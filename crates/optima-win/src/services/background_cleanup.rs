//! WindowsBackgroundCleanupService: closes only processes the user explicitly listed in their profile.

use std::collections::BTreeMap;

use optima_core::abstractions::BackgroundCleanupService;
use optima_core::error::{Error, Result};
use optima_core::text;
use optima_core::Cancel;
use tracing::{info, warn};

use crate::native::{process, window};

const NEVER_TOUCH: [&str; 16] = [
    "explorer", "dwm", "csrss", "winlogon", "services", "lsass", "svchost", "smss", "System", "Idle",
    "GooglePlayGamesServices", "crosvm", "client", "Bootstrapper", "Optima", "Optima.Watchdog",
];

/// System processes, the game, Google Play Games and Optima: never closed, never demoted.
pub fn is_protected(process_name: &str) -> bool {
    NEVER_TOUCH.iter().any(|n| text::eq_ignore_case(n, process_name))
}

#[derive(Default)]
pub struct WindowsBackgroundCleanupService;

impl WindowsBackgroundCleanupService {
    pub fn new() -> Self {
        Self
    }
}

fn sanitize(names: &[String]) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    for name in names.iter().map(|n| process::normalize_name(n)) {
        if !name.is_empty() && !is_protected(name) && !out.iter().any(|n| text::eq_ignore_case(n, name)) {
            out.push(name);
        }
    }
    out
}

fn ids_named(name: &str) -> Vec<i32> {
    process::entries().into_iter().filter(|e| text::eq_ignore_case(&e.name, name)).map(|e| e.id).collect()
}

impl BackgroundCleanupService for WindowsBackgroundCleanupService {
    fn estimate_impact(&self, process_names: &[String]) -> Result<BTreeMap<String, u64>> {
        let mut impact = BTreeMap::new();
        for name in sanitize(process_names) {
            let bytes: u64 = ids_named(name)
                .into_iter()
                .filter_map(|id| process::open_query(id).and_then(|h| process::working_set_bytes(*h)))
                .sum();
            if bytes > 0 {
                impact.insert(name.to_string(), bytes);
            }
        }
        Ok(impact)
    }

    fn close(&self, process_names: &[String], cancel: &Cancel) -> Result<Vec<String>> {
        let mut closed: Vec<String> = Vec::new();
        for name in sanitize(process_names) {
            cancel.check()?;
            for pid in ids_named(name) {
                let outcome = if window::close_main_window(pid) {
                    // Give it a moment to shut down cleanly before escalating.
                    match process::open(pid, windows::Win32::System::Threading::PROCESS_SYNCHRONIZE) {
                        Ok(handle) => {
                            let mut exited = false;
                            for _ in 0..60 {
                                if process::wait_for_exit(*handle, 50) {
                                    exited = true;
                                    break;
                                }
                                if cancel.is_cancelled() {
                                    return Err(Error::Cancelled);
                                }
                            }
                            if exited { Ok(()) } else { process::kill(pid).map(drop) }
                        }
                        Err(e) => Err(e),
                    }
                } else {
                    process::kill(pid).map(drop)
                };
                match outcome {
                    Ok(()) => {
                        info!(name, pid, "Closed background process");
                        if !closed.iter().any(|c| text::eq_ignore_case(c, name)) {
                            closed.push(name.to_string());
                        }
                    }
                    Err(e) => warn!(name, error = %e, "Could not close"),
                }
            }
        }
        Ok(closed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::process::tests::{WAITFOR, hidden};

    #[test]
    fn protected_names_are_never_listed_and_names_are_cleaned_once() {
        let names = ["Explorer.EXE", " chrome.exe ", "Chrome", "", "optima.watchdog"].map(String::from);
        assert_eq!(sanitize(&names), ["chrome"]);
    }

    #[test]
    fn a_listed_child_is_measured_and_closed() {
        // Closing goes by name, so only while no other waitfor runs: the demoter test's is held
        // off by the lock, and one from outside this test run makes the test stand down.
        let _only = WAITFOR.lock().unwrap_or_else(|e| e.into_inner());
        if !ids_named("waitfor").is_empty() {
            return;
        }
        let mut child = hidden("waitfor.exe", &["OptimaCleanupTest", "/T", "30"]);
        let service = WindowsBackgroundCleanupService::new();
        assert!(service.estimate_impact(&["waitfor".into()]).unwrap()["waitfor"] > 0);
        assert_eq!(service.close(&["WAITFOR.exe".into()], &Cancel::new()).unwrap(), ["WAITFOR"]);
        assert!(!child.wait().unwrap().success());
    }
}
