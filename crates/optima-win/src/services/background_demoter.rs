//! WindowsBackgroundDemoter: below-normal priority plus efficiency mode for the listed background
//! programs. Nothing is closed.

use std::collections::HashSet;

use optima_core::abstractions::BackgroundDemoter;
use optima_core::error::Result;
use optima_core::models::ProcessStateSnapshot;
use optima_core::text;
use tracing::{debug, info};
use windows::Win32::System::Threading::{
    BELOW_NORMAL_PRIORITY_CLASS, IDLE_PRIORITY_CLASS, PROCESS_ACCESS_RIGHTS, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SET_INFORMATION, REALTIME_PRIORITY_CLASS, SetPriorityClass,
};

use super::background_cleanup::is_protected;
use crate::native::process;

#[derive(Default)]
pub struct WindowsBackgroundDemoter;

impl WindowsBackgroundDemoter {
    pub fn new() -> Self {
        Self
    }
}

/// The names to demote: trimmed, without ".exe", never a protected one.
fn wanted(process_names: &[String]) -> Vec<&str> {
    let mut names: Vec<&str> = Vec::new();
    for name in process_names.iter().map(|n| process::normalize_name(n)) {
        if !name.is_empty() && !is_protected(name) && !names.iter().any(|n| text::eq_ignore_case(n, name)) {
            names.push(name);
        }
    }
    names
}

impl BackgroundDemoter for WindowsBackgroundDemoter {
    fn demote(&self, process_names: &[String], already_demoted: &HashSet<i32>) -> Result<Vec<ProcessStateSnapshot>> {
        let names = wanted(process_names);
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let own_session = process::own_session();
        let mut demoted: Vec<ProcessStateSnapshot> = Vec::new();
        // One listing of the system for the whole list: this runs every twenty seconds beside the game.
        for (id, name) in process::entries().into_iter().map(|e| (e.id, e.name)) {
            if !names.iter().any(|n| text::eq_ignore_case(n, &name)) || already_demoted.contains(&id) {
                continue;
            }
            // Another user's programs are not this user's to slow down.
            if process::session_of(id) != own_session {
                continue;
            }
            let access = PROCESS_ACCESS_RIGHTS(PROCESS_QUERY_LIMITED_INFORMATION.0 | PROCESS_SET_INFORMATION.0);
            let result = (|| -> windows::core::Result<()> {
                let handle = process::open(id, access)?;
                let original = process::priority_class(*handle)?;
                // Already out of the way, or raised on purpose by something that knows why.
                if [IDLE_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, REALTIME_PRIORITY_CLASS].iter().any(|c| c.0 == original) {
                    return Ok(());
                }
                let snapshot = ProcessStateSnapshot {
                    original_priority: process::from_priority_class(original),
                    original_affinity_mask: 0,
                    power_throttling_was_enabled: process::is_power_throttling_enabled(*handle).unwrap_or(false),
                    start_time: process::start_time(*handle),
                    ..ProcessStateSnapshot::new(id, &name)
                };
                unsafe { SetPriorityClass(*handle, BELOW_NORMAL_PRIORITY_CLASS) }?;
                // Recorded before the second step: a priority lowered here has to be put back
                // even when efficiency mode then fails.
                demoted.push(snapshot);
                process::set_power_throttling(*handle, Some(true))
            })();
            if let Err(e) = result {
                // Exited, or protected: left exactly as it is.
                debug!(name, error = %e, "Could not demote");
            }
        }
        if !demoted.is_empty() {
            let mut programs: Vec<&str> = Vec::new();
            for d in &demoted {
                if !programs.iter().any(|p| text::eq_ignore_case(p, &d.process_name)) {
                    programs.push(&d.process_name);
                }
            }
            info!(count = demoted.len(), names = programs.join(", "), "Demoted background process(es)");
        }
        Ok(demoted)
    }

    fn is_still_running(&self, demoted: &ProcessStateSnapshot) -> bool {
        let Some(handle) = process::open_query(demoted.process_id) else { return false };
        !process::has_exited(*handle)
            && demoted.start_time.as_ref().is_none_or(|s| process::start_time(*handle).is_some_and(|now| process::same_instant(&now, s)))
    }
}

#[cfg(test)]
mod tests {
    use optima_core::abstractions::ProcessOptimizer;
    use optima_core::json::Stamp;
    use optima_core::models::ProcessPriorityLevel;

    use super::*;
    use crate::native::process::tests::{WAITFOR, hidden};
    use crate::services::WindowsProcessOptimizer;

    #[test]
    fn a_real_process_is_demoted_and_comes_back_exactly() {
        // waitfor, not ping: other tests start ping children at the same time, and this test must
        // only ever demote a process it started itself.
        let _only = WAITFOR.lock().unwrap_or_else(|e| e.into_inner());
        let mut child = hidden("waitfor.exe", &["OptimaDemotionTest", "/T", "30"]);
        let pid = child.id() as i32;
        let handle = process::open(pid, PROCESS_ACCESS_RIGHTS(PROCESS_QUERY_LIMITED_INFORMATION.0 | PROCESS_SET_INFORMATION.0)).unwrap();
        let run = || {
            unsafe { SetPriorityClass(*handle, process::to_priority_class(ProcessPriorityLevel::AboveNormal)) }.unwrap();
            let demoter = WindowsBackgroundDemoter::new();
            // Any other instance on the machine is declared "already demoted" so this test only touches its own.
            let others: HashSet<i32> =
                process::entries().into_iter().filter(|e| text::eq_ignore_case(&e.name, "waitfor") && e.id != pid).map(|e| e.id).collect();

            // Written the way a user might type it: matched whatever the case, the extension or the spaces.
            let demoted = demoter.demote(&["WaitFor.exe ".to_string()], &others).unwrap();
            assert_eq!(demoted.len(), 1);
            let snapshot = &demoted[0];

            assert_eq!(process::from_priority_class(process::priority_class(*handle).unwrap()), ProcessPriorityLevel::BelowNormal);
            assert_eq!(snapshot.original_priority, ProcessPriorityLevel::AboveNormal);
            // What tells this process apart from a later one given the same id.
            assert_eq!(snapshot.start_time, process::start_time(*handle));
            assert!(demoter.is_still_running(snapshot));
            let earlier = Stamp::from_unix_ticks(snapshot.start_time.as_ref().unwrap().unix_ticks().unwrap() - 60 * 10_000_000);
            assert!(!demoter.is_still_running(&ProcessStateSnapshot { start_time: Some(earlier), ..snapshot.clone() }));

            WindowsProcessOptimizer::new().restore(snapshot).unwrap();
            assert_eq!(process::from_priority_class(process::priority_class(*handle).unwrap()), ProcessPriorityLevel::AboveNormal);
        };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
        let _ = child.kill();
        let _ = child.wait();
        outcome.unwrap();
    }

    #[test]
    fn a_process_that_has_ended_is_not_still_running() {
        let mut child = hidden("cmd.exe", &["/c", "exit 0"]);
        child.wait().unwrap();
        let demoter = WindowsBackgroundDemoter::new();
        assert!(!demoter.is_still_running(&ProcessStateSnapshot::new(child.id() as i32, "cmd")));
    }

    #[test]
    fn protected_names_are_never_demoted_whatever_the_list_says() {
        let names = ["explorer", "crosvm.exe", "Optima", "svchost"].map(String::from);
        assert!(wanted(&names).is_empty());
        assert!(WindowsBackgroundDemoter::new().demote(&names, &HashSet::new()).unwrap().is_empty());
    }
}
