//! Hand-written fakes for the launch and Boost tests (tests/Optima.Tests/Launch/Fakes.cs). Every
//! knob is behind a lock or an atomic, so a test can turn it while a session runs on a thread.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::abstractions::*;
use crate::error::{Cancel, Error, Guid, Result, UserFriendlyError};
use crate::ipc::{IpcEvent, IpcRequest, IpcResponse};
use crate::json::Stamp;
use crate::models::*;
use crate::stats::{CopsProfileDelta, CopsSeasonStats};

pub fn get<T: Clone>(m: &Mutex<T>) -> T {
    m.lock().unwrap().clone()
}

pub fn set<T>(m: &Mutex<T>, value: T) {
    *m.lock().unwrap() = value;
}

pub fn count(a: &AtomicUsize) -> usize {
    a.load(Ordering::SeqCst)
}

/// Run by a fake at a moment the test wants to look at.
pub type Hook = Mutex<Option<Box<dyn Fn() + Send + Sync>>>;

fn run(hook: &Hook) {
    if let Some(h) = hook.lock().unwrap().as_ref() {
        h();
    }
}

/// An error a fake returns, kept so it can be returned more than once.
#[derive(Debug, Clone)]
pub enum Fault {
    Optima(UserFriendlyError),
    Other(String),
    Io(String),
}

impl Fault {
    pub fn error(&self) -> Error {
        match self {
            Fault::Optima(e) => Error::optima(e.clone()),
            Fault::Other(m) => Error::other(m.clone()),
            Fault::Io(m) => Error::Io(std::io::Error::other(m.clone())),
        }
    }
}

/// `OptimaException.From(code, title, explanation)`.
pub fn optima(code: &str, title: &str, explanation: &str) -> Fault {
    Fault::Optima(UserFriendlyError::new(code, title, explanation, &[]))
}

fn fail_with(fault: &Mutex<Option<Fault>>) -> Result<()> {
    match &*fault.lock().unwrap() {
        Some(f) => Err(f.error()),
        None => Ok(()),
    }
}

pub fn emulator(pid: i32) -> TrackedProcess {
    TrackedProcess { process_id: pid, name: "crosvm".into(), main_window_title: String::new(), kind: TrackedProcessKind::Emulator, started_at: None }
}

pub struct FakeDetector {
    pub platform: Mutex<Option<GooglePlayGamesInstallation>>,
    pub game: Mutex<Option<InstalledGame>>,
}

impl Default for FakeDetector {
    fn default() -> Self {
        Self {
            platform: Mutex::new(Some(GooglePlayGamesInstallation { install_directory: r"C:\GPG".into(), ..Default::default() })),
            game: Mutex::new(Some(InstalledGame {
                package_id: "com.criticalforceentertainment.criticalops".into(),
                launch_uri: "googleplaygames://launch/?id=com.criticalforceentertainment.criticalops".into(),
                ..Default::default()
            })),
        }
    }
}

impl GameDetector for FakeDetector {
    fn detect_platform(&self) -> Result<Option<GooglePlayGamesInstallation>> {
        Ok(get(&self.platform))
    }
    fn detect_installed_games(&self) -> Result<Vec<InstalledGame>> {
        Ok(get(&self.game).into_iter().collect())
    }
    fn detect_target_game(&self) -> Result<Option<InstalledGame>> {
        Ok(get(&self.game))
    }
}

pub struct FakeLauncher {
    pub can_launch: AtomicBool,
    pub launch_succeeds: AtomicBool,
    pub launch_calls: AtomicUsize,
}

impl Default for FakeLauncher {
    fn default() -> Self {
        Self { can_launch: true.into(), launch_succeeds: true.into(), launch_calls: 0.into() }
    }
}

impl GameLauncher for FakeLauncher {
    fn name(&self) -> &str {
        "Fake"
    }
    fn order(&self) -> i32 {
        10
    }
    fn can_launch(&self, _: &InstalledGame) -> Result<bool> {
        Ok(self.can_launch.load(Ordering::SeqCst))
    }
    fn launch(&self, _: &InstalledGame) -> Result<bool> {
        self.launch_calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.launch_succeeds.load(Ordering::SeqCst))
    }
}

pub struct FakeDisplayService {
    pub log: Mutex<Vec<String>>,
    pub restored_topology: Mutex<Option<String>>,
    /// Returned by the next topology restores, one per call, before they start working again.
    pub restore_topology_errors: Mutex<VecDeque<Fault>>,
    /// What the next attach reports; true, as on a PC where the display came up on its own.
    pub attach_result: AtomicBool,
}

impl Default for FakeDisplayService {
    fn default() -> Self {
        Self { log: Mutex::default(), restored_topology: Mutex::default(), restore_topology_errors: Mutex::default(), attach_result: true.into() }
    }
}

impl FakeDisplayService {
    fn note(&self, entry: String) {
        self.log.lock().unwrap().push(entry);
    }
}

impl DisplayService for FakeDisplayService {
    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        Ok(Vec::new())
    }
    fn supported_modes(&self, _: &str) -> Result<Vec<DisplayMode>> {
        Ok(Vec::new())
    }
    fn apply_mode(&self, device_name: &str, mode: DisplayMode) -> Result<()> {
        self.note(format!("apply:{device_name}:{mode}"));
        Ok(())
    }
    fn saved_mode(&self, _: &str) -> Result<Option<DisplayMode>> {
        Ok(None)
    }
    fn make_primary(&self, device_name: &str) -> Result<()> {
        self.note(format!("primary:{device_name}"));
        Ok(())
    }
    fn attach_to_desktop(&self, adapter: &str) -> Result<bool> {
        self.note(format!("attach:{adapter}"));
        Ok(self.attach_result.load(Ordering::SeqCst))
    }
    fn capture_topology(&self) -> Result<String> {
        self.note("capture".into());
        Ok("v1:topology".into())
    }
    fn restore_topology(&self, topology: &str) -> Result<()> {
        self.note("restoreTopology".into());
        if let Some(e) = self.restore_topology_errors.lock().unwrap().pop_front() {
            return Err(e.error());
        }
        set(&self.restored_topology, Some(topology.into()));
        Ok(())
    }
}

pub struct FakePowerService {
    pub active: Mutex<Guid>,
    pub restored: Mutex<Option<Guid>>,
    pub log: Mutex<Vec<String>>,
    /// Returned by the apply instead of switching the plan, as a PC without that plan does.
    pub apply_error: Mutex<Option<Fault>>,
    /// What the PC lists; Balanced alone unless a test says otherwise.
    pub listed: Mutex<Vec<PowerScheme>>,
}

impl Default for FakePowerService {
    fn default() -> Self {
        Self {
            active: Mutex::new(Guid::parse("11111111-1111-1111-1111-111111111111").unwrap()),
            restored: Mutex::default(),
            log: Mutex::default(),
            apply_error: Mutex::default(),
            listed: Mutex::new(vec![PowerScheme { id: crate::launch::power_plan::BALANCED, name: "Balanced".into() }]),
        }
    }
}

impl FakePowerService {
    pub fn restores(&self) -> usize {
        self.log.lock().unwrap().iter().filter(|e| *e == "restore").count()
    }
}

impl PowerProfileService for FakePowerService {
    fn active_scheme(&self) -> Result<Guid> {
        Ok(get(&self.active))
    }
    fn scheme_name(&self, _: Guid) -> Result<String> {
        Ok("Fake Plan".into())
    }
    fn list_schemes(&self) -> Result<Vec<PowerScheme>> {
        Ok(get(&self.listed))
    }
    fn apply(&self, kind: PowerPlanKind) -> Result<Guid> {
        self.log.lock().unwrap().push(format!("apply:{}", kind.name()));
        fail_with(&self.apply_error)?;
        let previous = get(&self.active);
        set(&self.active, Guid::parse("22222222-2222-2222-2222-222222222222").unwrap());
        Ok(previous)
    }
    fn restore(&self, previous_scheme: Guid) -> Result<()> {
        self.log.lock().unwrap().push("restore".into());
        set(&self.restored, Some(previous_scheme));
        set(&self.active, previous_scheme);
        Ok(())
    }
}

pub struct FakeProcessMonitor {
    pub game_start_pid: Mutex<Option<i32>>,
    pub exit_after: Mutex<Duration>,
    /// Ends the wait before `exit_after` elapses, so a test does not have to wait it out.
    pub exit_now: AtomicBool,
    pub tracked: Mutex<Vec<TrackedProcess>>,
    /// What a sweep of the process list and the window list finds.
    pub game_state: Mutex<GameRuntimeState>,
    pub game_state_reads: AtomicUsize,
    /// Keeps the wait for the game to start going until the session is cancelled, as a game that is still loading does.
    pub game_still_loading: AtomicBool,
    /// How many waits for the game to start have returned.
    pub game_start_waits: AtomicUsize,
    /// Returned by the wait for the game to exit, as a monitor that breaks mid-session does.
    pub exit_error: Mutex<Option<Fault>>,
}

impl Default for FakeProcessMonitor {
    fn default() -> Self {
        Self {
            game_start_pid: Mutex::new(Some(4242)),
            exit_after: Mutex::new(Duration::ZERO),
            exit_now: false.into(),
            tracked: Mutex::default(),
            game_state: Mutex::new(GameRuntimeState::NotRunning),
            game_state_reads: 0.into(),
            game_still_loading: false.into(),
            game_start_waits: 0.into(),
            exit_error: Mutex::default(),
        }
    }
}

impl FakeProcessMonitor {
    pub fn end_game_now(&self) {
        self.exit_now.store(true, Ordering::SeqCst);
    }
}

impl ProcessMonitor for FakeProcessMonitor {
    fn tracked_processes(&self) -> Result<Vec<TrackedProcess>> {
        Ok(get(&self.tracked))
    }
    fn game_state(&self) -> Result<GameRuntimeState> {
        self.game_state_reads.fetch_add(1, Ordering::SeqCst);
        Ok(get(&self.game_state))
    }
    fn wait_for_game_start(&self, _timeout: Duration, cancel: &Cancel) -> Result<Option<i32>> {
        if self.game_still_loading.load(Ordering::SeqCst) {
            cancel.sleep(Duration::from_secs(3600));
            cancel.check()?;
        }
        self.game_start_waits.fetch_add(1, Ordering::SeqCst);
        Ok(get(&self.game_start_pid))
    }
    fn wait_for_game_exit(&self, cancel: &Cancel) -> Result<()> {
        fail_with(&self.exit_error)?;
        let end = Instant::now() + get(&self.exit_after);
        while Instant::now() < end && !self.exit_now.load(Ordering::SeqCst) {
            cancel.check()?;
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct FakeProcessOptimizer {
    pub applied: Mutex<Vec<i32>>,
    pub applied_profiles: Mutex<Vec<PerformanceProfile>>,
    pub reasserted: Mutex<Vec<i32>>,
    pub reasserted_profiles: Mutex<Vec<PerformanceProfile>>,
    pub restored: Mutex<Vec<i32>>,
    /// Apply hands back no snapshot: nothing was changed.
    pub no_snapshot: AtomicBool,
    pub apply_error: Mutex<Option<Fault>>,
    pub restore_error: Mutex<Option<Fault>>,
    /// Holds each re-assert pass until the test releases it, so a test can wait for a pass that has
    /// already been recorded instead of racing the clock.
    pub gate_released: AtomicBool,
}

impl FakeProcessOptimizer {
    pub fn release_gate(&self) {
        self.gate_released.store(true, Ordering::SeqCst);
    }
}

impl ProcessOptimizer for FakeProcessOptimizer {
    fn apply(&self, process_id: i32, profile: &PerformanceProfile) -> Result<Option<ProcessStateSnapshot>> {
        self.applied.lock().unwrap().push(process_id);
        self.applied_profiles.lock().unwrap().push(profile.clone());
        fail_with(&self.apply_error)?;
        Ok((!self.no_snapshot.load(Ordering::SeqCst)).then(|| ProcessStateSnapshot::new(process_id, "crosvm")))
    }
    fn reassert(&self, baseline: &ProcessStateSnapshot, profile: &PerformanceProfile) -> Result<bool> {
        self.reasserted.lock().unwrap().push(baseline.process_id);
        self.reasserted_profiles.lock().unwrap().push(profile.clone());
        // The trait's re-assert takes no cancel; a bound stands in for the session's.
        let end = Instant::now() + Duration::from_secs(10);
        while !self.gate_released.load(Ordering::SeqCst) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(false)
    }
    fn restore(&self, snapshot: &ProcessStateSnapshot) -> Result<()> {
        self.restored.lock().unwrap().push(snapshot.process_id);
        fail_with(&self.restore_error)
    }
}

#[derive(Default)]
pub struct FakeCleanup {
    pub closed: Mutex<Vec<String>>,
}

impl BackgroundCleanupService for FakeCleanup {
    fn estimate_impact(&self, _: &[String]) -> Result<BTreeMap<String, u64>> {
        Ok(BTreeMap::new())
    }
    fn close(&self, process_names: &[String], _: &Cancel) -> Result<Vec<String>> {
        self.closed.lock().unwrap().extend(process_names.iter().cloned());
        Ok(process_names.to_vec())
    }
}

#[derive(Default)]
pub struct FakeMetrics {
    pub available: AtomicBool,
    pub started: AtomicBool,
    pub stopped: AtomicBool,
    pub started_pids: Mutex<Vec<i32>>,
}

impl PerformanceMetricsProvider for FakeMetrics {
    fn name(&self) -> &str {
        "FakeMetrics"
    }
    fn is_available(&self) -> Result<bool> {
        Ok(self.available.load(Ordering::SeqCst))
    }
    fn start(&self, process_ids: &[i32]) -> Result<()> {
        self.started.store(true, Ordering::SeqCst);
        set(&self.started_pids, process_ids.to_vec());
        Ok(())
    }
    fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
    }
    fn session_stats(&self) -> SessionStats {
        SessionStats { average_fps: 200.0, sample_count: 100, ..Default::default() }
    }
    fn fps_samples(&self) -> Vec<f64> {
        vec![200.0, 201.0]
    }
}

/// The player's answer to an administrator prompt, given whenever the test says.
#[derive(Default)]
pub struct Answer(Mutex<Option<bool>>);

impl Answer {
    pub fn give(&self, yes: bool) {
        set(&self.0, Some(yes));
    }

    fn wait(&self) -> bool {
        loop {
            if let Some(a) = get(&self.0) {
                return a;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// An elevated helper that is there or is not. Asking it to start does not change which, unless a
/// test says the prompt is accepted.
#[derive(Default)]
pub struct FakeElevationBroker {
    pub connected: AtomicBool,
    pub last_start_failure: Mutex<ElevationStartFailure>,
    /// How often the helper was asked to start, each of which is an administrator prompt.
    pub prompts: AtomicUsize,
    /// The prompt is answered with Yes: the helper is there afterwards.
    pub connect_on_prompt: bool,
    /// The helper is there and refuses what it is asked.
    pub refuse: bool,
    pub sent: Mutex<Vec<IpcRequest>>,
    /// Run when the helper is asked to start, so a test can look at what had happened by then.
    pub on_prompt: Hook,
    /// The prompt stays open until the player answers here.
    pub answer: Option<Arc<Answer>>,
}

impl ElevationBroker for FakeElevationBroker {
    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }
    fn last_start_failure(&self) -> ElevationStartFailure {
        get(&self.last_start_failure)
    }
    fn current_process_is_elevated(&self) -> bool {
        false
    }
    fn ensure_started(&self, _: &Cancel) -> Result<bool> {
        self.prompts.fetch_add(1, Ordering::SeqCst);
        run(&self.on_prompt);
        if let Some(answer) = &self.answer {
            return Ok(answer.wait());
        }
        if self.connect_on_prompt {
            self.connected.store(true, Ordering::SeqCst);
        }
        Ok(self.is_connected())
    }
    fn send(&self, request: IpcRequest, _: &Cancel) -> Result<IpcResponse> {
        self.sent.lock().unwrap().push(request);
        Ok(IpcResponse { success: self.is_connected() && !self.refuse, ..Default::default() })
    }
    fn add_event_handler(&self, _: Handler<IpcEvent>) {}
}

#[derive(Default)]
pub struct FakeSessionStore {
    pub saved: Mutex<Vec<SessionRecord>>,
    pub save_error: Mutex<Option<Fault>>,
}

impl SessionStore for FakeSessionStore {
    fn initialize(&self) -> Result<()> {
        Ok(())
    }
    fn save_session(&self, record: &SessionRecord) -> Result<i64> {
        fail_with(&self.save_error)?;
        let mut saved = self.saved.lock().unwrap();
        saved.push(record.clone());
        Ok(saved.len() as i64)
    }
    fn sessions(&self, _: usize) -> Result<Vec<SessionRecord>> {
        Ok(get(&self.saved))
    }
    fn sessions_by_profile(&self, profile_name: &str) -> Result<Vec<SessionRecord>> {
        Ok(get(&self.saved).into_iter().filter(|s| s.profile_name == profile_name).collect())
    }
    fn sessions_by_ids(&self, ids: &[i64]) -> Result<Vec<SessionRecord>> {
        Ok(get(&self.saved).into_iter().filter(|s| ids.contains(&s.id)).collect())
    }
    fn attach_stats(&self, _: Option<&CopsProfileDelta>, _: Option<&CopsSeasonStats>, _: &Stamp) -> Result<Option<i64>> {
        Ok(Some(1))
    }
    fn update_stats_delta(&self, _: i64, _: &CopsProfileDelta) -> Result<bool> {
        Ok(true)
    }
    fn session_end_boundary(&self, _: i64) -> Result<SessionEndBoundary> {
        Ok(SessionEndBoundary { has_next_session: false, baseline: None })
    }
    fn save_match(&self, _: &MatchRecord) -> Result<i64> {
        Ok(1)
    }
    fn update_match(&self, _: &MatchRecord) -> Result<()> {
        Ok(())
    }
    fn delete_match(&self, _: i64) -> Result<()> {
        Ok(())
    }
    fn matches(&self, _: usize) -> Result<Vec<MatchRecord>> {
        Ok(Vec::new())
    }
}

#[derive(Default)]
pub struct FakeNetworkMonitor {
    pub started: AtomicBool,
    pub stopped: AtomicBool,
    pub stats_to_return: Mutex<Option<NetworkQualityStats>>,
}

impl NetworkQualityMonitor for FakeNetworkMonitor {
    fn latest(&self) -> Option<NetworkQualitySample> {
        None
    }
    fn add_sample_handler(&self, _: Handler<NetworkQualitySample>) {}
    fn start(&self, _: &[i32]) -> Result<()> {
        self.started.store(true, Ordering::SeqCst);
        Ok(())
    }
    fn stop(&self) -> Option<NetworkQualityStats> {
        self.stopped.store(true, Ordering::SeqCst);
        get(&self.stats_to_return)
    }
}

#[derive(Default)]
pub struct FakeLaunchSupport {
    pub preflights: AtomicUsize,
    pub preflight_error: Option<Fault>,
    pub repaired: Mutex<Vec<String>>,
    /// The codes a repair is known for.
    pub repairable: HashSet<String>,
    /// Run when the checks start, so a test can look at what the launch has done by then.
    pub on_preflight: Hook,
}

impl LaunchSupport for FakeLaunchSupport {
    fn preflight(&self, _: &Cancel) -> Result<()> {
        self.preflights.fetch_add(1, Ordering::SeqCst);
        run(&self.on_preflight);
        self.preflight_error.as_ref().map_or(Ok(()), |f| Err(f.error()))
    }
    fn try_repair(&self, code: &str, _: &Cancel) -> Result<bool> {
        if !self.repairable.contains(code) {
            return Ok(false);
        }
        self.repaired.lock().unwrap().push(code.into());
        Ok(true)
    }
}

#[derive(Default)]
pub struct FakeTweakService {
    pub states: Mutex<Vec<TweakState>>,
}

impl TweakService for FakeTweakService {
    fn states(&self) -> Result<Vec<TweakState>> {
        Ok(get(&self.states))
    }
    fn set_enabled(&self, _: &str, _: bool) -> Result<TweakState> {
        Err(Error::other("not supported"))
    }
}

pub struct FakeDriverInstaller {
    pub state: Mutex<DriverState>,
}

impl Default for FakeDriverInstaller {
    fn default() -> Self {
        Self { state: Mutex::new(DriverState::Installed) }
    }
}

impl DriverInstaller for FakeDriverInstaller {
    fn find_bundled_package(&self) -> Option<DriverPackageInfo> {
        None
    }
    fn state(&self) -> Result<DriverState> {
        Ok(get(&self.state))
    }
    fn install(&self, _: &Cancel) -> Result<DriverInstallResult> {
        Ok(DriverInstallResult::ok(false))
    }
    fn uninstall(&self, _: &Cancel) -> Result<DriverInstallResult> {
        Ok(DriverInstallResult::ok(false))
    }
}

pub struct FakeVirtualDisplay {
    pub active: AtomicBool,
    pub log: Mutex<Vec<String>>,
    pub enable_error: Mutex<Option<Fault>>,
    /// Returned by the next enables, one per call, before they start working.
    pub enable_errors: Mutex<VecDeque<Fault>>,
    /// Returned by the mode change, which comes after the display is already on.
    pub mode_error: Mutex<Option<Fault>>,
    /// Run when an enable starts, so a test can look at what the session has done by then.
    pub on_enable: Hook,
    /// The real driver needs the elevated helper; the developer's stand-in does not.
    pub requires_elevation: AtomicBool,
    /// The device was already on at the start, with only its display off the desktop.
    pub device_was_enabled_initially: AtomicBool,
}

impl Default for FakeVirtualDisplay {
    fn default() -> Self {
        Self {
            active: false.into(),
            log: Mutex::default(),
            enable_error: Mutex::default(),
            enable_errors: Mutex::default(),
            mode_error: Mutex::default(),
            on_enable: Hook::default(),
            requires_elevation: true.into(),
            device_was_enabled_initially: false.into(),
        }
    }
}

impl FakeVirtualDisplay {
    fn note(&self, entry: String) {
        self.log.lock().unwrap().push(entry);
    }

    pub fn entries(&self, entry: &str) -> usize {
        self.log.lock().unwrap().iter().filter(|e| *e == entry).count()
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }
}

impl VirtualDisplayProvider for FakeVirtualDisplay {
    fn name(&self) -> &str {
        "FakeVdd"
    }
    fn is_available(&self) -> Result<bool> {
        Ok(true)
    }
    fn capabilities(&self) -> Result<DriverCapabilities> {
        Ok(DriverCapabilities { requires_elevation: self.requires_elevation.load(Ordering::SeqCst), ..Default::default() })
    }
    fn initialize(&self) -> Result<()> {
        self.note("init".into());
        Ok(())
    }
    fn create_display(&self) -> Result<()> {
        self.enable_display(&Cancel::new())
    }
    fn enable_display(&self, _: &Cancel) -> Result<()> {
        self.note("enable".into());
        run(&self.on_enable);
        if let Some(once) = self.enable_errors.lock().unwrap().pop_front() {
            return Err(once.error());
        }
        fail_with(&self.enable_error)?;
        self.active.store(true, Ordering::SeqCst);
        Ok(())
    }
    fn disable_display(&self) -> Result<()> {
        self.note("disable".into());
        self.active.store(false, Ordering::SeqCst);
        Ok(())
    }
    fn set_resolution(&self, _: i32, _: i32) -> Result<()> {
        Ok(())
    }
    fn set_refresh_rate(&self, _: i32) -> Result<()> {
        Ok(())
    }
    fn set_mode(&self, mode: DisplayMode, _: &Cancel) -> Result<()> {
        self.note(format!("mode:{mode}"));
        fail_with(&self.mode_error)
    }
    fn supported_modes(&self) -> Result<Vec<DisplayMode>> {
        Ok(Vec::new())
    }
    fn current_mode(&self) -> Result<Option<DisplayMode>> {
        Ok(None)
    }
    fn is_display_active(&self) -> Result<bool> {
        Ok(self.is_active())
    }
    fn display_info(&self) -> Result<Option<DisplayInfo>> {
        Ok(None)
    }
    fn restore_original_state(&self) -> Result<()> {
        self.note("restoreOriginal".into());
        Ok(())
    }
    fn device_was_enabled_initially(&self) -> bool {
        self.device_was_enabled_initially.load(Ordering::SeqCst)
    }
}

/// Polls until `condition` holds; fails the test after 10 s.
pub fn wait_for(condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(Instant::now() < deadline, "Timed out waiting for the session");
        std::thread::sleep(Duration::from_millis(5));
    }
}
