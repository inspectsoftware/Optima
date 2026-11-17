//! WindowsProcessMonitor: watches Google Play Games, the emulator and the game window by polling.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use optima_core::abstractions::{ProcessMonitor, TrackedProcess, TrackedProcessKind};
use optima_core::detection::{RulesProvider, matches_any, rule_patterns};
use optima_core::error::{Cancel, Error, Result};
use optima_core::models::{DetectionRules, GameRuntimeState};
use optima_core::text;
use regex::Regex;
use tracing::info;

use crate::native::{process, window};

const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// The window must stay gone this many polls to count as an exit.
const EXIT_CONFIRMATION_POLLS: u32 = 5;

#[derive(Clone, Copy)]
struct PresenceTick {
    emulator_process_id: Option<i32>,
    game_window_present: bool,
    state: GameRuntimeState,
    at: Instant,
}

pub struct WindowsProcessMonitor {
    rules: RulesProvider,
    /// The last sweep of the process list and the window list, shared by every caller. Two loops
    /// want it (the always-on presence loop and, during a run, the game exit loop); one sweep per
    /// second answers both. The lock also makes a second caller wait for a sweep in progress.
    tick: Mutex<Option<PresenceTick>>,
}

fn emulator_patterns(rules: &DetectionRules) -> Vec<Regex> {
    rule_patterns(&rules.emulator_process_patterns, &DetectionRules::default().emulator_process_patterns)
}

fn platform_patterns(rules: &DetectionRules) -> Vec<Regex> {
    rule_patterns(&rules.platform_process_patterns, &DetectionRules::default().platform_process_patterns)
}

impl WindowsProcessMonitor {
    pub fn new(rules: RulesProvider) -> Self {
        Self { rules, tick: Mutex::new(None) }
    }

    /// The current sweep, refreshed at most once per poll interval however many callers ask for it.
    fn tick(&self, rules: &DetectionRules) -> PresenceTick {
        let mut tick = self.tick.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = *tick
            && t.at.elapsed() < POLL_INTERVAL
        {
            return t;
        }
        let fresh = capture(rules);
        *tick = Some(fresh);
        fresh
    }
}

fn capture(rules: &DetectionRules) -> PresenceTick {
    let patterns = emulator_patterns(rules);
    let emulator_process_id = process::running().into_iter().find(|(_, name)| matches_any(name, &patterns)).map(|(id, _)| id);
    let game_window_present = window::visible_windows().iter().any(|w| text::contains_ignore_case(&w.title, &rules.game_window_title_pattern));
    let state = match (emulator_process_id, game_window_present) {
        (None, _) => GameRuntimeState::NotRunning,
        (Some(_), true) => GameRuntimeState::Running,
        (Some(_), false) => GameRuntimeState::Starting,
    };
    PresenceTick { emulator_process_id, game_window_present, state, at: Instant::now() }
}

fn classify(name: &str, window_title: Option<&str>, emulator: &[Regex], platform: &[Regex], title_pattern: &str) -> TrackedProcessKind {
    if matches_any(name, emulator) {
        TrackedProcessKind::Emulator
    } else if matches_any(name, platform) {
        TrackedProcessKind::Platform
    // The title is matched literally, which is what the escaped-regex test this replaced did.
    } else if window_title.is_some_and(|t| text::contains_ignore_case(t, title_pattern)) {
        TrackedProcessKind::GameWindow
    } else {
        TrackedProcessKind::Other
    }
}

impl ProcessMonitor for WindowsProcessMonitor {
    fn tracked_processes(&self) -> Result<Vec<TrackedProcess>> {
        let rules = (self.rules)()?;
        let (emulator, platform) = (emulator_patterns(&rules), platform_patterns(&rules));
        let windows = window::visible_windows();
        // The first visible window of each process.
        let title_of = |pid: i32| windows.iter().find(|w| w.process_id == pid).map(|w| w.title.as_str());
        let mut tracked = Vec::new();
        for (id, name) in process::running() {
            let title = title_of(id);
            let kind = classify(&name, title, &emulator, &platform, &rules.game_window_title_pattern);
            if kind == TrackedProcessKind::Other {
                continue;
            }
            tracked.push(TrackedProcess {
                process_id: id,
                main_window_title: title.unwrap_or_default().to_string(),
                kind,
                started_at: process::open_query(id).and_then(|h| process::start_time(*h)),
                name,
            });
        }
        Ok(tracked)
    }

    fn game_state(&self) -> Result<GameRuntimeState> {
        let rules = (self.rules)()?;
        Ok(self.tick(&rules).state)
    }

    fn wait_for_game_start(&self, timeout: Duration, cancel: &Cancel) -> Result<Option<i32>> {
        let rules = (self.rules)()?;
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            cancel.check()?;
            let tick = self.tick(&rules);
            if let Some(pid) = tick.emulator_process_id
                && tick.game_window_present
            {
                return Ok(Some(pid));
            }
            if !cancel.sleep(POLL_INTERVAL) {
                return Err(Error::Cancelled);
            }
        }
        Ok(None)
    }

    fn wait_for_game_exit(&self, cancel: &Cancel) -> Result<()> {
        let rules = (self.rules)()?;
        let mut absent_polls = 0;
        loop {
            cancel.check()?;
            let tick = self.tick(&rules);
            if tick.emulator_process_id.is_none() {
                info!("Game exited (emulator process ended)");
                return Ok(());
            }
            absent_polls = if tick.game_window_present { 0 } else { absent_polls + 1 };
            if absent_polls >= EXIT_CONFIRMATION_POLLS {
                info!("Game exited (game window closed)");
                return Ok(());
            }
            if !cancel.sleep(POLL_INTERVAL) {
                return Err(Error::Cancelled);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn monitor_for(emulator: &str) -> WindowsProcessMonitor {
        let rules = DetectionRules { emulator_process_patterns: vec![emulator.into()], ..Default::default() };
        WindowsProcessMonitor::new(Arc::new(move || Ok(rules.clone())))
    }

    #[test]
    fn a_running_emulator_without_its_window_is_starting_and_is_tracked() {
        // This test binary stands in for the emulator: running, with no game window.
        let exe = std::env::current_exe().unwrap();
        let name = format!("^{}$", regex::escape(exe.file_stem().unwrap().to_str().unwrap()));
        let monitor = monitor_for(&name);
        assert_eq!(monitor.game_state().unwrap(), GameRuntimeState::Starting);
        let me = std::process::id() as i32;
        let tracked = monitor.tracked_processes().unwrap();
        let mine = tracked.iter().find(|t| t.process_id == me).unwrap();
        assert_eq!(mine.kind, TrackedProcessKind::Emulator);
        assert!(mine.started_at.is_some());
        // Not long enough to see the window, and never the start.
        assert_eq!(monitor.wait_for_game_start(Duration::from_millis(10), &Cancel::new()).unwrap(), None);
    }

    #[test]
    fn no_emulator_means_not_running_and_an_exit_at_once() {
        let monitor = monitor_for("^optima-no-such-emulator$");
        assert_eq!(monitor.game_state().unwrap(), GameRuntimeState::NotRunning);
        monitor.wait_for_game_exit(&Cancel::new()).unwrap();
        let cancel = Cancel::new();
        cancel.cancel();
        assert!(matches!(monitor.wait_for_game_start(Duration::from_secs(5), &cancel), Err(Error::Cancelled)));
    }

    #[test]
    fn processes_are_classified_emulator_first_then_platform_then_by_title() {
        let rules = DetectionRules::default();
        let (e, p) = (emulator_patterns(&rules), platform_patterns(&rules));
        let t = &rules.game_window_title_pattern;
        assert_eq!(classify("crosvm", None, &e, &p, t), TrackedProcessKind::Emulator);
        assert_eq!(classify("Bootstrapper", Some("Critical Ops"), &e, &p, t), TrackedProcessKind::Platform);
        assert_eq!(classify("other", Some("critical ops - x"), &e, &p, t), TrackedProcessKind::GameWindow);
        assert_eq!(classify("other", None, &e, &p, t), TrackedProcessKind::Other);
    }
}
