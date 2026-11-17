//! LaunchOrchestratorTests.cs: every scenario on the fakes, with the same meaning.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use super::*;
use crate::configuration::store::tests::TempDir;
use crate::configuration::{AppPaths, JsonStore, ProfileService};
use crate::health::exception::tests::win32;
use crate::launch::GameWatchService;
use crate::launch::fakes::*;
use crate::models::GameRuntimeState;
use crate::monitoring::GamePresenceService;
use crate::recovery;

struct Fixture {
    _dir: TempDir,
    paths: AppPaths,
    store: JsonStore,
    detector: Arc<FakeDetector>,
    launcher: Arc<FakeLauncher>,
    vdd: Arc<FakeVirtualDisplay>,
    display: Arc<FakeDisplayService>,
    power: Arc<FakePowerService>,
    monitor: Arc<FakeProcessMonitor>,
    optimizer: Arc<FakeProcessOptimizer>,
    cleanup: Arc<FakeCleanup>,
    metrics: Arc<FakeMetrics>,
    network: Arc<FakeNetworkMonitor>,
    sessions: Arc<FakeSessionStore>,
    tweaks: Arc<FakeTweakService>,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new("orch");
        let paths = AppPaths::new(&dir.0);
        paths.ensure_created().unwrap();
        Self {
            _dir: dir,
            paths,
            store: JsonStore::new(),
            detector: Arc::default(),
            launcher: Arc::default(),
            vdd: Arc::default(),
            display: Arc::default(),
            power: Arc::default(),
            monitor: Arc::default(),
            optimizer: Arc::default(),
            cleanup: Arc::default(),
            metrics: Arc::default(),
            network: Arc::default(),
            sessions: Arc::default(),
            tweaks: Arc::default(),
        }
    }

    fn recovery_with(&self, vdd: Arc<FakeVirtualDisplay>) -> Arc<recovery::RecoveryService> {
        Arc::new(recovery::RecoveryService::new(
            self.paths.clone(),
            Arc::new(self.store.clone()),
            self.display.clone(),
            self.power.clone(),
            vdd,
            self.optimizer.clone(),
            Duration::ZERO,
        ))
    }

    fn recovery(&self) -> Arc<recovery::RecoveryService> {
        self.recovery_with(self.vdd.clone())
    }

    fn services(&self) -> LaunchServices {
        LaunchServices {
            detector: self.detector.clone(),
            launchers: vec![self.launcher.clone()],
            virtual_display: self.vdd.clone(),
            display_service: self.display.clone(),
            power: self.power.clone(),
            process_monitor: self.monitor.clone(),
            process_optimizer: self.optimizer.clone(),
            cleanup: self.cleanup.clone(),
            recovery: self.recovery(),
            metrics: self.metrics.clone(),
            network: self.network.clone(),
            session_store: self.sessions.clone(),
            tweaks: self.tweaks.clone(),
            settings: None,
            support: None,
            elevation: None,
            driver: None,
            boost: None,
        }
    }

    fn orchestrator(&self) -> LaunchOrchestrator {
        LaunchOrchestrator::new(self.services())
    }

    fn with(&self, change: impl FnOnce(&mut LaunchServices)) -> LaunchOrchestrator {
        let mut services = self.services();
        change(&mut services);
        LaunchOrchestrator::new(services)
    }

    fn with_elevation(&self, elevation: &Arc<FakeElevationBroker>) -> LaunchOrchestrator {
        self.with(|s| s.elevation = Some(elevation.clone()))
    }

    fn settings(&self, settings: AppSettings) -> Arc<SettingsService> {
        let service = SettingsService::new(&self.paths, &self.store);
        service.save(settings).unwrap();
        Arc::new(service)
    }

    fn with_priority(&self, priority: &str) -> LaunchOrchestrator {
        let settings = self.settings(AppSettings { game_priority: priority.into(), ..Default::default() });
        self.with(|s| s.settings = Some(settings))
    }

    fn pending(&self) -> bool {
        self.paths.pending_snapshot_file.exists()
    }

    fn saved(&self) -> usize {
        self.sessions.saved.lock().unwrap().len()
    }

    fn power_log(&self) -> Vec<String> {
        get(&self.power.log)
    }

    fn vdd_log(&self) -> Vec<String> {
        get(&self.vdd.log)
    }

    fn applied_priorities(&self) -> Vec<ProcessPriorityLevel> {
        self.optimizer.applied_profiles.lock().unwrap().iter().map(|p| p.priority).collect()
    }
}

fn competitive() -> LaunchProfile {
    LaunchProfile {
        display: DisplayProfile { virtual_display: true, width: 1920, height: 1080, refresh_rate: 240, make_primary: false },
        performance: PerformanceProfile {
            power_plan: PowerPlanKind::HighPerformance,
            priority: ProcessPriorityLevel::High,
            disable_power_throttling: true,
            ..Default::default()
        },
        ..LaunchProfile::named("Test Competitive")
    }
}

fn without_display() -> LaunchProfile {
    LaunchProfile { display: DisplayProfile { virtual_display: false, ..Default::default() }, ..competitive() }
}

fn play(o: &LaunchOrchestrator, profile: &LaunchProfile) -> LaunchResult {
    o.run_session(profile, LaunchKind::Play, true, &Cancel::new())
}

fn attach(o: &LaunchOrchestrator, pid: i32, capture: bool) -> LaunchResult {
    o.attach_to_running_game(&competitive(), pid, capture, &Cancel::new())
}

fn code(result: &LaunchResult) -> Option<&str> {
    result.error.as_ref().map(|e| e.code.as_str())
}

fn single_warning(result: &LaunchResult) -> &LaunchWarning {
    assert_eq!(result.warnings.len(), 1, "{:?}", result.warnings);
    &result.warnings[0]
}

fn no_display() -> Fault {
    optima("VDD_NO_DISPLAY", "The virtual display did not appear.", "Windows never attached its display to the desktop.")
}

type Seen<T> = Arc<Mutex<Vec<T>>>;

fn record_progress(o: &LaunchOrchestrator) -> Seen<LaunchProgress> {
    let seen: Seen<LaunchProgress> = Arc::default();
    let s = seen.clone();
    o.add_progress_handler(Box::new(move |p| s.lock().unwrap().push(p.clone())));
    seen
}

fn has(log: &[String], entry: &str) -> bool {
    log.iter().any(|e| e == entry)
}

/// What the pending file said at the moment the display was switched on.
fn snapshot_at_enable(f: &Fixture) -> Arc<Mutex<Option<SystemStateSnapshot>>> {
    let seen: Arc<Mutex<Option<SystemStateSnapshot>>> = Arc::default();
    let (s, recovery) = (seen.clone(), f.recovery());
    set(&f.vdd.on_enable, Some(Box::new(move || set(&s, recovery.pending().unwrap()))));
    seen
}

#[test]
fn run_session_happy_path_applies_everything_and_restores() {
    let f = Fixture::new();
    f.metrics.available.store(true, Ordering::SeqCst);

    let result = play(&f.orchestrator(), &competitive());

    assert!(result.success);
    assert_eq!(result.session.as_ref().unwrap().stats.average_fps, 200.0);

    // Power applied then restored.
    assert!(has(&f.power_log(), "apply:HighPerformance"));
    assert!(has(&f.power_log(), "restore"));

    // Virtual display enabled, mode set, then original state restored and the display switched off.
    let vdd = f.vdd_log();
    assert!(has(&vdd, "enable"));
    assert!(has(&vdd, "mode:1920x1080 @ 240 Hz"));
    assert!(has(&vdd, "restoreOriginal"));
    assert!(has(&vdd, "disable"));
    assert!(!f.vdd.is_active());

    // Topology captured before changes and restored after.
    assert!(has(&get(&f.display.log), "capture"));
    assert!(has(&get(&f.display.log), "restoreTopology"));

    // Emulator process tuned then restored; metrics ran; session persisted.
    assert_eq!(get(&f.optimizer.applied), [4242]);
    assert_eq!(get(&f.optimizer.restored), [4242]);
    assert!(f.metrics.started.load(Ordering::SeqCst));
    assert!(f.metrics.stopped.load(Ordering::SeqCst));
    assert_eq!(f.saved(), 1);

    // No pending snapshot left behind.
    assert!(!f.pending());
}

#[test]
fn run_session_platform_missing_fails_with_friendly_error() {
    let f = Fixture::new();
    set(&f.detector.platform, None);

    let result = play(&f.orchestrator(), &competitive());

    assert!(!result.success);
    assert_eq!(code(&result), Some("GPG_NOT_FOUND"));
    assert!(!result.error.unwrap().suggested_fixes.is_empty());
}

#[test]
fn run_session_game_missing_fails_with_friendly_error() {
    let f = Fixture::new();
    set(&f.detector.game, None);

    let result = play(&f.orchestrator(), &competitive());

    assert!(!result.success);
    assert_eq!(code(&result), Some("GAME_NOT_FOUND"));
}

#[test]
fn run_session_all_launchers_fail_restores_everything() {
    let f = Fixture::new();
    f.launcher.launch_succeeds.store(false, Ordering::SeqCst);

    let result = play(&f.orchestrator(), &competitive());

    assert!(!result.success);
    assert_eq!(code(&result), Some("LAUNCH_FAILED"));
    assert!(has(&f.power_log(), "restore"));
    assert!(!f.pending());
    // The display came on at PLAY and went off with the restore.
    assert_eq!(f.vdd.entries("disable"), 1);
    assert!(!f.vdd.is_active());
}

#[test]
fn run_session_game_never_starts_times_out_and_restores() {
    let f = Fixture::new();
    set(&f.monitor.game_start_pid, None);

    let result = play(&f.orchestrator(), &competitive());

    assert!(!result.success);
    assert_eq!(code(&result), Some("GAME_START_TIMEOUT"));
    assert!(has(&f.power_log(), "restore"));
    assert_eq!(f.vdd.entries("disable"), 1);
    assert!(!f.vdd.is_active());
}

#[test]
fn run_session_power_plan_unavailable_still_starts_the_game_with_a_warning() {
    let f = Fixture::new();
    set(
        &f.power.apply_error,
        Some(optima("POWER_PLAN_UNAVAILABLE", "This PC does not offer that power plan", "Windows does not list it on this PC.")),
    );

    let result = play(&f.orchestrator(), &competitive());

    assert!(result.success);
    let warning = single_warning(&result);
    assert_eq!(warning.code, "POWER_PLAN_UNAVAILABLE");
    assert_eq!(warning.title, "This PC does not offer that power plan");

    // The rest of the profile still went on, and the game was launched and recorded.
    assert!(has(&f.vdd_log(), "enable"));
    assert_eq!(count(&f.launcher.launch_calls), 1);
    assert_eq!(get(&f.optimizer.applied), [4242]);
    assert_eq!(f.saved(), 1);

    // No plan was switched, so there is none to put back.
    assert!(!has(&f.power_log(), "restore"));
    assert!(!f.pending());
}

#[test]
fn run_session_power_call_fails_outright_the_warning_carries_what_windows_reported() {
    let f = Fixture::new();
    let failed = win32(5, "PowerSetActiveScheme failed");
    set(&f.power.apply_error, Some(Fault::Other(failed.to_string())));

    let result = play(&f.orchestrator(), &competitive());

    assert!(result.success);
    let warning = single_warning(&result);
    assert_eq!(warning.code, "LAUNCH_STEP_SKIPPED");
    assert!(warning.detail.contains("PowerSetActiveScheme failed (Win32 5"), "{}", warning.detail);
}

#[test]
fn run_session_unexpected_failure_names_the_phase_and_carries_the_error() {
    let f = Fixture::new();
    set(&f.monitor.exit_error, Some(Fault::Other("the process list went away".into())));

    let result = play(&f.orchestrator(), &competitive());

    assert!(!result.success);
    let error = result.error.unwrap();
    assert_eq!(error.code, "UNEXPECTED");
    assert!(error.explanation.contains("the game was running"));
    assert!(error.developer_details.starts_with("phase: Monitoring"));
    assert!(error.developer_details.contains("the process list went away"));

    // And everything came off again, the virtual display that was on under the game too.
    assert!(has(&f.power_log(), "restore"));
    assert!(has(&f.vdd_log(), "enable"));
    assert!(!f.vdd.is_active());
    assert!(!f.pending());
}

#[test]
fn run_session_the_display_fails_under_the_running_game_the_session_carries_on_with_a_warning() {
    let f = Fixture::new();
    set(&f.vdd.enable_error, Some(Fault::Other("the driver went away".into())));
    let o = f.orchestrator();
    let reports = record_progress(&o);

    let result = play(&o, &competitive());

    // The game is up by the time the display is tried, so nothing is put back under it.
    assert!(result.success);
    let warning = single_warning(&result);
    assert_eq!(warning.code, "LAUNCH_STEP_SKIPPED");
    assert_eq!(warning.title, "The virtual display was not set up");
    assert!(warning.detail.contains("the driver went away"));
    assert!(get(&reports).iter().any(|p| p.phase == LaunchPhase::ConfiguringDisplay && p.skipped));
    assert_eq!(get(&f.optimizer.applied), [4242]);
    assert_eq!(f.saved(), 1);
    assert_eq!(f.power.restores(), 1);
    assert!(!f.vdd.is_active());
    assert!(!f.pending());
}

#[test]
fn run_session_the_mode_is_refused_after_the_display_came_on_it_still_goes_off_at_exit() {
    let f = Fixture::new();
    set(&f.vdd.mode_error, Some(optima("VDD_MODE_NOT_APPLIED", "The virtual display did not take that mode.", "The driver kept its own.")));

    let result = play(&f.orchestrator(), &competitive());

    assert!(result.success);
    assert_eq!(single_warning(&result).code, "VDD_MODE_NOT_APPLIED");
    // It was on while the game ran, and the restore at exit switched it off.
    assert!(has(&f.vdd_log(), "enable"));
    assert_eq!(f.vdd.entries("disable"), 1);
    assert!(!f.vdd.is_active());
    assert!(!f.pending());
}

#[test]
fn run_session_the_display_comes_on_before_the_game_is_launched() {
    let f = Fixture::new();
    type Launches = (usize, usize, usize, bool);
    let at_enable: Arc<Mutex<Option<Launches>>> = Arc::default();
    let (seen, launcher, monitor, optimizer, network) = (at_enable.clone(), f.launcher.clone(), f.monitor.clone(), f.optimizer.clone(), f.network.clone());
    set(
        &f.vdd.on_enable,
        Some(Box::new(move || {
            set(
                &seen,
                Some((
                    count(&launcher.launch_calls),
                    count(&monitor.game_start_waits),
                    optimizer.applied.lock().unwrap().len(),
                    network.started.load(Ordering::SeqCst),
                )),
            )
        })),
    );

    let result = play(&f.orchestrator(), &competitive());

    // Before the launcher, so the game finds the display when it starts.
    assert!(result.success);
    assert_eq!(get(&at_enable), Some((0, 0, 0, false)));
}

#[test]
fn run_session_a_device_that_was_already_on_is_not_recorded_as_switched_on_by_us() {
    let f = Fixture::new();
    f.vdd.device_was_enabled_initially.store(true, Ordering::SeqCst);
    let on_disk = snapshot_at_enable(&f);

    assert!(play(&f.orchestrator(), &competitive()).success);

    // Its display was only off the desktop: the recovery must not switch the device off at the end.
    assert!(!get(&on_disk).unwrap().virtual_display_enabled_by_us);
}

#[test]
fn run_session_the_layout_is_captured_before_the_display_is_attached() {
    let f = Fixture::new();
    f.vdd.device_was_enabled_initially.store(true, Ordering::SeqCst);
    let on_disk = snapshot_at_enable(&f);

    assert!(play(&f.orchestrator(), &competitive()).success);

    // A device already on gets only its display attached; the layout from before that attach is
    // what takes it off the desktop again at exit.
    assert_eq!(get(&on_disk).unwrap().display_topology.as_deref(), Some("v1:topology"));
}

#[test]
fn run_session_optima_killed_while_the_display_comes_on_the_next_start_switches_it_off() {
    let f = Fixture::new();
    let on_disk = snapshot_at_enable(&f);

    assert!(play(&f.orchestrator(), &competitive()).success);

    // What the pending file said while the device was being switched on, restored by the next
    // start's fresh provider over a display the dead session left on.
    let snapshot = get(&on_disk).unwrap();
    assert!(snapshot.virtual_display_enabled_by_us);
    let after_kill = Arc::new(FakeVirtualDisplay::default());
    after_kill.active.store(true, Ordering::SeqCst);
    f.recovery_with(after_kill.clone()).restore(&snapshot).unwrap();
    assert!(!after_kill.is_active());
}

#[test]
fn run_session_the_displays_administrator_prompt_comes_before_the_game_starts() {
    let f = Fixture::new();
    let elevation = Arc::new(FakeElevationBroker { connect_on_prompt: true, ..Default::default() });
    let launches_at_prompt: Arc<Mutex<Option<usize>>> = Arc::default();
    let (seen, launcher) = (launches_at_prompt.clone(), f.launcher.clone());
    set(&elevation.on_prompt, Some(Box::new(move || set(&seen, Some(count(&launcher.launch_calls))))));

    let result = play(&f.with_elevation(&elevation), &competitive());

    // Asked once, before the launch, and the display then comes on without asking again.
    assert!(result.success);
    assert_eq!(count(&elevation.prompts), 1);
    assert_eq!(get(&launches_at_prompt), Some(0));
    assert!(has(&f.vdd_log(), "enable"));
    assert!(result.warnings.is_empty());
}

#[test]
fn run_session_the_administrator_prompt_is_declined_the_display_does_not_ask_again_over_the_game() {
    let f = Fixture::new();
    let elevation = Arc::new(FakeElevationBroker::default());

    let result = play(&f.with_elevation(&elevation), &competitive());

    // The game plays on without the display, and nothing of the driver is touched, since any of it
    // could put the prompt up again.
    assert!(result.success);
    assert_eq!(single_warning(&result).code, "ELEVATION_DECLINED");
    assert_eq!(count(&elevation.prompts), 1);
    assert!(f.vdd_log().is_empty());
    assert_eq!(f.saved(), 1);
    assert!(!f.pending());
}

#[test]
fn run_session_the_helper_is_already_there_nothing_is_asked() {
    let f = Fixture::new();
    let elevation = Arc::new(FakeElevationBroker { connected: true.into(), ..Default::default() });

    let result = play(&f.with_elevation(&elevation), &competitive());

    assert!(result.success);
    assert_eq!(count(&elevation.prompts), 0);
    assert!(has(&f.vdd_log(), "enable"));
}

#[test]
fn run_session_the_prompt_is_still_open_once_the_game_is_up_the_game_is_not_held_up_for_it() {
    let f = Fixture::new();
    let answer = Arc::new(Answer::default());
    let elevation = Arc::new(FakeElevationBroker { answer: Some(answer.clone()), ..Default::default() });
    let o = f.with_elevation(&elevation).with_display_helper_wait(Duration::from_millis(50));

    let result = play(&o, &competitive());

    // The game was tuned and watched to its exit, and the display stayed off and says why.
    assert!(result.success);
    assert_eq!(single_warning(&result).code, "ELEVATION_DECLINED");
    assert_eq!(get(&f.optimizer.applied), [4242]);
    assert_eq!(f.saved(), 1);
    assert!(!o.is_session_active());
    // A yes after the game has gone does not switch the display on.
    answer.give(true);
    thread::sleep(Duration::from_millis(20));
    assert!(f.vdd_log().is_empty());
}

#[test]
fn run_session_the_driver_is_not_installed_nothing_is_asked_and_the_missing_driver_is_the_reason() {
    let f = Fixture::new();
    // The prompt would be answered with No; it must not even be put up.
    let elevation = Arc::new(FakeElevationBroker::default());
    let driver = Arc::new(FakeDriverInstaller { state: Mutex::new(DriverState::NotInstalledPackageAvailable) });

    let result = play(
        &f.with(|s| {
            s.elevation = Some(elevation.clone());
            s.driver = Some(driver);
        }),
        &competitive(),
    );

    assert!(result.success);
    assert_eq!(count(&elevation.prompts), 0);
    assert_eq!(single_warning(&result).code, "VDD_NOT_INSTALLED");
    assert!(f.vdd_log().is_empty());
    assert!(!f.pending());
}

#[test]
fn run_session_a_provider_that_needs_no_administrator_is_neither_asked_for_nor_stopped() {
    let f = Fixture::new();
    // The developer's stand-in, which runs without the driver and without the helper.
    f.vdd.requires_elevation.store(false, Ordering::SeqCst);
    let elevation = Arc::new(FakeElevationBroker::default());
    let driver = Arc::new(FakeDriverInstaller { state: Mutex::new(DriverState::NotInstalledNoPackage) });

    let result = play(
        &f.with(|s| {
            s.elevation = Some(elevation.clone());
            s.driver = Some(driver);
        }),
        &competitive(),
    );

    assert!(result.success);
    assert_eq!(count(&elevation.prompts), 0);
    assert!(has(&f.vdd_log(), "enable"));
    assert!(result.warnings.is_empty());
}

#[test]
fn run_session_without_the_virtual_display_no_prompt_is_asked_for_it() {
    let f = Fixture::new();
    let elevation = Arc::new(FakeElevationBroker::default());

    let result = play(&f.with_elevation(&elevation), &without_display());

    assert!(result.success);
    assert_eq!(count(&elevation.prompts), 0);
    assert!(f.vdd_log().is_empty());
}

#[test]
fn run_session_reports_the_display_between_the_profile_and_the_launch() {
    let f = Fixture::new();
    let o = f.orchestrator();
    let reports = record_progress(&o);

    play(&o, &competitive());

    use LaunchPhase::*;
    let phases: Vec<LaunchPhase> = get(&reports).iter().map(|p| p.phase).collect();
    assert_eq!(phases, [Validating, ApplyingPerformanceProfile, ConfiguringDisplay, StartingPlatform, WaitingForGame, Monitoring, Restoring, Completed]);
}

#[test]
fn run_session_the_step_texts_are_the_ones_0_8_8_showed() {
    let f = Fixture::new();
    let o = f.orchestrator();
    let reports = record_progress(&o);

    play(&o, &competitive());

    let messages: Vec<String> = get(&reports).into_iter().map(|p| p.message).collect();
    assert_eq!(
        messages,
        [
            "Checking Google Play Games and Critical Ops…",
            "Applying performance profile…",
            "Configuring virtual display 1920x1080 @ 240 Hz…",
            "Launching Critical Ops through Google Play Games…",
            "Waiting for the game to start…",
            "Critical Ops is running.",
            "Restoring system settings…",
            "Session complete. Settings restored.",
        ]
    );
}

#[test]
fn run_session_the_display_is_on_while_the_game_runs_and_off_once_its_process_is_gone() {
    let f = Fixture::new();
    set(&f.monitor.exit_after, Duration::from_secs(60));
    let o = f.orchestrator();

    let result = thread::scope(|s| {
        let session = s.spawn(|| play(&o, &competitive()));
        wait_for(|| f.network.started.load(Ordering::SeqCst));
        assert!(f.vdd.is_active());
        // What the monitor's wait does when the emulator process is killed: it returns.
        f.monitor.end_game_now();
        session.join().unwrap()
    });

    assert!(result.success);
    assert_eq!(f.saved(), 1);
    assert!(!f.vdd.is_active());
    assert!(!f.pending());
}

#[test]
fn run_session_process_tuning_fails_the_running_game_keeps_its_session() {
    let f = Fixture::new();
    set(&f.optimizer.apply_error, Some(Fault::Other("the process refused the priority".into())));

    let result = play(&f.orchestrator(), &competitive());

    assert!(result.success);
    assert_eq!(single_warning(&result).code, "LAUNCH_STEP_SKIPPED");
    assert_eq!(f.saved(), 1);
    assert!(has(&f.power_log(), "restore"));
}

#[test]
fn run_session_session_save_fails_restores_only_once() {
    let f = Fixture::new();
    set(&f.sessions.save_error, Some(Fault::Io("the database is locked".into())));

    let result = play(&f.orchestrator(), &competitive());

    // The game ran and everything was put back; only the history entry is missing.
    assert!(result.success);
    assert!(result.session.is_some());
    assert_eq!(single_warning(&result).code, "SESSION_NOT_SAVED");
    assert_eq!(f.power.restores(), 1);
    assert_eq!(f.vdd.entries("restoreOriginal"), 1);
}

#[test]
fn run_session_capture_that_stops_still_saves_the_session() {
    // 0.8.8's test made the stop throw (a helper that never answers). The provider trait's stop
    // cannot fail; what is left of the scenario is that a stopped capture never costs the record.
    let f = Fixture::new();
    f.metrics.available.store(true, Ordering::SeqCst);

    let result = play(&f.orchestrator(), &competitive());

    assert!(result.success);
    assert_eq!(f.saved(), 1);
    assert!(f.network.stopped.load(Ordering::SeqCst));
    assert_eq!(f.power.restores(), 1);
    assert!(!f.pending());
}

#[test]
fn run_session_virtual_display_missing_reloads_once_and_continues() {
    let f = Fixture::new();
    let support = Arc::new(FakeLaunchSupport { repairable: ["VDD_NO_DISPLAY".to_string()].into(), ..Default::default() });
    f.vdd.enable_errors.lock().unwrap().push_back(no_display());

    let result = play(&f.with(|s| s.support = Some(support.clone())), &competitive());

    // The display did not come up, the driver was reloaded, and the second try brought it up.
    assert!(result.success);
    assert_eq!(get(&support.repaired), ["VDD_NO_DISPLAY"]);
    assert_eq!(f.vdd.entries("enable"), 2);
    assert!(has(&f.vdd_log(), "mode:1920x1080 @ 240 Hz"));
    assert_eq!(count(&f.launcher.launch_calls), 1);
}

#[test]
fn run_session_virtual_display_still_missing_the_game_keeps_its_session_under_the_typed_code() {
    let f = Fixture::new();
    let support = Arc::new(FakeLaunchSupport { repairable: ["VDD_NO_DISPLAY".to_string()].into(), ..Default::default() });
    f.vdd.enable_errors.lock().unwrap().extend([no_display(), no_display()]);

    let result = play(&f.with(|s| s.support = Some(support.clone())), &competitive());

    // One repair, one more try, and then the warning the step itself gave, not a generic one. The
    // game was already running, so the session goes on without the display.
    assert!(result.success);
    assert_eq!(single_warning(&result).code, "VDD_NO_DISPLAY");
    assert_eq!(support.repaired.lock().unwrap().len(), 1);
    assert_eq!(f.vdd.entries("enable"), 2);
    assert_eq!(count(&f.launcher.launch_calls), 1);
    assert_eq!(f.saved(), 1);
    assert!(has(&f.power_log(), "restore"));
    assert!(!f.pending());
}

#[test]
fn run_session_a_fault_no_repair_is_known_for_is_not_tried_a_second_time() {
    let f = Fixture::new();
    let support = Arc::new(FakeLaunchSupport::default());
    f.vdd.enable_errors.lock().unwrap().push_back(optima("DEVICE_TOGGLE_FAILED", "Windows refused to change the virtual display device.", "pnputil said no."));

    let result = play(&f.with(|s| s.support = Some(support.clone())), &competitive());

    assert!(result.success);
    assert_eq!(single_warning(&result).code, "DEVICE_TOGGLE_FAILED");
    assert!(get(&support.repaired).is_empty());
    assert_eq!(f.vdd.entries("enable"), 1);
}

#[test]
fn run_session_with_the_virtual_display_on_and_no_driver_plays_on_the_real_screen_and_says_so() {
    let f = Fixture::new();
    set(&f.vdd.enable_error, Some(optima("VDD_NOT_INSTALLED", "No virtual display driver device was found.", "It is not in Device Manager.")));
    let o = f.orchestrator();
    let reports = record_progress(&o);

    let result = play(&o, &competitive());

    // A driver nobody installed is not a reason to stop the game.
    assert!(result.success);
    assert_eq!(single_warning(&result).code, "VDD_NOT_INSTALLED");
    assert!(get(&reports).iter().any(|p| p.phase == LaunchPhase::ConfiguringDisplay && p.skipped));
    assert!(!f.vdd_log().iter().any(|e| e.starts_with("mode:")));
    // The rest of the profile still applied.
    assert!(has(&f.power_log(), "apply:HighPerformance"));
}

#[test]
fn run_session_the_display_is_the_display_pages_choice_not_the_profiles() {
    let f = Fixture::new();
    let settings = f.settings(AppSettings {
        virtual_display_enabled: Some(true),
        virtual_display_width: 2560,
        virtual_display_height: 1440,
        virtual_display_refresh_rate: 165,
        ..Default::default()
    });

    // A profile that says nothing about a virtual display, which is every built-in one now.
    let result = play(&f.with(|s| s.settings = Some(settings)), &without_display());

    assert!(result.success);
    assert!(has(&f.vdd_log(), "mode:2560x1440 @ 165 Hz"));
}

#[test]
fn run_session_the_display_pages_choice_can_also_be_off() {
    let f = Fixture::new();
    let settings = f.settings(AppSettings { virtual_display_enabled: Some(false), ..Default::default() });

    // The profile still carries the display it was saved with before the choice moved.
    let result = play(&f.with(|s| s.settings = Some(settings)), &competitive());

    assert!(result.success);
    assert!(!has(&f.vdd_log(), "enable"));
}

#[test]
fn run_session_checks_run_before_anything_is_changed() {
    let f = Fixture::new();
    let changed_by_then: Arc<Mutex<Option<usize>>> = Arc::default();
    let support = Arc::new(FakeLaunchSupport::default());
    let (seen, power, vdd, cleanup) = (changed_by_then.clone(), f.power.clone(), f.vdd.clone(), f.cleanup.clone());
    set(
        &support.on_preflight,
        Some(Box::new(move || set(&seen, Some(power.log.lock().unwrap().len() + vdd.log.lock().unwrap().len() + cleanup.closed.lock().unwrap().len())))),
    );

    let result = play(&f.with(|s| s.support = Some(support.clone())), &competitive());

    assert!(result.success);
    assert_eq!(count(&support.preflights), 1);
    assert_eq!(get(&changed_by_then), Some(0));
}

#[test]
fn run_session_checks_that_fail_never_stop_a_launch() {
    let f = Fixture::new();
    let support = Arc::new(FakeLaunchSupport { preflight_error: Some(Fault::Other("WMI is not answering".into())), ..Default::default() });

    let result = play(&f.with(|s| s.support = Some(support)), &competitive());

    assert!(result.success);
    assert!(result.warnings.is_empty());
}

#[test]
fn run_session_that_is_stopped_at_validation_runs_no_checks() {
    let f = Fixture::new();
    let support = Arc::new(FakeLaunchSupport::default());
    set(&f.detector.game, None);

    play(&f.with(|s| s.support = Some(support.clone())), &competitive());

    // Nothing is about to be changed, so there is nothing to check ahead of.
    assert_eq!(count(&support.preflights), 0);
}

#[test]
fn run_session_nothing_skipped_carries_no_warnings() {
    let f = Fixture::new();
    let o = f.orchestrator();
    let reports = record_progress(&o);

    let result = play(&o, &competitive());

    assert!(result.success);
    assert!(result.warnings.is_empty());
    assert!(!get(&reports).iter().any(|p| p.skipped));
}

#[test]
fn run_session_second_concurrent_start_is_rejected() {
    let f = Fixture::new();
    set(&f.monitor.exit_after, Duration::from_millis(600));
    let o = f.orchestrator();

    thread::scope(|s| {
        let first = s.spawn(|| play(&o, &competitive()));
        thread::sleep(Duration::from_millis(150));
        let second = play(&o, &competitive());

        assert_eq!(code(&second), Some("SESSION_ACTIVE"));
        assert!(first.join().unwrap().success);
    });
}

#[test]
fn run_session_default_profile_touches_nothing() {
    let f = Fixture::new();

    let result = play(&f.orchestrator(), &LaunchProfile::named("Default"));

    assert!(result.success);
    assert!(f.power_log().is_empty());
    assert!(f.vdd_log().is_empty());
    assert!(get(&f.display.log).is_empty());
}

#[test]
fn run_session_cleanup_list_only_closes_listed_processes() {
    let f = Fixture::new();
    let profile = LaunchProfile {
        performance: PerformanceProfile { cleanup_process_names: vec!["Discord".into(), "SomeUpdater".into()], ..Default::default() },
        ..LaunchProfile::named("Cleanup")
    };

    play(&f.orchestrator(), &profile);

    assert_eq!(get(&f.cleanup.closed), ["Discord", "SomeUpdater"]);
}

#[test]
fn attach_happy_path_applies_profile_monitors_and_restores() {
    let f = Fixture::new();
    f.metrics.available.store(true, Ordering::SeqCst);

    let result = attach(&f.orchestrator(), 4242, true);

    assert!(result.success);
    assert_eq!(result.session.as_ref().unwrap().launch_kind, LaunchKind::Watch);

    // The full profile went on and came off again, without any launch. The game is already
    // running, so the virtual display comes on at once.
    assert!(has(&f.power_log(), "apply:HighPerformance"));
    assert!(has(&f.power_log(), "restore"));
    assert!(has(&f.vdd_log(), "enable"));
    assert!(has(&f.vdd_log(), "restoreOriginal"));
    assert!(!f.vdd.is_active());
    assert_eq!(get(&f.optimizer.applied), [4242]);
    assert_eq!(get(&f.optimizer.restored), [4242]);
    assert!(f.metrics.started.load(Ordering::SeqCst));
    assert_eq!(f.saved(), 1);
    assert!(!f.pending());
}

#[test]
fn attach_a_prompt_left_open_holds_the_game_no_longer_than_play_does() {
    let f = Fixture::new();
    // A prompt that stays open: before the fix the session waited on it with the game up.
    let elevation = Arc::new(FakeElevationBroker { answer: Some(Arc::default()), ..Default::default() });
    let o = f.with_elevation(&elevation).with_display_helper_wait(Duration::from_millis(100));
    let reports = record_progress(&o);

    let result = attach(&o, 4242, false);

    // Asked once, given up on after the wait, nothing of the driver touched, and the game is tuned
    // and watched as usual.
    assert!(result.success);
    assert_eq!(count(&elevation.prompts), 1);
    assert_eq!(single_warning(&result).code, "ELEVATION_DECLINED");
    assert!(f.vdd_log().is_empty());
    assert_eq!(get(&f.optimizer.applied), [4242]);
    assert!(get(&reports).iter().any(|p| p.phase == LaunchPhase::Monitoring));
}

#[test]
fn attach_the_helper_is_not_running_a_yes_switches_the_display_on() {
    let f = Fixture::new();
    // The display follows the game also when watch mode found it: the prompt is the price of that.
    let elevation = Arc::new(FakeElevationBroker { connect_on_prompt: true, ..Default::default() });

    let result = attach(&f.with_elevation(&elevation), 4242, false);

    assert!(result.success);
    assert_eq!(count(&elevation.prompts), 1);
    assert!(has(&f.vdd_log(), "enable"));
    assert!(result.warnings.is_empty());
}

#[test]
fn attach_after_the_player_said_no_this_run_does_not_ask_again_over_the_game() {
    let f = Fixture::new();
    // The No came earlier in this run, at PLAY or at an earlier game watch mode found.
    let elevation = Arc::new(FakeElevationBroker { last_start_failure: Mutex::new(ElevationStartFailure::Declined), ..Default::default() });
    let o = f.with_elevation(&elevation);

    let first = attach(&o, 4242, false);
    let later = attach(&o, 4243, false);

    assert!(first.success);
    assert!(later.success);
    assert_eq!(count(&elevation.prompts), 0);
    assert!(!has(&f.vdd_log(), "enable"));
}

#[test]
fn play_after_a_no_this_run_may_still_ask() {
    let f = Fixture::new();
    let elevation = Arc::new(FakeElevationBroker {
        last_start_failure: Mutex::new(ElevationStartFailure::Declined),
        connect_on_prompt: true,
        ..Default::default()
    });

    let result = play(&f.with_elevation(&elevation), &competitive());

    assert!(result.success);
    assert_eq!(count(&elevation.prompts), 1);
}

#[test]
fn a_relaunch_nobody_clicked_for_after_a_no_this_run_does_not_ask_again() {
    let f = Fixture::new();
    // A relaunch after a crash goes through PLAY's path, but the player did not ask for it.
    let elevation = Arc::new(FakeElevationBroker {
        last_start_failure: Mutex::new(ElevationStartFailure::Declined),
        connect_on_prompt: true,
        ..Default::default()
    });

    let result = f.with_elevation(&elevation).run_session(&competitive(), LaunchKind::Play, false, &Cancel::new());

    assert!(result.success);
    assert_eq!(count(&elevation.prompts), 0);
    assert!(!has(&f.vdd_log(), "enable"));
}

#[test]
fn attach_the_helper_is_already_running_the_display_comes_on() {
    let f = Fixture::new();
    let elevation = Arc::new(FakeElevationBroker { connected: true.into(), ..Default::default() });

    let result = attach(&f.with_elevation(&elevation), 4242, false);

    assert!(result.success);
    assert_eq!(count(&elevation.prompts), 0);
    assert!(has(&f.vdd_log(), "enable"));
    assert!(result.warnings.is_empty());
}

#[test]
fn attach_capture_not_allowed_records_session_without_metrics() {
    let f = Fixture::new();
    f.metrics.available.store(true, Ordering::SeqCst);

    let result = attach(&f.orchestrator(), 4242, false);

    assert!(result.success);
    assert!(!f.metrics.started.load(Ordering::SeqCst));
    assert_eq!(f.saved(), 1);
    assert!(!f.sessions.saved.lock().unwrap()[0].stats.has_data());
}

#[test]
fn attach_while_play_session_runs_is_rejected() {
    let f = Fixture::new();
    set(&f.monitor.exit_after, Duration::from_millis(600));
    let o = f.orchestrator();

    thread::scope(|s| {
        let play_session = s.spawn(|| play(&o, &competitive()));
        thread::sleep(Duration::from_millis(150));
        let attached = attach(&o, 4242, true);

        assert_eq!(code(&attached), Some("SESSION_ACTIVE"));
        assert!(play_session.join().unwrap().success);
    });
}

#[test]
fn run_session_while_attached_is_rejected() {
    let f = Fixture::new();
    set(&f.monitor.exit_after, Duration::from_millis(600));
    let o = f.orchestrator();

    thread::scope(|s| {
        let attached = s.spawn(|| attach(&o, 4242, false));
        thread::sleep(Duration::from_millis(150));
        let played = play(&o, &competitive());

        assert_eq!(code(&played), Some("SESSION_ACTIVE"));
        assert!(attached.join().unwrap().success);
    });
}

#[test]
fn run_session_settings_game_priority_overrides_every_profile() {
    let f = Fixture::new();
    assert!(play(&f.with_priority("AboveNormal"), &competitive()).success);
    assert_eq!(f.applied_priorities(), [ProcessPriorityLevel::AboveNormal]);
}

#[test]
fn run_session_settings_game_priority_normal_overrides_every_profile() {
    let f = Fixture::new();
    assert!(play(&f.with_priority("Normal"), &competitive()).success);
    assert_eq!(f.applied_priorities(), [ProcessPriorityLevel::Normal]);
}

#[test]
fn run_session_settings_game_priority_unchanged_keeps_profile_priority() {
    let f = Fixture::new();
    assert!(play(&f.with_priority("Unchanged"), &competitive()).success);
    assert_eq!(f.applied_priorities(), [ProcessPriorityLevel::High]);
}

#[test]
fn run_session_unknown_game_priority_keeps_profile_priority() {
    let f = Fixture::new();
    assert!(play(&f.with_priority("definitely-not-a-priority"), &competitive()).success);
    assert_eq!(f.applied_priorities(), [ProcessPriorityLevel::High]);
}

#[test]
fn run_session_no_settings_at_all_keeps_profile_priority() {
    let f = Fixture::new();
    assert!(play(&f.orchestrator(), &competitive()).success);
    assert_eq!(f.applied_priorities(), [ProcessPriorityLevel::High]);
}

#[test]
fn attach_settings_game_priority_is_applied_too() {
    let f = Fixture::new();
    assert!(attach(&f.with_priority("AboveNormal"), 4242, false).success);
    assert_eq!(f.applied_priorities(), [ProcessPriorityLevel::AboveNormal]);
}

#[test]
fn run_session_keeps_reasserting_priority_until_the_game_exits() {
    let f = Fixture::new();
    set(&f.monitor.exit_after, Duration::from_secs(5));
    let o = f.orchestrator().with_priority_keeper_interval(Duration::from_millis(20));

    let result = thread::scope(|s| {
        let session = s.spawn(|| play(&o, &competitive()));
        // The first pass is recorded before it waits on the gate, so the wait cannot race it.
        wait_for(|| !f.optimizer.reasserted.lock().unwrap().is_empty());
        assert_eq!(get(&f.optimizer.reasserted), [4242]);
        assert_eq!(f.optimizer.reasserted_profiles.lock().unwrap()[0].priority, ProcessPriorityLevel::High);

        // Releasing the gate lets each pass finish; the keeper must keep going for the whole
        // session, not stop after correcting once.
        f.optimizer.release_gate();
        wait_for(|| f.optimizer.reasserted.lock().unwrap().len() >= 3);

        f.monitor.end_game_now();
        session.join().unwrap()
    });

    assert!(result.success);
    assert!(f.optimizer.reasserted.lock().unwrap().len() >= 3);
    assert_eq!(get(&f.optimizer.restored), [4242]);
}

#[test]
fn run_session_priority_keeper_uses_the_settings_priority() {
    let f = Fixture::new();
    set(&f.monitor.exit_after, Duration::from_secs(5));
    let o = f.with_priority("AboveNormal").with_priority_keeper_interval(Duration::from_millis(20));

    let result = thread::scope(|s| {
        let session = s.spawn(|| play(&o, &competitive()));
        wait_for(|| !f.optimizer.reasserted_profiles.lock().unwrap().is_empty());

        assert_eq!(f.optimizer.reasserted_profiles.lock().unwrap()[0].priority, ProcessPriorityLevel::AboveNormal);

        f.optimizer.release_gate();
        f.monitor.end_game_now();
        session.join().unwrap()
    });
    assert!(result.success);
}

#[test]
fn attach_priority_keeper_runs_for_the_attached_session_too() {
    let f = Fixture::new();
    set(&f.monitor.exit_after, Duration::from_secs(5));
    let o = f.orchestrator().with_priority_keeper_interval(Duration::from_millis(20));

    let result = thread::scope(|s| {
        let session = s.spawn(|| attach(&o, 4242, false));
        wait_for(|| !f.optimizer.reasserted.lock().unwrap().is_empty());
        assert_eq!(get(&f.optimizer.reasserted), [4242]);

        f.optimizer.release_gate();
        f.monitor.end_game_now();
        session.join().unwrap()
    });
    assert!(result.success);
}

#[test]
fn run_session_profile_without_process_tuning_starts_no_keeper() {
    let f = Fixture::new();
    f.optimizer.no_snapshot.store(true, Ordering::SeqCst);
    set(&f.monitor.exit_after, Duration::from_millis(200));
    let o = f.orchestrator().with_priority_keeper_interval(Duration::from_millis(20));

    let result = play(&o, &competitive());

    // Nothing was applied, so there is nothing to keep correcting.
    assert!(result.success);
    assert!(get(&f.optimizer.reasserted).is_empty());
}

#[test]
fn stop_while_the_game_runs_ends_the_session_and_saves_it() {
    let f = Fixture::new();
    f.metrics.available.store(true, Ordering::SeqCst);
    set(&f.monitor.exit_after, Duration::from_secs(60));
    let o = f.orchestrator();

    let (ended, result) = thread::scope(|s| {
        let session = s.spawn(|| play(&o, &competitive()));
        wait_for(|| f.network.started.load(Ordering::SeqCst));
        let ended = o.stop(Duration::from_secs(10));
        (ended, session.join().unwrap())
    });

    // The game is still up, and the session ended as if it had exited: recorded, not cancelled.
    assert!(ended);
    assert!(!o.is_session_active());
    assert!(result.success);
    assert!(result.session.is_some());
    assert_eq!(f.saved(), 1);
    assert!(f.metrics.stopped.load(Ordering::SeqCst));
    assert!(f.network.stopped.load(Ordering::SeqCst));

    // Everything was put back, once, and no snapshot is left to ask about at the next start. The
    // virtual display goes off although the game is still up.
    assert_eq!(f.power.restores(), 1);
    assert_eq!(f.vdd.entries("restoreOriginal"), 1);
    assert_eq!(f.vdd.entries("disable"), 1);
    assert!(!f.vdd.is_active());
    assert_eq!(get(&f.optimizer.restored), [4242]);
    assert!(!f.pending());
}

#[test]
fn stop_before_the_game_is_up_cancels_and_restores() {
    let f = Fixture::new();
    f.monitor.game_still_loading.store(true, Ordering::SeqCst);
    let o = f.orchestrator();
    let reports = record_progress(&o);

    let result = thread::scope(|s| {
        let session = s.spawn(|| play(&o, &competitive()));
        wait_for(|| count(&f.launcher.launch_calls) == 1);
        // Checked before the session is joined: a stop that did not end it must fail here, not
        // leave the test waiting on a session that never returns.
        assert!(o.stop(Duration::from_secs(10)));
        session.join().unwrap()
    });

    // Nothing was played, so there is nothing to record; the half-applied profile came off, and so
    // did the virtual display that came on at PLAY.
    assert_eq!(code(&result), Some("CANCELLED"));
    // The end is reported as a cancel, so the step list does not tick off the wait for the game.
    assert_eq!(
        get(&reports).last(),
        Some(&LaunchProgress { phase: LaunchPhase::Completed, message: "Cancelled. Settings restored.".into(), skipped: true })
    );
    assert_eq!(f.saved(), 0);
    assert_eq!(f.power.restores(), 1);
    assert_eq!(f.vdd.entries("disable"), 1);
    assert!(!f.vdd.is_active());
    assert!(!f.pending());
}

#[test]
fn stop_the_session_it_ended_cannot_be_attached_to_again() {
    let f = Fixture::new();
    set(&f.monitor.exit_after, Duration::from_secs(60));
    let o = Arc::new(f.orchestrator());
    // What watch mode does when a session ends with the game still on screen: one attach per run.
    let attach_run: Arc<Mutex<Option<thread::JoinHandle<LaunchResult>>>> = Arc::default();
    let (slot, weak) = (attach_run.clone(), Arc::downgrade(&o));
    o.add_session_ended_handler(Box::new(move |_| {
        let mut slot = slot.lock().unwrap();
        if slot.is_none()
            && let Some(o) = weak.upgrade()
        {
            *slot = Some(thread::spawn(move || attach(&o, 4242, false)));
        }
    }));

    let result = thread::scope(|s| {
        let session = s.spawn(|| play(&o, &competitive()));
        wait_for(|| f.network.started.load(Ordering::SeqCst));
        o.stop(Duration::from_secs(10));
        session.join().unwrap()
    });

    assert!(result.success);
    let attached = attach_run.lock().unwrap().take().expect("an attach was tried").join().unwrap();
    assert!(!attached.success);
    // The profile went on once and came off once, and stayed off.
    assert_eq!(f.optimizer.applied.lock().unwrap().len(), 1);
    assert_eq!(f.power.restores(), 1);
    assert_eq!(f.saved(), 1);
    assert!(!f.pending());
}

#[test]
fn stop_with_no_session_returns_at_once_and_refuses_the_next_one() {
    let f = Fixture::new();
    let o = f.orchestrator();
    let sessions_ended = Arc::new(Mutex::new(0));
    let n = sessions_ended.clone();
    o.add_session_ended_handler(Box::new(move |_| *n.lock().unwrap() += 1));

    assert!(o.stop(Duration::from_secs(10)));
    let result = play(&o, &competitive());

    // Turned away at the door: no session ran, so none ended and nothing was restored.
    assert!(!result.success);
    assert_eq!(*sessions_ended.lock().unwrap(), 0);
    assert_eq!(count(&f.launcher.launch_calls), 0);
    assert!(f.power_log().is_empty());
}

#[test]
fn run_session_cancelled_while_the_game_runs_restores_and_records_nothing() {
    let f = Fixture::new();
    set(&f.monitor.exit_after, Duration::from_secs(60));
    let o = f.orchestrator();
    let cancel = Cancel::new();

    let result = thread::scope(|s| {
        let session = s.spawn(|| o.run_session(&competitive(), LaunchKind::Play, true, &cancel));
        wait_for(|| f.network.started.load(Ordering::SeqCst));
        cancel.cancel();
        session.join().unwrap()
    });

    // The Cancel button: a stop asked for by the player is not a session to keep. The virtual
    // display that came on with the game goes off with the rest.
    assert_eq!(code(&result), Some("CANCELLED"));
    assert_eq!(f.saved(), 0);
    assert_eq!(f.power.restores(), 1);
    assert!(has(&f.vdd_log(), "enable"));
    assert!(!f.vdd.is_active());
    assert!(!f.pending());
}

#[test]
fn a_session_records_what_boost_did_during_it() {
    let f = Fixture::new();
    let settings = f.settings(AppSettings::default());
    settings.update(|s| AppSettings { boost_enabled: true, boost_timer_resolution_enabled: true, ..s }).unwrap();
    let boost = Arc::new(BoostSessionRecorder::new());
    boost.observe(crate::boost::features::TIMER, true);

    let result = play(&f.with(|s| {
        s.settings = Some(settings);
        s.boost = Some(boost.clone());
    }), &competitive());

    let record = result.session.unwrap().boost.unwrap();
    assert!(record.on.iter().any(|k| k == "timer"));
    assert_eq!(record.applied, ["timer"]);
}

fn start_watch_mode(f: &Fixture, o: &Arc<LaunchOrchestrator>, presence: Arc<GamePresenceService>) -> Arc<GameWatchService> {
    set(&f.monitor.tracked, vec![emulator(4242)]);
    let settings = f.settings(AppSettings { enable_watch_mode: true, ..Default::default() });
    let watch = Arc::new(GameWatchService::new(
        presence,
        f.monitor.clone(),
        o.clone(),
        settings,
        Arc::new(ProfileService::new(&f.paths, &f.store)),
        Arc::new(FakeElevationBroker::default()),
    ));
    watch.start().unwrap();
    watch
}

#[test]
fn watch_mode_a_session_ends_because_the_game_closed_is_not_attached_to_again() {
    let f = Fixture::new();
    // The window has gone and the emulator is still up. Presence only drops "in game" three polls
    // later, so for those seconds it still tells of a running game.
    set(&f.monitor.game_state, GameRuntimeState::Starting);
    let presence = Arc::new(GamePresenceService::new(f.monitor.clone()));
    presence.apply_state(GameRuntimeState::Running, crate::json::unix_ticks_now());
    let o = Arc::new(f.orchestrator());
    let watch = start_watch_mode(&f, &o, presence);
    let attached = Arc::new(Mutex::new(false));
    let a = attached.clone();
    watch.add_watch_session_started_handler(Box::new(move |_| *a.lock().unwrap() = true));

    play(&o, &competitive());
    wait_for(|| count(&f.monitor.game_state_reads) > 0);
    // An attach would be under way by now; there is nothing else to wait on for one not coming.
    thread::sleep(Duration::from_millis(100));

    assert!(!*attached.lock().unwrap());
    assert_eq!(f.saved(), 1);
}

#[test]
fn watch_mode_a_session_ends_with_the_game_still_up_attaches_to_it() {
    let f = Fixture::new();
    // The other way round: the sweep sees the game on screen, and presence, which looks half as
    // often, has not reported it yet.
    set(&f.monitor.game_state, GameRuntimeState::Running);
    let o = Arc::new(f.orchestrator());
    let watch = start_watch_mode(&f, &o, Arc::new(GamePresenceService::new(f.monitor.clone())));
    let watched: Arc<Mutex<Option<LaunchResult>>> = Arc::default();
    let w = watched.clone();
    watch.add_watch_session_ended_handler(Box::new(move |r| set(&w, Some(r.clone()))));

    play(&o, &competitive());
    wait_for(|| watched.lock().unwrap().is_some());

    let watched = get(&watched).unwrap();
    assert!(watched.success);
    assert_eq!(watched.session.unwrap().launch_kind, LaunchKind::Watch);
    assert_eq!(f.saved(), 2);
}
