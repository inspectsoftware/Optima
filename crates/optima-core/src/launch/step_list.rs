//! The session page's step list, moved along by the launch's progress reports (LaunchStepList.cs).
//! The rows are in the order things happen: the install is checked, the profile goes on, the
//! virtual display comes on before the game is launched, the game starts, and everything is put
//! back when it exits. A game found running gets the display in the same place, before it is
//! watched. Kept apart from the page so these rules can be tested; the page copies the states and
//! lines onto its rows.

use super::{LaunchPhase, LaunchProgress};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StepState {
    #[default]
    Todo,
    Live,
    Done,
    /// Not part of this session: switched off, or given up on. It looks like a step still to come.
    Skipped,
    Failed,
}

const LAUNCHER: usize = 0;
const PROFILE: usize = 1;
const DISPLAY: usize = 2;
const GAME: usize = 3;
const RESTORE: usize = 4;

#[derive(Debug, Default)]
pub struct LaunchStepList {
    states: [StepState; RESTORE + 1],
    /// What each row says beside its title; none for the row's own line.
    details: [Option<String>; RESTORE + 1],
    /// The game has been seen running in this session: the watch has begun.
    game_seen_running: bool,
}

impl LaunchStepList {
    pub const LAUNCHER: usize = LAUNCHER;
    pub const PROFILE: usize = PROFILE;
    pub const DISPLAY: usize = DISPLAY;
    pub const GAME: usize = GAME;
    pub const RESTORE: usize = RESTORE;

    pub fn new() -> Self {
        Self::default()
    }

    pub fn states(&self) -> &[StepState] {
        &self.states
    }

    pub fn details(&self) -> &[Option<String>] {
        &self.details
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn apply(&mut self, progress: &LaunchProgress) {
        match progress.phase {
            LaunchPhase::Idle => return,
            LaunchPhase::Completed => return self.complete(progress.skipped),
            LaunchPhase::Failed => return self.fail(),
            // Every session starts here, one that watch mode attached to as well as one PLAY
            // started, and nothing from the last one may show through.
            LaunchPhase::Validating => self.reset(),
            _ => {}
        }

        self.game_seen_running |= progress.phase == LaunchPhase::Monitoring;

        if progress.phase == LaunchPhase::ConfiguringDisplay && progress.skipped {
            // Why is on the session's notices; the row only says that it was not set up. Not "off":
            // the display can have come on and then refused the chosen mode.
            self.states[DISPLAY] = StepState::Skipped;
            self.details[DISPLAY] = Some("not set up".into());
            return;
        }

        let live = match progress.phase {
            LaunchPhase::Validating => LAUNCHER,
            LaunchPhase::ApplyingPerformanceProfile => PROFILE,
            LaunchPhase::StartingPlatform | LaunchPhase::WaitingForGame | LaunchPhase::Monitoring => GAME,
            LaunchPhase::ConfiguringDisplay => DISPLAY,
            LaunchPhase::Restoring => RESTORE,
            _ => return,
        };

        if live >= GAME {
            // The display row comes before the game's, and is settled once the launch or the watch
            // begins: it came on, it was given up on (marked when that happened), or it was never asked for.
            match self.states[DISPLAY] {
                StepState::Live | StepState::Done => {
                    self.states[DISPLAY] = StepState::Done;
                    self.details[DISPLAY] = Some("on while the game runs".into());
                }
                StepState::Todo => {
                    self.states[DISPLAY] = StepState::Skipped;
                    self.details[DISPLAY] = Some("off on the Display page".into());
                }
                _ => {}
            }
        }

        for state in &mut self.states[..live] {
            if *state != StepState::Skipped {
                *state = StepState::Done;
            }
        }
        self.states[live] = StepState::Live;
        self.details[live] = Some(if progress.phase == LaunchPhase::Monitoring { "running".into() } else { progress.message.clone() });
    }

    /// The session ended and everything was put back. A skipped step stays skipped, and a step the
    /// session never got to stays to come. Nor is the step a cancel stopped in ticked off: a game
    /// that was still being waited for never ran, and a display still coming on never came on. A
    /// game that was already running did run, and keeps its tick.
    pub fn complete(&mut self, cancelled: bool) {
        for i in 0..RESTORE {
            if cancelled && self.states[i] == StepState::Live && !(i == GAME && self.game_seen_running) {
                self.states[i] = StepState::Skipped;
                self.details[i] = Some("cancelled".into());
            } else if matches!(self.states[i], StepState::Live | StepState::Done) {
                self.states[i] = StepState::Done;
            }
        }
        self.states[RESTORE] = StepState::Done;
        self.details[RESTORE] = Some("everything restored".into());
    }

    /// The session failed: the step that was running is the one that failed.
    pub fn fail(&mut self) {
        // A failure is reported twice (by the phase and by the result); the second report finds no
        // live step and must not blame the first one.
        if self.states.contains(&StepState::Failed) {
            return;
        }
        let live = self.states.iter().position(|s| *s == StepState::Live).unwrap_or(LAUNCHER);
        self.states[live] = StepState::Failed;
    }
}

#[cfg(test)]
mod tests {
    use super::StepState::*;
    use super::*;

    /// Feeds the reports in, checking after each one that no more than one row is running.
    fn run(steps: &mut LaunchStepList, reports: &[LaunchProgress]) {
        for report in reports {
            steps.apply(report);
            assert!(steps.states().iter().filter(|s| **s == Live).count() <= 1, "two rows running after {:?}: {:?}", report.phase, steps.states());
        }
    }

    fn fresh(reports: &[LaunchProgress]) -> LaunchStepList {
        let mut steps = LaunchStepList::new();
        run(&mut steps, reports);
        steps
    }

    fn p(phase: LaunchPhase, message: &str) -> LaunchProgress {
        LaunchProgress { phase, message: message.into(), skipped: false }
    }

    fn up_to_the_profile() -> Vec<LaunchProgress> {
        vec![
            p(LaunchPhase::Validating, "Checking Google Play Games and Critical Ops…"),
            p(LaunchPhase::ApplyingPerformanceProfile, "Applying performance profile…"),
        ]
    }

    fn the_display() -> LaunchProgress {
        p(LaunchPhase::ConfiguringDisplay, "Configuring virtual display 1920x1080 @ 240 Hz…")
    }

    fn the_launch() -> Vec<LaunchProgress> {
        vec![
            p(LaunchPhase::StartingPlatform, "Launching Critical Ops through Google Play Games…"),
            p(LaunchPhase::WaitingForGame, "Waiting for the game to start…"),
        ]
    }

    /// A PLAY with the display switched off on the Display page.
    fn up_to_the_game() -> Vec<LaunchProgress> {
        [up_to_the_profile(), the_launch()].concat()
    }

    fn cancelled() -> LaunchProgress {
        LaunchProgress { phase: LaunchPhase::Completed, message: "Cancelled. Settings restored.".into(), skipped: true }
    }

    fn detail(steps: &LaunchStepList, row: usize) -> Option<&str> {
        steps.details()[row].as_deref()
    }

    #[test]
    fn with_the_display_it_comes_on_before_the_game_is_launched() {
        let mut steps = fresh(&[up_to_the_profile(), vec![the_display()]].concat());

        assert_eq!(steps.states(), [Done, Done, Live, Todo, Todo]);
        assert_eq!(detail(&steps, DISPLAY), Some("Configuring virtual display 1920x1080 @ 240 Hz…"));
        assert_eq!(detail(&steps, GAME), None);

        run(&mut steps, &the_launch());
        assert_eq!(steps.states(), [Done, Done, Done, Live, Todo]);
        assert_eq!(detail(&steps, GAME), Some("Waiting for the game to start…"));
        assert_eq!(detail(&steps, DISPLAY), Some("on while the game runs"));

        run(&mut steps, &[p(LaunchPhase::Monitoring, "Critical Ops is running.")]);
        assert_eq!(steps.states(), [Done, Done, Done, Live, Todo]);
        assert_eq!(detail(&steps, GAME), Some("running"));

        run(&mut steps, &[p(LaunchPhase::Restoring, "Restoring system settings…"), p(LaunchPhase::Completed, "Session complete.")]);
        assert!(steps.states().iter().all(|s| *s == Done));
        assert_eq!(detail(&steps, RESTORE), Some("everything restored"));
    }

    #[test]
    fn without_the_display_it_is_shown_as_not_used_rather_than_done() {
        let mut steps = fresh(&[up_to_the_game(), vec![p(LaunchPhase::Monitoring, "Critical Ops is running.")]].concat());

        assert_eq!(steps.states(), [Done, Done, Skipped, Live, Todo]);
        assert_eq!(detail(&steps, DISPLAY), Some("off on the Display page"));

        run(&mut steps, &[p(LaunchPhase::Restoring, ""), p(LaunchPhase::Completed, "")]);
        assert_eq!(steps.states(), [Done, Done, Skipped, Done, Done]);
    }

    #[test]
    fn a_display_that_was_given_up_stays_skipped_while_the_game_plays_on() {
        let given_up = LaunchProgress {
            phase: LaunchPhase::ConfiguringDisplay,
            message: "The virtual display was not set up. The game carries on.".into(),
            skipped: true,
        };
        let mut steps = fresh(&[up_to_the_profile(), vec![the_display(), given_up]].concat());

        // Nothing is running for the moment the display was given up; the game row takes over next.
        assert_eq!(steps.states()[DISPLAY], Skipped);
        assert_eq!(detail(&steps, DISPLAY), Some("not set up"));

        run(&mut steps, &[the_launch(), vec![p(LaunchPhase::Monitoring, "Critical Ops is running.")]].concat());
        assert_eq!(steps.states(), [Done, Done, Skipped, Live, Todo]);
        assert_eq!(detail(&steps, DISPLAY), Some("not set up"));

        run(&mut steps, &[p(LaunchPhase::Restoring, ""), p(LaunchPhase::Completed, "")]);
        assert_eq!(steps.states()[DISPLAY], Skipped);
    }

    #[test]
    fn a_failure_marks_the_row_that_was_running() {
        for (last, failed) in [
            (LaunchPhase::StartingPlatform, GAME),
            (LaunchPhase::WaitingForGame, GAME),
            (LaunchPhase::Monitoring, GAME),
            (LaunchPhase::ConfiguringDisplay, DISPLAY),
            (LaunchPhase::ApplyingPerformanceProfile, PROFILE),
        ] {
            let mut steps = fresh(&[p(LaunchPhase::Validating, ""), p(LaunchPhase::ApplyingPerformanceProfile, ""), p(last, "")]);

            run(&mut steps, &[p(LaunchPhase::Failed, "The game did not start within three minutes.")]);
            // The result reports the same failure a second time.
            steps.fail();

            assert_eq!(steps.states()[failed], Failed, "{last:?}");
            assert_eq!(steps.states().iter().filter(|s| **s == Failed).count(), 1);
            assert!(!steps.states().contains(&Live));
        }
    }

    #[test]
    fn a_cancel_before_the_game_is_up_does_not_tick_off_the_game() {
        // The cancel path reports Completed straight after the phase it stopped in.
        let steps = fresh(&[up_to_the_profile(), vec![the_display()], the_launch(), vec![cancelled()]].concat());

        assert_eq!(steps.states(), [Done, Done, Done, Skipped, Done]);
        assert_eq!(detail(&steps, GAME), Some("cancelled"));
        assert_eq!(detail(&steps, RESTORE), Some("everything restored"));
    }

    #[test]
    fn a_cancel_while_the_display_comes_on_does_not_tick_it_off() {
        let steps = fresh(&[up_to_the_profile(), vec![the_display(), cancelled()]].concat());

        assert_eq!(steps.states(), [Done, Done, Skipped, Todo, Done]);
        assert_eq!(detail(&steps, DISPLAY), Some("cancelled"));
        assert_eq!(detail(&steps, GAME), None);
    }

    #[test]
    fn a_cancel_while_the_game_runs_keeps_the_games_tick() {
        let steps = fresh(&[up_to_the_game(), vec![p(LaunchPhase::Monitoring, "Critical Ops is running."), cancelled()]].concat());

        assert_eq!(steps.states()[GAME], Done);
        assert_eq!(detail(&steps, GAME), Some("running"));
    }

    #[test]
    fn a_failure_before_any_report_blames_the_first_row() {
        let mut steps = LaunchStepList::new();

        steps.fail();

        assert_eq!(steps.states()[LAUNCHER], Failed);
    }

    #[test]
    fn a_watch_session_starts_from_a_clear_list_and_has_the_game_running_from_the_start() {
        // The last session ended and left every row done.
        let mut steps = fresh(&[up_to_the_game(), vec![p(LaunchPhase::Monitoring, ""), p(LaunchPhase::Completed, "")]].concat());

        // Watch mode attaches to a game that is already up: no launch and no wait for it.
        run(&mut steps, &[p(LaunchPhase::Validating, "Game detected. Applying the selected profile…")]);
        assert_eq!(steps.states(), [Live, Todo, Todo, Todo, Todo]);
        assert_eq!(detail(&steps, RESTORE), None);

        run(&mut steps, &[p(LaunchPhase::ApplyingPerformanceProfile, ""), the_display(), p(LaunchPhase::Monitoring, "")]);
        assert_eq!(steps.states(), [Done, Done, Done, Live, Todo]);
    }
}
