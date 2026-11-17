//! WindowsTimerResolution: holds a system timer resolution on behalf of Optima's own process. No
//! administrator rights are involved. The half-millisecond step is only reachable through
//! NtSetTimerResolution; the documented timeBeginPeriod stops at one millisecond.

use std::sync::Mutex;

use optima_core::abstractions::TimerResolution;
use optima_core::boost::timer_resolution::{TimerResolutionReach, reach_for};
use tracing::{debug, info, warn};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{GetCurrentProcess, PROCESS_SET_INFORMATION};

use crate::native::registry::{self, LOCAL_MACHINE};
use crate::native::{process, windows_build};

const KERNEL_KEY: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\kernel";
const GLOBAL_REQUESTS_VALUE: &str = "GlobalTimerResolutionRequests";

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn NtSetTimerResolution(desired: u32, set: u8, current: *mut u32) -> i32;
    fn NtQueryTimerResolution(minimum: *mut u32, maximum: *mut u32, current: *mut u32) -> i32;
}

#[derive(Default)]
pub struct WindowsTimerResolution {
    /// The resolution held, in 100 ns units; 0 when none.
    held: Mutex<u32>,
}

impl WindowsTimerResolution {
    pub fn new() -> Self {
        Self::default()
    }
}

fn try_honor(process: HANDLE, process_id: i32) {
    if let Err(e) = process::honor_timer_resolution_requests(process) {
        debug!(pid = process_id, error = %e, "Could not set the timer rule");
    }
}

fn release_held(held: &mut u32) {
    if *held == 0 {
        return;
    }
    let mut current = 0;
    unsafe { NtSetTimerResolution(*held, 0, &mut current) };
    *held = 0;
    info!("Timer resolution released");
}

impl TimerResolution for WindowsTimerResolution {
    fn windows_build(&self) -> i32 {
        windows_build()
    }

    fn global_requests_enabled(&self) -> bool {
        registry::value(LOCAL_MACHINE, KERNEL_KEY, GLOBAL_REQUESTS_VALUE).and_then(|v| v.as_dword()) == Some(1)
    }

    fn current_ms(&self) -> f64 {
        let (mut min, mut max, mut current) = (0, 0, 0);
        if unsafe { NtQueryTimerResolution(&mut min, &mut max, &mut current) } == 0 { current as f64 / 10_000.0 } else { 0.0 }
    }

    fn hold(&self, hundred_nanoseconds: u32) -> Option<f64> {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        if *held != 0 && *held != hundred_nanoseconds {
            release_held(&mut held);
        }
        // Windows 11 would drop the request as soon as Optima's window is hidden behind the game.
        if reach_for(self.windows_build()) == TimerResolutionReach::OwnProcessUnlessGlobalSwitch {
            try_honor(unsafe { GetCurrentProcess() }, std::process::id() as i32);
        }
        let mut applied = 0;
        let status = unsafe { NtSetTimerResolution(hundred_nanoseconds, 1, &mut applied) };
        if status != 0 {
            warn!(requested = hundred_nanoseconds, "Windows refused timer resolution (0x{status:08X})");
            return None;
        }
        *held = hundred_nanoseconds;
        info!(asked_ms = hundred_nanoseconds as f64 / 10_000.0, applied_ms = applied as f64 / 10_000.0, "Timer resolution held");
        Some(applied as f64 / 10_000.0)
    }

    fn release(&self) {
        release_held(&mut self.held.lock().unwrap_or_else(|e| e.into_inner()));
    }

    fn honor_requests_of(&self, process_id: i32) {
        if reach_for(self.windows_build()) != TimerResolutionReach::OwnProcessUnlessGlobalSwitch {
            return;
        }
        // A process that exited in the meantime cannot be opened, and is left at that.
        if let Ok(handle) = process::open(process_id, PROCESS_SET_INFORMATION) {
            try_honor(*handle, process_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_current_resolution_and_the_build_can_be_read() {
        let timer = WindowsTimerResolution::new();
        assert!((0.4..=15.7).contains(&timer.current_ms()));
        assert!(timer.windows_build() > 10000);
        let _ = timer.global_requests_enabled();
    }

    #[test]
    #[ignore = "holds a 1 ms timer resolution on this PC for a moment"]
    fn windows_applies_and_releases_a_real_request() {
        let timer = WindowsTimerResolution::new();
        let applied = timer.hold(10_000);
        let current = timer.current_ms();
        timer.release();
        assert!(applied.is_some());
        // Another program may already hold something finer; it is never coarser than what was asked.
        assert!((0.4..=1.05).contains(&current));
    }
}
