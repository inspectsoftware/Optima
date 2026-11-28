//! AppServices.cs: every service of the app, built once in `AppContext::build` and held in an
//! `Arc`. No container: the wiring is this one function, in the order the constructors need.
//! Everything here is `Send + Sync` and may be used from any thread; nothing touches a window.
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use optima_core::abstractions::*;
use optima_core::boost::BoostSessionRecorder;
use optima_core::configuration::{AppPaths, JsonStore, ProfileService, SettingsService};
use optima_core::crashes::{CrashSentinel, GpgLogReader};
use optima_core::detection::{GameDetectionEngine, RulesProvider};
use optima_core::error::{Cancel, Error};
use optima_core::health::checks::*;
use optima_core::health::clock::{Clock, local_clock};
use optima_core::health::repairs::{DiscardDisplayRestoreRepair, RestartPlatformRepair, RetryRestoreRepair, StartPlatformRepair};
use optima_core::health::{HealthLaunchSupport, IssueEngine, IssueStateFile, RepairAction, RepairEnvironment, RepairRunner};
use optima_core::launch::*;
use optima_core::models::{AppSettings, LaunchKind, LaunchProfile};
use optima_core::monitoring::{GamePresence, GamePresenceService};
use optima_core::protection::ShieldLoader;
use optima_core::recovery::{DEFAULT_RETRY_DELAY, RecoveryService as Recovery};
use optima_core::session_store::SqliteSessionStore;
use optima_core::stats::{CopsApiClient, FetchProfile, SessionStatsEnricher};
use optima_core::updates::UpdateService;
use optima_win::driver::installer::BUNDLED_DRIVER_FOLDER;
use optima_win::driver::{MockVirtualDisplayProvider, MttVddProvider, SelectingVirtualDisplayProvider, VddDriverInstaller};
use optima_win::elevation::{ElevationBrokerClient, HELPER_EXE};
use optima_win::launchers::{BootstrapperExeLauncher, CustomCommandLauncher, ProtocolUriLauncher, ShortcutLauncher};
use optima_win::monitoring::{EtwMetricsProviderClient, HardwareMonitor, MockMetricsProvider, NetworkQualityMonitor, StandbyCleanerService};
use optima_win::pnp::PnpDeviceLocator;
use optima_win::probes::*;
use optima_win::services::*;

use crate::services::{EnableHypervisorRepair, FirstRunFix, PlayerSwitcher, RepairService};
use crate::tray::{RAW_MOUSE, RawMouseMeter};

/// RepairMoment.WindowVisible: the main window is on screen (not in the tray, not minimized),
/// kept where the repair policy's thread can read it.
pub static WINDOW_VISIBLE: AtomicBool = AtomicBool::new(false);

type SettingsHandler = Box<dyn Fn(&AppSettings) + Send + Sync>;

/// SettingsService with the C# `SettingsChanged` event: the core's `update` returns whether it
/// changed, and this publishes it. Everything that changes settings goes through `update` here,
/// so the theme, the tray, Discord and the rest hear it.
pub struct Settings {
    pub service: Arc<SettingsService>,
    handlers: Mutex<Vec<SettingsHandler>>,
}

impl Settings {
    /// The settings, loaded on first use. A file that cannot be read is the defaults, logged.
    pub fn get(&self) -> AppSettings {
        self.service.get().unwrap_or_else(|e| {
            tracing::warn!(error = %e, "The settings could not be read; using the defaults");
            AppSettings::default()
        })
    }

    pub fn update(&self, mutate: impl FnOnce(AppSettings) -> AppSettings) -> io::Result<AppSettings> {
        let (settings, changed) = self.service.update(mutate)?;
        if changed {
            for handler in self.handlers.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                handler(&settings);
            }
        }
        Ok(settings)
    }

    /// Hears every change, on the thread that made it. Hand UI work to the event loop.
    pub fn on_changed(&self, handler: impl Fn(&AppSettings) + Send + Sync + 'static) {
        self.handlers.lock().unwrap_or_else(|e| e.into_inner()).push(Box::new(handler));
    }
}

pub type Relaunch = Box<dyn Fn(&LaunchProfile) + Send + Sync>;

#[allow(dead_code, reason = "the pages' half of the shell's API: their agents call it")]
pub struct AppContext {
    pub paths: AppPaths,
    pub store: Arc<JsonStore>,
    pub settings: Arc<Settings>,
    pub profiles: Arc<ProfileService>,
    pub rules: RulesProvider,
    /// The local time (DateTimeOffset.Now) for the health module's cards and reports.
    pub clock: Clock,

    pub detector: Arc<dyn GameDetector>,
    pub display: Arc<dyn DisplayService>,
    pub system_info: Arc<dyn SystemInfoService>,
    pub power: Arc<dyn PowerProfileService>,
    pub process_monitor: Arc<dyn ProcessMonitor>,
    pub process_optimizer: Arc<dyn ProcessOptimizer>,
    pub timer_resolution: Arc<dyn TimerResolution>,
    pub game_terminator: Arc<dyn GameTerminator>,
    pub tweaks: Arc<dyn TweakService>,
    pub cleanup: Arc<dyn BackgroundCleanupService>,
    pub platform: Arc<dyn PlatformControl>,
    pub host_tuning: Arc<dyn HostTuningProbe>,
    pub elevation: Arc<dyn ElevationBroker>,
    pub devices: Arc<PnpDeviceLocator>,
    /// The provider choice (MTT driver, or the mock): what everything else calls the virtual display.
    pub virtual_display: Arc<SelectingVirtualDisplayProvider>,
    pub driver: Arc<dyn DriverInstaller>,
    pub recovery: Arc<dyn RecoveryService>,

    pub session_store: Arc<dyn SessionStore>,
    pub metrics: Arc<dyn PerformanceMetricsProvider>,
    /// `metrics` when it is the real capture (none with the mock): PLAY asks it for the helper.
    pub capture: Option<Arc<EtwMetricsProviderClient>>,
    pub network: Arc<dyn optima_core::abstractions::NetworkQualityMonitor>,
    pub hardware: Arc<dyn PerformanceMonitor>,
    pub boost_recorder: Arc<BoostSessionRecorder>,
    pub orchestrator: Arc<LaunchOrchestrator>,
    pub presence: Arc<GamePresenceService>,
    pub watch: Arc<GameWatchService>,
    pub crash_sentinel: Arc<CrashSentinel>,
    pub crash_relaunch: Arc<CrashAutoRelaunchService>,
    /// What a crash relaunch runs. The PLAY page puts its own in (it shows the steps); until it
    /// does, the session runs here without a page.
    pub relaunch: Arc<Mutex<Option<Relaunch>>>,
    pub session_tweaks: Arc<SessionTweakService>,
    pub priority_guard: Arc<PriorityGuardService>,
    pub timer_service: Arc<TimerResolutionService>,
    pub demotion: Arc<BackgroundDemotionService>,
    pub extras: Arc<GameExtrasService>,
    pub wifi: Arc<WifiScanService>,
    pub standby_cleaner: Arc<StandbyCleanerService>,
    pub shield: Arc<ShieldLoader>,
    pub enricher: Arc<SessionStatsEnricher>,

    pub issues: Arc<IssueEngine>,
    pub repairs: Arc<RepairRunner>,
    pub launch_support: Arc<HealthLaunchSupport>,

    pub players: Arc<PlayerSwitcher>,
    pub repair_service: Arc<RepairService>,
    pub first_run_fix: Arc<FirstRunFix>,
    pub updates: Arc<UpdateService<'static>>,
    pub raw_mouse: &'static RawMouseMeter,
    /// Set once Optima is leaving: loops the app started end on it.
    pub stopping: Cancel,
}

/// Where Optima.exe is: the helper, the Shield and the driver folder sit beside it.
pub fn app_directory() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())).unwrap_or_default()
}

/// The real per-user folder, whatever folder this run was told to use: the Shield module looks
/// there itself (AppServices.cs).
fn real_data_directory() -> PathBuf {
    PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("Optima")
}

impl AppContext {
    /// Builds everything; starts nothing (the shell starts the loops once the window is up).
    pub fn build(paths: AppPaths, announce: optima_core::health::Announce) -> Arc<Self> {
        let store = Arc::new(JsonStore::new());
        let settings = Arc::new(Settings { service: Arc::new(SettingsService::new(&paths, &store)), handlers: Mutex::default() });
        let profiles = Arc::new(ProfileService::new(&paths, &store));
        let rules: RulesProvider = {
            let s = settings.service.clone();
            Arc::new(move || s.detection_rules().map_err(Error::from))
        };
        let clock = local_clock(crate::win::local_offset);

        let detector: Arc<dyn GameDetector> = Arc::new(GameDetectionEngine {
            registry: Arc::new(WindowsRegistryProbe),
            fs: Arc::new(WindowsFileSystemProbe),
            processes: Arc::new(WindowsProcessProbe),
            shortcuts: Arc::new(LnkShortcutResolver),
            rules: rules.clone(),
            expand_environment: Box::new(optima_win::native::expand_environment),
        });
        let display: Arc<dyn DisplayService> = Arc::new(WindowsDisplayService::new());
        let system_info: Arc<dyn SystemInfoService> = Arc::new(WindowsSystemInfoService::new(display.clone()));
        let power: Arc<dyn PowerProfileService> = Arc::new(WindowsPowerProfileService::new());
        let process_monitor: Arc<dyn ProcessMonitor> = Arc::new(WindowsProcessMonitor::new(rules.clone()));
        let process_optimizer: Arc<dyn ProcessOptimizer> = Arc::new(WindowsProcessOptimizer::new());
        let timer_resolution: Arc<dyn TimerResolution> = Arc::new(WindowsTimerResolution::new());
        let demoter: Arc<dyn BackgroundDemoter> = Arc::new(WindowsBackgroundDemoter::new());
        let game_extras: Arc<dyn GameExtras> = Arc::new(WindowsGameExtras::new());
        let wifi_pause: Arc<dyn WifiScanPause> = Arc::new(WindowsWifiScanPause::new());
        let game_terminator: Arc<dyn GameTerminator> = Arc::new(WindowsGameTerminator::new(rules.clone()));
        let elevation: Arc<dyn ElevationBroker> = Arc::new(ElevationBrokerClient::new());
        let tweaks: Arc<dyn TweakService> = Arc::new(WindowsTweakService::new(elevation.clone(), paths.clone(), (*store).clone()));
        let cleanup: Arc<dyn BackgroundCleanupService> = Arc::new(WindowsBackgroundCleanupService::new());
        let platform: Arc<dyn PlatformControl> = Arc::new(WindowsPlatformControl::new(detector.clone(), rules.clone()));
        let host_tuning: Arc<dyn HostTuningProbe> = Arc::new(WindowsHostTuningProbe::new());
        let devices = Arc::new(PnpDeviceLocator::new());

        let mtt = Arc::new(MttVddProvider::new(display.clone(), elevation.clone(), devices.clone(), settings.service.clone(), paths.clone()));
        let virtual_display = Arc::new(SelectingVirtualDisplayProvider::new(mtt, Arc::new(MockVirtualDisplayProvider::new()), settings.service.clone()));
        let driver: Arc<dyn DriverInstaller> = Arc::new(VddDriverInstaller::new(elevation.clone(), devices.clone(), settings.service.clone()));
        let recovery: Arc<dyn RecoveryService> = Arc::new(Recovery::new(
            paths.clone(),
            store.clone(),
            display.clone(),
            power.clone(),
            virtual_display.clone(),
            process_optimizer.clone(),
            DEFAULT_RETRY_DELAY,
        ));

        // The stale-restore check asks whether a session runs, and the session is built after the
        // checks: it looks the orchestrator up when it runs.
        let orchestrator_cell: Arc<OnceLock<Arc<LaunchOrchestrator>>> = Arc::default();
        let session_active = {
            let cell = orchestrator_cell.clone();
            move || cell.get().is_some_and(|o| o.is_session_active())
        };
        let resources: Arc<dyn ResourceProbe> = Arc::new(WindowsResourceProbe);
        let selected_profile: SelectedProfile = {
            let (s, p) = (settings.service.clone(), profiles.clone());
            Box::new(move || Ok(p.profile(&s.get()?.selected_profile_name)?))
        };
        let checks: Vec<Arc<dyn DiagnosticCheck>> = vec![
            Arc::new(VirtualizationCheck::new(system_info.clone())),
            Arc::new(WindowsHypervisorCheck::new(system_info.clone())),
            Arc::new(GooglePlayGamesCheck::new(detector.clone())),
            Arc::new(CriticalOpsCheck::new(detector.clone())),
            Arc::new(VirtualDriverCheck::new(virtual_display.clone(), driver.clone(), BUNDLED_DRIVER_FOLDER)),
            Arc::new(RefreshRateCheck::new(display.clone())),
            Arc::new(GpuDriverCheck::new(system_info.clone())),
            Arc::new(DiskSpaceCheck::new(resources.clone())),
            Arc::new(AdminPermissionsCheck::new(elevation.clone(), app_directory().join(HELPER_EXE))),
            Arc::new(OptimaOverheadCheck::new(resources)),
            Arc::new(PowerPlanCheck::new(selected_profile, power.clone())),
            Arc::new(MemoryIntegrityCheck::new(host_tuning.clone())),
            Arc::new(HypervisorSchedulerCheck::new(host_tuning.clone())),
            Arc::new(GpuInterruptModeCheck::new(host_tuning.clone())),
            Arc::new(StaleDisplayRestoreCheck::new(&paths, session_active.clone(), clock.clone())),
        ];
        let issues = Arc::new(IssueEngine::new(IssueStateFile::new(store.clone(), paths.issues_file.clone()), checks, clock.clone()));
        let launch_support = Arc::new(HealthLaunchSupport::new(issues.clone(), virtual_display.clone(), clock.clone()));

        let capture = (!settings.get().use_mock_metrics_provider).then(|| Arc::new(EtwMetricsProviderClient::new(elevation.clone(), settings.service.clone())));
        let metrics: Arc<dyn PerformanceMetricsProvider> = match &capture {
            Some(capture) => capture.clone(),
            None => Arc::new(MockMetricsProvider::new(optima_core::json::unix_ticks_now() as u64)),
        };
        let network: Arc<dyn optima_core::abstractions::NetworkQualityMonitor> =
            Arc::new(NetworkQualityMonitor::new(Arc::new(WindowsEndpointDiscovery::new()), settings.service.clone()));
        let session_store: Arc<dyn SessionStore> = Arc::new(SqliteSessionStore::new(&paths));
        let boost_recorder = Arc::new(BoostSessionRecorder::new());
        let orchestrator = Arc::new(LaunchOrchestrator::new(LaunchServices {
            detector: detector.clone(),
            launchers: vec![
                Arc::new(ProtocolUriLauncher),
                Arc::new(BootstrapperExeLauncher::new(detector.clone())),
                Arc::new(ShortcutLauncher),
                Arc::new(CustomCommandLauncher::new(rules.clone())),
            ],
            virtual_display: virtual_display.clone(),
            display_service: display.clone(),
            power: power.clone(),
            process_monitor: process_monitor.clone(),
            process_optimizer: process_optimizer.clone(),
            cleanup: cleanup.clone(),
            recovery: recovery.clone(),
            metrics: metrics.clone(),
            network: network.clone(),
            session_store: session_store.clone(),
            tweaks: tweaks.clone(),
            settings: Some(settings.service.clone()),
            support: Some(launch_support.clone()),
            elevation: Some(elevation.clone()),
            driver: Some(driver.clone()),
            boost: Some(boost_recorder.clone()),
        }));
        let _ = orchestrator_cell.set(orchestrator.clone());

        let presence = Arc::new(GamePresenceService::new(process_monitor.clone()));
        let watch = Arc::new(GameWatchService::new(
            presence.clone(),
            process_monitor.clone(),
            orchestrator.clone(),
            settings.service.clone(),
            profiles.clone(),
            elevation.clone(),
        ));
        let crash_sentinel = Arc::new(CrashSentinel::new(
            GpgLogReader::for_current_user(),
            paths.crashes_directory.clone(),
            rules.clone(),
            crate::win::local_offset,
            optima_win::native::version_string(),
        ));
        let relaunch: Arc<Mutex<Option<Relaunch>>> = Arc::default();
        let crash_relaunch = Arc::new(CrashAutoRelaunchService::new(settings.service.clone(), {
            let (hook, orchestrator) = (relaunch.clone(), orchestrator.clone());
            Box::new(move |profile| match hook.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                Some(run) => run(profile),
                None => {
                    orchestrator.run_session(profile, LaunchKind::Play, false, &Cancel::new());
                }
            })
        }));
        let boost_settings = || -> SettingsSource {
            let s = settings.service.clone();
            Box::new(move || s.current().map(|s| s.boost_effective()))
        };
        let session_tweaks = Arc::new(SessionTweakService::new(tweaks.clone(), presence.clone()));
        let priority_guard = Arc::new(PriorityGuardService::new(
            process_monitor.clone(),
            process_optimizer.clone(),
            boost_settings(),
            Box::new(session_active.clone()),
            PRIORITY_GUARD_INTERVAL,
        ));
        let timer_service = Arc::new(TimerResolutionService::new(timer_resolution.clone(), process_monitor.clone(), presence.clone(), boost_settings()));
        let demotion = Arc::new(BackgroundDemotionService::new(
            demoter,
            process_optimizer.clone(),
            presence.clone(),
            boost_settings(),
            (*store).clone(),
            paths.root.join("boost-demoted.json"),
            DEMOTION_INTERVAL,
        ));
        let remember_game_path = {
            let s = settings.clone();
            Box::new(move |path: &str| {
                let path = path.to_string();
                if let Err(e) = s.update(|x| AppSettings { boost_game_path: Some(path), ..x }) {
                    tracing::warn!(error = %e, "The game's path could not be saved");
                }
            })
        };
        let extras = Arc::new(
            GameExtrasService::new(
                game_extras,
                process_monitor.clone(),
                presence.clone(),
                boost_settings(),
                remember_game_path,
                (*store).clone(),
                paths.root.join("boost-coreparking.json"),
            )
            .with_stored_settings(settings.service.clone()),
        );
        let wifi = Arc::new(WifiScanService::new(wifi_pause, presence.clone(), boost_settings(), WIFI_SCAN_INTERVAL));
        let standby_cleaner = Arc::new(StandbyCleanerService::new(elevation.clone(), presence.clone(), boost_settings()));
        let shield = Arc::new(ShieldLoader::new(
            elevation.clone(),
            &app_directory(),
            &real_data_directory(),
            Box::new(crate::services::run_shield),
            Box::new(crate::win::account_is_administrator),
            Box::new(optima_core::json::unix_ticks_now),
            crate::services::shield_bundled(),
        ));
        // The automatic enrichment and the Sessions page's refresh resolve the player the same way.
        let fetch: FetchProfile<'static> = Box::new(|ign, account_id, _cancel| {
            let lookup = CopsApiClient::new(optima_core::net::shared()).lookup_player(ign, account_id);
            if lookup.is_found() { lookup.profile } else { None }
        });
        let enricher = Arc::new(SessionStatsEnricher::new(settings.service.clone(), session_store.clone(), fetch));
        let hardware: Arc<dyn PerformanceMonitor> = Arc::new(HardwareMonitor::new());

        let first_run_fix = Arc::new(FirstRunFix::new(elevation.clone(), system_info.clone(), detector.clone()));
        let actions: Vec<Arc<dyn RepairAction>> = vec![
            Arc::new(StartPlatformRepair::new(platform.clone())),
            Arc::new(RestartPlatformRepair::new(platform.clone())),
            Arc::new(RetryRestoreRepair::new(recovery.clone())),
            Arc::new(DiscardDisplayRestoreRepair::new(&paths)),
            Arc::new(EnableHypervisorRepair { fix: first_run_fix.clone() }),
        ];
        // Asked for at every decision: a repair must see the moment it runs in.
        let environment = {
            let (s, presence, elevation) = (settings.service.clone(), presence.clone(), elevation.clone());
            let session_active = session_active.clone();
            move || RepairEnvironment {
                mode: s.current().map(|s| s.auto_repair).unwrap_or(optima_core::models::AutoRepairMode::Escalate),
                game_running: session_active() || presence.current() != GamePresence::NotRunning,
                window_visible: WINDOW_VISIBLE.load(Ordering::SeqCst),
                helper_connected: elevation.is_connected(),
                elevation_declined_this_run: elevation.last_start_failure() == ElevationStartFailure::Declined,
            }
        };
        let repairs = Arc::new(RepairRunner::new(issues.clone(), actions, environment, clock.clone(), Some(announce)));

        let players = Arc::new(PlayerSwitcher::new(settings.clone()));
        let repair_service = Arc::new(RepairService::new(detector.clone(), platform.clone(), settings.clone(), paths.clone()));
        let updates = Arc::new(UpdateService::new(&paths, optima_core::net::shared()));

        // A change of provider in Settings takes effect without a restart.
        {
            let vd = virtual_display.clone();
            settings.on_changed(move |_| vd.settings_changed());
        }

        Arc::new(Self {
            paths,
            store,
            settings,
            profiles,
            rules,
            clock,
            detector,
            display,
            system_info,
            power,
            process_monitor,
            process_optimizer,
            timer_resolution,
            game_terminator,
            tweaks,
            cleanup,
            platform,
            host_tuning,
            elevation,
            devices,
            virtual_display,
            driver,
            recovery,
            session_store,
            metrics,
            capture,
            network,
            hardware,
            boost_recorder,
            orchestrator,
            presence,
            watch,
            crash_sentinel,
            crash_relaunch,
            relaunch,
            session_tweaks,
            priority_guard,
            timer_service,
            demotion,
            extras,
            wifi,
            standby_cleaner,
            shield,
            enricher,
            issues,
            repairs,
            launch_support,
            players,
            repair_service,
            first_run_fix,
            updates,
            raw_mouse: &RAW_MOUSE,
            stopping: Cancel::new(),
        })
    }

    /// A game is up or a session runs: what updates, repairs and the like must not interrupt.
    pub fn game_running(&self) -> bool {
        self.orchestrator.is_session_active() || self.presence.current() != GamePresence::NotRunning
    }
}
