//! While the game is on screen, keeps the listed background programs demoted, including the ones
//! that start mid-game (BackgroundDemotionService.cs). When the game leaves, when the switch is
//! turned off, and when Optima closes, every process gets back exactly what it had. What was
//! demoted is also written to recovery/boost-demoted.json, so if Optima itself dies mid-game the
//! next start still puts those processes back.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tracing::{debug, info, warn};

use super::{SettingsSource, crosses_in_game, every, lock, lock_within, on_presence};
use crate::abstractions::{BackgroundDemoter, Handler, ProcessOptimizer};
use crate::configuration::JsonStore;
use crate::error::{Cancel, Result};
use crate::models::ProcessStateSnapshot;
use crate::monitoring::{GamePresence, GamePresenceService};
use crate::text;

pub const DEMOTION_INTERVAL: Duration = Duration::from_secs(20);

/// What the demotion is doing right now, for the BOOST page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackgroundDemotionStatus {
    pub enabled: bool,
    pub game_on_screen: bool,
    pub process_count: usize,
    pub program_count: usize,
    /// The processes held back right now, by id and name.
    pub demoted: Vec<ProcessStateSnapshot>,
}

pub struct BackgroundDemotionService {
    demoter: Arc<dyn BackgroundDemoter>,
    optimizer: Arc<dyn ProcessOptimizer>,
    presence: Arc<GamePresenceService>,
    settings: SettingsSource,
    store: JsonStore,
    ledger_path: PathBuf,
    interval: Duration,
    /// One pass at a time.
    demoted: Mutex<BTreeMap<i32, ProcessStateSnapshot>>,
    status: Mutex<BackgroundDemotionStatus>,
    handlers: Mutex<Vec<Handler<BackgroundDemotionStatus>>>,
    stop: Mutex<Option<Cancel>>,
    leftovers_restored: AtomicBool,
}

impl BackgroundDemotionService {
    /// `ledger_path`: recovery/boost-demoted.json.
    pub fn new(
        demoter: Arc<dyn BackgroundDemoter>,
        optimizer: Arc<dyn ProcessOptimizer>,
        presence: Arc<GamePresenceService>,
        settings: SettingsSource,
        store: JsonStore,
        ledger_path: PathBuf,
        interval: Duration,
    ) -> Self {
        Self {
            demoter,
            optimizer,
            presence,
            settings,
            store,
            ledger_path,
            interval,
            demoted: Mutex::default(),
            status: Mutex::default(),
            handlers: Mutex::default(),
            stop: Mutex::default(),
            leftovers_restored: AtomicBool::new(false),
        }
    }

    pub fn status(&self) -> BackgroundDemotionStatus {
        lock(&self.status).clone()
    }

    pub fn add_status_handler(&self, handler: Handler<BackgroundDemotionStatus>) {
        lock(&self.handlers).push(handler);
    }

    /// Restores what an earlier run left demoted, then passes every `interval` and at each edge of
    /// the game coming on screen or leaving it.
    pub fn start(self: &Arc<Self>) {
        let mut stop = lock(&self.stop);
        if stop.is_some() {
            return;
        }
        let cancel = Cancel::new();
        *stop = Some(cancel.clone());
        on_presence(&self.presence, self, crosses_in_game, |me: &Self| {
            if lock(&me.stop).is_some() {
                me.sync();
            }
        });
        every(self, self.interval, &cancel, |me: &Self| {
            // The first pass, before anything is demoted (and the ledger written again).
            if !me.leftovers_restored.swap(true, Ordering::SeqCst) {
                me.restore_leftovers();
            }
            me.sync();
        });
    }

    /// Processes a previous run demoted and never got to restore (it crashed, or was killed).
    pub fn restore_leftovers(&self) {
        let run = || -> Result<()> {
            let leftovers: Vec<ProcessStateSnapshot> = self.store.load(&self.ledger_path)?.unwrap_or_default();
            if leftovers.is_empty() {
                return Ok(());
            }
            // The restore checks the name behind each pid, so a pid Windows has reused is left alone.
            for snapshot in &leftovers {
                self.optimizer.restore(snapshot)?;
            }
            self.store.delete(&self.ledger_path);
            info!(count = leftovers.len(), "Restored background processes left demoted by an earlier run");
            Ok(())
        };
        if let Err(e) = run() {
            warn!(error = %e, "Could not restore background processes left by an earlier run");
        }
    }

    /// One pass: demote what is new while the game is on screen, restore everything otherwise.
    pub fn sync(&self) {
        let mut demoted = lock(&self.demoted);
        if let Err(e) = self.pass(&mut demoted) {
            warn!(error = %e, "Background demotion pass failed");
        }
    }

    fn pass(&self, demoted: &mut BTreeMap<i32, ProcessStateSnapshot>) -> Result<()> {
        let settings = (self.settings)();
        let enabled = settings.as_ref().is_some_and(|s| s.boost_demote_background_enabled);
        let in_game = self.presence.current() == GamePresence::InGame;

        if let Some(settings) = settings.filter(|_| enabled && in_game) {
            // One that has ended is not held back any more (browsers end processes all the time),
            // and its id may already be a new process's, which is to be demoted, not skipped.
            let before = demoted.len();
            demoted.retain(|_, d| self.demoter.is_still_running(d));
            let ended = before - demoted.len();
            let already: HashSet<i32> = demoted.keys().copied().collect();
            let fresh = self.demoter.demote(&settings.boost_demote_process_names, &already)?;
            let changed = !fresh.is_empty() || ended > 0;
            demoted.extend(fresh.into_iter().map(|s| (s.process_id, s)));
            if changed {
                self.store.save(&self.ledger_path, &demoted.values().collect::<Vec<_>>())?;
            }
        } else {
            self.restore_all(demoted)?;
        }

        let mut programs: Vec<&str> = Vec::new();
        for d in demoted.values() {
            if !programs.iter().any(|p| text::eq_ignore_case(p, &d.process_name)) {
                programs.push(&d.process_name);
            }
        }
        let status = BackgroundDemotionStatus {
            enabled,
            game_on_screen: in_game,
            process_count: demoted.len(),
            program_count: programs.len(),
            demoted: demoted.values().cloned().collect(),
        };
        *lock(&self.status) = status.clone();
        for handler in lock(&self.handlers).iter() {
            handler(&status);
        }
        Ok(())
    }

    fn restore_all(&self, demoted: &mut BTreeMap<i32, ProcessStateSnapshot>) -> Result<()> {
        if demoted.is_empty() {
            return Ok(());
        }
        for snapshot in demoted.values() {
            self.optimizer.restore(snapshot)?;
        }
        info!(count = demoted.len(), "Restored demoted background processes");
        demoted.clear();
        self.store.delete(&self.ledger_path);
        Ok(())
    }

    /// Bounded: app exit must not hang on a process that will not answer. Whatever does not make
    /// it stays in the ledger and is restored by the next start.
    pub fn dispose(&self) {
        if let Some(stop) = lock(&self.stop).take() {
            stop.cancel();
        }
        if let Some(mut demoted) = lock_within(&self.demoted, Duration::from_secs(3))
            && let Err(e) = self.restore_all(&mut demoted)
        {
            debug!(error = %e, "Background demotion could not restore on exit");
        }
    }
}

impl Drop for BackgroundDemotionService {
    fn drop(&mut self) {
        self.dispose();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::configuration::store::tests::TempDir;
    use crate::launch::fakes::*;
    use crate::models::{AppSettings, GameRuntimeState};

    #[derive(Default)]
    struct FakeDemoter {
        running: Mutex<Vec<ProcessStateSnapshot>>,
        asked_for: Mutex<Vec<Vec<String>>>,
    }

    impl BackgroundDemoter for FakeDemoter {
        fn demote(&self, process_names: &[String], already_demoted: &HashSet<i32>) -> Result<Vec<ProcessStateSnapshot>> {
            self.asked_for.lock().unwrap().push(process_names.to_vec());
            Ok(get(&self.running).into_iter().filter(|p| !already_demoted.contains(&p.process_id)).collect())
        }
        fn is_still_running(&self, demoted: &ProcessStateSnapshot) -> bool {
            self.running.lock().unwrap().iter().any(|p| p.process_id == demoted.process_id)
        }
    }

    fn chrome(pid: i32) -> ProcessStateSnapshot {
        ProcessStateSnapshot::new(pid, "chrome")
    }

    struct Fixture {
        dir: TempDir,
        demoter: Arc<FakeDemoter>,
        optimizer: Arc<FakeProcessOptimizer>,
        presence: Arc<GamePresenceService>,
        store: JsonStore,
        settings: Arc<Mutex<AppSettings>>,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                dir: TempDir::new("demotion"),
                demoter: Arc::default(),
                optimizer: Arc::default(),
                presence: Arc::new(GamePresenceService::new(Arc::new(FakeProcessMonitor::default()))),
                store: JsonStore::new(),
                settings: Arc::new(Mutex::new(AppSettings {
                    boost_demote_background_enabled: true,
                    boost_demote_process_names: vec!["chrome".into()],
                    ..Default::default()
                })),
            }
        }

        fn ledger(&self) -> PathBuf {
            self.dir.0.join("boost-demoted.json")
        }

        fn create(&self) -> BackgroundDemotionService {
            let settings = self.settings.clone();
            BackgroundDemotionService::new(
                self.demoter.clone(),
                self.optimizer.clone(),
                self.presence.clone(),
                Box::new(move || Some(get(&settings))),
                self.store.clone(),
                self.ledger(),
                DEMOTION_INTERVAL,
            )
        }

        fn game_on_screen(&self) {
            self.presence.apply_state(GameRuntimeState::Running, crate::json::unix_ticks_now());
        }

        fn running(&self, pids: &[i32]) {
            self.demoter.running.lock().unwrap().extend(pids.iter().map(|p| chrome(*p)));
        }
    }

    fn pids(snapshots: &[ProcessStateSnapshot]) -> Vec<i32> {
        let mut pids: Vec<i32> = snapshots.iter().map(|p| p.process_id).collect();
        pids.sort();
        pids
    }

    #[test]
    fn nothing_is_touched_without_the_game() {
        let f = Fixture::new();
        f.running(&[1]);
        let service = f.create();

        service.sync();

        assert!(get(&f.demoter.asked_for).is_empty());
        assert_eq!(service.status().process_count, 0);
    }

    #[test]
    fn processes_that_start_mid_game_are_demoted_too_and_each_only_once() {
        let f = Fixture::new();
        f.running(&[1]);
        f.game_on_screen();
        let service = f.create();
        service.sync();

        f.running(&[2]);
        service.sync();

        assert_eq!(service.status().process_count, 2);
        assert_eq!(service.status().program_count, 1);
        assert!(f.ledger().exists());
    }

    #[test]
    fn the_status_names_the_processes_held_back_and_empties_when_they_are_put_back() {
        let f = Fixture::new();
        f.running(&[1, 2]);
        f.game_on_screen();
        let service = f.create();
        service.sync();
        let held = service.status().demoted;

        f.settings.lock().unwrap().boost_demote_background_enabled = false;
        service.sync();

        assert_eq!(pids(&held), [1, 2]);
        assert!(held.iter().all(|p| p.process_name == "chrome"));
        assert!(service.status().demoted.is_empty());
    }

    #[test]
    fn a_process_that_ends_mid_game_leaves_the_count_and_a_new_one_with_its_id_is_demoted() {
        let f = Fixture::new();
        f.running(&[1, 2, 3]);
        f.game_on_screen();
        let service = f.create();
        service.sync();

        f.demoter.running.lock().unwrap().retain(|p| p.process_id == 1);
        service.sync();

        assert_eq!(pids(&service.status().demoted), [1]);
        assert_eq!(service.status().process_count, 1);
        let ledger: Vec<ProcessStateSnapshot> = f.store.load(&f.ledger()).unwrap().unwrap();
        assert_eq!(pids(&ledger), [1]);

        // Windows hands an ended process's id to the next one it starts.
        f.running(&[2]);
        service.sync();

        assert_eq!(pids(&service.status().demoted), [1, 2]);
    }

    #[test]
    fn when_the_game_leaves_everything_is_put_back_and_the_ledger_is_gone() {
        let f = Fixture::new();
        f.running(&[1, 2]);
        f.game_on_screen();
        let service = f.create();
        service.sync();

        // The presence service debounces an exit over several polls.
        for _ in 0..5 {
            if f.presence.current() != GamePresence::InGame {
                break;
            }
            f.presence.apply_state(GameRuntimeState::NotRunning, crate::json::unix_ticks_now());
        }
        service.sync();

        let mut restored = get(&f.optimizer.restored);
        restored.sort();
        assert_eq!(restored, [1, 2]);
        assert!(!f.ledger().exists());
    }

    #[test]
    fn switched_off_mid_game_puts_everything_back() {
        let f = Fixture::new();
        f.running(&[1]);
        f.game_on_screen();
        let service = f.create();
        service.sync();

        f.settings.lock().unwrap().boost_demote_background_enabled = false;
        service.sync();

        assert_eq!(get(&f.optimizer.restored), [1]);
    }

    #[test]
    fn a_ledger_left_by_a_crashed_run_is_restored_on_the_next_start() {
        let f = Fixture::new();
        f.store.save(&f.ledger(), &vec![chrome(7), chrome(8)]).unwrap();
        let service = f.create();

        service.restore_leftovers();

        assert_eq!(get(&f.optimizer.restored), [7, 8]);
        assert!(!f.ledger().exists());
    }
}
