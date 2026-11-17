//! The always-on presence loop (GamePresenceService.cs): one cheap poll (process list and window
//! scan through ProcessMonitor) every couple of seconds, turned into the edges everyone else
//! consumes: Discord presence, session tracking, the watch-attach policy and crash capture.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tracing::{debug, info};

use crate::abstractions::{Handler, ProcessMonitor};
use crate::error::Cancel;
use crate::json::unix_ticks_now;
use crate::models::GameRuntimeState;

const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Polls in a row that may read "starting" after "in game" before the run counts as over: the
/// game window flickers while the emulator lives on.
pub const EXIT_DEBOUNCE_POLLS: u32 = 3;

/// Game presence as consumers care about it, independent of platform plumbing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GamePresence {
    NotRunning,
    Starting,
    InGame,
}

/// One presence transition. `at` is in unix ticks (100 ns, UTC).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresenceChange {
    pub previous: GamePresence,
    pub current: GamePresence,
    pub at: i64,
}

/// The synthesized end-of-run edge. `at` is in unix ticks (100 ns, UTC).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GameExit {
    pub at: i64,
    pub run_duration: Duration,
    pub emulator_still_alive: bool,
}

struct State {
    current: GamePresence,
    in_game_since: Option<i64>,
    falling_polls: u32,
}

/// Shared by every consumer (hold it in an `Arc`). The app drives it: `run` on a thread of its own
/// until the `Cancel` is set, or `apply_state` directly.
pub struct GamePresenceService {
    process_monitor: Arc<dyn ProcessMonitor>,
    state: Mutex<State>,
    change_handlers: Mutex<Vec<Handler<PresenceChange>>>,
    exit_handlers: Mutex<Vec<Handler<GameExit>>>,
}

impl GamePresenceService {
    pub fn new(process_monitor: Arc<dyn ProcessMonitor>) -> Self {
        Self {
            process_monitor,
            state: Mutex::new(State { current: GamePresence::NotRunning, in_game_since: None, falling_polls: 0 }),
            change_handlers: Mutex::new(Vec::new()),
            exit_handlers: Mutex::new(Vec::new()),
        }
    }

    /// The presence edges. Everything that reacts to a session listens here; there is deliberately
    /// no raw per-poll event, which would be a second, slower copy of this state machine.
    pub fn add_presence_handler(&self, handler: Handler<PresenceChange>) {
        self.change_handlers.lock().unwrap().push(handler);
    }

    pub fn add_exit_handler(&self, handler: Handler<GameExit>) {
        self.exit_handlers.lock().unwrap().push(handler);
    }

    pub fn current(&self) -> GamePresence {
        self.state.lock().unwrap().current
    }

    pub fn in_game_since(&self) -> Option<i64> {
        self.state.lock().unwrap().in_game_since
    }

    /// Polls every 2 s until `cancel` is set. Blocks: give it a thread.
    pub fn run(&self, cancel: &Cancel) {
        info!("Watchdog presence loop started");
        while !cancel.is_cancelled() {
            self.tick();
            if !cancel.sleep(POLL_INTERVAL) {
                break;
            }
        }
    }

    /// One poll of the game state.
    pub fn tick(&self) {
        match self.process_monitor.game_state() {
            Ok(state) => self.apply_state(state, unix_ticks_now()),
            Err(e) => debug!(error = %e, "Presence tick failed"),
        }
    }

    /// Handlers run on the caller's thread after the state is updated, so they see the new state.
    pub fn apply_state(&self, state: GameRuntimeState, now: i64) {
        let (exit, change) = self.step(state, now);
        if let Some(exit) = exit {
            info!(seconds = exit.run_duration.as_secs(), emulator_alive = exit.emulator_still_alive, "Game run ended");
            for h in self.exit_handlers.lock().unwrap().iter() {
                h(&exit);
            }
        }
        if let Some(change) = change {
            for h in self.change_handlers.lock().unwrap().iter() {
                h(&change);
            }
        }
    }

    fn step(&self, state: GameRuntimeState, now: i64) -> (Option<GameExit>, Option<PresenceChange>) {
        let mut s = self.state.lock().unwrap();
        let next = match state {
            GameRuntimeState::Running => GamePresence::InGame,
            GameRuntimeState::Starting => GamePresence::Starting,
            _ => GamePresence::NotRunning,
        };
        let change = |s: &mut State, next| {
            let previous = std::mem::replace(&mut s.current, next);
            PresenceChange { previous, current: next, at: now }
        };

        if s.current == GamePresence::InGame && next != GamePresence::InGame {
            let emulator_still_alive = next == GamePresence::Starting;
            if emulator_still_alive {
                s.falling_polls += 1;
                if s.falling_polls < EXIT_DEBOUNCE_POLLS {
                    return (None, None);
                }
            }
            let ticks = s.in_game_since.take().map_or(0, |since| now - since).max(0);
            s.falling_polls = 0;
            let run_duration = Duration::from_nanos(ticks as u64 * 100);
            let exit = GameExit { at: now, run_duration, emulator_still_alive };
            return (Some(exit), Some(change(&mut s, GamePresence::NotRunning)));
        }

        s.falling_polls = 0;
        if next == GamePresence::InGame && s.in_game_since.is_none() {
            s.in_game_since = Some(now);
        }
        (None, (next != s.current).then(|| change(&mut s, next)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abstractions::TrackedProcess;
    use crate::error::Result;

    struct FakeProcessMonitor;

    impl ProcessMonitor for FakeProcessMonitor {
        fn tracked_processes(&self) -> Result<Vec<TrackedProcess>> {
            Ok(Vec::new())
        }

        fn game_state(&self) -> Result<GameRuntimeState> {
            Ok(GameRuntimeState::NotRunning)
        }

        fn wait_for_game_start(&self, _timeout: Duration, _cancel: &Cancel) -> Result<Option<i32>> {
            Ok(None)
        }

        fn wait_for_game_exit(&self, _cancel: &Cancel) -> Result<()> {
            Ok(())
        }
    }

    const T0: i64 = 1_788_091_200 * 10_000_000; // 2026-08-30 12:00 UTC

    fn at(seconds: i64) -> i64 {
        T0 + seconds * 10_000_000
    }

    type Seen<T> = Arc<Mutex<Vec<T>>>;

    fn create() -> (Arc<GamePresenceService>, Seen<PresenceChange>, Seen<GameExit>) {
        let svc = Arc::new(GamePresenceService::new(Arc::new(FakeProcessMonitor)));
        let changes = Arc::new(Mutex::new(Vec::new()));
        let exits = Arc::new(Mutex::new(Vec::new()));
        let c = changes.clone();
        svc.add_presence_handler(Box::new(move |x| c.lock().unwrap().push(*x)));
        let e = exits.clone();
        svc.add_exit_handler(Box::new(move |x| e.lock().unwrap().push(*x)));
        (svc, changes, exits)
    }

    use GameRuntimeState::{NotRunning, Running, Starting};

    #[test]
    fn startup_to_in_game_raises_ordered_changes() {
        let (svc, changes, _) = create();

        svc.apply_state(NotRunning, at(0));
        svc.apply_state(Starting, at(2));
        svc.apply_state(Running, at(4));

        let seen: Vec<_> = changes.lock().unwrap().iter().map(|c| (c.previous, c.current)).collect();
        assert_eq!(seen, [(GamePresence::NotRunning, GamePresence::Starting), (GamePresence::Starting, GamePresence::InGame)]);
        assert_eq!(svc.current(), GamePresence::InGame);
        assert_eq!(svc.in_game_since(), Some(at(4)));
    }

    #[test]
    fn a_direct_fall_to_not_running_exits_immediately() {
        let (svc, _, exits) = create();

        svc.apply_state(Running, at(0));
        svc.apply_state(NotRunning, at(120));

        let exits = exits.lock().unwrap();
        assert_eq!(exits.len(), 1);
        assert!(!exits[0].emulator_still_alive);
        assert_eq!(exits[0].run_duration, Duration::from_secs(120));
        assert_eq!(svc.current(), GamePresence::NotRunning);
    }

    #[test]
    fn a_fall_to_starting_is_debounced_then_exits_with_the_emulator_alive_hint() {
        let (svc, _, exits) = create();

        svc.apply_state(Running, at(0));
        svc.apply_state(Starting, at(2));
        svc.apply_state(Starting, at(4));
        assert!(exits.lock().unwrap().is_empty());
        assert_eq!(svc.current(), GamePresence::InGame);

        svc.apply_state(Starting, at(6));

        let exits = exits.lock().unwrap();
        assert_eq!(exits.len(), 1);
        assert!(exits[0].emulator_still_alive);
        assert_eq!(svc.current(), GamePresence::NotRunning);
    }

    #[test]
    fn window_flicker_does_not_end_the_run() {
        let (svc, _, exits) = create();

        svc.apply_state(Running, at(0));
        svc.apply_state(Starting, at(2));
        svc.apply_state(Running, at(4));
        svc.apply_state(Starting, at(6));
        svc.apply_state(Running, at(8));

        assert!(exits.lock().unwrap().is_empty());
        assert_eq!(svc.current(), GamePresence::InGame);
        assert_eq!(svc.in_game_since(), Some(at(0)));
    }

    #[test]
    fn exit_fires_exactly_once_per_run() {
        let (svc, _, exits) = create();

        svc.apply_state(Running, at(0));
        svc.apply_state(NotRunning, at(60));
        svc.apply_state(NotRunning, at(62));
        svc.apply_state(NotRunning, at(64));
        assert_eq!(exits.lock().unwrap().len(), 1);

        // A second run raises a second, separate exit.
        svc.apply_state(Running, at(100));
        svc.apply_state(NotRunning, at(160));
        let exits = exits.lock().unwrap();
        assert_eq!(exits.len(), 2);
        assert_eq!(exits[1].run_duration, Duration::from_secs(60));
    }

    #[test]
    fn presence_edges_are_the_only_channel_consumers_see() {
        // A repeated poll of the same state raises nothing: consumers act on transitions.
        let (svc, changes, _) = create();

        svc.apply_state(Running, at(0));
        svc.apply_state(Running, at(2));
        svc.apply_state(NotRunning, at(4));

        let seen: Vec<_> = changes.lock().unwrap().iter().map(|c| c.current).collect();
        assert_eq!(seen, [GamePresence::InGame, GamePresence::NotRunning]);
    }

    #[test]
    fn a_handler_can_read_the_new_state() {
        let svc = Arc::new(GamePresenceService::new(Arc::new(FakeProcessMonitor)));
        let seen = Arc::new(Mutex::new(None));
        let (s, w) = (Arc::downgrade(&svc), seen.clone());
        svc.add_presence_handler(Box::new(move |_| *w.lock().unwrap() = s.upgrade().map(|s| s.current())));

        svc.apply_state(Running, at(0));

        assert_eq!(*seen.lock().unwrap(), Some(GamePresence::InGame));
    }

    #[test]
    fn run_polls_until_cancelled() {
        let svc = Arc::new(GamePresenceService::new(Arc::new(FakeProcessMonitor)));
        svc.apply_state(Running, at(0));
        let cancel = Cancel::new();
        let (s, c) = (svc.clone(), cancel.clone());
        let loop_thread = std::thread::spawn(move || s.run(&c));
        while svc.current() != GamePresence::NotRunning {
            std::thread::sleep(Duration::from_millis(5));
        }
        cancel.cancel();
        loop_thread.join().unwrap();
    }
}
