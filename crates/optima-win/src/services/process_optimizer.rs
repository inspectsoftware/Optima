//! WindowsProcessOptimizer: reversible per-process tuning (priority class, CPU affinity, EcoQoS).

use optima_core::abstractions::ProcessOptimizer;
use optima_core::error::Result;
use optima_core::models::{PerformanceProfile, ProcessPriorityLevel, ProcessStateSnapshot};
use optima_core::text;
use tracing::{debug, info, warn};
use windows::Win32::Foundation::ERROR_INVALID_PARAMETER;
use windows::Win32::System::Threading::{PROCESS_ACCESS_RIGHTS, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION, SetPriorityClass, SetProcessAffinityMask};

use crate::native::process::{self, ProcessHandle};

#[derive(Default)]
pub struct WindowsProcessOptimizer;

impl WindowsProcessOptimizer {
    pub fn new() -> Self {
        Self
    }
}

const TUNE_ACCESS: PROCESS_ACCESS_RIGHTS = PROCESS_ACCESS_RIGHTS(PROCESS_QUERY_LIMITED_INFORMATION.0 | PROCESS_SET_INFORMATION.0);

enum Opened {
    Gone,
    Refused(windows::core::Error),
    Open(ProcessHandle),
}

/// `Process.GetProcessById` and its handle: an id no process holds is gone, anything else refused.
fn open(process_id: i32) -> Opened {
    match process::open(process_id, TUNE_ACCESS) {
        Ok(h) => Opened::Open(h),
        Err(e) if e.code() == ERROR_INVALID_PARAMETER.to_hresult() => Opened::Gone,
        Err(e) => Opened::Refused(e),
    }
}

fn set_priority(process: &ProcessHandle, level: ProcessPriorityLevel) -> windows::core::Result<()> {
    unsafe { SetPriorityClass(**process, process::to_priority_class(level)) }
}

fn set_affinity(process: &ProcessHandle, mask: u64) -> windows::core::Result<()> {
    unsafe { SetProcessAffinityMask(**process, mask as usize) }
}

fn system_affinity_mask() -> u64 {
    let count = std::thread::available_parallelism().map_or(1, |n| n.get());
    if count >= 64 { u64::MAX } else { (1u64 << count) - 1 }
}

impl ProcessOptimizer for WindowsProcessOptimizer {
    fn apply(&self, process_id: i32, profile: &PerformanceProfile) -> Result<Option<ProcessStateSnapshot>> {
        let wants_priority = profile.priority != ProcessPriorityLevel::Unchanged;
        let wants_affinity = profile.cpu_affinity_mask != 0;
        if !wants_priority && !wants_affinity && !profile.disable_power_throttling {
            return Ok(None);
        }
        let process = match open(process_id) {
            Opened::Open(p) => p,
            Opened::Gone => {
                warn!(pid = process_id, "Process exited before optimization could be applied");
                return Ok(None);
            }
            Opened::Refused(e) => {
                // Refused for a protected process. Not a reason to fail a session that is already running.
                warn!(pid = process_id, error = %e, "Could not read process settings; leaving it untouched");
                return Ok(None);
            }
        };
        let read = || -> windows::core::Result<ProcessStateSnapshot> {
            Ok(ProcessStateSnapshot {
                original_priority: process::from_priority_class(process::priority_class(*process)?),
                original_affinity_mask: process::affinity_mask(*process)?,
                power_throttling_was_enabled: process::is_power_throttling_enabled(*process).unwrap_or(false),
                ..ProcessStateSnapshot::new(process_id, &process::image_name(*process).unwrap_or_default())
            })
        };
        let snapshot = match read() {
            Ok(s) => s,
            Err(e) => {
                warn!(pid = process_id, error = %e, "Could not read process settings; leaving it untouched");
                return Ok(None);
            }
        };
        let name = &snapshot.process_name;

        let applied = (|| -> windows::core::Result<()> {
            if wants_priority {
                set_priority(&process, profile.priority)?;
                info!(priority = ?profile.priority, name, pid = process_id, "Priority applied");
            }
            if wants_affinity {
                let mask = profile.cpu_affinity_mask & system_affinity_mask();
                if mask != 0 {
                    set_affinity(&process, mask)?;
                    info!(name, "CPU affinity 0x{mask:X} applied");
                }
            }
            if profile.disable_power_throttling {
                process::set_power_throttling(*process, Some(false))?;
                info!(name, "Power throttling disabled");
            }
            Ok(())
        })();
        if let Err(e) = applied {
            warn!(pid = process_id, error = %e, "Could not fully optimize process, partial settings remain and will be restored");
        }
        Ok(Some(snapshot))
    }

    fn reassert(&self, baseline: &ProcessStateSnapshot, profile: &PerformanceProfile) -> Result<bool> {
        let Opened::Open(process) = open(baseline.process_id) else { return Ok(false) };
        let mut changed = false;
        let result = (|| -> windows::core::Result<()> {
            // Guard against PID reuse: only touch the process if the name still matches.
            if !process::image_name(*process).is_some_and(|n| text::eq_ignore_case(&n, &baseline.process_name)) {
                return Ok(());
            }
            let name = &baseline.process_name;
            if profile.priority != ProcessPriorityLevel::Unchanged
                && process::priority_class(*process)? != process::to_priority_class(profile.priority).0
            {
                set_priority(&process, profile.priority)?;
                info!(priority = ?profile.priority, name, pid = baseline.process_id, "Priority re-asserted");
                changed = true;
            }
            if profile.cpu_affinity_mask != 0 {
                let mask = profile.cpu_affinity_mask & system_affinity_mask();
                if mask != 0 && process::affinity_mask(*process)? != mask {
                    set_affinity(&process, mask)?;
                    info!(name, "CPU affinity 0x{mask:X} re-asserted");
                    changed = true;
                }
            }
            if profile.disable_power_throttling {
                match process::is_power_throttling_enabled(*process) {
                    Some(true) => {
                        process::set_power_throttling(*process, Some(false))?;
                        info!(name, "Power throttling disabled again");
                        changed = true;
                    }
                    // Windows 10 cannot read EcoQoS back, so it is applied again unseen; not
                    // counted as a correction, since there is no telling whether it was one.
                    None => process::set_power_throttling(*process, Some(false))?,
                    Some(false) => {}
                }
            }
            Ok(())
        })();
        if let Err(e) = result {
            debug!(pid = baseline.process_id, error = %e, "Could not re-assert process settings");
        }
        Ok(changed)
    }

    fn restore(&self, snapshot: &ProcessStateSnapshot) -> Result<()> {
        let Opened::Open(process) = open(snapshot.process_id) else { return Ok(()) };
        let result = (|| -> windows::core::Result<()> {
            // Guard against PID reuse: only touch the process if the name still matches.
            if !process::image_name(*process).is_some_and(|n| text::eq_ignore_case(&n, &snapshot.process_name)) {
                return Ok(());
            }
            // A demoted process carries its start time, which also tells it from a later process
            // of the same name that Windows gave its id to, as browsers start them all the time.
            if let Some(started) = &snapshot.start_time
                && !process::start_time(*process).is_some_and(|now| process::same_instant(&now, started))
            {
                return Ok(());
            }
            set_priority(&process, snapshot.original_priority)?;
            if snapshot.original_affinity_mask != 0 {
                set_affinity(&process, snapshot.original_affinity_mask)?;
            }
            process::set_power_throttling(*process, snapshot.power_throttling_was_enabled.then_some(true))
        })();
        if let Err(e) = result {
            warn!(pid = snapshot.process_id, error = %e, "Could not restore process settings");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use optima_core::json::Stamp;

    use super::*;
    use crate::native::process::tests::idle_child;

    /// Runs the real optimizer against a throwaway child process, because the keeper's whole
    /// promise is that it puts a setting back after something else changed it, and a fake cannot
    /// show that the process APIs actually read and write what we think.
    struct Child(std::process::Child, ProcessHandle);

    impl Child {
        fn start() -> Self {
            let child = idle_child();
            let handle = process::open(child.id() as i32, TUNE_ACCESS).unwrap();
            Self(child, handle)
        }
        fn pid(&self) -> i32 {
            self.0.id() as i32
        }
        fn priority(&self) -> ProcessPriorityLevel {
            process::from_priority_class(process::priority_class(*self.1).unwrap())
        }
    }

    impl Drop for Child {
        fn drop(&mut self) {
            let _ = process::kill_tree(self.pid());
            let _ = self.0.wait();
        }
    }

    #[test]
    fn reassert_puts_back_a_priority_and_throttling_something_else_changed() {
        let child = Child::start();
        let optimizer = WindowsProcessOptimizer::new();
        let profile = PerformanceProfile { priority: ProcessPriorityLevel::High, disable_power_throttling: true, ..Default::default() };

        let baseline = optimizer.apply(child.pid(), &profile).unwrap().unwrap();
        assert_eq!(baseline.original_priority, ProcessPriorityLevel::Normal);
        assert_eq!(baseline.process_name, "cmd");
        assert_eq!(child.priority(), ProcessPriorityLevel::High);

        // Something else on the machine demotes the game and re-enables EcoQoS.
        set_priority(&child.1, ProcessPriorityLevel::Normal).unwrap();
        process::set_power_throttling(*child.1, Some(true)).unwrap();
        // Windows 10 cannot read EcoQoS back (None); where it can, it must read as on now.
        assert_ne!(process::is_power_throttling_enabled(*child.1), Some(false));

        assert!(optimizer.reassert(&baseline, &profile).unwrap());

        assert_eq!(child.priority(), ProcessPriorityLevel::High);
        assert_ne!(process::is_power_throttling_enabled(*child.1), Some(true));
        // The keeper corrects the process; it must never rewrite the baseline it restores from.
        assert_eq!(baseline.original_priority, ProcessPriorityLevel::Normal);

        optimizer.restore(&baseline).unwrap();
        assert_eq!(child.priority(), ProcessPriorityLevel::Normal);
    }

    #[test]
    fn reassert_puts_back_an_affinity_mask_something_else_changed() {
        let child = Child::start();
        let optimizer = WindowsProcessOptimizer::new();
        let profile = PerformanceProfile { cpu_affinity_mask: 1, ..Default::default() };

        let baseline = optimizer.apply(child.pid(), &profile).unwrap().unwrap();
        assert_eq!(process::affinity_mask(*child.1).unwrap(), 1);

        set_affinity(&child.1, system_affinity_mask()).unwrap();
        assert_eq!(process::affinity_mask(*child.1).unwrap(), system_affinity_mask());

        optimizer.reassert(&baseline, &profile).unwrap();
        assert_eq!(process::affinity_mask(*child.1).unwrap(), 1);
    }

    #[test]
    fn restore_leaves_a_later_process_with_the_same_name_and_id_alone() {
        // A demoted cmd ended and Windows gave its id to another cmd: same id and name, later start.
        let child = Child::start();
        let started = process::start_time(*child.1).unwrap().unix_ticks().unwrap();
        let ended_one = ProcessStateSnapshot {
            original_priority: ProcessPriorityLevel::AboveNormal,
            start_time: Some(Stamp::from_unix_ticks(started - 5 * 60 * 10_000_000)),
            ..ProcessStateSnapshot::new(child.pid(), "cmd")
        };
        let optimizer = WindowsProcessOptimizer::new();

        optimizer.restore(&ended_one).unwrap();
        assert_eq!(child.priority(), ProcessPriorityLevel::Normal);

        // The process the snapshot was taken of is still put back.
        optimizer.restore(&ProcessStateSnapshot { start_time: Some(Stamp::from_unix_ticks(started)), ..ended_one }).unwrap();
        assert_eq!(child.priority(), ProcessPriorityLevel::AboveNormal);
    }

    #[test]
    fn a_process_that_is_gone_is_neither_tuned_nor_an_error() {
        let mut child = idle_child();
        let pid = child.id() as i32;
        child.kill().unwrap();
        child.wait().unwrap();
        let profile = PerformanceProfile { priority: ProcessPriorityLevel::High, ..Default::default() };
        // The Child's handle keeps the id from being reused while this runs.
        let optimizer = WindowsProcessOptimizer::new();
        let snapshot = ProcessStateSnapshot::new(pid, "cmd");
        assert!(!optimizer.reassert(&snapshot, &profile).unwrap());
        optimizer.restore(&snapshot).unwrap();
    }
}
