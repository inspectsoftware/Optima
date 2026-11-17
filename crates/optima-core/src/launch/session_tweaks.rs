//! Applies the session-scoped tweaks when the game comes on screen and restores the captured
//! originals when the run ends, including on crashes and app exit (SessionTweakService.cs). Only
//! CurrentUser values are touched here; the persistent catalog on PERFORMANCE still owns anything
//! machine-wide.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tracing::{debug, info, warn};

use super::{lock, lock_within, on_presence};
use crate::abstractions::{Handler, TweakService};
use crate::models::{TweakStatus, tweak_catalog};
use crate::monitoring::{GamePresence, GamePresenceService};

pub struct SessionTweakService {
    tweaks: Arc<dyn TweakService>,
    presence: Arc<GamePresenceService>,
    /// What this run switched on and has to put back. Recorded before the first write.
    active: Mutex<Vec<String>>,
    /// One apply or restore at a time. A restore that ran beside a slow apply found nothing
    /// recorded yet, returned, and the tweak the apply then recorded stayed on.
    serial: Mutex<()>,
    enabled_ids: Mutex<Vec<String>>,
    handlers: Mutex<Vec<Handler<String>>>,
    listening: AtomicBool,
}

impl SessionTweakService {
    pub fn new(tweaks: Arc<dyn TweakService>, presence: Arc<GamePresenceService>) -> Self {
        Self {
            tweaks,
            presence,
            active: Mutex::default(),
            serial: Mutex::new(()),
            enabled_ids: Mutex::default(),
            handlers: Mutex::default(),
            listening: AtomicBool::new(false),
        }
    }

    /// Which session tweaks are wanted; effective from the next session start.
    pub fn set_enabled_ids(&self, ids: Vec<String>) {
        *lock(&self.enabled_ids) = ids;
    }

    pub fn add_status_handler(&self, handler: Handler<String>) {
        lock(&self.handlers).push(handler);
    }

    pub fn start(self: &Arc<Self>) {
        if self.listening.swap(true, Ordering::SeqCst) {
            return;
        }
        on_presence(
            &self.presence,
            self,
            |c| c.current == GamePresence::InGame && c.previous != GamePresence::InGame,
            |me: &Self| {
                if me.listening.load(Ordering::SeqCst) {
                    me.apply();
                }
            },
        );
        let me = Arc::downgrade(self);
        self.presence.add_exit_handler(Box::new(move |_| {
            let me = me.clone();
            std::thread::spawn(move || {
                if let Some(me) = me.upgrade().filter(|m| m.listening.load(Ordering::SeqCst)) {
                    me.restore("session ended");
                }
            });
        }));
        let me = self.clone();
        std::thread::spawn(move || me.restore_leftover());
    }

    fn notify(&self, status: String) {
        for handler in lock(&self.handlers).iter() {
            handler(&status);
        }
    }

    /// What a run that never got to its exit left switched on: Optima killed or crashed with the
    /// game open, or the PC lost power. The originals are still on record from that run, and that
    /// record is the only thing that marks a value as changed by Optima and not by the player.
    fn restore_leftover(&self) {
        let _serial = lock(&self.serial);
        let run = || -> crate::Result<()> {
            for id in self.tweaks.captured_ids()? {
                if lock(&self.active).contains(&id) || tweak_catalog::session_find(&id).is_none() {
                    continue;
                }
                self.tweaks.set_enabled(&id, false)?;
                info!(id = %id, "A session tweak left on by an earlier run has been put back");
            }
            Ok(())
        };
        if let Err(e) = run() {
            warn!(error = %e, "Could not put back the session tweaks left by an earlier run");
        }
    }

    fn apply(&self) {
        let _serial = lock(&self.serial);
        let wanted = lock(&self.enabled_ids).clone();
        let mut applied = Vec::new();
        for id in &wanted {
            // An entry with no values changes nothing, and must not be reported as applied.
            let Some(definition) = tweak_catalog::session_find(id) else { continue };
            if definition.requires_elevation() || definition.values.is_empty() {
                continue;
            }
            // Recorded before the first write, not after a full success: a tweak that got half
            // way, or failed after writing, still has to be put back at the end.
            {
                let mut active = lock(&self.active);
                if !active.contains(id) {
                    active.push(id.clone());
                }
            }
            match self.tweaks.set_enabled(id, true) {
                Ok(state) if state.status == TweakStatus::Enabled => applied.push(id.clone()),
                Ok(_) => {}
                Err(e) => warn!(id = %id, error = %e, "Session tweak failed to apply"),
            }
        }
        if !wanted.is_empty() {
            self.notify(if applied.is_empty() { String::new() } else { format!("session tweaks applied: {}", applied.join(", ")) });
        }
    }

    fn restore(&self, reason: &str) {
        let _serial = lock(&self.serial);
        self.restore_locked(reason);
    }

    fn restore_locked(&self, reason: &str) {
        let active = std::mem::take(&mut *lock(&self.active));
        if active.is_empty() {
            return;
        }
        for id in &active {
            if let Err(e) = self.tweaks.set_enabled(id, false) {
                warn!(id = %id, error = %e, "Session tweak failed to restore");
            }
        }
        self.notify(format!("session tweaks restored ({reason})"));
    }

    /// Puts the session tweaks back before it returns, or the process is gone before the first
    /// value is written back. Bounded: app exit must not hang behind a pass that will not finish.
    pub fn dispose(&self) {
        self.listening.store(false, Ordering::SeqCst);
        match lock_within(&self.serial, Duration::from_secs(2)) {
            Some(_serial) => self.restore_locked("shutdown"),
            None => debug!("Session tweaks could not be restored on exit"),
        }
    }
}

impl Drop for SessionTweakService {
    fn drop(&mut self) {
        self.dispose();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abstractions::TweakState;
    use crate::error::Result;
    use crate::launch::fakes::*;
    use crate::models::GameRuntimeState;

    const GAME_BAR_OFF: &str = "session-gamebar-off";

    /// Records what was switched, a moment after being asked, as a service that reads a file first does.
    #[derive(Default)]
    struct SlowTweaks {
        switched: Mutex<Vec<(String, bool)>>,
    }

    impl TweakService for SlowTweaks {
        fn states(&self) -> Result<Vec<TweakState>> {
            Ok(Vec::new())
        }
        fn set_enabled(&self, tweak_id: &str, enable: bool) -> Result<TweakState> {
            std::thread::sleep(Duration::from_millis(50));
            self.switched.lock().unwrap().push((tweak_id.into(), enable));
            Ok(TweakState {
                definition: tweak_catalog::session_find(tweak_id).unwrap().clone(),
                status: if enable { TweakStatus::Enabled } else { TweakStatus::Disabled },
            })
        }
    }

    #[test]
    fn dispose_puts_the_session_tweaks_back_before_it_returns() {
        let tweaks = Arc::new(SlowTweaks::default());
        let presence = Arc::new(GamePresenceService::new(Arc::new(FakeProcessMonitor::default())));
        let service = Arc::new(SessionTweakService::new(tweaks.clone(), presence.clone()));
        service.set_enabled_ids(vec![GAME_BAR_OFF.into()]);
        let applied = Arc::new(Mutex::new(false));
        let a = applied.clone();
        service.add_status_handler(Box::new(move |_| set(&a, true)));
        service.start();
        presence.apply_state(GameRuntimeState::Running, crate::json::unix_ticks_now());
        wait_for(|| get(&applied));

        // Optima exits with the game still on screen. Once this returns the process is on its way
        // out, so a restore that is still running by then never writes anything back.
        service.dispose();

        assert_eq!(get(&tweaks.switched), [(GAME_BAR_OFF.to_string(), true), (GAME_BAR_OFF.to_string(), false)]);
    }
}
