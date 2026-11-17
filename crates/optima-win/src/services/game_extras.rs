//! WindowsGameExtras: core parking and the power floor through the documented power-setting API,
//! the per-app graphics preference through the same registry value the Windows Settings app
//! writes, CPU sets and GPU priority. None of it needs administrator rights.

use optima_core::abstractions::{CoreParkingSnapshot, GameExtras, GpuPriorityResult, PowerFloorSnapshot, RunningProcess, ThreadCpuSets};
use optima_core::error::Result;
use optima_core::json::Stamp;
use optima_core::models::LogicalCpu;
use optima_core::text;
use tracing::{info, warn};

use super::background_cleanup::is_protected;
use crate::native::registry::{self, CURRENT_USER, Key};
use crate::native::{cpu_set, gpu_priority, power, process};

const GPU_PREFERENCES_KEY: &str = r"Software\Microsoft\DirectX\UserGpuPreferences";
const ADAPTER_ENTRY: &str = "GpuPreference=";
const ALL_CORES: u32 = 100;

#[derive(Default)]
pub struct WindowsGameExtras;

impl WindowsGameExtras {
    pub fn new() -> Self {
        Self
    }

    fn try_keep_cores_unparked(&self) -> Result<Option<CoreParkingSnapshot>> {
        let scheme = power::active_scheme()?;
        let (ac, dc) = power::read_value(scheme, power::MIN_UNPARKED_CORES)?;
        if ac >= ALL_CORES && dc >= ALL_CORES {
            return Ok(None);
        }
        power::write_value(scheme, power::MIN_UNPARKED_CORES, Some(ALL_CORES), Some(ALL_CORES))?;
        power::reactivate_if_active(scheme)?;
        info!(%scheme, ac, dc, "Core parking floor raised to 100% (was ac% on mains, dc% on battery)");
        Ok(Some(CoreParkingSnapshot { scheme, ac_min_cores_percent: ac, dc_min_cores_percent: dc }))
    }

    fn try_raise_power_floor(&self) -> Result<Option<PowerFloorSnapshot>> {
        let scheme = power::active_scheme()?;
        let (min_ac, _) = power::read_value(scheme, power::MIN_PROCESSOR_STATE)?;
        let (usb_ac, usb_dc) = power::read_value(scheme, power::USB_SELECTIVE_SUSPEND)?;
        let Some(snapshot) = PowerFloorSnapshot::of(scheme, min_ac, usb_ac, usb_dc) else { return Ok(None) };
        let written = (|| {
            let full = snapshot.ac_min_processor_percent.map(|_| PowerFloorSnapshot::FULL_SPEED);
            power::write_value(scheme, power::MIN_PROCESSOR_STATE, full, None)?;
            let off = |v: Option<u32>| v.map(|_| PowerFloorSnapshot::SUSPEND_OFF);
            power::write_value(scheme, power::USB_SELECTIVE_SUSPEND, off(snapshot.ac_usb_suspend), off(snapshot.dc_usb_suspend))?;
            power::reactivate_if_active(scheme)
        })();
        if let Err(e) = written {
            // Nothing is held when this fails, so a value already written would be read at the
            // next try as the plan's own and kept for good. What was written is put back first;
            // writing back one that was never changed writes the value it already has.
            if let Err(undo) = restore_power_floor(&snapshot) {
                warn!(%scheme, error = %undo, "The power floor could not be taken back after a failed change");
            }
            return Err(e);
        }
        info!(%scheme, min_ac, usb_ac, usb_dc, "Power floor set (minimum processor state, USB selective suspend on mains and battery were these)");
        Ok(Some(snapshot))
    }
}

fn restore_power_floor(snapshot: &PowerFloorSnapshot) -> Result<()> {
    power::write_value(snapshot.scheme, power::MIN_PROCESSOR_STATE, snapshot.ac_min_processor_percent, None)?;
    power::write_value(snapshot.scheme, power::USB_SELECTIVE_SUSPEND, snapshot.ac_usb_suspend, snapshot.dc_usb_suspend)?;
    power::reactivate_if_active(snapshot.scheme)
}

impl GameExtras for WindowsGameExtras {
    fn keep_cores_unparked(&self) -> Option<CoreParkingSnapshot> {
        self.try_keep_cores_unparked().unwrap_or_else(|e| {
            warn!(error = %e, "Core parking floor could not be raised");
            None
        })
    }

    fn restore_core_parking(&self, snapshot: &CoreParkingSnapshot) {
        let restored = power::write_value(
            snapshot.scheme,
            power::MIN_UNPARKED_CORES,
            Some(snapshot.ac_min_cores_percent),
            Some(snapshot.dc_min_cores_percent),
        )
        .and_then(|_| power::reactivate_if_active(snapshot.scheme));
        match restored {
            Ok(()) => info!(scheme = %snapshot.scheme, "Core parking floor restored"),
            Err(e) => warn!(scheme = %snapshot.scheme, error = %e, "Core parking floor could not be restored"),
        }
    }

    fn raise_power_floor(&self) -> Option<PowerFloorSnapshot> {
        self.try_raise_power_floor().unwrap_or_else(|e| {
            warn!(error = %e, "The power floor could not be raised");
            None
        })
    }

    fn restore_power_floor(&self, snapshot: &PowerFloorSnapshot) {
        match restore_power_floor(snapshot) {
            Ok(()) => info!(scheme = %snapshot.scheme, "Power floor restored"),
            Err(e) => warn!(scheme = %snapshot.scheme, error = %e, "Power floor could not be restored"),
        }
    }

    fn process_path(&self, process_id: i32) -> Option<String> {
        process::open_query(process_id).and_then(|h| process::image_path(*h))
    }

    fn gpu_preference(&self, executable_path: &str) -> Option<String> {
        let data = registry::value(CURRENT_USER, GPU_PREFERENCES_KEY, executable_path);
        gpu_preference_of(data.as_ref().and_then(|v| v.as_text()))
    }

    fn set_gpu_preference(&self, executable_path: &str, preference: Option<&str>) {
        let written = Key::create(CURRENT_USER, GPU_PREFERENCES_KEY).and_then(|key| {
            let current = key.value(executable_path);
            let updated = with_gpu_preference(current.as_ref().and_then(|v| v.as_text()), preference);
            if updated.is_empty() { key.delete_value(executable_path) } else { key.set_string(executable_path, &updated) }
        });
        match written {
            Ok(()) => info!(path = executable_path, preference = preference.unwrap_or("cleared"), "Graphics preference set"),
            Err(e) => warn!(path = executable_path, error = %e, "Graphics preference could not be written"),
        }
    }

    fn read_processors(&self) -> Vec<LogicalCpu> {
        cpu_set::read_processors().unwrap_or_else(|e| {
            warn!(error = %e, "The CPU set table could not be read");
            Vec::new()
        })
    }

    fn place_process(&self, process_id: i32, cpu_set_ids: Option<&[u32]>) -> bool {
        let placed = cpu_set::set_default_cpu_sets(process_id, cpu_set_ids);
        let action = cpu_set_ids.map_or("cleared".into(), |ids| {
            format!("set to {}", ids.iter().map(u32::to_string).collect::<Vec<_>>().join(","))
        });
        info!(pid = process_id, action, result = if placed { "done" } else { "refused or gone" }, "CPU sets of process");
        placed
    }

    fn read_placement(&self, process_id: i32) -> Option<Vec<u32>> {
        cpu_set::default_cpu_sets(process_id)
    }

    fn read_thread_placement(&self, process_id: i32) -> Vec<ThreadCpuSets> {
        cpu_set::thread_cpu_sets(process_id)
    }

    fn place_thread(&self, process_id: i32, thread: &ThreadCpuSets, cpu_set_ids: &[u32]) -> bool {
        cpu_set::set_thread_cpu_sets(process_id, thread, cpu_set_ids)
    }

    fn count_pinned_threads(&self, process_id: i32, logical_processors: &[i32]) -> i32 {
        cpu_set::count_pinned_threads(process_id, logical_processors)
    }

    fn find_processes(&self, names: &[String]) -> Vec<RunningProcess> {
        let wanted: Vec<&str> = names.iter().map(|n| process::normalize_name(n)).filter(|n| !n.is_empty() && !is_protected(n)).collect();
        let own_session = process::own_session();
        process::running()
            .into_iter()
            .filter(|(_, name)| wanted.iter().any(|w| text::eq_ignore_case(w, name)))
            // Another user's programs are not this user's to move.
            .filter(|(id, _)| own_session.is_some() && process::session_of(*id) == own_session)
            .filter_map(|(id, _)| self.start_time_of(id).map(|started| RunningProcess { process_id: id, started_at: Some(started) }))
            .collect()
    }

    fn start_time_of(&self, process_id: i32) -> Option<Stamp> {
        let handle = process::open_query(process_id)?;
        if process::has_exited(*handle) { None } else { process::start_time(*handle) }
    }

    fn read_gpu_priority(&self, process_id: i32) -> (GpuPriorityResult, i32) {
        gpu_priority::read(process_id)
    }

    fn set_gpu_priority(&self, process_id: i32, priority_class: i32) -> GpuPriorityResult {
        let result = gpu_priority::set(process_id, priority_class);
        info!(pid = process_id, class = priority_class, ?result, "GPU priority of process set");
        result
    }
}

fn entries(data: Option<&str>) -> impl Iterator<Item = &str> {
    data.unwrap_or_default().split(';').map(str::trim).filter(|e| !e.is_empty())
}

fn is_adapter_entry(entry: &str) -> bool {
    entry.len() >= ADAPTER_ENTRY.len() && entry.is_char_boundary(ADAPTER_ENTRY.len()) && text::eq_ignore_case(&entry[..ADAPTER_ENTRY.len()], ADAPTER_ENTRY)
}

/// The adapter choice in a Windows value such as "SwapEffectUpgradeEnable=1;GpuPreference=1;".
pub fn gpu_preference_of(data: Option<&str>) -> Option<String> {
    entries(data).find(|e| is_adapter_entry(e)).map(|e| e[ADAPTER_ENTRY.len()..].to_string())
}

/// The value holds other per-app choices beside the adapter (windowed optimizations, Auto HDR),
/// so only the adapter entry is replaced or taken out.
pub fn with_gpu_preference(data: Option<&str>, preference: Option<&str>) -> String {
    let mut kept: Vec<String> = entries(data).filter(|e| !is_adapter_entry(e)).map(String::from).collect();
    if let Some(p) = preference {
        kept.push(format!("{ADAPTER_ENTRY}{p}"));
    }
    if kept.is_empty() { String::new() } else { kept.join(";") + ";" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_adapter_entry_of_the_windows_value_is_touched() {
        let cases = [
            (None, Some("2"), "GpuPreference=2;"),
            (Some("GpuPreference=1;"), Some("2"), "GpuPreference=2;"),
            (Some("SwapEffectUpgradeEnable=1;GpuPreference=1;"), Some("2"), "SwapEffectUpgradeEnable=1;GpuPreference=2;"),
            (Some("SwapEffectUpgradeEnable=1;GpuPreference=2;"), None, "SwapEffectUpgradeEnable=1;"),
            (Some("SwapEffectUpgradeEnable=1;GpuPreference=2;"), Some("1"), "SwapEffectUpgradeEnable=1;GpuPreference=1;"),
            (Some("GpuPreference=2;"), None, ""),
        ];
        for (existing, preference, expected) in cases {
            assert_eq!(with_gpu_preference(existing, preference), expected);
        }
    }

    #[test]
    fn the_adapter_choice_is_read_from_the_windows_value() {
        assert_eq!(gpu_preference_of(None), None);
        assert_eq!(gpu_preference_of(Some("SwapEffectUpgradeEnable=1;")), None);
        assert_eq!(gpu_preference_of(Some("GpuPreference=1;")).as_deref(), Some("1"));
        assert_eq!(gpu_preference_of(Some("SwapEffectUpgradeEnable=1;GpuPreference=2;")).as_deref(), Some("2"));
    }

    #[test]
    fn this_processs_start_is_found_by_name() {
        let extras = WindowsGameExtras::new();
        let me = std::process::id() as i32;
        let exe = std::env::current_exe().unwrap();
        let name = exe.file_name().unwrap().to_str().unwrap().to_uppercase();
        let found = extras.find_processes(&[name]);
        assert!(found.iter().any(|p| p.process_id == me && p.started_at == extras.start_time_of(me)));
        assert!(extras.process_path(me).unwrap().eq_ignore_ascii_case(exe.to_str().unwrap()));
        assert!(extras.find_processes(&["explorer".into()]).is_empty());
    }

    #[test]
    #[ignore = "writes HKCU\\Software\\Microsoft\\DirectX\\UserGpuPreferences on this PC"]
    fn the_real_graphics_preference_round_trips_and_leaves_nothing_behind() {
        let extras = WindowsGameExtras::new();
        let path = format!(r"C:\optima-test\{:x}.exe", optima_core::json::unix_ticks_now());
        assert_eq!(extras.gpu_preference(&path), None);
        extras.set_gpu_preference(&path, Some("2"));
        let read = extras.gpu_preference(&path);
        extras.set_gpu_preference(&path, None);
        assert_eq!(read.as_deref(), Some("2"));
        assert_eq!(extras.gpu_preference(&path), None);
    }

    #[test]
    #[ignore = "raises and restores the active power plan's core parking and power floor on this PC"]
    fn core_parking_and_the_power_floor_are_put_back_as_found() {
        let extras = WindowsGameExtras::new();
        let scheme = power::active_scheme().unwrap();
        let before = [power::MIN_UNPARKED_CORES, power::MIN_PROCESSOR_STATE, power::USB_SELECTIVE_SUSPEND]
            .map(|s| power::read_value(scheme, s).unwrap());
        if let Some(s) = extras.keep_cores_unparked() {
            assert_eq!(power::read_value(scheme, power::MIN_UNPARKED_CORES).unwrap(), (100, 100));
            extras.restore_core_parking(&s);
        }
        if let Some(s) = extras.raise_power_floor() {
            extras.restore_power_floor(&s);
        }
        let after = [power::MIN_UNPARKED_CORES, power::MIN_PROCESSOR_STATE, power::USB_SELECTIVE_SUSPEND]
            .map(|s| power::read_value(scheme, s).unwrap());
        assert_eq!(before, after);
    }
}
