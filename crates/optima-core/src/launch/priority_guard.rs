//! Keeps the game's processes at the chosen priority for as long as they exist, whoever started
//! them (PriorityGuardService.cs). A session Optima launched already has a keeper of its own, bound
//! to the one process it started; this covers what that cannot: a game opened straight from Google
//! Play Games, an emulator that restarted, more than one emulator process, and a priority changed
//! mid-game. While an Optima session is active the guard stands down, so the two never write
//! against each other. What it raised it puts back when it is switched off or the app exits.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tracing::{debug, info};

use super::{SettingsSource, every, lock, lock_within, on_presence};
use crate::abstractions::{Handler, ProcessMonitor, ProcessOptimizer, TrackedProcessKind};
use crate::error::{Cancel, Result};
use crate::json::Stamp;
use crate::models::{PerformanceProfile, ProcessPriorityLevel, ProcessStateSnapshot};
use crate::monitoring::GamePresenceService;

pub const PRIORITY_GUARD_INTERVAL: Duration = Duration::from_secs(10);

/// What the guard is doing right now, for the BOOST page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PriorityGuardStatus {
    pub enabled: bool,
    pub wanted: ProcessPriorityLevel,
    pub process_count: usize,
    pub session_owned: bool,
    pub corrections: i32,
    pub guarding_since: Option<Stamp>,
    pub last_check: Option<Stamp>,
}

impl Default for PriorityGuardStatus {
    /// PriorityGuardStatus.Idle.
    fn default() -> Self {
        Self { enabled: false, wanted: ProcessPriorityLevel::Unchanged, process_count: 0, session_owned: false, corrections: 0, guarding_since: None, last_check: None }
    }
}

#[derive(Default)]
struct GuardState {
    baselines: BTreeMap<i32, ProcessStateSnapshot>,
    since: Option<Stamp>,
    corrections: i32,
}

pub struct PriorityGuardService {
    monitor: Arc<dyn ProcessMonitor>,
    optimizer: Arc<dyn ProcessOptimizer>,
    settings: SettingsSource,
    session_active: Box<dyn Fn() -> bool + Send + Sync>,
    interval: Duration,
    /// One pass at a time.
    state: Mutex<GuardState>,
    status: Mutex<PriorityGuardStatus>,
    handlers: Mutex<Vec<Handler<PriorityGuardStatus>>>,
    /// Some while started.
    stop: Mutex<Option<Cancel>>,
}

impl PriorityGuardService {
    pub fn new(
        monitor: Arc<dyn ProcessMonitor>,
        optimizer: Arc<dyn ProcessOptimizer>,
        settings: SettingsSource,
        session_active: Box<dyn Fn() -> bool + Send + Sync>,
        interval: Duration,
    ) -> Self {
        Self {
            monitor,
            optimizer,
            settings,
            session_active,
            interval,
            state: Mutex::default(),
            status: Mutex::default(),
            handlers: Mutex::default(),
            stop: Mutex::default(),
        }
    }

    pub fn status(&self) -> PriorityGuardStatus {
        lock(&self.status).clone()
    }

    /// After every pass, on whatever thread ran it.
    pub fn add_status_handler(&self, handler: Handler<PriorityGuardStatus>) {
        lock(&self.handlers).push(handler);
    }

    /// Starts the periodic pass; a presence edge triggers one at once instead of waiting for the next.
    pub fn start(self: &Arc<Self>, presence: Option<&GamePresenceService>) {
        let mut stop = lock(&self.stop);
        if stop.is_some() {
            return;
        }
        let cancel = Cancel::new();
        *stop = Some(cancel.clone());
        if let Some(presence) = presence {
            on_presence(presence, self, |_| true, |me: &Self| {
                if lock(&me.stop).is_some() {
                    me.check_now();
                }
            });
        }
        every(self, self.interval, &cancel, Self::check_now);
    }

    /// One pass: find the game's processes, raise the new ones, correct the ones that drifted.
    pub fn check_now(&self) {
        let mut s = lock(&self.state);
        if let Err(e) = self.pass(&mut s) {
            debug!(error = %e, "Priority guard pass failed");
        }
    }

    fn pass(&self, s: &mut GuardState) -> Result<()> {
        let settings = (self.settings)();
        let enabled = settings.as_ref().is_some_and(|s| s.boost_priority_guard_enabled);
        let wanted = settings.and_then(|s| ProcessPriorityLevel::from_name(&s.game_priority)).unwrap_or(ProcessPriorityLevel::Unchanged);

        if !enabled || wanted == ProcessPriorityLevel::Unchanged {
            self.release(s, true)?;
            self.publish(s, enabled, wanted, false);
            return Ok(());
        }
        if (self.session_active)() {
            // The session captured its own baseline and restores from it; restoring ours as well
            // would write the same process twice.
            self.release(s, false)?;
            self.publish(s, enabled, wanted, true);
            return Ok(());
        }

        let mut pids: Vec<i32> = self.monitor.tracked_processes()?.iter().filter(|p| p.kind == TrackedProcessKind::Emulator).map(|p| p.process_id).collect();
        let mut seen = std::collections::HashSet::new();
        pids.retain(|p| seen.insert(*p));
        s.baselines.retain(|pid, _| pids.contains(pid));

        let profile = PerformanceProfile { priority: wanted, ..Default::default() };
        for pid in pids {
            if let Some(baseline) = s.baselines.get(&pid) {
                if self.optimizer.reassert(baseline, &profile)? {
                    s.corrections += 1;
                }
            } else if let Some(snapshot) = self.optimizer.apply(pid, &profile)? {
                s.baselines.insert(pid, snapshot);
                s.since.get_or_insert_with(Stamp::now);
                info!(priority = wanted.name(), pid, "Priority guard holds the game's priority");
            }
        }

        if s.baselines.is_empty() {
            s.since = None;
            s.corrections = 0;
        }
        self.publish(s, enabled, wanted, false);
        Ok(())
    }

    fn release(&self, s: &mut GuardState, restore: bool) -> Result<()> {
        if restore {
            for baseline in s.baselines.values() {
                self.optimizer.restore(baseline)?;
            }
        }
        *s = GuardState::default();
        Ok(())
    }

    fn publish(&self, s: &GuardState, enabled: bool, wanted: ProcessPriorityLevel, session_owned: bool) {
        let status = PriorityGuardStatus {
            enabled,
            wanted,
            process_count: s.baselines.len(),
            session_owned,
            corrections: s.corrections,
            guarding_since: s.since.clone(),
            last_check: Some(Stamp::now()),
        };
        *lock(&self.status) = status.clone();
        for handler in lock(&self.handlers).iter() {
            handler(&status);
        }
    }

    /// Stops the passes and puts back what the guard raised. Bounded: app exit must not hang on a
    /// process that will not answer.
    pub fn dispose(&self) {
        if let Some(stop) = lock(&self.stop).take() {
            stop.cancel();
        }
        if let Some(mut s) = lock_within(&self.state, Duration::from_secs(2))
            && let Err(e) = self.release(&mut s, true)
        {
            debug!(error = %e, "Priority guard could not restore on exit");
        }
    }
}

impl Drop for PriorityGuardService {
    fn drop(&mut self) {
        self.dispose();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abstractions::TrackedProcess;
    use crate::launch::fakes::*;
    use crate::models::AppSettings;

    struct Fixture {
        monitor: Arc<FakeProcessMonitor>,
        optimizer: Arc<FakeProcessOptimizer>,
        settings: Arc<Mutex<AppSettings>>,
        session_active: Arc<Mutex<bool>>,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                monitor: Arc::default(),
                optimizer: Arc::default(),
                settings: Arc::new(Mutex::new(AppSettings { game_priority: "High".into(), boost_priority_guard_enabled: true, ..Default::default() })),
                session_active: Arc::default(),
            }
        }

        fn create(&self) -> PriorityGuardService {
            // The fake holds a re-assert until released; these tests do not need that.
            self.optimizer.release_gate();
            let (settings, active) = (self.settings.clone(), self.session_active.clone());
            PriorityGuardService::new(
                self.monitor.clone(),
                self.optimizer.clone(),
                Box::new(move || Some(get(&settings))),
                Box::new(move || get(&active)),
                PRIORITY_GUARD_INTERVAL,
            )
        }

        fn change(&self, change: impl FnOnce(&mut AppSettings)) {
            change(&mut self.settings.lock().unwrap());
        }
    }

    #[test]
    fn every_emulator_process_is_raised_and_only_emulators() {
        let f = Fixture::new();
        set(&f.monitor.tracked, vec![emulator(10), emulator(11), TrackedProcess { kind: TrackedProcessKind::Platform, ..emulator(12) }]);
        let guard = f.create();

        guard.check_now();

        assert_eq!(get(&f.optimizer.applied), [10, 11]);
        assert!(get(&f.optimizer.applied_profiles).iter().all(|p| p.priority == ProcessPriorityLevel::High));
        assert_eq!(guard.status().process_count, 2);
    }

    #[test]
    fn a_known_process_is_reasserted_and_a_restarted_one_is_raised_again() {
        let f = Fixture::new();
        set(&f.monitor.tracked, vec![emulator(10)]);
        let guard = f.create();
        guard.check_now();

        guard.check_now();
        assert_eq!(get(&f.optimizer.applied), [10]);
        assert_eq!(get(&f.optimizer.reasserted), [10]);

        // The emulator restarted under a new pid.
        set(&f.monitor.tracked, vec![emulator(20)]);
        guard.check_now();

        assert_eq!(get(&f.optimizer.applied), [10, 20]);
        assert_eq!(guard.status().process_count, 1);
    }

    #[test]
    fn an_active_session_owns_the_priority_the_guard_writes_nothing() {
        let f = Fixture::new();
        set(&f.monitor.tracked, vec![emulator(10)]);
        set(&f.session_active, true);
        let guard = f.create();

        guard.check_now();

        assert!(get(&f.optimizer.applied).is_empty());
        assert!(get(&f.optimizer.restored).is_empty());
        assert!(guard.status().session_owned);
    }

    #[test]
    fn switching_the_guard_off_puts_the_original_back() {
        let f = Fixture::new();
        set(&f.monitor.tracked, vec![emulator(10)]);
        let guard = f.create();
        guard.check_now();

        f.change(|s| s.boost_priority_guard_enabled = false);
        guard.check_now();

        assert_eq!(get(&f.optimizer.restored), [10]);
        assert_eq!(guard.status().process_count, 0);
    }

    #[test]
    fn unchanged_priority_means_nothing_to_keep() {
        let f = Fixture::new();
        set(&f.monitor.tracked, vec![emulator(10)]);
        f.change(|s| s.game_priority = "Unchanged".into());
        let guard = f.create();

        guard.check_now();

        assert!(get(&f.optimizer.applied).is_empty());
    }

    #[test]
    fn a_changed_priority_is_picked_up_on_the_next_pass() {
        let f = Fixture::new();
        set(&f.monitor.tracked, vec![emulator(10)]);
        let guard = f.create();
        guard.check_now();

        f.change(|s| s.game_priority = "AboveNormal".into());
        guard.check_now();

        assert_eq!(get(&f.optimizer.reasserted_profiles).last().unwrap().priority, ProcessPriorityLevel::AboveNormal);
    }

    #[test]
    fn dispose_restores_what_it_raised() {
        let f = Fixture::new();
        set(&f.monitor.tracked, vec![emulator(10)]);
        let guard = f.create();
        guard.check_now();

        guard.dispose();

        assert_eq!(get(&f.optimizer.restored), [10]);
    }
}
