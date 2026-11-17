//! Holds the chosen timer resolution for exactly as long as the game is on screen and lets go when
//! it leaves (TimerResolutionService.cs): a fine timer costs battery and a little throughput, so it
//! is not kept a second longer. Whether the hold reaches the game depends on the Windows version;
//! `boost::timer_resolution` has the rules and the page reports them rather than assuming.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tracing::warn;

use super::{SettingsSource, crosses_in_game, lock, lock_within, on_presence};
use crate::abstractions::{Handler, ProcessMonitor, TimerResolution, TrackedProcessKind};
use crate::boost::timer_resolution as policy;
use crate::error::Result;
use crate::monitoring::{GamePresence, GamePresenceService};

/// What the timer is doing right now, for the BOOST page.
#[derive(Debug, Clone, PartialEq)]
pub struct TimerResolutionStatus {
    pub enabled: bool,
    pub holding: bool,
    pub requested_ms: f64,
    pub applied_ms: Option<f64>,
    pub current_ms: f64,
    pub reaches_game: bool,
}

#[derive(Default)]
struct Held {
    applied_ms: Option<f64>,
    /// The resolution held, in 100 ns units; 0 for none.
    held: u32,
}

pub struct TimerResolutionService {
    timer: Arc<dyn TimerResolution>,
    monitor: Arc<dyn ProcessMonitor>,
    presence: Arc<GamePresenceService>,
    settings: SettingsSource,
    state: Mutex<Held>,
    status: Mutex<TimerResolutionStatus>,
    handlers: Mutex<Vec<Handler<TimerResolutionStatus>>>,
    started: AtomicBool,
    disposed: AtomicBool,
}

impl TimerResolutionService {
    pub fn new(timer: Arc<dyn TimerResolution>, monitor: Arc<dyn ProcessMonitor>, presence: Arc<GamePresenceService>, settings: SettingsSource) -> Self {
        Self {
            timer,
            monitor,
            presence,
            settings,
            state: Mutex::default(),
            status: Mutex::new(TimerResolutionStatus {
                enabled: false,
                holding: false,
                requested_ms: 1.0,
                applied_ms: None,
                current_ms: 0.0,
                reaches_game: false,
            }),
            handlers: Mutex::default(),
            started: AtomicBool::new(false),
            disposed: AtomicBool::new(false),
        }
    }

    pub fn status(&self) -> TimerResolutionStatus {
        lock(&self.status).clone()
    }

    pub fn add_status_handler(&self, handler: Handler<TimerResolutionStatus>) {
        lock(&self.handlers).push(handler);
    }

    /// Syncs now and at every edge of the game coming on screen or leaving it.
    pub fn start(self: &Arc<Self>) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let edge = |me: &Self| {
            if !me.disposed.load(Ordering::SeqCst) {
                me.sync();
            }
        };
        on_presence(&self.presence, self, crosses_in_game, edge);
        let me = self.clone();
        std::thread::spawn(move || edge(&me));
    }

    /// Brings the hold in line with the settings and with whether the game is on screen.
    pub fn sync(&self) {
        let mut s = lock(&self.state);
        if let Err(e) = self.pass(&mut s) {
            warn!(error = %e, "Timer resolution sync failed");
        }
    }

    fn pass(&self, s: &mut Held) -> Result<()> {
        let settings = (self.settings)();
        let enabled = settings.as_ref().is_some_and(|s| s.boost_timer_resolution_enabled);
        let wanted = policy::to_hundred_nanoseconds(settings.as_ref().map(|s| s.boost_timer_resolution.as_str()));
        let in_game = self.presence.current() == GamePresence::InGame;

        if enabled && in_game {
            if s.held != wanted {
                s.applied_ms = self.timer.hold(wanted);
                s.held = if s.applied_ms.is_some() { wanted } else { 0 };
            }
            for process in self.monitor.tracked_processes()?.iter().filter(|p| p.kind == TrackedProcessKind::Emulator) {
                self.timer.honor_requests_of(process.process_id);
            }
        } else if s.held != 0 {
            self.timer.release();
            s.held = 0;
            s.applied_ms = None;
        }

        let status = TimerResolutionStatus {
            enabled,
            holding: s.held != 0,
            requested_ms: wanted as f64 / 10_000.0,
            applied_ms: s.applied_ms,
            current_ms: self.timer.current_ms(),
            reaches_game: policy::hold_reaches_game(self.timer.windows_build(), self.timer.global_requests_enabled()),
        };
        *lock(&self.status) = status.clone();
        for handler in lock(&self.handlers).iter() {
            handler(&status);
        }
        Ok(())
    }

    pub fn dispose(&self) {
        self.disposed.store(true, Ordering::SeqCst);
        if let Some(mut s) = lock_within(&self.state, Duration::from_secs(2))
            && s.held != 0
        {
            self.timer.release();
            s.held = 0;
        }
    }
}

impl Drop for TimerResolutionService {
    fn drop(&mut self) {
        self.dispose();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::fakes::*;
    use crate::models::{AppSettings, GameRuntimeState};

    #[derive(Default)]
    struct FakeTimer {
        held: Mutex<Option<u32>>,
        releases: Mutex<usize>,
        honored: Mutex<Vec<i32>>,
    }

    impl TimerResolution for FakeTimer {
        fn windows_build(&self) -> i32 {
            22631
        }
        fn global_requests_enabled(&self) -> bool {
            false
        }
        fn current_ms(&self) -> f64 {
            get(&self.held).map_or(15.625, |h| h as f64 / 10_000.0)
        }
        fn hold(&self, hundred_nanoseconds: u32) -> Option<f64> {
            set(&self.held, Some(hundred_nanoseconds));
            Some(hundred_nanoseconds as f64 / 10_000.0)
        }
        fn release(&self) {
            set(&self.held, None);
            *self.releases.lock().unwrap() += 1;
        }
        fn honor_requests_of(&self, process_id: i32) {
            self.honored.lock().unwrap().push(process_id);
        }
    }

    struct Fixture {
        timer: Arc<FakeTimer>,
        monitor: Arc<FakeProcessMonitor>,
        presence: Arc<GamePresenceService>,
        settings: Arc<Mutex<AppSettings>>,
    }

    impl Fixture {
        fn new() -> Self {
            let monitor = Arc::new(FakeProcessMonitor::default());
            set(&monitor.tracked, vec![emulator(77)]);
            Self {
                timer: Arc::default(),
                presence: Arc::new(GamePresenceService::new(monitor.clone())),
                monitor,
                settings: Arc::new(Mutex::new(AppSettings {
                    boost_timer_resolution_enabled: true,
                    boost_timer_resolution: "0.5".into(),
                    ..Default::default()
                })),
            }
        }

        fn create(&self) -> TimerResolutionService {
            let settings = self.settings.clone();
            TimerResolutionService::new(self.timer.clone(), self.monitor.clone(), self.presence.clone(), Box::new(move || Some(get(&settings))))
        }

        fn game_on_screen(&self) {
            self.presence.apply_state(GameRuntimeState::Running, crate::json::unix_ticks_now());
        }
    }

    #[test]
    fn held_only_while_the_game_is_on_screen() {
        let f = Fixture::new();
        let service = f.create();

        service.sync();
        assert_eq!(get(&f.timer.held), None);

        f.game_on_screen();
        service.sync();
        assert_eq!(get(&f.timer.held), Some(5_000));
        assert_eq!(get(&f.timer.honored), [77]);
        assert!(service.status().holding);
        assert_eq!(service.status().applied_ms, Some(0.5));
    }

    #[test]
    fn switched_off_mid_game_lets_go() {
        let f = Fixture::new();
        f.game_on_screen();
        let service = f.create();
        service.sync();

        f.settings.lock().unwrap().boost_timer_resolution_enabled = false;
        service.sync();

        assert_eq!(get(&f.timer.held), None);
        assert_eq!(get(&f.timer.releases), 1);
        assert!(!service.status().holding);
    }

    #[test]
    fn dispose_releases_the_hold() {
        let f = Fixture::new();
        f.game_on_screen();
        let service = f.create();
        service.sync();

        service.dispose();

        assert_eq!(get(&f.timer.held), None);
    }
}
