//! The live dashboard feed (HardwareMonitor.cs): one sample a second while someone can see it.
//! Processor load from GetSystemTimes, memory, the GPU through NVML (load, memory, temperature,
//! clock) or the GPU Engine counters (load only), and the game's own processor and memory use.
//! CPU temperature and AMD/Intel GPU temperature are not read (0.9.0 dropped LibreHardwareMonitor).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tracing::{debug, info, warn};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{GetProcessTimes, GetSystemTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

use optima_core::abstractions::{Handler, PerformanceMonitor};
use optima_core::error::{Cancel, Result};
use optima_core::json::unix_ticks_now;
use optima_core::models::HardwareMetrics;

use super::gpu_engines::GpuEngineCounters;
use super::nvml::NvmlGpuReader;

const INTERVAL: Duration = Duration::from_secs(1);

fn ticks(t: FILETIME) -> u64 {
    ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64
}

/// (idle, kernel, user) in 100 ns; kernel includes idle.
fn system_times() -> (u64, u64, u64) {
    let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
    // SAFETY: out pointers to locals.
    let _ = unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) };
    (ticks(idle), ticks(kernel), ticks(user))
}

/// (total, available) physical memory in bytes.
fn memory_status() -> (u64, u64) {
    let mut status = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: an out pointer to a sized local.
    let _ = unsafe { GlobalMemoryStatusEx(&mut status) };
    (status.ullTotalPhys, status.ullAvailPhys)
}

/// A process handle opened once and kept (ProcessQuery.cs): it answers with the final figures even
/// after the process ended.
struct ProcessHandle(HANDLE);

// SAFETY: a kernel handle, used under the sampler's lock.
unsafe impl Send for ProcessHandle {}

impl ProcessHandle {
    fn open(process_id: i32) -> Option<Self> {
        // SAFETY: no pointers; the handle is closed on drop.
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id as u32) }.ok().map(Self)
    }

    /// Kernel plus user time, 100 ns.
    fn processor_time(&self) -> Option<u64> {
        let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
        // SAFETY: out pointers to locals.
        unsafe { GetProcessTimes(self.0, &mut created, &mut exited, &mut kernel, &mut user) }.ok()?;
        Some(ticks(kernel) + ticks(user))
    }

    fn working_set(&self) -> Option<u64> {
        let mut counters = PROCESS_MEMORY_COUNTERS::default();
        // SAFETY: an out pointer to a sized local.
        unsafe { GetProcessMemoryInfo(self.0, &mut counters, size_of::<PROCESS_MEMORY_COUNTERS>() as u32) }.ok()?;
        Some(counters.WorkingSetSize as u64)
    }
}

impl Drop for ProcessHandle {
    fn drop(&mut self) {
        // SAFETY: owned, closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

#[derive(Default)]
struct Sampler {
    nvml: Option<NvmlGpuReader>,
    gpu_engines: Option<GpuEngineCounters>,
    gpu_engines_unavailable: bool,
    previous_system: (u64, u64, u64),
    games: HashMap<i32, ProcessHandle>,
    previous_game_cpu: HashMap<i32, u64>,
    previous_game_sample: Option<Instant>,
}

impl Sampler {
    /// The baselines the first sample, one interval on, measures against: the processor's and the
    /// game's together. Without the game's, the first sample after every start (a restore from
    /// minimized or from the tray) read the game at 0% while it ran.
    fn take_baselines(&mut self) {
        self.previous_system = system_times();
        self.previous_game_cpu = self.games.iter().filter_map(|(pid, h)| Some((*pid, h.processor_time()?))).collect();
        self.previous_game_sample = Some(Instant::now());
    }

    fn sample(&mut self) -> HardwareMetrics {
        let (idle, kernel, user) = system_times();
        let (idle0, kernel0, user0) = std::mem::replace(&mut self.previous_system, (idle, kernel, user));
        let total = (kernel.wrapping_sub(kernel0) + user.wrapping_sub(user0)) as f64;
        let busy = total - idle.wrapping_sub(idle0) as f64;
        let cpu = if total > 0.0 { (100.0 * busy / total).clamp(0.0, 100.0) } else { 0.0 };

        let (ram_total, ram_available) = memory_status();
        let mut metrics = HardwareMetrics {
            timestamp: unix_ticks_now(),
            cpu_utilization_percent: cpu,
            ram_total_bytes: ram_total,
            ram_used_bytes: ram_total.saturating_sub(ram_available),
            ..Default::default()
        };
        match self.nvml.as_ref().filter(|n| n.is_available()) {
            Some(nvml) => {
                let reading = nvml.read();
                metrics.gpu_utilization_percent = reading.utilization_percent.unwrap_or(0.0);
                metrics.gpu_memory_used_bytes = reading.memory_used_bytes.unwrap_or(0);
                metrics.gpu_temperature_celsius = reading.temperature_c;
                metrics.gpu_clock_mhz = reading.clock_mhz;
            }
            None => metrics.gpu_utilization_percent = self.sample_gpu_engines(),
        }
        (metrics.game_cpu_percent, metrics.game_ram_bytes) = self.sample_games();
        metrics
    }

    fn sample_games(&mut self) -> (f64, u64) {
        if self.games.is_empty() {
            return (0.0, 0);
        }
        let now = Instant::now();
        let elapsed = self.previous_game_sample.replace(now).map_or(INTERVAL, |before| now - before);
        let processors = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
        let (mut cpu, mut ram) = (0.0, 0u64);
        for (pid, handle) in &self.games {
            ram += handle.working_set().unwrap_or(0);
            if let Some(now_cpu) = handle.processor_time() {
                if let Some(before) = self.previous_game_cpu.get(pid)
                    && !elapsed.is_zero()
                {
                    let used_ms = now_cpu.saturating_sub(*before) as f64 / 10_000.0;
                    cpu += 100.0 * used_ms / (elapsed.as_secs_f64() * 1000.0 * processors);
                }
                self.previous_game_cpu.insert(*pid, now_cpu);
            }
        }
        (cpu.clamp(0.0, 100.0), ram)
    }

    fn sample_gpu_engines(&mut self) -> f64 {
        if self.gpu_engines_unavailable {
            return 0.0;
        }
        if self.gpu_engines.is_none() {
            self.gpu_engines = GpuEngineCounters::open().map_err(|status| self.gpu_engines_off(status)).ok();
        }
        match self.gpu_engines.as_mut().map(|c| c.sample()) {
            Some(Ok(utilization)) => utilization,
            Some(Err(status)) => {
                self.gpu_engines_off(status);
                0.0
            }
            None => 0.0,
        }
    }

    fn gpu_engines_off(&mut self, status: u32) {
        debug!(pdh_status = format!("0x{status:08X}"), "GPU Engine counters unavailable; GPU utilization stays at 0");
        self.gpu_engines_unavailable = true;
        self.gpu_engines = None;
    }
}

struct Inner {
    sampler: Mutex<Sampler>,
    latest: Mutex<Option<HardwareMetrics>>,
    handlers: Mutex<Vec<Handler<HardwareMetrics>>>,
}

pub struct HardwareMonitor {
    inner: Arc<Inner>,
    loop_thread: Mutex<Option<(Cancel, JoinHandle<()>)>>,
}

impl Default for HardwareMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl HardwareMonitor {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Inner { sampler: Mutex::new(Sampler::default()), latest: Mutex::new(None), handlers: Mutex::new(Vec::new()) }),
            loop_thread: Mutex::new(None),
        }
    }
}

impl PerformanceMonitor for HardwareMonitor {
    fn latest(&self) -> Option<HardwareMetrics> {
        *self.inner.latest.lock().unwrap()
    }

    fn add_metrics_handler(&self, handler: Handler<HardwareMetrics>) {
        self.inner.handlers.lock().unwrap().push(handler);
    }

    fn set_game_process_ids(&self, process_ids: &[i32]) {
        let s = &mut *self.inner.sampler.lock().unwrap();
        s.games.retain(|pid, _| process_ids.contains(pid));
        s.previous_game_cpu.retain(|pid, _| process_ids.contains(pid));
        for pid in process_ids {
            if !s.games.contains_key(pid)
                && let Some(handle) = ProcessHandle::open(*pid)
            {
                s.games.insert(*pid, handle);
            }
        }
    }

    /// Blocks while NVML loads on the first start (keep it off the UI thread).
    fn start(&self) -> Result<()> {
        let mut running = self.loop_thread.lock().unwrap();
        if running.is_some() {
            return Ok(());
        }
        let nvml_available = {
            let mut s = self.inner.sampler.lock().unwrap();
            let nvml = s.nvml.get_or_insert_with(NvmlGpuReader::new).is_available();
            s.take_baselines();
            nvml
        };
        let cancel = Cancel::new();
        let (inner, stop) = (self.inner.clone(), cancel.clone());
        let thread = std::thread::spawn(move || {
            // The wait comes first: a sample taken straight after the baselines measured an
            // instant, which reads as 0% for the processor and the game alike.
            while stop.sleep(INTERVAL) {
                let metrics = inner.sampler.lock().unwrap().sample();
                *inner.latest.lock().unwrap() = Some(metrics);
                for handler in inner.handlers.lock().unwrap().iter() {
                    handler(&metrics);
                }
            }
        });
        *running = Some((cancel, thread));
        info!("Hardware monitor sampling (NVML available: {nvml_available})");
        Ok(())
    }

    fn stop(&self) {
        let Some((cancel, thread)) = self.loop_thread.lock().unwrap().take() else { return };
        cancel.cancel();
        if thread.join().is_err() {
            warn!("Hardware sampling loop panicked");
        }
        debug!("Hardware monitor paused");
    }
}

impl Drop for HardwareMonitor {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;

    #[test]
    fn the_first_sample_after_every_start_measures_a_busy_game() {
        // This test process stands in for the game, with one thread kept busy.
        let stop = Arc::new(AtomicBool::new(false));
        let spin = {
            let stop = stop.clone();
            std::thread::spawn(move || while !stop.load(Ordering::Relaxed) {})
        };
        let monitor = HardwareMonitor::new();
        monitor.set_game_process_ids(&[std::process::id() as i32]);
        let (tx, samples) = mpsc::channel();
        let tx = Mutex::new(tx);
        monitor.add_metrics_handler(Box::new(move |m| {
            let _ = tx.lock().unwrap().send(*m);
        }));

        // The monitor stops while the window is minimized or in the tray and starts on its return.
        for start in 1..=2 {
            while samples.try_recv().is_ok() {}
            monitor.start().unwrap();
            let metrics = samples.recv_timeout(Duration::from_secs(10)).unwrap();
            monitor.stop();
            assert!(metrics.game_cpu_percent > 0.0, "start {start}: the game read {}%", metrics.game_cpu_percent);
            assert!(metrics.ram_total_bytes > 0 && metrics.ram_used_bytes <= metrics.ram_total_bytes);
            assert!(metrics.game_ram_bytes > 0);
            assert!((0.0..=100.0).contains(&metrics.cpu_utilization_percent));
            assert_eq!(monitor.latest(), Some(metrics));
        }
        stop.store(true, Ordering::Relaxed);
        spin.join().unwrap();
    }
}
