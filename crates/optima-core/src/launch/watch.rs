//! Watch mode (GameWatchPolicy.cs, GameWatchService.cs): notices the game starting outside Optima
//! and runs the orchestrator's attach path around it (full profile, monitoring, restore on exit).

use std::sync::{Arc, Mutex, Weak};

use tracing::{info, warn};

use super::{LaunchOrchestrator, LaunchResult, lock};
use crate::abstractions::{ElevationBroker, Handler, ProcessMonitor, TrackedProcessKind};
use crate::configuration::{ProfileService, SettingsService};
use crate::error::{Cancel, Error, Result};
use crate::models::GameRuntimeState;
use crate::monitoring::{GamePresence, GamePresenceService, PresenceChange};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchAction {
    None,
    Attach,
}

/// Pure decision logic for watch mode: at most one attach per game run. It rides the presence
/// edges every other consumer gets (the presence service already debounces them), and only
/// remembers whether this run has already been attached.
#[derive(Debug, Default)]
pub struct GameWatchPolicy {
    attached: bool,
}

impl GameWatchPolicy {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn on_presence_change(&mut self, watch_enabled: bool, session_active: bool, change: &PresenceChange) -> WatchAction {
        match change.current {
            // The run is over; the next one may attach again.
            GamePresence::NotRunning => {
                self.attached = false;
                WatchAction::None
            }
            // Only the in-game edge attaches; "starting" means the emulator is up but no game window yet.
            GamePresence::InGame => self.decide(watch_enabled, session_active),
            GamePresence::Starting => WatchAction::None,
        }
    }

    /// A session Optima ran can end while the game stays up (cancelled launch, or the run stopped
    /// from the launcher), and that same game run should then be attached to. The decision is
    /// re-offered when the session gate closes.
    pub fn on_session_ended(&mut self, watch_enabled: bool, session_active: bool, game_running: bool) -> WatchAction {
        if game_running { self.decide(watch_enabled, session_active) } else { WatchAction::None }
    }

    fn decide(&mut self, watch_enabled: bool, session_active: bool) -> WatchAction {
        if !watch_enabled || session_active || self.attached {
            return WatchAction::None;
        }
        self.attached = true;
        WatchAction::Attach
    }
}

/// Hold it in an `Arc`: `start` hands the presence service and the orchestrator a `Weak` to it.
pub struct GameWatchService {
    presence: Arc<GamePresenceService>,
    process_monitor: Arc<dyn ProcessMonitor>,
    orchestrator: Arc<LaunchOrchestrator>,
    settings: Arc<SettingsService>,
    profiles: Arc<ProfileService>,
    elevation: Arc<dyn ElevationBroker>,
    policy: Mutex<GameWatchPolicy>,
    /// Some while listening; set when stopped, so an attach under way is cancelled.
    listening: Mutex<Option<Cancel>>,
    subscribed: Mutex<bool>,
    started_handlers: Mutex<Vec<Handler<()>>>,
    ended_handlers: Mutex<Vec<Handler<LaunchResult>>>,
}

impl GameWatchService {
    pub fn new(
        presence: Arc<GamePresenceService>,
        process_monitor: Arc<dyn ProcessMonitor>,
        orchestrator: Arc<LaunchOrchestrator>,
        settings: Arc<SettingsService>,
        profiles: Arc<ProfileService>,
        elevation: Arc<dyn ElevationBroker>,
    ) -> Self {
        Self {
            presence,
            process_monitor,
            orchestrator,
            settings,
            profiles,
            elevation,
            policy: Mutex::default(),
            listening: Mutex::default(),
            subscribed: Mutex::new(false),
            started_handlers: Mutex::default(),
            ended_handlers: Mutex::default(),
        }
    }

    /// A watch session is about to attach.
    pub fn add_watch_session_started_handler(&self, handler: Handler<()>) {
        lock(&self.started_handlers).push(handler);
    }

    pub fn add_watch_session_ended_handler(&self, handler: Handler<LaunchResult>) {
        lock(&self.ended_handlers).push(handler);
    }

    pub fn start(self: &Arc<Self>) -> Result<()> {
        if lock(&self.listening).is_some() {
            return Ok(());
        }
        let enabled = self.settings.get()?.enable_watch_mode;
        let mut subscribed = lock(&self.subscribed);
        if !*subscribed {
            let me = Arc::downgrade(self);
            self.presence.add_presence_handler(Box::new(move |change| {
                if let Some(me) = me.upgrade() {
                    me.on_presence_changed(change);
                }
            }));
            let me = Arc::downgrade(self);
            self.orchestrator.add_session_ended_handler(Box::new(move |_| on_session_ended(&me)));
            *subscribed = true;
        }
        *lock(&self.listening) = Some(Cancel::new());
        info!(enabled, "Watch mode listening to presence ticks");
        Ok(())
    }

    pub fn stop(&self) {
        if let Some(cancel) = lock(&self.listening).take() {
            cancel.cancel();
        }
    }

    /// The switch as it is now: the settings service holds what the Settings page last changed.
    fn watch_enabled(&self) -> bool {
        self.settings.current().is_some_and(|s| s.enable_watch_mode)
    }

    fn token(&self) -> Option<Cancel> {
        lock(&self.listening).clone()
    }

    fn on_presence_changed(self: Arc<Self>, change: &PresenceChange) {
        let Some(token) = self.token() else { return };
        let action = lock(&self.policy).on_presence_change(self.watch_enabled(), self.orchestrator.is_session_active(), change);
        if action == WatchAction::Attach {
            // The attach spans the whole game session; it must never block the presence loop, so
            // it runs on its own thread. The policy's attached flag plus the orchestrator gate
            // prevent double entry.
            std::thread::spawn(move || {
                if let Err(e) = self.attach(&token)
                    && !matches!(e, Error::Cancelled)
                {
                    warn!(error = %e, "Watch attach failed");
                }
            });
        }
    }

    fn attach_if_still_running(&self, token: &Cancel) -> Result<()> {
        // The monitor is asked, not presence. Presence keeps saying "in game" for three more polls
        // after the game window has gone, so a session that ended because the game closed would be
        // told the game is still up and be attached to a second time. The monitor's sweep is the
        // one that has just ended the session.
        let running = self.process_monitor.game_state()? == GameRuntimeState::Running;
        let action = lock(&self.policy).on_session_ended(self.watch_enabled(), self.orchestrator.is_session_active(), running);
        if action == WatchAction::Attach { self.attach(token) } else { Ok(()) }
    }

    fn attach(&self, token: &Cancel) -> Result<()> {
        let tracked = self.process_monitor.tracked_processes()?;
        let Some(emulator) = tracked.iter().find(|p| p.kind == TrackedProcessKind::Emulator) else {
            warn!("Watch mode saw the game running but found no emulator process; skipping");
            return Ok(());
        };
        let settings = self.settings.get()?;
        let profile = self.profiles.profile(&settings.selected_profile_name)?;

        // Capture never launches the helper (and its UAC prompt) from the background: it only joins
        // when the helper is already up from earlier use. The virtual display is the one exception,
        // asked for once by the attach, because it follows the game.
        let capture_allowed = settings.enable_frametime_capture && self.elevation.is_connected();

        info!(process = %emulator.name, pid = emulator.process_id, profile = %profile.name, capture = capture_allowed, "Watch mode attaching");
        for handler in lock(&self.started_handlers).iter() {
            handler(&());
        }

        let result = self.orchestrator.attach_to_running_game(&profile, emulator.process_id, capture_allowed, token);
        if result.success {
            info!("Watch session complete; settings restored");
        } else {
            warn!(error = result.error.as_ref().map_or("unknown error", |e| e.title.as_str()), "Watch session ended");
        }
        for handler in lock(&self.ended_handlers).iter() {
            handler(&result);
        }
        Ok(())
    }
}

/// A session finished while the game may still be up: the same run is offered to watch mode, so
/// stopping a session in the launcher does not leave the still-running game unwatched.
fn on_session_ended(me: &Weak<GameWatchService>) {
    let Some(me) = me.upgrade() else { return };
    let Some(token) = me.token() else { return };
    if !me.watch_enabled() {
        return;
    }
    std::thread::spawn(move || {
        if let Err(e) = me.attach_if_still_running(&token)
            && !matches!(e, Error::Cancelled)
        {
            warn!(error = %e, "Watch mode session-end handling failed");
        }
    });
}

impl Drop for GameWatchService {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edge(previous: GamePresence, current: GamePresence) -> PresenceChange {
        PresenceChange { previous, current, at: 0 }
    }

    use GamePresence::{InGame, NotRunning, Starting};

    #[test]
    fn attaches_on_the_in_game_edge() {
        let mut policy = GameWatchPolicy::new();
        assert_eq!(policy.on_presence_change(true, false, &edge(NotRunning, Starting)), WatchAction::None);
        assert_eq!(policy.on_presence_change(true, false, &edge(Starting, InGame)), WatchAction::Attach);
    }

    #[test]
    fn never_attaches_when_disabled() {
        let mut policy = GameWatchPolicy::new();
        assert_eq!(policy.on_presence_change(false, false, &edge(Starting, InGame)), WatchAction::None);
        assert_eq!(policy.on_session_ended(false, false, true), WatchAction::None);
    }

    #[test]
    fn never_attaches_while_a_session_is_active() {
        let mut policy = GameWatchPolicy::new();
        assert_eq!(policy.on_presence_change(true, true, &edge(Starting, InGame)), WatchAction::None);
        assert_eq!(policy.on_session_ended(true, true, true), WatchAction::None);
    }

    #[test]
    fn attaches_when_a_session_ends_while_the_game_still_runs() {
        // The run was cancelled from the launcher but the game stayed up.
        let mut policy = GameWatchPolicy::new();
        assert_eq!(policy.on_presence_change(true, true, &edge(Starting, InGame)), WatchAction::None);
        assert_eq!(policy.on_session_ended(true, false, true), WatchAction::Attach);
    }

    #[test]
    fn session_ended_with_no_game_running_attaches_nothing() {
        assert_eq!(GameWatchPolicy::new().on_session_ended(true, false, false), WatchAction::None);
    }

    #[test]
    fn never_attaches_twice_for_the_same_game_run() {
        let mut policy = GameWatchPolicy::new();
        assert_eq!(policy.on_presence_change(true, false, &edge(Starting, InGame)), WatchAction::Attach);

        // A session that ends for the same run must not hand out a second attach.
        assert_eq!(policy.on_session_ended(true, false, true), WatchAction::None);
    }

    #[test]
    fn attaches_again_for_a_new_game_run() {
        let mut policy = GameWatchPolicy::new();
        assert_eq!(policy.on_presence_change(true, false, &edge(Starting, InGame)), WatchAction::Attach);

        // Game exits, then a new run starts.
        assert_eq!(policy.on_presence_change(true, false, &edge(InGame, NotRunning)), WatchAction::None);
        assert_eq!(policy.on_presence_change(true, false, &edge(Starting, InGame)), WatchAction::Attach);
    }

    #[test]
    fn a_failed_attach_does_not_retry_until_the_game_restarts() {
        // Attach was handed out; whatever happened to it, the same game run is not retried.
        let mut policy = GameWatchPolicy::new();
        assert_eq!(policy.on_presence_change(true, false, &edge(Starting, InGame)), WatchAction::Attach);
        assert_eq!(policy.on_session_ended(true, false, true), WatchAction::None);

        // Only a fresh run re-arms it.
        policy.on_presence_change(true, false, &edge(InGame, NotRunning));
        assert_eq!(policy.on_presence_change(true, false, &edge(Starting, InGame)), WatchAction::Attach);
    }
}
