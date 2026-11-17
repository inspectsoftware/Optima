//! Optima.Core.Launch: the session pipeline (orchestrator, watch mode, crash relaunch), the
//! decisions behind the session and display pages, and the Boost services that hold something on
//! Windows while the game is on screen.
//!
//! Everything here is synchronous. A session runs on the caller's thread; a service's periodic
//! pass runs on a thread `start` spawns, which holds only a `Weak` to it, so dropping the last
//! `Arc` (or calling `dispose`) puts back what the service holds.

mod crash_relaunch;
pub mod custom_resolution;
mod demotion;
mod display_check;
mod extras;
mod orchestrator;
pub mod power_plan;
mod priority_guard;
mod session_tweaks;
mod step_list;
mod timer;
mod tray;
mod watch;
mod wifi;

#[cfg(test)]
pub(crate) mod fakes;

pub use crash_relaunch::*;
pub use demotion::*;
pub use display_check::*;
pub use extras::*;
pub use orchestrator::*;
pub use priority_guard::*;
pub use session_tweaks::*;
pub use step_list::*;
pub use timer::*;
pub use tray::*;
pub use watch::*;
pub use wifi::*;

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::error::Cancel;
use crate::models::AppSettings;
use crate::monitoring::{GamePresenceService, PresenceChange};

/// The settings a Boost service reads at each pass (`Func<AppSettings?>`): the effective ones, so
/// a feature reads off while the master switch is.
pub type SettingsSource = Box<dyn Fn() -> Option<AppSettings> + Send + Sync>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The lock, waited for at most `limit`: app exit must not hang on a pass stuck in Windows.
fn lock_within<T>(m: &Mutex<T>, limit: Duration) -> Option<MutexGuard<'_, T>> {
    let end = Instant::now() + limit;
    loop {
        match m.try_lock() {
            Ok(g) => return Some(g),
            Err(std::sync::TryLockError::Poisoned(e)) => return Some(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) if Instant::now() < end => std::thread::sleep(Duration::from_millis(10)),
            Err(std::sync::TryLockError::WouldBlock) => return None,
        }
    }
}

/// The game came on screen or left it: the edge every Boost service syncs on.
fn crosses_in_game(change: &PresenceChange) -> bool {
    use crate::monitoring::GamePresence::InGame;
    (change.current == InGame) != (change.previous == InGame)
}

/// `pass` now and then every `interval`, on a thread of its own, until `stop` is set or the
/// service is gone. The thread holds only a `Weak`, so it never keeps the service alive.
fn every<S: Send + Sync + 'static>(service: &Arc<S>, interval: Duration, stop: &Cancel, pass: fn(&S)) {
    let (me, stop) = (Arc::downgrade(service), stop.clone());
    std::thread::spawn(move || {
        loop {
            match me.upgrade() {
                Some(s) => pass(&s),
                None => return,
            }
            if !stop.sleep(interval) {
                return;
            }
        }
    });
}

/// `pass` on a thread of its own at each presence change `wanted` picks: it must never block the
/// presence loop. The handler holds only a `Weak`.
fn on_presence<S: Send + Sync + 'static>(presence: &GamePresenceService, service: &Arc<S>, wanted: fn(&PresenceChange) -> bool, pass: fn(&S)) {
    let me = Arc::downgrade(service);
    presence.add_presence_handler(Box::new(move |change| {
        if wanted(change) {
            let me = me.clone();
            std::thread::spawn(move || {
                if let Some(s) = me.upgrade() {
                    pass(&s);
                }
            });
        }
    }));
}
