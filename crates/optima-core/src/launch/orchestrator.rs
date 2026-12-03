//! The session pipeline (LaunchOrchestrator.cs): validate, snapshot, apply the profile, the virtual
//! display, launch, detect the runtime, monitor, wait for the exit, restore, session stats. The
//! virtual display comes on before the game is launched, so the game finds it at its start, and
//! goes off again with the restore when it exits, is killed, or the session ends.
//!
//! A session blocks the caller's thread from `run_session` / `attach_to_running_game` to its end;
//! the app runs it on a worker. Progress comes through `add_progress_handler`, on that thread.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use tracing::{debug, error, info, warn};

use super::lock;
use crate::abstractions::{
    BackgroundCleanupService, DisplayService, DriverInstaller, DriverState, ElevationBroker, ElevationStartFailure, GameDetector, GameLauncher,
    Handler, LaunchSupport, NetworkQualityMonitor, PerformanceMetricsProvider, PowerProfileService, ProcessMonitor, ProcessOptimizer,
    RecoveryService, SessionStore, TrackedProcessKind, TweakService, VirtualDisplayProvider,
};
use crate::boost::BoostSessionRecorder;
use crate::configuration::{SettingsService, profile_hash};
use crate::error::{Cancel, Error, Result, UserFriendlyError};
use crate::health::ExceptionDetail;
use crate::json::Stamp;
use crate::models::{
    AppSettings, DisplayProfile, LaunchKind, LaunchProfile, NetworkQualityStats, PerformanceProfile, PowerPlanKind, ProcessPriorityLevel,
    ProcessStateSnapshot, SessionRecord, SessionStats, SystemStateSnapshot, TweakStatus,
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LaunchPhase {
    #[default]
    Idle,
    Validating,
    ApplyingPerformanceProfile,
    ConfiguringDisplay,
    StartingPlatform,
    WaitingForGame,
    Monitoring,
    Restoring,
    Completed,
    Failed,
}

/// `skipped`: the step the phase names was given up on and the session carries on without it.
/// Reported after the phase itself, so the step list can show the step as not done rather than
/// done. On `Completed` it means the session was cancelled, and the step it was in the middle of
/// never finished.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchProgress {
    pub phase: LaunchPhase,
    pub message: String,
    pub skipped: bool,
}

/// Something a session went without: a step that failed and was not worth stopping the launch for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchWarning {
    pub code: String,
    pub title: String,
    pub detail: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LaunchResult {
    pub success: bool,
    pub error: Option<UserFriendlyError>,
    pub session: Option<SessionRecord>,
    /// What the session went without. A session can succeed and still carry these.
    pub warnings: Vec<LaunchWarning>,
}

impl LaunchResult {
    fn fail(code: &str, title: &str, explanation: &str, fixes: &[&str]) -> Self {
        Self { error: Some(UserFriendlyError::new(code, title, explanation, fixes)), ..Self::default() }
    }
}

/// What a session works with (the C# constructor's parameters). The optional ones may be left out:
/// a launch without them behaves as one without settings, checks, helper, driver or Boost.
pub struct LaunchServices {
    pub detector: Arc<dyn GameDetector>,
    /// Tried in their `order`.
    pub launchers: Vec<Arc<dyn GameLauncher>>,
    pub virtual_display: Arc<dyn VirtualDisplayProvider>,
    pub display_service: Arc<dyn DisplayService>,
    pub power: Arc<dyn PowerProfileService>,
    pub process_monitor: Arc<dyn ProcessMonitor>,
    pub process_optimizer: Arc<dyn ProcessOptimizer>,
    pub cleanup: Arc<dyn BackgroundCleanupService>,
    pub recovery: Arc<dyn RecoveryService>,
    pub metrics: Arc<dyn PerformanceMetricsProvider>,
    pub network: Arc<dyn NetworkQualityMonitor>,
    pub session_store: Arc<dyn SessionStore>,
    pub tweaks: Arc<dyn TweakService>,
    pub settings: Option<Arc<SettingsService>>,
    pub support: Option<Arc<dyn LaunchSupport>>,
    pub elevation: Option<Arc<dyn ElevationBroker>>,
    pub driver: Option<Arc<dyn DriverInstaller>>,
    pub boost: Option<Arc<BoostSessionRecorder>>,
}

/// How often the session re-asserts the applied profile on the game process by default.
pub const DEFAULT_PRIORITY_KEEPER_INTERVAL: Duration = Duration::from_secs(10);

/// How long the display step waits by default for an administrator prompt not answered yet.
pub const DEFAULT_DISPLAY_HELPER_WAIT: Duration = Duration::from_secs(20);

const GAME_START_TIMEOUT: Duration = Duration::from_secs(180);

/// The elevated helper's answer, asked for before the game started: (started, driver missing).
type HelperAnswer = mpsc::Receiver<Result<(bool, bool)>>;

/// Mutable per-session state, so the failure paths always restore the latest snapshot.
struct SessionContext {
    snapshot: SystemStateSnapshot,
    metrics_started: bool,
    warnings: Vec<LaunchWarning>,
    /// The elevated helper the virtual display needs; none when the session asked for none.
    display_helper: Option<HelperAnswer>,
}

pub struct LaunchOrchestrator {
    s: LaunchServices,
    running: AtomicBool,
    /// Set once, by `stop`, when Optima is closing. Every session's cancel follows it and it is
    /// never reset: nothing may start a session in a process that is leaving.
    stop: Cancel,
    /// The phase last reported. One session runs at a time, so a single field is enough for the
    /// catch-all to say where a failure it knows nothing else about happened.
    phase: Mutex<LaunchPhase>,
    progress_handlers: Mutex<Vec<Handler<LaunchProgress>>>,
    ended_handlers: Mutex<Vec<Handler<()>>>,
    priority_keeper_interval: Duration,
    display_helper_wait: Duration,
}

impl LaunchOrchestrator {
    pub fn new(mut services: LaunchServices) -> Self {
        services.launchers.sort_by_key(|l| l.order());
        Self {
            s: services,
            running: AtomicBool::new(false),
            stop: Cancel::new(),
            phase: Mutex::new(LaunchPhase::Idle),
            progress_handlers: Mutex::default(),
            ended_handlers: Mutex::default(),
            priority_keeper_interval: DEFAULT_PRIORITY_KEEPER_INTERVAL,
            display_helper_wait: DEFAULT_DISPLAY_HELPER_WAIT,
        }
    }

    /// The keeper's wake-up interval. Anything on Windows can change a process's scheduling class
    /// or power-throttling state while a game runs, so the session corrects the game process for as
    /// long as it lives instead of trusting the one application at the start.
    pub fn with_priority_keeper_interval(mut self, interval: Duration) -> Self {
        self.priority_keeper_interval = interval;
        self
    }

    /// How long the display step waits for an administrator prompt the player has not answered
    /// yet. PLAY holds the launch while it waits; a game found running is neither tuned nor watched.
    pub fn with_display_helper_wait(mut self, wait: Duration) -> Self {
        self.display_helper_wait = wait;
        self
    }

    /// Every phase as it is reached, on the session's thread.
    pub fn add_progress_handler(&self, handler: Handler<LaunchProgress>) {
        lock(&self.progress_handlers).push(handler);
    }

    /// Called once a session has finished, whatever its outcome, after `is_session_active` turned
    /// false. It exists for watch mode: a session Optima ran can end while the game is still up,
    /// and watch mode has to notice that without polling for it.
    pub fn add_session_ended_handler(&self, handler: Handler<()>) {
        lock(&self.ended_handlers).push(handler);
    }

    pub fn is_session_active(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Ends the running session because Optima is closing, and refuses every later one. A session
    /// whose game is up ends the way it does when the game exits: capture stops, the system is put
    /// back and the session is saved. One that has not got that far is cancelled and restored.
    /// False when the session was still running after `timeout`.
    pub fn stop(&self, timeout: Duration) -> bool {
        self.stop.cancel();
        let end = Instant::now() + timeout;
        while self.is_session_active() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(25));
        }
        !self.is_session_active()
    }

    /// PLAY. `started_by_player` false is a launch nobody clicked for (a relaunch after a crash):
    /// it runs unasked, so a No the player gave earlier in this run stands for it, as it does for
    /// watch mode.
    pub fn run_session(&self, requested: &LaunchProfile, kind: LaunchKind, started_by_player: bool, cancel: &Cancel) -> LaunchResult {
        let profile = self.with_settings_display(requested);
        self.run_gated(&profile, cancel, |ctx, token| {
            self.report(LaunchPhase::Validating, "Checking Google Play Games and Critical Ops…", false);
            if self.s.detector.detect_platform()?.is_none() {
                return Ok(LaunchResult::fail(
                    "GPG_NOT_FOUND",
                    "Google Play Games was not found.",
                    "Install Google Play Games for PC from Google, then run diagnostics.",
                    &["Install Google Play Games (beta) from Google's site", "If it is installed in a custom location, set the path in Settings"],
                ));
            }
            let Some(game) = self.s.detector.detect_target_game()? else {
                return Ok(LaunchResult::fail(
                    "GAME_NOT_FOUND",
                    "Critical Ops is not installed in Google Play Games.",
                    "Open Google Play Games and install Critical Ops, then try again.",
                    &["Open Google Play Games and install Critical Ops", "Run detection again from the Checks tab on the Debug page"],
                ));
            };

            // Switching the virtual display on takes the elevated helper. Its administrator prompt
            // is asked here, at the PLAY click, where it meets the other requests and is one prompt
            // with them. The display step below waits for the answer.
            self.ask_for_display_helper_if_needed(&profile.display, ctx, started_by_player);

            self.preflight(token)?;
            self.s.recovery.save_pending(&ctx.snapshot)?;
            self.apply_environment(&profile, ctx, token)?;

            // Before the launch, not once the game is seen running: Critical Ops reads the displays
            // and their refresh rates when it starts, and a display that comes on later is missed.
            self.apply_virtual_display(&profile.display, ctx, token)?;

            self.report(LaunchPhase::StartingPlatform, "Launching Critical Ops through Google Play Games…", false);
            let mut launched = false;
            for launcher in &self.s.launchers {
                token.check()?;
                if !launcher.can_launch(&game)? {
                    continue;
                }
                info!(strategy = launcher.name(), "Trying launch strategy");
                if launcher.launch(&game)? {
                    launched = true;
                    info!(strategy = launcher.name(), "Launch strategy succeeded");
                    break;
                }
            }
            if !launched {
                return self.fail_and_restore(
                    ctx,
                    "LAUNCH_FAILED",
                    "Could not start Critical Ops.",
                    "Every launch strategy failed. Google Play Games may need an update or a repair.",
                    &[
                        "Start Google Play Games manually and check it opens",
                        "Re-run detection from the Checks tab on the Debug page",
                        "Configure a custom launch command in Settings",
                    ],
                );
            }

            self.report(LaunchPhase::WaitingForGame, "Waiting for the game to start…", false);
            let Some(emulator_pid) = self.s.process_monitor.wait_for_game_start(GAME_START_TIMEOUT, token)? else {
                return self.fail_and_restore(
                    ctx,
                    "GAME_START_TIMEOUT",
                    "The game did not start within three minutes.",
                    "Google Play Games opened but the game runtime never appeared.",
                    &["Check Google Play Games for sign-in prompts or updates", "Try launching once from Google Play Games directly"],
                );
            };
            info!(pid = emulator_pid, "Game process detected");

            self.monitor_and_complete(&profile, &game.package_id, emulator_pid, ctx, kind, true, token)
        })
    }

    /// Watch mode: the full profile around a game that is already running, without a launch.
    pub fn attach_to_running_game(&self, requested: &LaunchProfile, emulator_pid: i32, capture_allowed: bool, cancel: &Cancel) -> LaunchResult {
        let profile = self.with_settings_display(requested);
        self.run_gated(&profile, cancel, |ctx, token| {
            self.report(LaunchPhase::Validating, "Game detected. Applying the selected profile…", false);
            let game = self.s.detector.detect_target_game()?;

            // A game found running still gets the display, and with the helper not running that
            // means one administrator prompt over the game. Asked here, like PLAY does, so the
            // display step waits for the answer only as long as PLAY does.
            self.ask_for_display_helper_if_needed(&profile.display, ctx, false);

            self.s.recovery.save_pending(&ctx.snapshot)?;
            self.apply_environment(&profile, ctx, token)?;
            self.apply_virtual_display(&profile.display, ctx, token)?;

            let package = game.map_or_else(|| "unknown".to_string(), |g| g.package_id);
            self.monitor_and_complete(&profile, &package, emulator_pid, ctx, LaunchKind::Watch, capture_allowed, token)
        })
    }

    fn settings(&self) -> Option<AppSettings> {
        self.s.settings.as_ref().and_then(|s| s.current())
    }

    /// The profile with the display the session will really use. Whether the game runs on the
    /// virtual display, and at which mode, is one choice on the Display page for every profile;
    /// what a profile itself says about the display only counts until that choice exists.
    fn with_settings_display(&self, profile: &LaunchProfile) -> LaunchProfile {
        match self.settings() {
            Some(s) if s.virtual_display_enabled.is_some() => LaunchProfile { display: s.effective_display(), ..profile.clone() },
            _ => profile.clone(),
        }
    }

    /// The performance profile as it will actually be applied: the Settings page can pin one
    /// priority for the game process across every profile; Unchanged there leaves the profile's.
    fn with_settings_game_priority(&self, profile: &PerformanceProfile) -> PerformanceProfile {
        match self.settings().and_then(|s| ProcessPriorityLevel::from_name(&s.game_priority)) {
            Some(level) if level != ProcessPriorityLevel::Unchanged => PerformanceProfile { priority: level, ..profile.clone() },
            _ => profile.clone(),
        }
    }

    fn run_gated(
        &self,
        profile: &LaunchProfile,
        cancel: &Cancel,
        body: impl FnOnce(&mut SessionContext, &Cancel) -> Result<LaunchResult>,
    ) -> LaunchResult {
        // Before the gate: the session that Optima's exit has just ended leaves the game running,
        // and watch mode must not answer that by attaching to it again.
        if self.stop.is_cancelled() {
            return LaunchResult::fail("CANCELLED", "Optima is closing.", "No session was started.", &[]);
        }
        if self.running.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return LaunchResult::fail(
                "SESSION_ACTIVE",
                "A session is already running.",
                "Wait for the current game session to finish before starting another.",
                &[],
            );
        }

        *lock(&self.phase) = LaunchPhase::Idle;
        let mut ctx = SessionContext {
            snapshot: SystemStateSnapshot { profile_name: profile.name.clone(), ..Default::default() },
            metrics_started: false,
            warnings: Vec::new(),
            display_helper: None,
        };
        // The session's cancel follows the caller's and Optima's exit (a linked token source).
        let (session, done) = (Cancel::new(), Cancel::new());
        let outcome = std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.is_cancelled() {
                    if cancel.is_cancelled() || self.stop.is_cancelled() {
                        session.cancel();
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            });
            let outcome = body(&mut ctx, &session);
            done.cancel();
            outcome
        });

        let mut result = match outcome {
            Ok(result) => result,
            Err(Error::Cancelled) => {
                warn!("Session cancelled, restoring system state");
                self.stop_monitoring(&mut ctx);
                self.restore_after_failure(&ctx.snapshot);
                self.report(LaunchPhase::Completed, "Cancelled. Settings restored.", true);
                LaunchResult::fail("CANCELLED", "The session was cancelled.", "All temporary settings were restored.", &[])
            }
            Err(Error::Optima(e)) => {
                error!(error_code = %e.code, error = %e.title, "Session failed");
                self.stop_monitoring(&mut ctx);
                self.restore_after_failure(&ctx.snapshot);
                self.report(LaunchPhase::Failed, &e.title, false);
                LaunchResult { error: Some(*e), ..LaunchResult::default() }
            }
            Err(e) => {
                // Read before the Failed report below overwrites it.
                let phase = *lock(&self.phase);
                error!(code = "session-failed-unexpectedly", phase = ?phase, error = %e, "Unexpected session failure");
                self.stop_monitoring(&mut ctx);
                self.restore_after_failure(&ctx.snapshot);
                self.report(LaunchPhase::Failed, "Unexpected error", false);
                let fixes = [
                    "Open developer details below: it names the step and what Windows reported",
                    "Check the log on the Debug page for details",
                    "Run the checks on the Debug page to verify the environment",
                ];
                let explanation = format!("The session stopped while {}. All temporary settings were restored.", describe(phase));
                LaunchResult {
                    error: Some(UserFriendlyError {
                        developer_details: format!("phase: {phase:?}\n{}", ExceptionDetail::capture(&e).full_text),
                        ..UserFriendlyError::new("UNEXPECTED", "Something went wrong during the session.", &explanation, &fixes)
                    }),
                    ..LaunchResult::default()
                }
            }
        };
        result.warnings = ctx.warnings;

        self.running.store(false, Ordering::SeqCst);
        // After the gate closes, so a listener asking `is_session_active` sees the truth.
        for handler in lock(&self.ended_handlers).iter() {
            handler(&());
        }
        result
    }

    fn apply_environment(&self, profile: &LaunchProfile, ctx: &mut SessionContext, cancel: &Cancel) -> Result<()> {
        self.report(LaunchPhase::ApplyingPerformanceProfile, "Applying performance profile…", false);
        let plan = profile.performance.power_plan;
        if plan != PowerPlanKind::Unchanged {
            self.run_optional(ctx, "LAUNCH_STEP_SKIPPED", "The power plan was left as it was", |ctx| {
                ctx.snapshot.previous_power_scheme = Some(self.s.power.apply(plan)?);
                self.s.recovery.update_pending(&ctx.snapshot)?;
                info!(plan = plan.name(), "Performance profile applied: power plan");
                Ok(())
            })?;
        }

        let names = &profile.performance.cleanup_process_names;
        if !names.is_empty() {
            self.run_optional(ctx, "LAUNCH_STEP_SKIPPED", "Background cleanup was skipped", |_| {
                let closed = self.s.cleanup.close(names, cancel)?;
                if !closed.is_empty() {
                    info!(processes = %closed.join(", "), "Background cleanup closed processes");
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    fn ask_for_display_helper_if_needed(&self, display: &DisplayProfile, ctx: &mut SessionContext, started_by_player: bool) {
        if let Some(elevation) = self.s.elevation.as_ref().filter(|e| display.virtual_display && !e.is_connected()) {
            ctx.display_helper = Some(self.ask_for_display_helper(elevation.clone(), started_by_player));
        }
    }

    /// Asks for the helper only when the display will need it, on a thread of its own: the prompt
    /// stays open while the launch goes on. A provider that needs no administrator rights (the
    /// developer's stand-in) needs no prompt. Nor does a PC without the driver: there is nothing for
    /// the helper to switch on, and a No to a prompt that was never needed would then be blamed for
    /// a display that could not have come on anyway.
    fn ask_for_display_helper(&self, elevation: Arc<dyn ElevationBroker>, started_by_player: bool) -> HelperAnswer {
        let (answer, helper) = mpsc::channel();
        let (provider, driver) = (self.s.virtual_display.clone(), self.s.driver.clone());
        std::thread::spawn(move || {
            let ask = || -> Result<(bool, bool)> {
                if !provider.capabilities()?.requires_elevation {
                    return Ok((true, false));
                }
                if let Some(driver) = &driver
                    && driver.state()? != DriverState::Installed
                {
                    return Ok((false, true));
                }
                // Watch mode and a relaunch after a crash run unasked, so a No the player gave
                // earlier in this run stands for them: asked again, it was a new prompt over every
                // later game. PLAY is the player asking, so it may ask.
                if !started_by_player && elevation.last_start_failure() == ElevationStartFailure::Declined {
                    return Ok((false, false));
                }
                Ok((elevation.ensure_started(&Cancel::new())?, false))
            };
            let _ = answer.send(ask());
        });
        helper
    }

    /// Waits for the answer to the helper's prompt, but not for long: PLAY holds the launch for it,
    /// and a game found running is not tuned or watched meanwhile. A prompt still open after the
    /// wait is given up on for this session, and a yes that comes later only starts the helper for
    /// whoever asks next.
    fn wait_for_display_helper(&self, helper: &HelperAnswer, cancel: &Cancel) -> Result<(bool, bool)> {
        let end = Instant::now() + self.display_helper_wait;
        loop {
            cancel.check()?;
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::optima(UserFriendlyError::new(
                    "ELEVATION_DECLINED",
                    "The administrator prompt was left open too long.",
                    "The virtual display needs Optima's helper, and the game was not held up any longer waiting for it. \
                     The display stayed off for this session and the game ran on your real screen.",
                    &["Approve the administrator prompt when you press PLAY"],
                )));
            }
            match helper.recv_timeout(left.min(Duration::from_millis(25))) {
                Ok(answer) => return answer,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(Error::other("The administrator prompt ended without an answer")),
            }
        }
    }

    /// Switches the virtual display on, before PLAY launches the game or for a game found running.
    /// Nothing here ends the session: a display that does not come on is a warning, and the game
    /// plays on the real screen. Whatever did come on goes off with the restore at exit.
    fn apply_virtual_display(&self, display: &DisplayProfile, ctx: &mut SessionContext, cancel: &Cancel) -> Result<()> {
        if !display.virtual_display {
            return Ok(());
        }
        let mut on = false;
        self.run_optional(ctx, "LAUNCH_STEP_SKIPPED", "The virtual display was not set up", |ctx| match self.configure_virtual_display(display, ctx, cancel) {
            Ok(()) => {
                on = true;
                Ok(())
            }
            // The choice says "virtual display" and the driver is not on this PC (never installed,
            // or uninstalled since). The game plays on without it, and the session says so.
            Err(Error::Optima(e)) if e.code == "VDD_NOT_INSTALLED" => {
                warn!("The virtual display is switched on but its driver is not installed; the game runs on the real screen");
                ctx.warnings.push(LaunchWarning {
                    code: e.code,
                    title: "The virtual display driver is not installed".into(),
                    detail: "The game ran on your real screen. Install the driver on the Display page, or switch the virtual display off there.".into(),
                });
                ctx.snapshot.virtual_display_configured = false;
                ctx.snapshot.virtual_display_enabled_by_us = false;
                self.s.recovery.update_pending(&ctx.snapshot)
            }
            Err(e) => Err(e),
        })?;
        if !on {
            self.report(LaunchPhase::ConfiguringDisplay, "The virtual display was not set up. The game carries on.", true);
        }
        Ok(())
    }

    fn configure_virtual_display(&self, display: &DisplayProfile, ctx: &mut SessionContext, cancel: &Cancel) -> Result<()> {
        self.report(LaunchPhase::ConfiguringDisplay, &format!("Configuring virtual display {}…", display.mode()), false);

        // A No to the prompt is not answered by asking again now: every step of the driver below
        // may need the helper, so none of them is tried.
        if let Some(helper) = ctx.display_helper.take() {
            let (started, driver_missing) = self.wait_for_display_helper(&helper, cancel)?;
            if !started && driver_missing {
                return Err(Error::optima(UserFriendlyError::new(
                    "VDD_NOT_INSTALLED",
                    "No virtual display driver device was found.",
                    "The Virtual Display Driver does not appear in Device Manager.",
                    &[],
                )));
            }
            if !started {
                return Err(Error::optima(UserFriendlyError::new(
                    "ELEVATION_DECLINED",
                    "Administrator access is needed to switch the virtual display.",
                    "The administrator prompt at the start of the session did not start Optima's helper, so the virtual display stayed off \
                     rather than ask again over the game. The game ran on your real screen.",
                    &["Approve the administrator prompt when you press PLAY"],
                )));
            }
        }

        ctx.snapshot.virtual_display_configured = true;
        self.s.recovery.update_pending(&ctx.snapshot)?;

        // Captured before the display is switched on or attached, as Check my setup does: a device
        // that was already on gets its display attached with nothing recorded as switched on by us,
        // and only a layout from before that attach takes it off the desktop again at exit.
        ctx.snapshot.display_topology = Some(self.s.display_service.capture_topology()?);
        self.s.recovery.update_pending(&ctx.snapshot)?;

        let vdd = &self.s.virtual_display;
        vdd.initialize()?;
        if !vdd.is_display_active()? {
            // Only a device that was off is recorded: one that was on (its display merely off the
            // desktop, or no driver bound) must end the session as it started, not switched off.
            if !vdd.device_was_enabled_initially() {
                // Written down before the device is switched on, not after. The helper switches it
                // on in its own process, and an Optima killed while the enable waits for the display
                // would otherwise leave a snapshot that says nothing was switched on, so the next
                // start's restore would leave the display on for good.
                ctx.snapshot.virtual_display_enabled_by_us = true;
                self.s.recovery.update_pending(&ctx.snapshot)?;
            }
            self.run_with_repair(|| vdd.enable_display(cancel), cancel)?;
        }

        let mode = display.mode();
        vdd.set_mode(mode, cancel)?;
        info!(mode = %mode, "Resolution applied on virtual display");
        // Never made the main screen, whatever an old profile says: the game window opens on the
        // player's own monitor, and Windows would move it onto a new main screen nobody can see.
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn monitor_and_complete(
        &self,
        profile: &LaunchProfile,
        package_id: &str,
        emulator_pid: i32,
        ctx: &mut SessionContext,
        kind: LaunchKind,
        capture_allowed: bool,
        cancel: &Cancel,
    ) -> Result<LaunchResult> {
        let performance = self.with_settings_game_priority(&profile.performance);
        // The game is already running here; a tuning failure must not end a session it is part of.
        let mut baseline = None;
        self.run_optional(ctx, "LAUNCH_STEP_SKIPPED", "The game's process was not tuned", |ctx| {
            baseline = self.s.process_optimizer.apply(emulator_pid, &performance)?;
            if let Some(b) = &baseline {
                ctx.snapshot.process_states.push(b.clone());
                self.s.recovery.update_pending(&ctx.snapshot)?;
            }
            Ok(())
        })?;

        self.report(LaunchPhase::Monitoring, "Critical Ops is running.", false);
        let watch = Instant::now();
        let started_at = Stamp::now();
        if let Some(boost) = &self.s.boost {
            boost.begin(self.settings().as_ref());
        }
        let pids = self.collect_candidate_pids(emulator_pid)?;

        if capture_allowed && self.s.metrics.is_available()? {
            match self.s.metrics.start(&pids) {
                Ok(()) => ctx.metrics_started = true,
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(e) => warn!(error = %e, "Frametime capture unavailable, continuing without FPS metrics"),
            }
        }
        match self.s.network.start(&pids) {
            Ok(()) => {}
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(e) => warn!(error = %e, "Network quality monitoring unavailable for this session"),
        }

        match self.monitor_game(&performance, baseline.as_ref(), cancel) {
            Ok(()) => info!(seconds = watch.elapsed().as_secs(), "Game exited"),
            // Optima is closing with the game still up. The session ends here the way it does when
            // the game exits, so what it measured is saved and the system is put back. A cancel
            // restores too, but throws the record away.
            Err(Error::Cancelled) if self.stop.is_cancelled() => {
                info!(seconds = watch.elapsed().as_secs(), "Optima is closing; ending the session with the game still running")
            }
            Err(e) => return Err(e),
        }
        let duration = watch.elapsed();

        self.report(LaunchPhase::Restoring, "Restoring system settings…", false);
        // A session whose capture never started must save empty stats, not whatever the provider
        // still holds from a previous session.
        let captured = ctx.metrics_started;
        let network = self.stop_monitoring(ctx);
        self.s.recovery.restore(&ctx.snapshot)?;

        let mut session = SessionRecord {
            started_at: Some(started_at),
            duration,
            stats: if captured { self.s.metrics.session_stats() } else { SessionStats::default() },
            fps_samples: if captured { self.s.metrics.fps_samples() } else { Vec::new() },
            tweak_ids: self.enabled_tweak_ids(),
            profile_hash: profile_hash(profile),
            launch_kind: kind,
            network,
            // Taken after the restore on purpose: the recorder kept what worked while the game ran.
            boost: self.s.boost.as_ref().and_then(|b| b.end(self.settings().as_ref())),
            ..SessionRecord::new(&profile.name, package_id)
        };
        // Everything is restored by now. A history that cannot be written must not turn a finished
        // session into a failed one, nor send the catch-all through a second restore.
        self.run_optional(ctx, "SESSION_NOT_SAVED", "This session was not saved to the history", |_| {
            session.id = self.s.session_store.save_session(&session)?;
            Ok(())
        })?;

        self.report(LaunchPhase::Completed, "Session complete. Settings restored.", false);
        Ok(LaunchResult { success: true, session: Some(session), ..LaunchResult::default() })
    }

    /// Waits for the game to exit while the priority keeper holds the applied profile on the game
    /// process. The monitor call is the primary wait; the keeper only wakes on its interval and is
    /// stopped with the wait, so an exit is never delayed by it.
    fn monitor_game(&self, performance: &PerformanceProfile, baseline: Option<&ProcessStateSnapshot>, cancel: &Cancel) -> Result<()> {
        let Some(baseline) = baseline else {
            return self.s.process_monitor.wait_for_game_exit(cancel);
        };
        let keeper = Cancel::new();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while keeper.sleep(self.priority_keeper_interval) {
                    if let Err(e) = self.s.process_optimizer.reassert(baseline, performance) {
                        debug!(error = %e, pid = baseline.process_id, "Priority keeper pass failed");
                    }
                }
            });
            let exited = self.s.process_monitor.wait_for_game_exit(cancel);
            keeper.cancel();
            exited
        })
    }

    fn stop_monitoring(&self, ctx: &mut SessionContext) -> Option<NetworkQualityStats> {
        if ctx.metrics_started {
            self.s.metrics.stop();
            ctx.metrics_started = false;
        }
        self.s.network.stop()
    }

    /// The restore of a session that failed or was cancelled. Its own failure is logged: the
    /// session already has its result, and what failed stays pending for the next start.
    fn restore_after_failure(&self, snapshot: &SystemStateSnapshot) {
        if let Err(e) = self.s.recovery.restore(snapshot) {
            error!(code = "restore-step-failed", error = %e, "Restoring the system after the session failed");
        }
    }

    fn enabled_tweak_ids(&self) -> Vec<String> {
        match self.s.tweaks.states() {
            Ok(states) => {
                let mut ids: Vec<String> = states.into_iter().filter(|s| s.status == TweakStatus::Enabled).map(|s| s.definition.id).collect();
                ids.sort();
                ids
            }
            Err(e) => {
                warn!(error = %e, "Could not read tweak states for the session record");
                Vec::new()
            }
        }
    }

    fn collect_candidate_pids(&self, emulator_pid: i32) -> Result<Vec<i32>> {
        let mut pids = vec![emulator_pid];
        match self.s.process_monitor.tracked_processes() {
            Ok(tracked) => pids.extend(tracked.iter().filter(|p| p.kind != TrackedProcessKind::Other).map(|p| p.process_id)),
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(e) => warn!(error = %e, "Could not enumerate tracked processes, capturing the emulator pid only"),
        }
        let mut seen = HashSet::new();
        pids.retain(|p| seen.insert(*p));
        pids.truncate(16);
        Ok(pids)
    }

    /// The quick checks, before anything is changed. Whatever they find goes on the issue list; a
    /// launch is never stopped by them and never made to wait for them.
    fn preflight(&self, cancel: &Cancel) -> Result<()> {
        let Some(support) = &self.s.support else { return Ok(()) };
        match support.preflight(cancel) {
            Err(Error::Cancelled) => Err(Error::Cancelled),
            Err(e) => {
                debug!(error = %e, "The checks before the launch failed; launching without them");
                Ok(())
            }
            Ok(()) => Ok(()),
        }
    }

    /// Runs a step that a known repair can rescue. When it fails with a fault a repair is known
    /// for, the repair runs and the step gets one more try; a second failure is the step's failure,
    /// under the error the step itself gave.
    fn run_with_repair(&self, step: impl Fn() -> Result<()>, cancel: &Cancel) -> Result<()> {
        let error = match step() {
            Err(Error::Optima(e)) => e,
            done => return done,
        };
        let Some(support) = &self.s.support else { return Err(Error::Optima(error)) };
        if !support.try_repair(&error.code, cancel)? {
            return Err(Error::Optima(error));
        }
        info!(error_code = %error.code, "A repair ran; trying the step once more");
        step()
    }

    /// Runs a step the game does not need in order to start or to have run. A failure is written
    /// down as a warning on the session and the session carries on: a power plan this PC does not
    /// offer is no reason to refuse to start the game. Only a cancel comes back as an error.
    fn run_optional(
        &self,
        ctx: &mut SessionContext,
        code: &str,
        title: &str,
        step: impl FnOnce(&mut SessionContext) -> Result<()>,
    ) -> Result<()> {
        let warning = match step(ctx) {
            Ok(()) => return Ok(()),
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            // The step already knows what went wrong and says it better than the generic title.
            Err(Error::Optima(e)) => {
                warn!(code = "launch-step-skipped", error_code = %e.code, "Session step skipped ({}): {}", e.code, e.title);
                LaunchWarning { code: e.code, title: e.title, detail: e.explanation }
            }
            Err(e) => {
                warn!(code = "launch-step-skipped", error_code = code, error = %e, "Session step skipped ({code}): {title}");
                LaunchWarning { code: code.into(), title: title.into(), detail: ExceptionDetail::capture(&e).summary() }
            }
        };
        ctx.warnings.push(warning);
        Ok(())
    }

    fn fail_and_restore(&self, ctx: &SessionContext, code: &str, title: &str, explanation: &str, fixes: &[&str]) -> Result<LaunchResult> {
        self.s.recovery.restore(&ctx.snapshot)?;
        self.report(LaunchPhase::Failed, title, false);
        Ok(LaunchResult::fail(code, title, explanation, fixes))
    }

    fn report(&self, phase: LaunchPhase, message: &str, skipped: bool) {
        *lock(&self.phase) = phase;
        info!(phase = ?phase, "[{phase:?}] {message}");
        let progress = LaunchProgress { phase, message: message.into(), skipped };
        for handler in lock(&self.progress_handlers).iter() {
            handler(&progress);
        }
    }
}

fn describe(phase: LaunchPhase) -> &'static str {
    match phase {
        LaunchPhase::Validating => "checking Google Play Games and Critical Ops",
        LaunchPhase::ApplyingPerformanceProfile => "applying the performance profile",
        LaunchPhase::ConfiguringDisplay => "configuring the virtual display",
        LaunchPhase::StartingPlatform => "starting Google Play Games",
        LaunchPhase::WaitingForGame => "waiting for the game to start",
        LaunchPhase::Monitoring => "the game was running",
        LaunchPhase::Restoring => "restoring system settings",
        _ => "getting ready",
    }
}

#[cfg(test)]
#[path = "orchestrator_tests.rs"]
mod tests;
