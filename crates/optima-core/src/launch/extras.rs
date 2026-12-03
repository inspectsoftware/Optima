//! Boost's settings around the game that are not about its processor priority (GameExtrasService.cs):
//!
//! - Core parking off and the power floor (minimum processor state 100 % on mains, USB selective
//!   suspend off): held only while the game is on screen and put back afterwards, also after a
//!   crash, from recovery/boost-coreparking.json and boost-power-floor.json.
//! - The game's emulator on the best cores (a CPU set on the emulator processes) and the held-back
//!   programs on the cores left over. The emulator outlives the game (Google Play Games keeps it
//!   running between games), so the placed processes go in boost-placement.json and a start after
//!   a crash takes the sets off any of them still running.
//! - The high-performance graphics adapter for the game: a standing Windows preference read when
//!   the game starts, so it is written once the game's executable is known and removed when the
//!   switch goes off. Windows keeps it after Optima closes and Boost starts off at the next launch,
//!   so boost-gpu.json says which preference is Boost's to remove.
//! - A higher GPU scheduling priority for the emulator while the game is on screen, so the graphics
//!   kernel runs its frames ahead of other programs' work. It belongs to the process and outlives
//!   the game, so it has boost-gpu-priority.json.
//!
//! Every ledger keeps 0.8.8's file name and JSON shape: a crash under 0.8.8 is put back by 1.0.0.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use super::{SettingsSource, crosses_in_game, lock, lock_within, on_presence};
use crate::abstractions::{CoreParkingSnapshot, GameExtras, GpuPriorityResult, Handler, PowerFloorSnapshot, ProcessMonitor, RunningProcess, ThreadCpuSets, TrackedProcess, TrackedProcessKind};
use crate::boost::core_placement::{self, CorePlacementPlan};
use crate::configuration::{JsonStore, SettingsService};
use crate::error::{Cancel, Result};
use crate::json::Stamp;
use crate::models::AppSettings;
use crate::monitoring::{GamePresence, GamePresenceService};
use crate::text;

/// How often the placement and the GPU priority are checked while the game is on screen, and put right.
pub const EXTRAS_KEEPER_INTERVAL: Duration = Duration::from_secs(5);

/// The adapter choice Windows calls "High performance".
const HIGH_PERFORMANCE: &str = "2";

/// D3DKMT_SCHEDULINGPRIORITYCLASS_HIGH. Never realtime, which can starve the desktop's own drawing.
const GPU_PRIORITY_HIGH: i32 = 4;

/// What the extras are doing right now, for the BOOST page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GameExtrasStatus {
    pub cores_enabled: bool,
    pub cores_held: bool,
    pub cores_already_awake: bool,
    pub gpu_enabled: bool,
    pub gpu_applied: bool,
    pub game_path: Option<String>,
    pub placement_enabled: bool,
    pub placement: Option<CorePlacementPlan>,
    pub placement_applied: bool,
    pub placement_unsupported: bool,
    pub placement_corrections: i32,
    pub placement_pinned_threads: i32,
    pub programs_on_spare_cores: usize,
    pub gpu_priority_enabled: bool,
    pub gpu_priority_raised: usize,
    pub gpu_priority_already_high: bool,
    pub gpu_priority_refused: bool,
    pub power_floor_enabled: bool,
    pub power_floor_held: bool,
    pub power_floor_already_set: bool,
    pub gpu_already_set: bool,
}

/// recovery/boost-gpu.json: the game executable Boost gave the high-performance graphics preference
/// to, and the adapter choice Windows had for it before (none when it had none), put back afterwards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuPreferenceLedger {
    pub executable_path: String,
    #[serde(default)]
    pub previous: Option<String>,
}

/// recovery/boost-placement.json: the processes Boost gave a CPU set to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlacementLedger {
    pub processes: Vec<PlacedProcess>,
}

/// recovery/boost-gpu-priority.json: the emulator processes Boost raised the GPU priority of.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuPriorityLedger {
    pub processes: Vec<RaisedGpuPriority>,
}

/// A process Boost gave high GPU priority to: the start time that tells it from a later process
/// given its id, and the priority class it had before, which is put back afterwards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RaisedGpuPriority {
    pub process_id: i32,
    pub started_at: Option<Stamp>,
    pub previous: i32,
}

/// A process Boost gave CPU sets to: the start time that tells it from a later process given its
/// id, the default CPU sets it had before (empty or none for none), the ones Boost gave it, and the
/// threads whose own CPU sets Boost replaced, each with the sets it had.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlacedProcess {
    pub process_id: i32,
    pub started_at: Option<Stamp>,
    #[serde(default)]
    pub previous: Option<Vec<u32>>,
    #[serde(default)]
    pub placed: Option<Vec<u32>>,
    #[serde(default)]
    pub threads: Option<Vec<ThreadCpuSets>>,
}

#[derive(Default)]
struct Held {
    parking: Option<CoreParkingSnapshot>,
    cores_already_awake: bool,
    power_floor: Option<PowerFloorSnapshot>,
    power_floor_already_set: bool,
    plan: Option<CorePlacementPlan>,
    /// Every process Boost placed, the emulator's and the held-back programs', by process id. One
    /// that could not be put back stays here, and in the ledger, until it is.
    placed: BTreeMap<i32, PlacedProcess>,
    /// Of those, the held-back programs sent to the spare cores.
    on_spare: HashSet<i32>,
    game_placed: bool,
    corrections: i32,
    pinned: i32,
    /// The emulator processes whose GPU priority Boost raised, with the class each had before.
    raised: BTreeMap<i32, RaisedGpuPriority>,
    /// Processes Windows would not let Boost read or raise. Not asked again this match: the answer
    /// will not change, and every refused change is a line in the log.
    gpu_refused: HashSet<i32>,
    gpu_already_high: bool,
}

pub struct GameExtrasService {
    extras: Arc<dyn GameExtras>,
    monitor: Arc<dyn ProcessMonitor>,
    presence: Arc<GamePresenceService>,
    settings: SettingsSource,
    remember_game_path: Box<dyn Fn(&str) + Send + Sync>,
    store: JsonStore,
    ledger_path: PathBuf,
    gpu_ledger_path: PathBuf,
    placement_ledger_path: PathBuf,
    gpu_priority_ledger_path: PathBuf,
    power_floor_ledger_path: PathBuf,
    stored_settings: Option<Arc<SettingsService>>,
    /// One sync at a time.
    state: Mutex<Held>,
    status: Mutex<GameExtrasStatus>,
    handlers: Mutex<Vec<Handler<GameExtrasStatus>>>,
    started: AtomicBool,
    disposed: AtomicBool,
    stop: Cancel,
}

fn same_sets(a: &[u32], b: &[u32]) -> bool {
    let (mut a, mut b) = (a.to_vec(), b.to_vec());
    a.sort_unstable();
    b.sort_unstable();
    a == b
}

fn same_instant(a: &Stamp, b: &Stamp) -> bool {
    match (a.unix_ticks(), b.unix_ticks()) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

impl GameExtrasService {
    /// `ledger_path`: recovery/boost-coreparking.json; the other ledgers sit beside it.
    /// `remember_game_path` stores the game's executable in the settings once it is seen.
    pub fn new(
        extras: Arc<dyn GameExtras>,
        monitor: Arc<dyn ProcessMonitor>,
        presence: Arc<GamePresenceService>,
        settings: SettingsSource,
        remember_game_path: Box<dyn Fn(&str) + Send + Sync>,
        store: JsonStore,
        ledger_path: PathBuf,
    ) -> Self {
        let beside = |name: &str| ledger_path.parent().unwrap_or(Path::new("")).join(name);
        Self {
            gpu_ledger_path: beside("boost-gpu.json"),
            placement_ledger_path: beside("boost-placement.json"),
            gpu_priority_ledger_path: beside("boost-gpu-priority.json"),
            power_floor_ledger_path: beside("boost-power-floor.json"),
            extras,
            monitor,
            presence,
            settings,
            remember_game_path,
            store,
            ledger_path,
            stored_settings: None,
            state: Mutex::default(),
            status: Mutex::default(),
            handlers: Mutex::default(),
            started: AtomicBool::new(false),
            disposed: AtomicBool::new(false),
            stop: Cancel::new(),
        }
    }

    /// The settings service, for the one-time look for an older release's preference
    /// (`adopt_older_release_preference`); without it that look is skipped.
    pub fn with_stored_settings(mut self, stored: Arc<SettingsService>) -> Self {
        self.stored_settings = Some(stored);
        self
    }

    pub fn status(&self) -> GameExtrasStatus {
        lock(&self.status).clone()
    }

    pub fn add_status_handler(&self, handler: Handler<GameExtrasStatus>) {
        lock(&self.handlers).push(handler);
    }

    /// Puts back what an earlier run left and syncs, then keeps the placement and the GPU priority
    /// while the game is on screen, and syncs at every edge of the game coming or going.
    pub fn start(self: &Arc<Self>) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        on_presence(&self.presence, self, crosses_in_game, Self::sync);
        let me = self.clone();
        std::thread::spawn(move || {
            me.adopt_older_release_preference();
            me.restore_leftover();
            me.sync();
        });
        let (me, stop) = (Arc::downgrade(self), self.stop.clone());
        std::thread::spawn(move || {
            while stop.sleep(EXTRAS_KEEPER_INTERVAL) {
                let Some(me) = me.upgrade() else { return };
                if (me.settings)().is_some_and(|s| s.boost_core_placement || s.boost_gpu_priority_high)
                    && me.presence.current() == GamePresence::InGame
                {
                    me.sync();
                }
            }
        });
    }

    /// 0.8.0 and 0.8.1 wrote the graphics preference with no ledger and kept Boost on from one
    /// start to the next, so a player who closed one of them with Boost on still has the
    /// preference in Windows, and nothing here would ever take it away. Once, at the first start of
    /// a build with the ledger, a high-performance preference for the game they last saw, with the
    /// graphics switch still ticked, is taken to be that one and put in the ledger, and Boost
    /// starting off removes it. Only when that release closed with Boost on: with it off, 0.8.x had
    /// removed its own already, and one there is the player's.
    pub fn adopt_older_release_preference(&self) {
        let Some(stored) = &self.stored_settings else { return };
        let run = || -> Result<()> {
            // The stored switch, not the effective one: Boost itself starts off.
            let current = stored.get()?;
            if current.boost_gpu_leftover_checked {
                return Ok(());
            }
            {
                let _gate = lock(&self.state);
                if let Some(path) = current.boost_game_path.as_deref().filter(|p| !p.is_empty())
                    && current.older_release_closed_with_boost_on
                    && current.boost_gpu_high_performance
                    && self.store.load::<GpuPreferenceLedger>(&self.gpu_ledger_path)?.is_none()
                    && self.is_high_performance(path)
                {
                    self.store.save(&self.gpu_ledger_path, &GpuPreferenceLedger { executable_path: path.into(), previous: None })?;
                    info!(path, "The graphics preference an older Optima set is now Boost's to remove");
                }
            }
            stored.update(|s| AppSettings { boost_gpu_leftover_checked: true, older_release_closed_with_boost_on: false, ..s })?;
            Ok(())
        };
        // Looked for again at the next start.
        if let Err(e) = run() {
            warn!(error = %e, "Could not look for a graphics preference left by an older Optima");
        }
    }

    /// What a previous run raised, placed or wrote and never got to put back.
    pub fn restore_leftover(&self) {
        let parking = || -> Result<()> {
            if let Some(leftover) = self.store.load::<CoreParkingSnapshot>(&self.ledger_path)? {
                self.extras.restore_core_parking(&leftover);
                self.store.delete(&self.ledger_path);
            }
            Ok(())
        };
        if let Err(e) = parking() {
            warn!(error = %e, "Could not restore the core parking setting left by an earlier run");
        }
        let floor = || -> Result<()> {
            if let Some(leftover) = self.store.load::<PowerFloorSnapshot>(&self.power_floor_ledger_path)? {
                self.extras.restore_power_floor(&leftover);
                self.store.delete(&self.power_floor_ledger_path);
            }
            Ok(())
        };
        if let Err(e) = floor() {
            warn!(error = %e, "Could not restore the power floor left by an earlier run");
        }
        let placement = || -> Result<()> {
            if let Some(ledger) = self.store.load::<PlacementLedger>(&self.placement_ledger_path)? {
                let mut s = lock(&self.state);
                // One that cannot be put back now is kept, and tried again at the next sync.
                for process in ledger.processes {
                    if !self.release(&process) {
                        s.placed.entry(process.process_id).or_insert(process);
                    }
                }
                if s.placed.is_empty() {
                    self.store.delete(&self.placement_ledger_path);
                }
            }
            Ok(())
        };
        if let Err(e) = placement() {
            warn!(error = %e, "Could not take off the core placement left by an earlier run");
        }
        let priority = || -> Result<()> {
            if let Some(ledger) = self.store.load::<GpuPriorityLedger>(&self.gpu_priority_ledger_path)? {
                let mut s = lock(&self.state);
                for process in ledger.processes {
                    if !self.lower_gpu_priority(&process) {
                        s.raised.entry(process.process_id).or_insert(process);
                    }
                }
                if s.raised.is_empty() {
                    self.store.delete(&self.gpu_priority_ledger_path);
                }
            }
            Ok(())
        };
        if let Err(e) = priority() {
            warn!(error = %e, "Could not put back the GPU priority left by an earlier run");
        }
    }

    fn emulators(&self) -> Result<Vec<TrackedProcess>> {
        Ok(self.monitor.tracked_processes()?.into_iter().filter(|p| p.kind == TrackedProcessKind::Emulator).collect())
    }

    /// Whether a process id is still the process that was placed, not a later one given its id.
    fn is_still_running(&self, process_id: i32, started_at: Option<&Stamp>) -> bool {
        self.extras.start_time_of(process_id).is_some_and(|now| started_at.is_none_or(|at| same_instant(&now, at)))
    }

    pub fn sync(&self) {
        let mut s = lock(&self.state);
        // Optima is closing and has already put everything back. Written now, a preference would
        // have no ledger and stay in Windows for good.
        if self.disposed.load(Ordering::SeqCst) {
            return;
        }
        if let Err(e) = self.pass(&mut s) {
            warn!(error = %e, "Game extras sync failed");
        }
    }

    fn pass(&self, s: &mut Held) -> Result<()> {
        // No settings reads as every switch off.
        let settings = (self.settings)().unwrap_or_default();
        let cores_enabled = settings.boost_keep_cores_awake;
        let gpu_enabled = settings.boost_gpu_high_performance;
        let in_game = self.presence.current() == GamePresence::InGame;

        // Its own try, as the power floor's: a plan that refuses it must not stop the extras after it.
        let parking = |s: &mut Held| -> Result<()> {
            if cores_enabled && in_game {
                if s.parking.is_none() && !s.cores_already_awake {
                    s.parking = self.extras.keep_cores_unparked();
                    s.cores_already_awake = s.parking.is_none();
                    if let Some(p) = &s.parking {
                        self.store.save(&self.ledger_path, p)?;
                    }
                }
            } else {
                if let Some(p) = s.parking.take() {
                    self.extras.restore_core_parking(&p);
                    self.store.delete(&self.ledger_path);
                }
                s.cores_already_awake = false;
            }
            Ok(())
        };
        // Tried again at the next sync; one that could not be put back stays in the ledger.
        if let Err(e) = parking(s) {
            warn!(error = %e, "Core parking could not be changed");
        }

        let power_floor_enabled = settings.boost_power_floor;
        let floor = |s: &mut Held| -> Result<()> {
            if power_floor_enabled && in_game {
                if s.power_floor.is_none() && !s.power_floor_already_set {
                    s.power_floor = self.extras.raise_power_floor();
                    s.power_floor_already_set = s.power_floor.is_none();
                    if let Some(p) = &s.power_floor {
                        self.store.save(&self.power_floor_ledger_path, p)?;
                    }
                }
            } else {
                if let Some(p) = s.power_floor.take() {
                    self.extras.restore_power_floor(&p);
                    self.store.delete(&self.power_floor_ledger_path);
                }
                s.power_floor_already_set = false;
            }
            Ok(())
        };
        if let Err(e) = floor(s) {
            warn!(error = %e, "The power floor could not be changed");
        }

        let mut game_path = settings.boost_game_path.clone();
        let emulators = if in_game { self.emulators()? } else { Vec::new() };
        // Dispose may have taken everything off while the processes were being listed.
        if self.disposed.load(Ordering::SeqCst) {
            return Ok(());
        }
        let placement_enabled = settings.boost_core_placement;
        if placement_enabled && in_game {
            // The held-back programs only with their own card on: that card is where the player
            // chose to have them touched.
            let background: &[String] = if settings.boost_demote_background_enabled { &settings.boost_demote_process_names } else { &[] };
            self.place(s, &emulators, background)?;
        } else {
            self.release_placement(s);
        }

        let gpu_priority_enabled = settings.boost_gpu_priority_high;
        if gpu_priority_enabled && in_game {
            self.raise_gpu_priority(s, &emulators)?;
        } else {
            self.release_gpu_priority(s);
        }

        if in_game
            && let Some(emulator) = emulators.first()
            && let Some(found) = self.extras.process_path(emulator.process_id).filter(|p| !p.is_empty())
            && !game_path.as_deref().is_some_and(|known| text::eq_ignore_case(known, &found))
        {
            (self.remember_game_path)(&found);
            game_path = Some(found);
        }

        // A preference Boost wrote, in this run or an earlier one, goes as soon as the switch is
        // off. Boost starts off at every launch, so this is also what takes away the one a run
        // left behind when it closed with Boost on.
        if !gpu_enabled {
            self.remove_written_gpu_preference()?;
        }

        let mut gpu_applied = false;
        let mut gpu_already_set = false;
        if let Some(path) = game_path.as_deref().filter(|p| !p.is_empty()) {
            if gpu_enabled && !self.is_high_performance(path) {
                // The ledger holds one path, so the one it holds now (the game at an earlier path,
                // before an emulator update or reinstall) is taken away before it is replaced.
                self.remove_written_gpu_preference()?;
                // Into the ledger first: a preference written with no ledger would be taken for the
                // player's own and left in Windows for good. With it goes the choice it replaces
                // (power saving, say), which comes back when Boost's goes.
                let ledger = GpuPreferenceLedger { executable_path: path.into(), previous: self.extras.gpu_preference(path) };
                self.store.save(&self.gpu_ledger_path, &ledger)?;
                self.extras.set_gpu_preference(path, Some(HIGH_PERFORMANCE));
            } else if gpu_enabled {
                // High performance that the ledger does not name is the player's own, which a
                // session with the switch off has as well, so it is not Boost's doing.
                gpu_already_set = !self
                    .store
                    .load::<GpuPreferenceLedger>(&self.gpu_ledger_path)?
                    .is_some_and(|l| text::eq_ignore_case(&l.executable_path, path));
            }
            // Nothing else is removed: every preference Boost wrote is in the ledger, so one that
            // is not is the player's own, set in Windows.
            gpu_applied = gpu_enabled;
        }

        let status = GameExtrasStatus {
            cores_enabled,
            cores_held: s.parking.is_some(),
            cores_already_awake: s.cores_already_awake,
            gpu_enabled,
            gpu_applied,
            game_path,
            placement_enabled,
            placement: s.plan.clone(),
            placement_applied: s.game_placed,
            placement_unsupported: placement_enabled && in_game && s.plan.is_none(),
            placement_corrections: s.corrections,
            placement_pinned_threads: s.pinned,
            programs_on_spare_cores: s.on_spare.len(),
            gpu_priority_enabled,
            gpu_priority_raised: if gpu_priority_enabled && in_game { s.raised.keys().filter(|p| !s.gpu_refused.contains(p)).count() } else { 0 },
            gpu_priority_already_high: s.gpu_already_high,
            gpu_priority_refused: !s.gpu_refused.is_empty(),
            power_floor_enabled,
            power_floor_held: s.power_floor.is_some(),
            power_floor_already_set: s.power_floor_already_set,
            gpu_already_set,
        };
        *lock(&self.status) = status.clone();
        for handler in lock(&self.handlers).iter() {
            handler(&status);
        }
        Ok(())
    }

    /// Puts the emulator's processes on the chosen cores and the listed background programs (the
    /// ones Boost holds back) on the cores left over, then reads the emulator's placement back and
    /// puts it right where something changed it. The cores are chosen once per match, since
    /// Windows' ranking of them can change between matches.
    fn place(&self, s: &mut Held, emulators: &[TrackedProcess], background_names: &[String]) -> Result<()> {
        if s.plan.is_none() {
            s.plan = core_placement::choose(&self.extras.read_processors());
        }
        let Some(plan) = s.plan.clone().filter(|p| p.narrows()) else { return Ok(()) };

        let game: Vec<RunningProcess> = emulators.iter().map(|e| RunningProcess { process_id: e.process_id, started_at: e.started_at.clone() }).collect();
        let background: Vec<RunningProcess> = if !plan.spare_cpu_set_ids.is_empty() && !background_names.is_empty() {
            self.extras.find_processes(background_names).into_iter().filter(|p| game.iter().all(|g| g.process_id != p.process_id)).collect()
        } else {
            Vec::new()
        };
        let running: HashSet<i32> = game.iter().chain(&background).map(|p| p.process_id).collect();
        // A placed process missing from this sync's lists may still be running: a program the
        // player took off the list or turned its card off for, or the emulator the monitor missed
        // this once. Its sets are put back, not forgotten; it is placed again if it comes back.
        let gone: Vec<PlacedProcess> = s.placed.values().filter(|p| !running.contains(&p.process_id)).cloned().collect();
        for process in gone {
            if self.release(&process) {
                s.placed.remove(&process.process_id);
                s.on_spare.remove(&process.process_id);
            }
        }

        let mut placed_now = HashSet::new();
        for (process, spare) in game.iter().map(|p| (p, false)).chain(background.iter().map(|p| (p, true))) {
            let pid = process.process_id;
            if s.placed.contains_key(&pid) {
                continue;
            }
            let sets = if spare { &plan.spare_cpu_set_ids } else { &plan.cpu_set_ids };
            // With what it had before (none, for most), which is put back afterwards.
            let entry = PlacedProcess {
                process_id: pid,
                started_at: process.started_at.clone(),
                previous: self.extras.read_placement(pid),
                placed: Some(sets.clone()),
                threads: None,
            };
            // Into the ledger first, as with the graphics preference: a set placed with no ledger
            // would stay on the emulator, which outlives the game, after a crash.
            self.save_placement_ledger(s.placed.values().chain([&entry]))?;
            if self.extras.place_process(pid, Some(sets)) {
                s.placed.insert(pid, entry);
                placed_now.insert(pid);
                if spare {
                    s.on_spare.insert(pid);
                }
            }
        }

        // The emulator's placement, read back and put right.
        let mut pinned = 0;
        for pid in game.iter().map(|g| g.process_id) {
            let Some(mut entry) = s.placed.get(&pid).cloned() else { continue };
            if !placed_now.contains(&pid)
                && let Some(now) = self.extras.read_placement(pid)
                && !same_sets(&now, &plan.cpu_set_ids)
            {
                // A process kept from an earlier match, whose release failed, has that match's
                // cores in the ledger; only the sets the ledger names are taken off again.
                if entry.placed.as_deref().is_none_or(|p| !same_sets(p, &plan.cpu_set_ids)) {
                    entry.placed = Some(plan.cpu_set_ids.clone());
                    s.placed.insert(pid, entry.clone());
                    self.save_placement_ledger(s.placed.values())?;
                }
                if self.extras.place_process(pid, Some(&plan.cpu_set_ids)) {
                    s.corrections += 1;
                    info!(pid, now = ?now, "The game's placement had changed and was put back");
                }
            }
            // A thread's own CPU sets replace the process default, so those are given the game's
            // too. What each had goes into the ledger first and comes back with the process's; a
            // thread overridden again keeps what it had before Boost first replaced it.
            let threads: Vec<ThreadCpuSets> =
                self.extras.read_thread_placement(pid).into_iter().filter(|t| !same_sets(&t.cpu_set_ids, &plan.cpu_set_ids)).collect();
            if !threads.is_empty() {
                let mut saved = entry.threads.clone().unwrap_or_default();
                let new: Vec<ThreadCpuSets> = threads
                    .iter()
                    .filter(|t| !saved.iter().any(|k| k.thread_id == t.thread_id && k.created_at == t.created_at))
                    .cloned()
                    .collect();
                saved.extend(new);
                s.placed.insert(pid, PlacedProcess { threads: Some(saved), ..entry });
                self.save_placement_ledger(s.placed.values())?;
                s.corrections += threads.iter().filter(|t| self.extras.place_thread(pid, t, &plan.cpu_set_ids)).count() as i32;
            }
            // A hard pin is counted, not undone.
            pinned += self.extras.count_pinned_threads(pid, &plan.logical_processors);
        }
        s.game_placed = game.iter().any(|g| s.placed.contains_key(&g.process_id));
        if pinned > 0 && s.pinned == 0 {
            warn!(count = pinned, "Some of the game's threads are pinned to cores outside its placement; Windows follows the pin");
        }
        s.pinned = pinned;
        if s.placed.is_empty() {
            self.store.delete(&self.placement_ledger_path);
        }
        Ok(())
    }

    fn save_placement_ledger<'a>(&self, processes: impl Iterator<Item = &'a PlacedProcess>) -> Result<()> {
        Ok(self.store.save(&self.placement_ledger_path, &PlacementLedger { processes: processes.cloned().collect() })?)
    }

    /// Puts back what a placed process had: the CPU sets of the threads Boost gave the game's, then
    /// its own default sets. Sets changed again since Boost gave them were changed by someone else
    /// (the player, another tool), and stay. True when nothing is left to put back, also when the
    /// process is gone or is a later one given its id.
    fn release(&self, process: &PlacedProcess) -> bool {
        let pid = process.process_id;
        if !self.is_still_running(pid, process.started_at.as_ref()) {
            return true;
        }
        let mut released = true;
        if let Some(threads) = process.threads.as_ref().filter(|t| !t.is_empty()) {
            let now = self.extras.read_thread_placement(pid);
            for thread in threads {
                if let Some(current) = now.iter().find(|n| n.thread_id == thread.thread_id && n.created_at == thread.created_at)
                    && process.placed.as_deref().is_none_or(|p| same_sets(&current.cpu_set_ids, p))
                {
                    released &= self.extras.place_thread(pid, thread, &thread.cpu_set_ids);
                }
            }
        }
        if let Some(placed) = &process.placed
            && let Some(sets) = self.extras.read_placement(pid)
            && !same_sets(&sets, placed)
        {
            return released;
        }
        let previous = process.previous.as_deref().filter(|p| !p.is_empty());
        self.extras.place_process(pid, previous) && released
    }

    /// Puts back every placed process (see `release`), then the ledger. One that could not be put
    /// back stays, here and in the ledger, and is tried again at the next sync and, after a crash,
    /// at the next start.
    fn release_placement(&self, s: &mut Held) {
        let had = !s.placed.is_empty();
        let placed: Vec<PlacedProcess> = s.placed.values().cloned().collect();
        for process in placed {
            if self.release(&process) {
                s.placed.remove(&process.process_id);
                s.on_spare.remove(&process.process_id);
            }
        }
        if had && s.placed.is_empty() {
            self.store.delete(&self.placement_ledger_path);
        }
        s.game_placed = false;
        s.corrections = 0;
        s.pinned = 0;
        s.plan = None;
    }

    /// Raises each emulator process to high GPU priority, after reading the class it has, which is
    /// put back afterwards; then reads the raised ones back and raises again one something lowered.
    /// A process already at high or above was put there by someone else and is left alone, and so
    /// is one that has not used the graphics card yet: the graphics kernel has no priority for it,
    /// and the next keeper pass asks again.
    fn raise_gpu_priority(&self, s: &mut Held, emulators: &[TrackedProcess]) -> Result<()> {
        // One the monitor no longer lists is put back, as with the placement; raised again if it comes back.
        let gone: Vec<RaisedGpuPriority> = s.raised.values().filter(|r| emulators.iter().all(|e| e.process_id != r.process_id)).cloned().collect();
        for process in gone {
            if self.lower_gpu_priority(&process) {
                s.raised.remove(&process.process_id);
            }
        }
        let mut already_high = false;
        let asked: Vec<&TrackedProcess> = emulators.iter().filter(|e| !s.gpu_refused.contains(&e.process_id)).collect();
        for emulator in asked {
            let pid = emulator.process_id;
            let (read, now) = self.extras.read_gpu_priority(pid);
            if read == GpuPriorityResult::Refused {
                s.gpu_refused.insert(pid);
                continue;
            }
            if read != GpuPriorityResult::Done {
                continue;
            }
            if s.raised.contains_key(&pid) {
                if now > GPU_PRIORITY_HIGH {
                    // Raised above high by someone else: that choice is theirs and stays, so this
                    // one is no longer Boost's to put back.
                    s.raised.remove(&pid);
                    self.save_gpu_priority_ledger(s.raised.values())?;
                    already_high = true;
                    continue;
                }
                if now < GPU_PRIORITY_HIGH {
                    match self.extras.set_gpu_priority(pid, GPU_PRIORITY_HIGH) {
                        GpuPriorityResult::Done => info!(pid, now, "The GPU priority had changed and was put back"),
                        // Not asked again this match, and no longer counted as raised; it stays in
                        // the ledger so the end still puts it back if it is at high again by then.
                        GpuPriorityResult::Refused => {
                            s.gpu_refused.insert(pid);
                        }
                        GpuPriorityResult::Unavailable => {}
                    }
                }
                continue;
            }
            if now >= GPU_PRIORITY_HIGH {
                already_high = true;
                continue;
            }
            let entry = RaisedGpuPriority { process_id: pid, started_at: emulator.started_at.clone(), previous: now };
            // Into the ledger first: the emulator outlives the game, and a priority raised with no
            // ledger would stay on it after a crash.
            self.save_gpu_priority_ledger(s.raised.values().chain([&entry]))?;
            match self.extras.set_gpu_priority(pid, GPU_PRIORITY_HIGH) {
                GpuPriorityResult::Done => {
                    s.raised.insert(pid, entry);
                    continue;
                }
                GpuPriorityResult::Refused => {
                    s.gpu_refused.insert(pid);
                }
                GpuPriorityResult::Unavailable => {}
            }
            self.save_gpu_priority_ledger(s.raised.values())?;
        }
        s.gpu_already_high = already_high;
        if s.raised.is_empty() {
            self.store.delete(&self.gpu_priority_ledger_path);
        }
        Ok(())
    }

    fn save_gpu_priority_ledger<'a>(&self, processes: impl Iterator<Item = &'a RaisedGpuPriority>) -> Result<()> {
        Ok(self.store.save(&self.gpu_priority_ledger_path, &GpuPriorityLedger { processes: processes.cloned().collect() })?)
    }

    /// Puts back the GPU priority class a raised process had. One no longer at high was changed by
    /// someone else since, and keeps that. True when nothing is left to put back, also when the
    /// process is gone or is a later one given its id.
    fn lower_gpu_priority(&self, raised: &RaisedGpuPriority) -> bool {
        let pid = raised.process_id;
        if !self.is_still_running(pid, raised.started_at.as_ref()) {
            return true;
        }
        match self.extras.read_gpu_priority(pid) {
            (GpuPriorityResult::Done, now) if now == GPU_PRIORITY_HIGH => self.extras.set_gpu_priority(pid, raised.previous) != GpuPriorityResult::Refused,
            (GpuPriorityResult::Refused, _) => false,
            _ => true,
        }
    }

    /// Puts back every raised process (see `lower_gpu_priority`), then the ledger.
    fn release_gpu_priority(&self, s: &mut Held) {
        let had = !s.raised.is_empty();
        let raised: Vec<RaisedGpuPriority> = s.raised.values().cloned().collect();
        for process in raised {
            if self.lower_gpu_priority(&process) {
                s.raised.remove(&process.process_id);
            }
        }
        if had && s.raised.is_empty() {
            self.store.delete(&self.gpu_priority_ledger_path);
        }
        s.gpu_refused.clear();
        s.gpu_already_high = false;
    }

    /// Takes away the graphics preference the ledger says Boost wrote, putting back the choice it
    /// replaced, then the ledger. A preference that is no longer high performance was changed in
    /// Windows since, and that change is the player's.
    fn remove_written_gpu_preference(&self) -> Result<()> {
        let Some(ledger) = self.store.load::<GpuPreferenceLedger>(&self.gpu_ledger_path)?.filter(|l| !l.executable_path.is_empty()) else {
            return Ok(());
        };
        if self.is_high_performance(&ledger.executable_path) {
            self.extras.set_gpu_preference(&ledger.executable_path, ledger.previous.as_deref());
        }
        self.store.delete(&self.gpu_ledger_path);
        Ok(())
    }

    fn is_high_performance(&self, path: &str) -> bool {
        self.extras.gpu_preference(path).as_deref() == Some(HIGH_PERFORMANCE)
    }

    /// Boost does not outlive Optima, and neither does what it asked of Windows. A sync caught
    /// between saving the ledger and writing the preference would otherwise have the ledger taken
    /// from under it and then write a preference nothing ever removes, so this waits for that sync,
    /// briefly, and no sync after it writes anything. What it cannot put back stays in its ledger,
    /// and the next start does.
    pub fn dispose(&self) {
        if self.disposed.swap(true, Ordering::SeqCst) {
            return;
        }
        self.stop.cancel();
        let held = lock_within(&self.state, Duration::from_secs(2));
        if let Err(e) = self.remove_written_gpu_preference() {
            debug!(error = %e, "The graphics preference could not be removed on exit");
        }
        // Only with the lock: a sync still running would change the placed processes under it.
        // Everything it holds is in a ledger already, so the next start takes it off.
        let Some(mut s) = held else { return };
        self.release_placement(&mut s);
        self.release_gpu_priority(&mut s);
        if let Some(p) = s.parking.take() {
            self.extras.restore_core_parking(&p);
            self.store.delete(&self.ledger_path);
        }
        if let Some(p) = s.power_floor.take() {
            self.extras.restore_power_floor(&p);
            self.store.delete(&self.power_floor_ledger_path);
        }
    }
}

impl Drop for GameExtrasService {
    fn drop(&mut self) {
        self.dispose();
    }
}

#[cfg(test)]
#[path = "extras_tests.rs"]
mod tests;
