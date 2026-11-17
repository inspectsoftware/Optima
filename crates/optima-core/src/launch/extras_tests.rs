//! GameExtrasTests.cs, the parts of the service (the Windows calls are optima-win's).

use std::collections::HashMap;
use std::sync::atomic::AtomicUsize;

use super::*;
use crate::configuration::AppPaths;
use crate::configuration::store::tests::TempDir;
use crate::error::Guid;
use crate::launch::fakes::*;
use crate::models::{GameRuntimeState, LogicalCpu};

const GAME: &str = r"C:\Program Files\Google\Play Games\current\emulator\crosvm.exe";

fn key(path: &str) -> String {
    path.to_lowercase()
}

type BeforeSet = Arc<dyn Fn(Option<&str>) + Send + Sync>;

struct FakeExtras {
    plan_already_awake: AtomicBool,
    raised: AtomicUsize,
    restored: Mutex<Vec<CoreParkingSnapshot>>,
    /// Preferences by lower-cased path: "2" is high performance, "1" power saving.
    preferences: Mutex<HashMap<String, String>>,
    path_of_game: Mutex<Option<String>>,
    /// The trait reports a refusal as nothing held (it has no error to give).
    refuse_core_parking: AtomicBool,
    plan_has_power_floor: AtomicBool,
    refuse_power_floor: AtomicBool,
    power_floors_raised: AtomicUsize,
    power_floors_restored: Mutex<Vec<PowerFloorSnapshot>>,
    /// Runs before a preference is written, with the preference about to be written.
    before_set: Mutex<Option<BeforeSet>>,
    processors: Mutex<Vec<LogicalCpu>>,
    refuse_placement: AtomicBool,
    placed: Mutex<HashMap<i32, Option<Vec<u32>>>>,
    place_calls: AtomicUsize,
    /// What Windows reports as a process's CPU sets; by default what was placed.
    reported: Mutex<HashMap<i32, Vec<u32>>>,
    threads: Mutex<Vec<ThreadCpuSets>>,
    threads_pinned: Mutex<i32>,
    /// Processes Windows refuses to place, as it does a protected one.
    refused: Mutex<HashSet<i32>>,
    background: Mutex<Vec<RunningProcess>>,
    /// Every process runs, started at the epoch, unless a test says otherwise.
    start_time: Mutex<Option<Stamp>>,
    /// GPU priority classes by process; a process not in it has not used the graphics card.
    gpu_priority: Mutex<HashMap<i32, i32>>,
    refuse_gpu_priority_read: AtomicBool,
    refuse_gpu_priority_set: AtomicBool,
    gpu_priority_sets: AtomicUsize,
}

impl Default for FakeExtras {
    fn default() -> Self {
        Self {
            plan_already_awake: false.into(),
            raised: 0.into(),
            restored: Mutex::default(),
            preferences: Mutex::default(),
            path_of_game: Mutex::new(Some(GAME.into())),
            refuse_core_parking: false.into(),
            plan_has_power_floor: false.into(),
            refuse_power_floor: false.into(),
            power_floors_raised: 0.into(),
            power_floors_restored: Mutex::default(),
            before_set: Mutex::default(),
            processors: Mutex::new(eight_alike_cores()),
            refuse_placement: false.into(),
            placed: Mutex::default(),
            place_calls: 0.into(),
            reported: Mutex::default(),
            threads: Mutex::default(),
            threads_pinned: Mutex::new(0),
            refused: Mutex::default(),
            background: Mutex::default(),
            start_time: Mutex::new(Some(Stamp::from_unix_ticks(0))),
            gpu_priority: Mutex::new(HashMap::from([(5, 2)])),
            refuse_gpu_priority_read: false.into(),
            refuse_gpu_priority_set: false.into(),
            gpu_priority_sets: 0.into(),
        }
    }
}

/// Eight alike-sized cores with two threads each and distinct ranks, CPU set ids from 256.
fn eight_alike_cores() -> Vec<LogicalCpu> {
    (0..16u8)
        .map(|i| LogicalCpu {
            id: 256 + i as u32,
            group: 0,
            logical_index: i,
            core: i / 2 * 2,
            last_level_cache: 0,
            efficiency_class: 0,
            scheduling_class: i / 2,
            reserved: false,
            l3_bytes: 16 << 20,
        })
        .collect()
}

fn on(flag: &AtomicBool) -> bool {
    flag.load(Ordering::SeqCst)
}

impl FakeExtras {
    fn preference(&self, path: &str) -> Option<String> {
        self.preferences.lock().unwrap().get(&key(path)).cloned()
    }

    fn is_high(&self, path: &str) -> bool {
        self.preference(path).as_deref() == Some("2")
    }

    fn any_high(&self) -> bool {
        self.preferences.lock().unwrap().values().any(|p| p == "2")
    }

    fn placed_of(&self, pid: i32) -> Option<Option<Vec<u32>>> {
        self.placed.lock().unwrap().get(&pid).cloned()
    }

    fn gpu(&self, pid: i32) -> i32 {
        self.gpu_priority.lock().unwrap()[&pid]
    }
}

impl GameExtras for FakeExtras {
    fn keep_cores_unparked(&self) -> Option<CoreParkingSnapshot> {
        if on(&self.refuse_core_parking) || on(&self.plan_already_awake) {
            return None;
        }
        self.raised.fetch_add(1, Ordering::SeqCst);
        Some(CoreParkingSnapshot { scheme: crate::launch::power_plan::BALANCED, ac_min_cores_percent: 50, dc_min_cores_percent: 10 })
    }
    fn restore_core_parking(&self, snapshot: &CoreParkingSnapshot) {
        self.restored.lock().unwrap().push(*snapshot);
    }
    fn raise_power_floor(&self) -> Option<PowerFloorSnapshot> {
        if on(&self.refuse_power_floor) || on(&self.plan_has_power_floor) {
            return None;
        }
        self.power_floors_raised.fetch_add(1, Ordering::SeqCst);
        Some(PowerFloorSnapshot { scheme: crate::launch::power_plan::BALANCED, ac_min_processor_percent: Some(5), ac_usb_suspend: Some(1), dc_usb_suspend: None })
    }
    fn restore_power_floor(&self, snapshot: &PowerFloorSnapshot) {
        self.power_floors_restored.lock().unwrap().push(*snapshot);
    }
    fn process_path(&self, _: i32) -> Option<String> {
        get(&self.path_of_game)
    }
    fn gpu_preference(&self, executable_path: &str) -> Option<String> {
        self.preference(executable_path)
    }
    fn set_gpu_preference(&self, executable_path: &str, preference: Option<&str>) {
        let hook = get(&self.before_set);
        if let Some(hook) = hook {
            hook(preference);
        }
        let mut preferences = self.preferences.lock().unwrap();
        match preference {
            Some(p) => preferences.insert(key(executable_path), p.into()),
            None => preferences.remove(&key(executable_path)),
        };
    }
    fn read_processors(&self) -> Vec<LogicalCpu> {
        get(&self.processors)
    }
    fn place_process(&self, process_id: i32, cpu_set_ids: Option<&[u32]>) -> bool {
        self.place_calls.fetch_add(1, Ordering::SeqCst);
        if on(&self.refuse_placement) || self.refused.lock().unwrap().contains(&process_id) {
            return false;
        }
        self.placed.lock().unwrap().insert(process_id, cpu_set_ids.map(<[u32]>::to_vec));
        true
    }
    fn read_placement(&self, process_id: i32) -> Option<Vec<u32>> {
        if let Some(r) = self.reported.lock().unwrap().get(&process_id) {
            return Some(r.clone());
        }
        Some(self.placed.lock().unwrap().get(&process_id).cloned().flatten().unwrap_or_default())
    }
    fn read_thread_placement(&self, _: i32) -> Vec<ThreadCpuSets> {
        get(&self.threads)
    }
    fn place_thread(&self, _: i32, thread: &ThreadCpuSets, cpu_set_ids: &[u32]) -> bool {
        let mut threads = self.threads.lock().unwrap();
        let Some(at) = threads.iter().position(|t| t.thread_id == thread.thread_id && t.created_at == thread.created_at) else { return false };
        if on(&self.refuse_placement) {
            return false;
        }
        threads[at].cpu_set_ids = cpu_set_ids.to_vec();
        true
    }
    fn count_pinned_threads(&self, _: i32, _: &[i32]) -> i32 {
        get(&self.threads_pinned)
    }
    fn find_processes(&self, _: &[String]) -> Vec<RunningProcess> {
        get(&self.background)
    }
    fn start_time_of(&self, _: i32) -> Option<Stamp> {
        get(&self.start_time)
    }
    fn read_gpu_priority(&self, process_id: i32) -> (GpuPriorityResult, i32) {
        let classes = self.gpu_priority.lock().unwrap();
        let class = classes.get(&process_id).copied().unwrap_or(0);
        let result = if on(&self.refuse_gpu_priority_read) {
            GpuPriorityResult::Refused
        } else if classes.contains_key(&process_id) {
            GpuPriorityResult::Done
        } else {
            GpuPriorityResult::Unavailable
        };
        (result, class)
    }
    fn set_gpu_priority(&self, process_id: i32, priority_class: i32) -> GpuPriorityResult {
        self.gpu_priority_sets.fetch_add(1, Ordering::SeqCst);
        if on(&self.refuse_gpu_priority_set) {
            return GpuPriorityResult::Refused;
        }
        let mut classes = self.gpu_priority.lock().unwrap();
        match classes.get_mut(&process_id) {
            Some(c) => {
                *c = priority_class;
                GpuPriorityResult::Done
            }
            None => GpuPriorityResult::Unavailable,
        }
    }
}

struct Fixture {
    dir: TempDir,
    extras: Arc<FakeExtras>,
    monitor: Arc<FakeProcessMonitor>,
    presence: Arc<GamePresenceService>,
    store: JsonStore,
    settings: Arc<Mutex<AppSettings>>,
}

impl Fixture {
    fn new() -> Self {
        let monitor = Arc::new(FakeProcessMonitor::default());
        set(&monitor.tracked, vec![emulator(5)]);
        Self {
            dir: TempDir::new("extras"),
            extras: Arc::default(),
            presence: Arc::new(GamePresenceService::new(monitor.clone())),
            monitor,
            store: JsonStore::new(),
            settings: Arc::new(Mutex::new(AppSettings { boost_keep_cores_awake: true, boost_gpu_high_performance: true, ..Default::default() })),
        }
    }

    fn ledger(&self) -> PathBuf {
        self.dir.0.join("boost-coreparking.json")
    }
    fn placement_ledger(&self) -> PathBuf {
        self.dir.0.join("boost-placement.json")
    }
    fn gpu_priority_ledger(&self) -> PathBuf {
        self.dir.0.join("boost-gpu-priority.json")
    }
    fn power_floor_ledger(&self) -> PathBuf {
        self.dir.0.join("boost-power-floor.json")
    }
    fn gpu_ledger(&self) -> PathBuf {
        self.dir.0.join("boost-gpu.json")
    }

    fn create_with(&self, stored: Option<Arc<SettingsService>>) -> GameExtrasService {
        let (settings, remember) = (self.settings.clone(), self.settings.clone());
        let service = GameExtrasService::new(
            self.extras.clone(),
            self.monitor.clone(),
            self.presence.clone(),
            Box::new(move || Some(get(&settings))),
            Box::new(move |path| remember.lock().unwrap().boost_game_path = Some(path.into())),
            self.store.clone(),
            self.ledger(),
        );
        match stored {
            Some(stored) => service.with_stored_settings(stored),
            None => service,
        }
    }

    fn create(&self) -> GameExtrasService {
        self.create_with(None)
    }

    fn change(&self, change: impl FnOnce(&mut AppSettings)) {
        change(&mut self.settings.lock().unwrap());
    }

    fn game(&self, running: bool) {
        let state = if running { GameRuntimeState::Running } else { GameRuntimeState::NotRunning };
        self.presence.apply_state(state, crate::json::unix_ticks_now());
    }

    fn placement(&self) {
        self.change(|s| s.boost_core_placement = true);
    }

    fn gpu_priority(&self) {
        self.change(|s| s.boost_gpu_priority_high = true);
    }

    fn calls(&self) -> usize {
        count(&self.extras.place_calls)
    }
}

/// The run died: no dispose, nothing put back.
fn crash(service: GameExtrasService) {
    std::mem::forget(service);
}

#[test]
fn the_emulator_is_placed_only_while_the_game_is_on_screen_and_released() {
    let f = Fixture::new();
    f.placement();
    let service = f.create();
    service.sync();
    assert!(f.extras.placed.lock().unwrap().is_empty());

    f.game(true);
    service.sync();
    service.sync();
    assert_eq!(f.calls(), 1);
    assert_eq!(f.extras.placed_of(5).unwrap().unwrap().len(), 12);
    assert!(service.status().placement_applied);
    assert_eq!(service.status().placement.unwrap().cores, 6);

    f.game(false);
    service.sync();
    assert_eq!(f.extras.placed_of(5), Some(None));
    assert!(!service.status().placement_applied);
}

#[test]
fn a_new_emulator_process_mid_match_is_placed_too() {
    let f = Fixture::new();
    f.placement();
    f.game(true);
    let service = f.create();
    service.sync();

    f.monitor.tracked.lock().unwrap().push(emulator(9));
    service.sync();

    assert!(f.extras.placed_of(9).unwrap().is_some());
    assert_eq!(f.calls(), 2);
}

#[test]
fn processors_with_nothing_to_choose_are_left_alone() {
    let f = Fixture::new();
    f.placement();
    set(
        &f.extras.processors,
        (0..8u8)
            .map(|i| LogicalCpu { id: 256 + i as u32, group: 0, logical_index: i, core: i / 2, last_level_cache: 0, efficiency_class: 0, scheduling_class: 0, reserved: false, l3_bytes: 0 })
            .collect(),
    );
    f.game(true);
    let service = f.create();

    service.sync();

    assert_eq!(f.calls(), 0);
    assert!(!service.status().placement_applied);
    assert!(!service.status().placement.unwrap().narrows());
}

#[test]
fn a_refused_placement_is_not_reported_as_applied() {
    let f = Fixture::new();
    f.placement();
    f.extras.refuse_placement.store(true, Ordering::SeqCst);
    f.game(true);
    let service = f.create();

    service.sync();

    assert!(!service.status().placement_applied);
}

#[test]
fn placement_is_taken_off_when_optima_closes() {
    let f = Fixture::new();
    f.placement();
    f.game(true);
    let service = f.create();
    service.sync();

    service.dispose();

    assert_eq!(f.extras.placed_of(5), Some(None));
}

#[test]
fn a_placement_left_by_a_crashed_run_is_taken_off_the_emulator_at_the_next_start() {
    let f = Fixture::new();
    f.placement();
    f.game(true);
    let crashed = f.create();
    crashed.sync();
    assert!(f.placement_ledger().exists());
    crash(crashed);

    // The emulator is still running, the game is not.
    f.game(false);
    let next = f.create();
    next.restore_leftover();

    assert_eq!(f.extras.placed_of(5), Some(None));
    assert!(!f.placement_ledger().exists());
}

#[test]
fn a_process_that_took_a_placed_emulators_id_is_left_alone() {
    let f = Fixture::new();
    let started = crate::json::unix_ticks_now() - 5 * 60 * 10_000_000;
    set(&f.monitor.tracked, vec![TrackedProcess { started_at: Some(Stamp::from_unix_ticks(started)), ..emulator(5) }]);
    f.placement();
    f.game(true);
    let crashed = f.create();
    crashed.sync();
    crash(crashed);

    set(&f.extras.start_time, Some(Stamp::from_unix_ticks(started + 4 * 60 * 10_000_000)));
    let next = f.create();
    next.restore_leftover();

    assert!(f.extras.placed_of(5).unwrap().is_some());
    assert!(!f.placement_ledger().exists());
}

#[test]
fn placement_is_released_and_its_ledger_goes_when_the_game_leaves() {
    let f = Fixture::new();
    f.placement();
    f.game(true);
    let service = f.create();
    service.sync();

    f.game(false);
    service.sync();

    assert!(!f.placement_ledger().exists());
}

#[test]
fn a_layout_that_cannot_be_placed_says_so_in_game() {
    let f = Fixture::new();
    f.placement();
    let split: Vec<LogicalCpu> = eight_alike_cores().into_iter().enumerate().map(|(i, c)| LogicalCpu { group: (i % 2) as u16, ..c }).collect();
    set(&f.extras.processors, split);
    f.game(true);
    let service = f.create();

    service.sync();

    assert!(service.status().placement_unsupported);
    assert_eq!(f.calls(), 0);
}

#[test]
fn a_placement_something_else_changed_is_put_back() {
    let f = Fixture::new();
    f.placement();
    f.game(true);
    let service = f.create();
    service.sync();

    f.extras.reported.lock().unwrap().insert(5, vec![256, 257]);
    service.sync();

    assert_eq!(service.status().placement_corrections, 1);
    assert_eq!(f.calls(), 2);
    f.extras.reported.lock().unwrap().remove(&5);
    service.sync();
    assert_eq!(service.status().placement_corrections, 1);
}

fn thread(id: i32, created_at: i64, sets: &[u32]) -> ThreadCpuSets {
    ThreadCpuSets { thread_id: id, created_at, cpu_set_ids: sets.to_vec() }
}

#[test]
fn threads_with_cpu_sets_of_their_own_are_counted_as_put_back_and_pinned_ones_reported() {
    let f = Fixture::new();
    f.placement();
    f.extras.threads.lock().unwrap().extend([thread(1, 10, &[256]), thread(2, 20, &[257]), thread(3, 30, &[258])]);
    set(&f.extras.threads_pinned, 2);
    f.game(true);
    let service = f.create();

    service.sync();
    service.sync();

    assert_eq!(service.status().placement_corrections, 3);
    assert_eq!(service.status().placement_pinned_threads, 2);
    assert!(get(&f.extras.threads).iter().all(|t| t.cpu_set_ids.len() == 12));
}

#[test]
fn thread_sets_boost_replaced_come_back_when_the_game_leaves() {
    let f = Fixture::new();
    f.placement();
    f.extras.threads.lock().unwrap().extend([thread(1, 10, &[256, 257]), thread(2, 20, &[300])]);
    f.game(true);
    let service = f.create();
    service.sync();
    // Something else changes one again mid-match; it keeps what it had before Boost.
    f.extras.threads.lock().unwrap()[1].cpu_set_ids = vec![301];
    service.sync();

    f.game(false);
    service.sync();

    let threads = get(&f.extras.threads);
    assert_eq!(threads[0].cpu_set_ids, [256, 257]);
    assert_eq!(threads[1].cpu_set_ids, [300]);
}

#[test]
fn thread_sets_boost_replaced_come_back_after_a_crash() {
    let f = Fixture::new();
    f.placement();
    f.extras.threads.lock().unwrap().push(thread(1, 10, &[256, 257]));
    f.game(true);
    let crashed = f.create();
    crashed.sync();
    crash(crashed);

    f.game(false);
    let next = f.create();
    next.restore_leftover();

    assert_eq!(get(&f.extras.threads)[0].cpu_set_ids, [256, 257]);
    assert_eq!(f.extras.placed_of(5), Some(None));
}

#[test]
fn cpu_sets_a_process_had_before_are_put_back() {
    let f = Fixture::new();
    f.placement();
    f.extras.placed.lock().unwrap().insert(5, Some(vec![300, 301]));
    f.game(true);
    let service = f.create();
    service.sync();
    assert_eq!(f.extras.placed_of(5).unwrap().unwrap().len(), 12);

    f.game(false);
    service.sync();

    assert_eq!(f.extras.placed_of(5), Some(Some(vec![300, 301])));
}

#[test]
fn cpu_sets_someone_else_changed_since_are_left_as_they_are() {
    let f = Fixture::new();
    f.placement();
    f.game(true);
    let service = f.create();
    service.sync();
    let calls = f.calls();

    f.extras.reported.lock().unwrap().insert(5, vec![300]);
    f.game(false);
    service.sync();

    assert_eq!(f.calls(), calls);
    assert!(!f.placement_ledger().exists());
}

#[test]
fn a_release_that_fails_keeps_its_ledger_and_is_tried_again() {
    let f = Fixture::new();
    f.placement();
    f.game(true);
    let service = f.create();
    service.sync();

    f.extras.refuse_placement.store(true, Ordering::SeqCst);
    f.game(false);
    service.sync();
    assert!(f.extras.placed_of(5).unwrap().is_some());
    assert!(f.placement_ledger().exists());
    assert!(!service.status().placement_applied);

    f.extras.refuse_placement.store(false, Ordering::SeqCst);
    service.sync();
    assert_eq!(f.extras.placed_of(5), Some(None));
    assert!(!f.placement_ledger().exists());
}

fn chrome_held_back(f: &Fixture) {
    f.change(|s| {
        s.boost_core_placement = true;
        s.boost_demote_background_enabled = true;
        s.boost_demote_process_names = vec!["chrome".into()];
    });
    f.extras.background.lock().unwrap().push(RunningProcess { process_id: 40, started_at: Some(Stamp::from_unix_ticks(0)) });
}

#[test]
fn a_process_that_could_not_be_placed_is_not_touched_by_a_crash_restore() {
    let f = Fixture::new();
    chrome_held_back(&f);
    f.extras.refused.lock().unwrap().insert(40);
    f.game(true);
    let crashed = f.create();
    crashed.sync();
    crash(crashed);

    // Its own sets, from elsewhere.
    f.extras.refused.lock().unwrap().clear();
    f.extras.placed.lock().unwrap().insert(40, Some(vec![7]));
    f.game(false);
    let next = f.create();
    next.restore_leftover();

    assert_eq!(f.extras.placed_of(40), Some(Some(vec![7])));
    assert_eq!(f.extras.placed_of(5), Some(None));
}

#[test]
fn a_program_taken_off_the_list_mid_match_gets_its_cores_back() {
    let f = Fixture::new();
    chrome_held_back(&f);
    f.game(true);
    let service = f.create();
    service.sync();
    assert!(f.extras.placed_of(40).unwrap().is_some());

    f.change(|s| s.boost_demote_process_names.clear());
    service.sync();

    assert_eq!(f.extras.placed_of(40), Some(None));
    assert_eq!(service.status().programs_on_spare_cores, 0);
    assert!(service.status().placement_applied);
}

#[test]
fn held_back_programs_are_left_alone_while_their_card_is_off() {
    let f = Fixture::new();
    chrome_held_back(&f);
    f.change(|s| s.boost_demote_background_enabled = false);
    f.game(true);
    let service = f.create();

    service.sync();

    assert_eq!(f.extras.placed_of(40), None);
    assert!(f.extras.placed_of(5).unwrap().is_some());
}

#[test]
fn held_back_programs_go_to_the_cores_the_game_does_not_use_and_come_back() {
    let f = Fixture::new();
    chrome_held_back(&f);
    f.game(true);
    let service = f.create();

    service.sync();

    let game = f.extras.placed_of(5).unwrap().unwrap();
    let spare = f.extras.placed_of(40).unwrap().unwrap();
    assert!(!game.iter().any(|g| spare.contains(g)));
    assert_eq!(game.len() + spare.len(), 16);
    assert_eq!(service.status().programs_on_spare_cores, 1);
    assert!(service.status().placement_applied);

    f.game(false);
    service.sync();
    assert_eq!(f.extras.placed_of(40), Some(None));
}

#[test]
fn the_emulators_gpu_priority_is_high_only_while_the_game_is_on_screen_and_put_back() {
    let f = Fixture::new();
    f.gpu_priority();
    let service = f.create();
    service.sync();
    assert_eq!(f.extras.gpu(5), 2);

    f.game(true);
    service.sync();
    service.sync();
    assert_eq!(f.extras.gpu(5), 4);
    assert_eq!(count(&f.extras.gpu_priority_sets), 1);
    assert_eq!(service.status().gpu_priority_raised, 1);
    assert!(f.gpu_priority_ledger().exists());

    f.game(false);
    service.sync();
    assert_eq!(f.extras.gpu(5), 2);
    assert_eq!(service.status().gpu_priority_raised, 0);
    assert!(!f.gpu_priority_ledger().exists());
}

#[test]
fn the_gpu_priority_the_emulator_had_before_comes_back_when_optima_closes() {
    let f = Fixture::new();
    f.extras.gpu_priority.lock().unwrap().insert(5, 1);
    f.gpu_priority();
    f.game(true);
    let service = f.create();
    service.sync();

    service.dispose();

    assert_eq!(f.extras.gpu(5), 1);
    assert!(!f.gpu_priority_ledger().exists());
}

#[test]
fn the_gpu_priority_comes_back_when_the_switch_goes_off_mid_match() {
    let f = Fixture::new();
    f.gpu_priority();
    f.game(true);
    let service = f.create();
    service.sync();

    f.change(|s| s.boost_gpu_priority_high = false);
    service.sync();

    assert_eq!(f.extras.gpu(5), 2);
    assert!(!service.status().gpu_priority_enabled);
}

#[test]
fn a_gpu_priority_left_by_a_crashed_run_is_put_back_at_the_next_start() {
    let f = Fixture::new();
    f.gpu_priority();
    f.game(true);
    let crashed = f.create();
    crashed.sync();
    crash(crashed);

    // The emulator is still running.
    f.game(false);
    let next = f.create();
    next.restore_leftover();

    assert_eq!(f.extras.gpu(5), 2);
    assert!(!f.gpu_priority_ledger().exists());
}

#[test]
fn a_process_that_took_a_raised_emulators_id_keeps_its_gpu_priority() {
    let f = Fixture::new();
    let started = crate::json::unix_ticks_now() - 5 * 60 * 10_000_000;
    set(&f.monitor.tracked, vec![TrackedProcess { started_at: Some(Stamp::from_unix_ticks(started)), ..emulator(5) }]);
    f.gpu_priority();
    f.game(true);
    let crashed = f.create();
    crashed.sync();
    crash(crashed);

    set(&f.extras.start_time, Some(Stamp::from_unix_ticks(started + 4 * 60 * 10_000_000)));
    let next = f.create();
    next.restore_leftover();

    assert_eq!(f.extras.gpu(5), 4);
    assert!(!f.gpu_priority_ledger().exists());
}

#[test]
fn an_emulator_already_at_high_gpu_priority_or_above_is_left_alone() {
    for already in [4, 5] {
        let f = Fixture::new();
        f.extras.gpu_priority.lock().unwrap().insert(5, already);
        f.gpu_priority();
        f.game(true);
        let service = f.create();
        service.sync();
        assert!(service.status().gpu_priority_already_high);

        f.game(false);
        service.sync();

        assert_eq!(count(&f.extras.gpu_priority_sets), 0);
        assert_eq!(f.extras.gpu(5), already);
    }
}

#[test]
fn a_gpu_priority_read_windows_refuses_is_reported_and_nothing_is_changed() {
    let f = Fixture::new();
    f.extras.refuse_gpu_priority_read.store(true, Ordering::SeqCst);
    f.gpu_priority();
    f.game(true);
    let service = f.create();

    service.sync();

    assert!(service.status().gpu_priority_refused);
    assert_eq!(count(&f.extras.gpu_priority_sets), 0);
    assert!(!f.gpu_priority_ledger().exists());
}

#[test]
fn a_gpu_priority_change_windows_refuses_is_reported_and_not_asked_again_this_match() {
    let f = Fixture::new();
    f.extras.refuse_gpu_priority_set.store(true, Ordering::SeqCst);
    f.gpu_priority();
    f.game(true);
    let service = f.create();

    service.sync();
    service.sync();

    assert!(service.status().gpu_priority_refused);
    assert_eq!(service.status().gpu_priority_raised, 0);
    assert_eq!(count(&f.extras.gpu_priority_sets), 1);
    assert_eq!(f.extras.gpu(5), 2);
    assert!(!f.gpu_priority_ledger().exists());

    f.game(false);
    service.sync();
    assert!(!service.status().gpu_priority_refused);
}

#[test]
fn a_gpu_priority_something_lowered_is_raised_again_and_one_changed_after_is_left_at_the_end() {
    let f = Fixture::new();
    f.gpu_priority();
    f.game(true);
    let service = f.create();
    service.sync();

    f.extras.gpu_priority.lock().unwrap().insert(5, 2);
    service.sync();
    assert_eq!(f.extras.gpu(5), 4);

    // Changed by someone else after the match: that change stays.
    f.change(|s| s.boost_gpu_priority_high = false);
    f.extras.gpu_priority.lock().unwrap().insert(5, 3);
    service.sync();
    assert_eq!(f.extras.gpu(5), 3);
    assert!(!f.gpu_priority_ledger().exists());
}

#[test]
fn a_gpu_priority_something_raised_above_high_mid_match_is_kept_and_stays_at_the_end() {
    let f = Fixture::new();
    f.gpu_priority();
    f.game(true);
    let service = f.create();
    service.sync();

    f.extras.gpu_priority.lock().unwrap().insert(5, 5);
    service.sync();
    assert_eq!(f.extras.gpu(5), 5);
    assert_eq!(count(&f.extras.gpu_priority_sets), 1);

    f.game(false);
    service.sync();
    assert_eq!(f.extras.gpu(5), 5);
    assert!(!f.gpu_priority_ledger().exists());
}

#[test]
fn a_raise_again_windows_refuses_is_reported_and_not_asked_again_this_match() {
    let f = Fixture::new();
    f.gpu_priority();
    f.game(true);
    let service = f.create();
    service.sync();

    f.extras.gpu_priority.lock().unwrap().insert(5, 2);
    f.extras.refuse_gpu_priority_set.store(true, Ordering::SeqCst);
    service.sync();
    service.sync();

    assert_eq!(count(&f.extras.gpu_priority_sets), 2);
    assert!(service.status().gpu_priority_refused);
    assert_eq!(service.status().gpu_priority_raised, 0);
}

#[test]
fn an_emulator_that_has_not_used_the_graphics_card_yet_is_raised_once_it_has() {
    let f = Fixture::new();
    f.extras.gpu_priority.lock().unwrap().remove(&5);
    f.gpu_priority();
    f.game(true);
    let service = f.create();
    service.sync();
    assert_eq!(service.status().gpu_priority_raised, 0);
    assert!(!service.status().gpu_priority_refused);

    f.extras.gpu_priority.lock().unwrap().insert(5, 2);
    service.sync();

    assert_eq!(f.extras.gpu(5), 4);
}

#[test]
fn the_gpu_priority_switch_is_off_while_boost_is_off() {
    assert!(!AppSettings { boost_gpu_priority_high: true, ..Default::default() }.boost_effective().boost_gpu_priority_high);
    assert!(AppSettings { boost_enabled: true, boost_gpu_priority_high: true, ..Default::default() }.boost_effective().boost_gpu_priority_high);
}

#[test]
fn cores_are_kept_awake_only_while_the_game_is_on_screen_and_put_back() {
    let f = Fixture::new();
    let service = f.create();
    service.sync();
    assert_eq!(count(&f.extras.raised), 0);

    f.game(true);
    service.sync();
    service.sync();
    assert_eq!(count(&f.extras.raised), 1);
    assert!(service.status().cores_held);
    assert!(f.ledger().exists());

    f.game(false);
    service.sync();
    let restored = get(&f.extras.restored);
    assert_eq!(restored.len(), 1);
    assert_eq!((restored[0].ac_min_cores_percent, restored[0].dc_min_cores_percent), (50, 10));
    assert!(!f.ledger().exists());
}

#[test]
fn a_plan_that_already_keeps_every_core_awake_is_left_alone() {
    let f = Fixture::new();
    f.extras.plan_already_awake.store(true, Ordering::SeqCst);
    f.game(true);
    let service = f.create();

    service.sync();

    assert!(!service.status().cores_held);
    assert!(service.status().cores_already_awake);
    assert!(!f.ledger().exists());
}

#[test]
fn a_ledger_from_a_crashed_run_is_put_back_on_the_next_start() {
    let f = Fixture::new();
    let left = CoreParkingSnapshot { scheme: Guid(42), ac_min_cores_percent: 25, dc_min_cores_percent: 5 };
    f.store.save(&f.ledger(), &left).unwrap();
    let service = f.create();

    service.restore_leftover();

    assert_eq!(get(&f.extras.restored), [left]);
    assert!(!f.ledger().exists());
}

#[test]
fn the_power_floor_is_held_only_while_the_game_is_on_screen_and_put_back() {
    let f = Fixture::new();
    f.change(|s| s.boost_power_floor = true);
    let service = f.create();
    service.sync();
    assert_eq!(count(&f.extras.power_floors_raised), 0);

    f.game(true);
    service.sync();
    service.sync();
    assert_eq!(count(&f.extras.power_floors_raised), 1);
    assert!(service.status().power_floor_held);
    assert!(f.power_floor_ledger().exists());

    f.game(false);
    service.sync();
    let restored = get(&f.extras.power_floors_restored);
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].ac_min_processor_percent, Some(5));
    assert_eq!(restored[0].dc_usb_suspend, None);
    assert!(!service.status().power_floor_held);
    assert!(!f.power_floor_ledger().exists());
}

#[test]
fn the_power_floor_switched_off_mid_match_is_put_back() {
    let f = Fixture::new();
    f.change(|s| s.boost_power_floor = true);
    f.game(true);
    let service = f.create();
    service.sync();

    f.change(|s| s.boost_power_floor = false);
    service.sync();

    assert_eq!(f.extras.power_floors_restored.lock().unwrap().len(), 1);
    assert!(!service.status().power_floor_enabled);
    assert!(!f.power_floor_ledger().exists());
}

#[test]
fn a_plan_that_already_has_the_power_floor_is_left_alone() {
    let f = Fixture::new();
    f.change(|s| s.boost_power_floor = true);
    f.extras.plan_has_power_floor.store(true, Ordering::SeqCst);
    f.game(true);
    let service = f.create();

    service.sync();

    assert!(!service.status().power_floor_held);
    assert!(service.status().power_floor_already_set);
    assert!(!f.power_floor_ledger().exists());
}

#[test]
fn a_power_floor_windows_refuses_does_not_stop_the_other_extras() {
    let f = Fixture::new();
    f.change(|s| s.boost_power_floor = true);
    f.extras.refuse_power_floor.store(true, Ordering::SeqCst);
    f.game(true);
    let service = f.create();

    service.sync();

    assert!(!service.status().power_floor_held);
    assert!(f.extras.is_high(GAME));
    assert!(service.status().cores_held);
}

#[test]
fn core_parking_windows_refuses_does_not_stop_the_power_floor() {
    let f = Fixture::new();
    f.change(|s| s.boost_power_floor = true);
    f.extras.refuse_core_parking.store(true, Ordering::SeqCst);
    f.game(true);
    let service = f.create();

    service.sync();

    assert!(!service.status().cores_held);
    assert!(service.status().power_floor_held);
    assert!(f.extras.is_high(GAME));
}

#[test]
fn the_power_floor_is_put_back_when_optima_closes() {
    let f = Fixture::new();
    f.change(|s| s.boost_power_floor = true);
    f.game(true);
    let service = f.create();
    service.sync();

    service.dispose();

    assert_eq!(f.extras.power_floors_restored.lock().unwrap().len(), 1);
    assert!(!f.power_floor_ledger().exists());
}

#[test]
fn a_power_floor_ledger_from_a_crashed_run_is_put_back_on_the_next_start() {
    let f = Fixture::new();
    let left = PowerFloorSnapshot { scheme: Guid(42), ac_min_processor_percent: Some(5), ac_usb_suspend: None, dc_usb_suspend: Some(1) };
    f.store.save(&f.power_floor_ledger(), &left).unwrap();
    let service = f.create();

    service.restore_leftover();

    assert_eq!(get(&f.extras.power_floors_restored), [left]);
    assert!(!f.power_floor_ledger().exists());
}

#[test]
fn the_power_floor_changes_only_the_values_the_plan_lacks() {
    let scheme = Guid(9);
    for (min_ac, usb_ac, usb_dc, want) in [
        (100, 0, 0, None),
        (5, 0, 0, Some((Some(5), None, None))),
        (100, 1, 0, Some((None, Some(1), None))),
        (100, 0, 1, Some((None, None, Some(1)))),
        (99, 1, 1, Some((Some(99), Some(1), Some(1)))),
    ] {
        let snapshot = PowerFloorSnapshot::of(scheme, min_ac, usb_ac, usb_dc);
        let want = want.map(|(a, b, c)| PowerFloorSnapshot { scheme, ac_min_processor_percent: a, ac_usb_suspend: b, dc_usb_suspend: c });
        assert_eq!(snapshot, want);
    }
}

#[test]
fn the_graphics_preference_is_set_once_the_game_is_seen_and_removed_when_switched_off() {
    let f = Fixture::new();
    let service = f.create();
    service.sync();
    assert!(!f.extras.any_high()); // the game's path is not known yet

    f.game(true);
    service.sync();
    assert!(f.extras.is_high(GAME));
    assert_eq!(get(&f.settings).boost_game_path.as_deref(), Some(GAME));

    // Off, with the game closed: the remembered path is what lets it be removed.
    f.game(false);
    f.change(|s| s.boost_gpu_high_performance = false);
    service.sync();
    assert!(!f.extras.any_high());
}

#[test]
fn a_preference_the_player_set_in_windows_is_left_alone_while_the_switch_stays_off() {
    let f = Fixture::new();
    f.change(|s| {
        s.boost_gpu_high_performance = false;
        s.boost_game_path = Some(GAME.into());
    });
    f.extras.set_gpu_preference(GAME, Some("2"));
    let service = f.create();

    service.sync();
    service.sync();

    assert!(f.extras.is_high(GAME));
}

#[test]
fn a_preference_the_player_set_in_windows_is_left_alone_when_the_switch_goes_on_and_off() {
    let f = Fixture::new();
    f.change(|s| {
        s.boost_gpu_high_performance = false;
        s.boost_game_path = Some(GAME.into());
    });
    f.extras.set_gpu_preference(GAME, Some("2"));
    let service = f.create();

    // Already high performance, so Boost writes nothing and keeps no ledger of it.
    f.change(|s| s.boost_gpu_high_performance = true);
    service.sync();
    f.change(|s| s.boost_gpu_high_performance = false);
    service.sync();

    assert!(f.extras.is_high(GAME));
}

#[test]
fn a_preference_the_player_set_in_windows_is_reported_as_already_set_and_one_boost_wrote_is_not() {
    let f = Fixture::new();
    f.change(|s| s.boost_game_path = Some(GAME.into()));
    f.extras.set_gpu_preference(GAME, Some("2"));
    {
        let service = f.create();
        service.sync();
        assert!(service.status().gpu_applied);
        assert!(service.status().gpu_already_set);
    }

    f.extras.preferences.lock().unwrap().clear();
    let written = f.create();
    written.sync();
    written.sync();
    assert!(written.status().gpu_applied);
    assert!(!written.status().gpu_already_set);
}

#[test]
fn a_preference_boost_wrote_is_taken_away_at_the_next_start_which_begins_with_boost_off() {
    let f = Fixture::new();
    // Run 1 ends with Boost on and without its own clean-up (killed, or a crash).
    let paths = AppPaths::new(&f.dir.0);
    paths.ensure_created().unwrap();
    let run1 = SettingsService::new(&paths, &f.store);
    run1.update(|s| AppSettings { boost_enabled: true, boost_gpu_high_performance: true, ..s }).unwrap();
    set(&f.settings, run1.current().unwrap().boost_effective());
    f.game(true);
    let first = f.create();
    first.sync();
    crash(first);
    assert!(f.extras.is_high(GAME));

    // Run 2 reads the tick back but not the switch, so the feature reads off: what Boost wrote goes.
    f.game(false);
    let reloaded = SettingsService::new(&paths, &f.store).get().unwrap();
    assert!(!reloaded.boost_enabled);
    assert!(reloaded.boost_gpu_high_performance);
    set(&f.settings, reloaded.boost_effective());
    let service = f.create();
    service.sync();

    assert!(!f.extras.is_high(GAME));
    assert!(!service.status().gpu_applied);
    assert!(!f.gpu_ledger().exists());
}

fn older_release_config(f: &Fixture, boost_on: bool) -> AppPaths {
    let paths = AppPaths::new(&f.dir.0);
    paths.ensure_created().unwrap();
    let game = serde_json::to_string(GAME).unwrap();
    std::fs::write(&paths.config_file, format!("{{\"boostEnabled\":{boost_on},\"boostGpuHighPerformance\":true,\"boostGamePath\":{game}}}")).unwrap();
    f.extras.set_gpu_preference(GAME, Some("2"));
    paths
}

#[test]
fn a_preference_left_by_an_older_release_without_a_ledger_is_taken_away_once() {
    let f = Fixture::new();
    // As 0.8.1 left it: Boost saved on, the graphics switch ticked, the game seen, and no ledger.
    let paths = older_release_config(&f, true);
    // Something in this build saves the settings before the look; the old switch survives it.
    SettingsService::new(&paths, &f.store).update(|s| AppSettings { theme: "Light".into(), ..s }).unwrap();
    let stored = Arc::new(SettingsService::new(&paths, &f.store));
    set(&f.settings, stored.get().unwrap().boost_effective());
    let service = f.create_with(Some(stored.clone()));

    service.adopt_older_release_preference();
    service.sync();
    service.dispose();

    assert!(!f.extras.is_high(GAME));
    assert!(stored.current().unwrap().boost_gpu_leftover_checked);
    assert!(!std::fs::read_to_string(&paths.config_file).unwrap().to_lowercase().contains("boostenabled"));

    // Only once: a preference the player sets in Windows afterwards is theirs.
    f.extras.set_gpu_preference(GAME, Some("2"));
    let next = f.create_with(Some(Arc::new(SettingsService::new(&paths, &f.store))));
    next.adopt_older_release_preference();
    next.sync();
    next.dispose();

    assert!(f.extras.is_high(GAME));
}

#[test]
fn an_older_release_closed_with_boost_off_leaves_the_high_performance_the_player_set_in_windows() {
    let f = Fixture::new();
    // 0.8.x removed its own preference when Boost went off, and never touched the player's.
    let paths = older_release_config(&f, false);
    let stored = Arc::new(SettingsService::new(&paths, &f.store));
    set(&f.settings, stored.get().unwrap().boost_effective());
    let service = f.create_with(Some(stored.clone()));

    service.adopt_older_release_preference();
    service.restore_leftover();
    service.sync();
    service.dispose();

    assert_eq!(f.extras.preference(GAME).as_deref(), Some("2"));
    assert!(stored.current().unwrap().boost_gpu_leftover_checked);
}

#[test]
fn a_preference_written_for_an_earlier_game_path_is_taken_away_when_the_game_moves() {
    let f = Fixture::new();
    const OLD: &str = r"C:\Old\Emulator\HD-Player.exe";
    f.change(|s| s.boost_game_path = Some(OLD.into()));
    let service = f.create();
    service.sync();
    assert!(f.extras.is_high(OLD));

    // The game is seen at its new path: the preference follows it.
    f.game(true);
    service.sync();
    assert!(f.extras.is_high(GAME));
    assert!(!f.extras.is_high(OLD));

    f.change(|s| s.boost_gpu_high_performance = false);
    service.sync();
    service.dispose();
    assert!(!f.extras.any_high());
}

#[test]
fn closing_optima_takes_away_the_preference_boost_wrote_but_not_the_players_own() {
    let f = Fixture::new();
    let service = f.create();
    f.game(true);
    service.sync();
    const PLAYERS_OWN: &str = r"C:\Games\other.exe";
    f.extras.set_gpu_preference(PLAYERS_OWN, Some("2"));

    service.dispose();

    assert!(!f.extras.is_high(GAME));
    assert!(f.extras.is_high(PLAYERS_OWN));
}

#[test]
fn a_power_saving_choice_the_player_made_in_windows_comes_back_when_boost_goes_off() {
    let f = Fixture::new();
    f.extras.set_gpu_preference(GAME, Some("1"));
    let service = f.create();

    f.game(true);
    service.sync();
    assert!(f.extras.is_high(GAME));

    f.change(|s| s.boost_gpu_high_performance = false);
    service.sync();
    assert_eq!(f.extras.preference(GAME).as_deref(), Some("1"));

    // And the same when Optima closes with Boost still on.
    f.change(|s| s.boost_gpu_high_performance = true);
    service.sync();
    assert!(f.extras.is_high(GAME));
    service.dispose();
    assert_eq!(f.extras.preference(GAME).as_deref(), Some("1"));
}

#[test]
fn closing_optima_while_a_sync_writes_the_preference_still_puts_back_the_players_choice() {
    let f = Fixture::new();
    f.extras.set_gpu_preference(GAME, Some("1"));
    let service = f.create();
    f.game(true);
    let writing = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
    let (w, r) = (writing.clone(), release.clone());
    set(
        &f.extras.before_set,
        Some(Arc::new(move |preference: Option<&str>| {
            if preference == Some("2") {
                w.store(true, Ordering::SeqCst);
                let end = std::time::Instant::now() + Duration::from_secs(10);
                while !r.load(Ordering::SeqCst) && std::time::Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }) as BeforeSet),
    );

    // The sync has saved the ledger and is about to write high performance when Optima closes.
    std::thread::scope(|s| {
        let sync = s.spawn(|| service.sync());
        wait_for(|| writing.load(Ordering::SeqCst));
        let exit = s.spawn(|| service.dispose());
        std::thread::sleep(Duration::from_millis(300));
        release.store(true, Ordering::SeqCst);
        sync.join().unwrap();
        exit.join().unwrap();
    });

    assert_eq!(f.extras.preference(GAME).as_deref(), Some("1"));
    assert!(!f.gpu_ledger().exists());
}

#[test]
fn a_choice_the_player_made_in_windows_while_boost_was_on_is_left_as_they_made_it() {
    let f = Fixture::new();
    let service = f.create();
    f.game(true);
    service.sync();

    f.extras.set_gpu_preference(GAME, Some("0"));
    service.dispose();

    assert_eq!(f.extras.preference(GAME).as_deref(), Some("0"));
}
