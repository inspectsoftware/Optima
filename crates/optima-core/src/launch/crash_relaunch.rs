//! Relaunches the last profile once when the game dies within five minutes of launch and the
//! emulator did not survive (the user choosing to quit is not a crash). Opt-in in Settings
//! (CrashAutoRelaunchService.cs).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tracing::{debug, error, warn};

use super::lock;
use crate::abstractions::Handler;
use crate::configuration::SettingsService;
use crate::models::LaunchProfile;
use crate::monitoring::{GameExit, GamePresenceService};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrashRelaunchDecision {
    /// The emulator died early and the profile should be relaunched.
    Relaunch,
    /// The user closed the game normally, or the emulator is still alive.
    NotACrash,
    /// A crash, but relaunching is disabled or the per-outage relaunch was used.
    Skipped,
}

/// How early a death counts as a crash rather than a normal short session.
pub const CRASH_WINDOW: Duration = Duration::from_secs(5 * 60);

const MAX_RELAUNCHES_PER_OUTAGE: u32 = 1;

/// How long after the player ended the game an exit still counts as theirs.
const INTENTIONAL_EXIT_WINDOW: Duration = Duration::from_secs(60);

/// Pure decision core, so the crash window and guardrails stay testable.
pub fn decide(exit: &GameExit, enabled: bool, relaunches_used: u32) -> CrashRelaunchDecision {
    if !enabled {
        CrashRelaunchDecision::Skipped
    } else if exit.emulator_still_alive || exit.run_duration > CRASH_WINDOW {
        CrashRelaunchDecision::NotACrash
    } else if relaunches_used >= MAX_RELAUNCHES_PER_OUTAGE {
        CrashRelaunchDecision::Skipped
    } else {
        CrashRelaunchDecision::Relaunch
    }
}

#[derive(Default)]
struct Outage {
    last_profile: Option<LaunchProfile>,
    relaunches_used: u32,
}

pub struct CrashAutoRelaunchService {
    settings: Arc<SettingsService>,
    /// Runs the session again (blocking, on a thread of its own).
    relaunch: Box<dyn Fn(&LaunchProfile) + Send + Sync>,
    outage: Mutex<Outage>,
    relaunching: AtomicBool,
    intentional_exit_at: Mutex<Option<Instant>>,
    subscribed: AtomicBool,
    handlers: Mutex<Vec<Handler<String>>>,
}

impl CrashAutoRelaunchService {
    pub fn new(settings: Arc<SettingsService>, relaunch: Box<dyn Fn(&LaunchProfile) + Send + Sync>) -> Self {
        Self {
            settings,
            relaunch,
            outage: Mutex::default(),
            relaunching: AtomicBool::new(false),
            intentional_exit_at: Mutex::default(),
            subscribed: AtomicBool::new(false),
            handlers: Mutex::default(),
        }
    }

    /// The profile's name, as a relaunch begins.
    pub fn add_relaunching_handler(&self, handler: Handler<String>) {
        lock(&self.handlers).push(handler);
    }

    /// Call when a session starts so the service knows what to relaunch.
    pub fn note_session_start(&self, profile: &LaunchProfile) {
        let mut o = lock(&self.outage);
        o.last_profile = Some(profile.clone());
        // A session this service started is part of the same outage: only a start the user asked
        // for clears the count, otherwise a game that keeps dying is relaunched forever.
        if !self.relaunching.load(Ordering::SeqCst) {
            o.relaunches_used = 0;
        }
    }

    /// Call when the player ends the game from Optima (Terminate, the hotkey, Cancel). The exit that
    /// follows looks exactly like a crash, an early death with the emulator gone, and is not one.
    pub fn note_intentional_exit(&self) {
        *lock(&self.intentional_exit_at) = Some(Instant::now());
    }

    pub fn start(self: &Arc<Self>, presence: &GamePresenceService) {
        if self.subscribed.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = Arc::downgrade(self);
        presence.add_exit_handler(Box::new(move |exit| {
            let (me, exit) = (me.clone(), *exit);
            std::thread::spawn(move || {
                if let Some(me) = me.upgrade() {
                    me.handle_exit(&exit);
                }
            });
        }));
    }

    fn handle_exit(&self, exit: &GameExit) {
        if lock(&self.intentional_exit_at).is_some_and(|at| at.elapsed() < INTENTIONAL_EXIT_WINDOW) {
            debug!("Crash relaunch not needed: the player ended the game");
            return;
        }
        let settings = match self.settings.get() {
            Ok(s) => s,
            Err(e) => {
                error!(error = %e, "Crash auto-relaunch failed");
                return;
            }
        };
        let profile = {
            let mut o = lock(&self.outage);
            let decision = decide(exit, settings.auto_relaunch_on_crash, o.relaunches_used);
            if decision != CrashRelaunchDecision::Relaunch {
                debug!(decision = ?decision, seconds = exit.run_duration.as_secs(), "Crash relaunch not needed");
                return;
            }
            let Some(profile) = o.last_profile.clone() else { return };
            o.relaunches_used += 1;
            warn!(
                seconds = exit.run_duration.as_secs(),
                profile = %profile.name,
                attempt = o.relaunches_used,
                max = MAX_RELAUNCHES_PER_OUTAGE,
                "Game died early; relaunching"
            );
            profile
        };
        for handler in lock(&self.handlers).iter() {
            handler(&profile.name);
        }
        self.relaunching.store(true, Ordering::SeqCst);
        (self.relaunch)(&profile);
        self.relaunching.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exit(minutes: u64, emulator_still_alive: bool) -> GameExit {
        GameExit { at: 0, run_duration: Duration::from_secs(minutes * 60), emulator_still_alive }
    }

    #[test]
    fn only_an_early_death_with_the_emulator_gone_is_relaunched_and_only_once() {
        assert_eq!(decide(&exit(2, false), true, 0), CrashRelaunchDecision::Relaunch);
        assert_eq!(decide(&exit(2, false), true, 1), CrashRelaunchDecision::Skipped);
        assert_eq!(decide(&exit(2, false), false, 0), CrashRelaunchDecision::Skipped);
        assert_eq!(decide(&exit(2, true), true, 0), CrashRelaunchDecision::NotACrash);
        assert_eq!(decide(&exit(6, false), true, 0), CrashRelaunchDecision::NotACrash);
    }
}
