//! The app's side of the BOOST memory cleaner (Metrics/StandbyCleanerService.cs). The elevated
//! helper does the work; this decides when it runs: only while the game is on screen, and only
//! through a helper that is already there. The one thing that may raise the admin prompt is a
//! deliberate act (switching the cleaner on, PLAY, "purge now"), never a game that happened to
//! start in the background.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use tracing::warn;

use optima_core::abstractions::{ElevationBroker, Handler};
use optima_core::boost::standby_cleaner::{DEFAULT_INTERVAL_MS, PurgeTally, clamp_threshold};
use optima_core::error::{Cancel, Error, Result};
use optima_core::ipc::{IpcCommand, IpcEvent, IpcRequest};
use optima_core::json::Stamp;
use optima_core::models::AppSettings;
use optima_core::monitoring::presence::{GamePresence, GamePresenceService};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StandbyCleanerState {
    Off,
    WaitingForGame,
    /// The game runs but the elevated helper does not, and a background start would mean a surprise admin prompt.
    WaitingForHelper,
    Running,
}

/// The cleaner's state and the helper's latest readout, for the BOOST page.
#[derive(Debug, Clone, PartialEq)]
pub struct StandbyCleanerStatus {
    pub state: StandbyCleanerState,
    pub free_mb: Option<i64>,
    pub standby_mb: Option<i64>,
    pub purges: i32,
    pub last_freed_mb: i64,
    pub last_purge_at: Option<Stamp>,
    /// Everything purged in this run of Optima, "purge now" included.
    pub tally: PurgeTally,
}

impl Default for StandbyCleanerStatus {
    fn default() -> Self {
        Self { state: StandbyCleanerState::Off, free_mb: None, standby_mb: None, purges: 0, last_freed_mb: 0, last_purge_at: None, tally: PurgeTally::default() }
    }
}

/// The settings as last loaded (`SettingsService::current`), or none before the first load.
pub type SettingsSource = Box<dyn Fn() -> Option<AppSettings> + Send + Sync>;

fn parse_i64(text: Option<&String>) -> Option<i64> {
    text.and_then(|t| t.trim().parse().ok())
}

fn parse_stamp(text: Option<&String>) -> Option<Stamp> {
    text.map(|t| Stamp(t.trim().to_string())).filter(|s| s.unix_ticks().is_some())
}

struct Inner {
    broker: Arc<dyn ElevationBroker>,
    presence: Arc<GamePresenceService>,
    settings: SettingsSource,
    gate: Mutex<()>,
    running: AtomicBool,
    status: Mutex<StandbyCleanerStatus>,
    handlers: Mutex<Vec<Handler<StandbyCleanerStatus>>>,
}

pub struct StandbyCleanerService {
    inner: Arc<Inner>,
    started: AtomicBool,
}

impl StandbyCleanerService {
    pub fn new(broker: Arc<dyn ElevationBroker>, presence: Arc<GamePresenceService>, settings: SettingsSource) -> Self {
        Self {
            inner: Arc::new(Inner {
                broker,
                presence,
                settings,
                gate: Mutex::new(()),
                running: AtomicBool::new(false),
                status: Mutex::new(StandbyCleanerStatus::default()),
                handlers: Mutex::new(Vec::new()),
            }),
            started: AtomicBool::new(false),
        }
    }

    pub fn status(&self) -> StandbyCleanerStatus {
        self.inner.status.lock().unwrap().clone()
    }

    /// Called on a state change and on every readout from the helper, on whatever thread delivered
    /// it, and in order. A handler only hands the status on (to the UI thread, say) and never waits.
    pub fn add_status_handler(&self, handler: Handler<StandbyCleanerStatus>) {
        self.inner.handlers.lock().unwrap().push(handler);
    }

    /// Listens to the helper's readouts and the game's presence, and syncs once in the background.
    pub fn start(&self) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        // Weak: the broker and the presence service keep their handlers for good.
        let weak: Weak<Inner> = Arc::downgrade(&self.inner);
        let w = weak.clone();
        self.inner.broker.add_event_handler(Box::new(move |event| {
            if let Some(inner) = w.upgrade() {
                inner.on_event(event);
            }
        }));
        self.inner.presence.add_presence_handler(Box::new(move |change| {
            if (change.current == GamePresence::InGame) != (change.previous == GamePresence::InGame)
                && let Some(inner) = weak.upgrade()
            {
                std::thread::spawn(move || inner.sync(false, &Cancel::new()));
            }
        }));
        let inner = self.inner.clone();
        std::thread::spawn(move || inner.sync(false, &Cancel::new()));
    }

    /// Brings the helper's cleaner in line with the settings and the game. `allow_prompt` from the
    /// page and from PLAY, where an admin prompt is expected. Failures are logged, not returned.
    pub fn sync(&self, allow_prompt: bool, cancel: &Cancel) {
        self.inner.sync(allow_prompt, cancel);
    }

    /// One purge now. Deliberate, so it may raise the admin prompt. The megabytes freed, or none
    /// when it could not run.
    pub fn purge_now(&self, cancel: &Cancel) -> Result<Option<i64>> {
        let inner = &self.inner;
        if !inner.broker.ensure_started(cancel)? {
            return Ok(None);
        }
        let response = inner.broker.send(IpcRequest::new(IpcCommand::PurgeStandbyList), cancel)?;
        if !response.success {
            warn!("Standby purge failed: {}", response.error);
            return Ok(None);
        }
        let freed = parse_i64(response.data.get("freedMb")).unwrap_or(0);
        inner.publish(|s| StandbyCleanerStatus {
            free_mb: parse_i64(response.data.get("freeMb")),
            standby_mb: parse_i64(response.data.get("standbyMb")),
            purges: s.purges + 1,
            last_freed_mb: freed,
            last_purge_at: Some(Stamp::now()),
            ..s.clone()
        });
        Ok(Some(freed))
    }
}

impl Inner {
    fn sync(&self, allow_prompt: bool, cancel: &Cancel) {
        let _one_at_a_time = self.gate.lock().unwrap();
        match self.sync_core(allow_prompt, cancel) {
            Ok(()) | Err(Error::Cancelled) => {}
            Err(e) => warn!(error = %e, "Memory cleaner sync failed"),
        }
    }

    fn sync_core(&self, allow_prompt: bool, cancel: &Cancel) -> Result<()> {
        let settings = (self.settings)();
        let Some(settings) = settings.filter(|s| s.boost_standby_cleaner_enabled) else {
            self.stop_core(cancel)?;
            self.publish(|s| StandbyCleanerStatus { state: StandbyCleanerState::Off, ..s.clone() });
            return Ok(());
        };
        if allow_prompt && !self.broker.is_connected() {
            self.broker.ensure_started(cancel)?;
        }
        if self.presence.current() != GamePresence::InGame {
            self.stop_core(cancel)?;
            self.publish(|s| StandbyCleanerStatus { state: StandbyCleanerState::WaitingForGame, ..s.clone() });
            return Ok(());
        }
        if !self.broker.is_connected() {
            self.running.store(false, Ordering::SeqCst);
            self.publish(|s| StandbyCleanerStatus { state: StandbyCleanerState::WaitingForHelper, ..s.clone() });
            return Ok(());
        }
        let request = IpcRequest::new(IpcCommand::StartStandbyCleaner)
            .arg("freeBelowMb", clamp_threshold(settings.boost_standby_free_below_mb).to_string())
            .arg("standbyAboveMb", clamp_threshold(settings.boost_standby_above_mb).to_string())
            .arg("intervalMs", DEFAULT_INTERVAL_MS.to_string());
        let response = self.broker.send(request, cancel)?;
        self.running.store(response.success, Ordering::SeqCst);
        if !response.success {
            warn!("Memory cleaner did not start: {}", response.error);
        }
        let state = if response.success { StandbyCleanerState::Running } else { StandbyCleanerState::WaitingForHelper };
        self.publish(|s| StandbyCleanerStatus { state, ..s.clone() });
        Ok(())
    }

    fn stop_core(&self, cancel: &Cancel) -> Result<()> {
        if self.running.load(Ordering::SeqCst) && self.broker.is_connected() {
            self.broker.send(IpcRequest::new(IpcCommand::StopStandbyCleaner), cancel)?;
        }
        self.running.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn on_event(&self, event: &IpcEvent) {
        if event.kind != "memoryStatus" {
            return;
        }
        let data = &event.data;
        let last_purge = parse_stamp(data.get("lastPurgeAt"));
        self.publish(|s| {
            // The readout names the helper's own last purge, if it has made one. A "purge now" since
            // then is newer and stays the last purge, with what it freed.
            let older = s.last_purge_at.as_ref().and_then(Stamp::unix_ticks).is_some_and(|known| {
                last_purge.as_ref().and_then(Stamp::unix_ticks).is_none_or(|named| named < known)
            });
            StandbyCleanerStatus {
                free_mb: parse_i64(data.get("freeMb")),
                standby_mb: parse_i64(data.get("standbyMb")),
                purges: parse_i64(data.get("purges")).map_or(s.purges, |p| p as i32),
                last_freed_mb: if older { s.last_freed_mb } else { parse_i64(data.get("lastFreedMb")).unwrap_or(s.last_freed_mb) },
                last_purge_at: if older { s.last_purge_at.clone() } else { last_purge.clone().or_else(|| s.last_purge_at.clone()) },
                ..s.clone()
            }
        });
    }

    /// Applies one change to the status. The helper's readouts arrive on the pipe's thread while a
    /// sync runs on another, and each change is read and written as one step: done apart, a sync
    /// that read the status just before a readout wrote it back without the readout's numbers. The
    /// handlers run in the same step, so they hear the changes in the order they were made.
    fn publish(&self, change: impl FnOnce(&StandbyCleanerStatus) -> StandbyCleanerStatus) {
        let mut status = self.status.lock().unwrap();
        let mut next = change(&status);
        next.tally = next.tally.add(status.last_purge_at.as_ref(), next.last_purge_at.as_ref(), next.last_freed_mb);
        *status = next;
        for handler in self.handlers.lock().unwrap().iter() {
            handler(&status);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_fakes::FakeBroker;
    use optima_core::abstractions::{ProcessMonitor, TrackedProcess};
    use optima_core::ipc::IpcArgs;
    use optima_core::json::unix_ticks_now;
    use optima_core::models::GameRuntimeState;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    struct NoGame;

    impl ProcessMonitor for NoGame {
        fn tracked_processes(&self) -> Result<Vec<TrackedProcess>> {
            Ok(Vec::new())
        }
        fn game_state(&self) -> Result<GameRuntimeState> {
            Ok(GameRuntimeState::NotRunning)
        }
        fn wait_for_game_start(&self, _timeout: Duration, _cancel: &Cancel) -> Result<Option<i32>> {
            Ok(None)
        }
        fn wait_for_game_exit(&self, _cancel: &Cancel) -> Result<()> {
            Ok(())
        }
    }

    struct Fixture {
        broker: Arc<FakeBroker>,
        presence: Arc<GamePresenceService>,
        settings: Arc<Mutex<AppSettings>>,
    }

    impl Fixture {
        fn new() -> Self {
            let broker = Arc::new(FakeBroker::default());
            broker.connect_on_prompt.store(true, Ordering::SeqCst);
            Self {
                broker,
                presence: Arc::new(GamePresenceService::new(Arc::new(NoGame))),
                settings: Arc::new(Mutex::new(AppSettings { boost_standby_cleaner_enabled: true, ..AppSettings::default() })),
            }
        }

        fn create(&self) -> StandbyCleanerService {
            let settings = self.settings.clone();
            StandbyCleanerService::new(self.broker.clone(), self.presence.clone(), Box::new(move || Some(settings.lock().unwrap().clone())))
        }

        fn game_on_screen(&self) {
            self.presence.apply_state(GameRuntimeState::Running, unix_ticks_now());
        }

        fn edit(&self, change: impl FnOnce(&mut AppSettings)) {
            change(&mut self.settings.lock().unwrap());
        }

        fn readout(&self, pairs: &[(&str, &str)]) {
            let data: IpcArgs = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            self.broker.raise(IpcEvent { kind: "memoryStatus".into(), data });
        }
    }

    fn sync(cleaner: &StandbyCleanerService, allow_prompt: bool) {
        cleaner.sync(allow_prompt, &Cancel::new());
    }

    #[test]
    fn a_game_in_the_background_never_raises_the_admin_prompt() {
        let f = Fixture::new();
        f.game_on_screen();
        let cleaner = f.create();

        sync(&cleaner, false);

        assert_eq!(f.broker.prompts(), 0);
        assert!(f.broker.sent().is_empty());
        assert_eq!(cleaner.status().state, StandbyCleanerState::WaitingForHelper);
    }

    #[test]
    fn with_the_helper_there_the_cleaner_starts_with_the_saved_thresholds() {
        let f = Fixture::new();
        f.broker.set_connected(true);
        f.edit(|s| {
            s.boost_standby_free_below_mb = 2048;
            s.boost_standby_above_mb = 512;
        });
        f.game_on_screen();
        let cleaner = f.create();

        sync(&cleaner, false);

        let sent = f.broker.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].command, IpcCommand::StartStandbyCleaner);
        assert_eq!(sent[0].args["freeBelowMb"], "2048");
        assert_eq!(sent[0].args["standbyAboveMb"], "512");
        assert_eq!(cleaner.status().state, StandbyCleanerState::Running);
    }

    #[test]
    fn without_the_game_it_waits_and_a_deliberate_sync_may_start_the_helper() {
        let f = Fixture::new();
        let cleaner = f.create();

        sync(&cleaner, true);

        assert_eq!(f.broker.prompts(), 1);
        assert!(f.broker.sent().is_empty());
        assert_eq!(cleaner.status().state, StandbyCleanerState::WaitingForGame);
    }

    #[test]
    fn switched_off_stops_a_running_cleaner() {
        let f = Fixture::new();
        f.broker.set_connected(true);
        f.game_on_screen();
        let cleaner = f.create();
        sync(&cleaner, false);

        f.edit(|s| s.boost_standby_cleaner_enabled = false);
        sync(&cleaner, false);

        assert_eq!(f.broker.sent().last().unwrap().command, IpcCommand::StopStandbyCleaner);
        assert_eq!(cleaner.status().state, StandbyCleanerState::Off);
    }

    #[test]
    fn the_helpers_readout_reaches_the_status() {
        let f = Fixture::new();
        let cleaner = f.create();
        cleaner.start();

        f.readout(&[("freeMb", "731"), ("standbyMb", "5120"), ("purges", "2"), ("lastFreedMb", "4096"), ("lastPurgeAt", "")]);

        let s = cleaner.status();
        assert_eq!((s.free_mb, s.standby_mb, s.purges, s.last_freed_mb), (Some(731), Some(5120), 2, 4096));
    }

    #[test]
    fn a_readout_that_lands_during_a_sync_is_never_written_over() {
        // A sync reads the status and writes back a new state; a readout arriving between the two
        // used to be lost. Raced many times so a lost readout cannot slip through by luck.
        let f = Fixture::new();
        for _ in 0..300 {
            let cleaner = Arc::new(f.create());
            cleaner.start();
            let c = cleaner.clone();
            let syncing = std::thread::spawn(move || sync(&c, false));
            f.readout(&[("freeMb", "731"), ("standbyMb", "5120"), ("purges", "2")]);
            syncing.join().unwrap();

            let s = cleaner.status();
            assert_eq!((s.free_mb, s.purges), (Some(731), 2));
        }
    }

    #[test]
    fn the_last_status_heard_is_the_current_one_when_a_readout_and_a_stop_cross() {
        let f = Arc::new(Fixture::new());
        f.broker.set_connected(true);
        f.game_on_screen();
        let cleaner = Arc::new(f.create());
        cleaner.start();
        sync(&cleaner, false);
        // Start's own sync too, so no later Running is mistaken for the readout's.
        let end = Instant::now() + Duration::from_secs(5);
        while f.broker.sent().len() < 2 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        let heard = Arc::new(Mutex::new(Vec::new()));
        let (handing_tx, handing) = mpsc::channel();
        let (release_tx, release) = mpsc::channel::<()>();
        let (handing_tx, release) = (Mutex::new(handing_tx), Mutex::new(release));
        let h = heard.clone();
        cleaner.add_status_handler(Box::new(move |status| {
            // The readout's handler is held up between the change and handing it on, as a thread
            // switch there would.
            if status.state == StandbyCleanerState::Running {
                let _ = handing_tx.lock().unwrap().send(());
                let _ = release.lock().unwrap().recv_timeout(Duration::from_secs(10));
            }
            h.lock().unwrap().push(status.clone());
        }));

        let fr = f.clone();
        let readout = std::thread::spawn(move || fr.readout(&[("freeMb", "731"), ("standbyMb", "5120")]));
        handing.recv_timeout(Duration::from_secs(10)).unwrap();
        f.edit(|s| s.boost_standby_cleaner_enabled = false);
        let c = cleaner.clone();
        let stop = std::thread::spawn(move || sync(&c, false));
        std::thread::sleep(Duration::from_millis(300));
        release_tx.send(()).unwrap();
        readout.join().unwrap();
        stop.join().unwrap();

        let status = cleaner.status();
        assert_eq!(status.state, StandbyCleanerState::Off);
        assert_eq!(heard.lock().unwrap().last(), Some(&status));
    }

    #[test]
    fn freed_memory_is_totalled_over_the_run_each_purge_once() {
        let f = Fixture::new();
        let cleaner = f.create();
        cleaner.start();
        let readout = |purges: &str, freed: &str, at: &str| {
            f.readout(&[("freeMb", "900"), ("standbyMb", "3000"), ("purges", purges), ("lastFreedMb", freed), ("lastPurgeAt", at)])
        };

        readout("0", "0", "");
        readout("1", "742", "2026-10-24T20:51:00.0000000+00:00");
        readout("1", "742", "2026-10-24T20:51:00.0000000+00:00");
        readout("2", "300", "2026-10-24T20:55:00.0000000+00:00");

        let tally = cleaner.status().tally;
        assert_eq!((tally.total_freed_mb, tally.recent.len()), (1042, 2));
    }

    #[test]
    fn purge_now_stays_the_last_purge_through_the_helpers_next_readouts() {
        let f = Fixture::new();
        f.broker.set_connected(true);
        let cleaner = f.create();
        cleaner.start();
        // Start's own first sync publishes too; it is let finish so it cannot land between readouts.
        let end = Instant::now() + Duration::from_secs(5);
        while cleaner.status().state != StandbyCleanerState::WaitingForGame && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(cleaner.status().state, StandbyCleanerState::WaitingForGame);
        let helper_purge = Stamp::from_unix_ticks(unix_ticks_now() - 10 * 60 * 10_000_000).0;
        let readout = |freed: &str, at: &str| f.readout(&[("freeMb", "900"), ("standbyMb", "3000"), ("purges", "1"), ("lastFreedMb", freed), ("lastPurgeAt", at)]);
        readout("742", &helper_purge);
        *f.broker.reply.lock().unwrap() = [("freedMb".to_string(), "300".to_string())].into_iter().collect();
        assert_eq!(cleaner.purge_now(&Cancel::new()).unwrap(), Some(300));
        let purged_now = cleaner.status().last_purge_at;

        // The helper still names its own, older purge, and after a restart of its cleaner, none.
        readout("742", &helper_purge);
        readout("0", "");

        let s = cleaner.status();
        assert_eq!(s.last_purge_at, purged_now);
        assert_eq!(s.last_freed_mb, 300);
        assert_eq!((s.tally.total_freed_mb, s.tally.purges), (1042, 2));
    }
}
