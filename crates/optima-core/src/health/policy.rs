//! Whether Optima may run a repair that nobody asked for (RepairPolicy.cs). Pure, so every rule is
//! a test.
//!
//! The ladder is climbed one rung at a time, and a rung is only reached when the ones below it
//! were tried and the issue is still there. What bounds it: nothing runs while a game does; a
//! repair that interrupts needs the window on screen; an administrator prompt appears at most once
//! per issue per day, never over a hidden window, and a prompt that was declined is not shown
//! again until the player asks for it.

use super::clock::{TICKS_PER_HOUR, TICKS_PER_MINUTE, TICKS_PER_SECOND, ticks};
use super::{RepairAttempt, RepairOutcome, RepairTier, RepairTrigger};
use crate::json::Stamp;
use crate::models::AutoRepairMode;

/// A rung of an issue's ladder: which repair, and what it asks of the player.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairStep {
    pub id: String,
    pub tier: RepairTier,
}

impl RepairStep {
    pub fn new(id: &str, tier: RepairTier) -> Self {
        Self { id: id.into(), tier }
    }
}

/// Everything the decision depends on, so that the decision is a function of it and nothing else.
#[derive(Debug, Clone)]
pub struct RepairRequest {
    pub ladder: Vec<RepairStep>,
    /// The repairs already run for this issue, in this run and earlier ones.
    pub history: Vec<RepairAttempt>,
    pub mode: AutoRepairMode,
    pub now: Stamp,
    /// A session is running, or the game is, however it was started.
    pub game_running: bool,
    /// Optima's window is on screen: the player would see what a repair does and any prompt it raises.
    pub window_visible: bool,
    /// The elevated helper is already running, so an elevated repair raises no prompt.
    pub helper_connected: bool,
    pub elevation_declined_this_run: bool,
    pub automatic_repairs_last_hour: usize,
    pub last_disruptive_at: Option<Stamp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepairVerdict {
    /// Run the step now, unasked.
    Run,
    /// Not now; the reason says what it is waiting for. Asked again when things change.
    Defer,
    /// The step is the right one and is the player's to start.
    AskUser,
    /// Nothing more for Optima to do about this issue by itself.
    Stop,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairDecision {
    pub verdict: RepairVerdict,
    pub step: Option<RepairStep>,
    pub reason: String,
}

/// Attempts older than this no longer count against a rung: the problem may be a new one.
pub const ATTEMPT_WINDOW_TICKS: i64 = 24 * TICKS_PER_HOUR;
pub const SAFE_RETRY_AFTER_TICKS: i64 = 60 * TICKS_PER_SECOND;
pub const DISRUPTIVE_SPACING_TICKS: i64 = 10 * TICKS_PER_MINUTE;
pub const AUTOMATIC_REPAIRS_PER_HOUR: usize = 6;

fn stop(reason: &str) -> RepairDecision {
    RepairDecision { verdict: RepairVerdict::Stop, step: None, reason: reason.into() }
}

fn defer(reason: &str) -> RepairDecision {
    RepairDecision { verdict: RepairVerdict::Defer, step: None, reason: reason.into() }
}

fn ask(step: &RepairStep, reason: &str) -> RepairDecision {
    RepairDecision { verdict: RepairVerdict::AskUser, step: Some(step.clone()), reason: reason.into() }
}

fn run(step: &RepairStep, reason: &str) -> RepairDecision {
    RepairDecision { verdict: RepairVerdict::Run, step: Some(step.clone()), reason: reason.into() }
}

pub fn decide(request: &RepairRequest) -> RepairDecision {
    if request.mode == AutoRepairMode::Off {
        return stop("automatic repair is off");
    }
    if request.ladder.is_empty() {
        return stop("there is no repair Optima can run for this by itself");
    }

    let now = ticks(&request.now);
    let recent: Vec<&RepairAttempt> = request
        .history
        .iter()
        .filter(|a| a.trigger == RepairTrigger::Background && now - ticks(&a.at) < ATTEMPT_WINDOW_TICKS)
        .collect();
    if recent.iter().any(|a| a.outcome == RepairOutcome::NeedsUser) {
        return stop("the last repair left a step that is yours");
    }

    if request.game_running {
        return defer("waiting for the game to close: nothing is repaired while it runs");
    }
    if request.automatic_repairs_last_hour >= AUTOMATIC_REPAIRS_PER_HOUR {
        return defer("six repairs ran in the last hour; waiting before trying more");
    }

    for step in &request.ladder {
        let tried: Vec<i64> = recent.iter().filter(|a| a.repair_id == step.id).map(|a| ticks(&a.at)).collect();
        let allowed = if step.tier == RepairTier::Safe { 2 } else { 1 };
        if tried.len() >= allowed {
            continue;
        }
        if tried.iter().max().is_some_and(|last| now - last < SAFE_RETRY_AFTER_TICKS) {
            return defer("trying the same repair once more in a minute");
        }
        return gate(step, request, &recent);
    }
    stop("every repair Optima can run by itself was tried")
}

fn gate(step: &RepairStep, request: &RepairRequest, recent: &[&RepairAttempt]) -> RepairDecision {
    if step.tier == RepairTier::Safe {
        return run(step, "safe to run unasked");
    }
    if request.mode != AutoRepairMode::Escalate {
        return ask(
            step,
            if step.tier == RepairTier::Elevated {
                "needs administrator rights, so it waits for you"
            } else {
                "interrupts what is running, so it waits for you"
            },
        );
    }

    // An elevated repair with the helper already running raises no prompt: it is only disruptive.
    if step.tier == RepairTier::Elevated && !request.helper_connected {
        if request.elevation_declined_this_run {
            return ask(step, "an administrator prompt was declined; it is not shown again until you ask");
        }
        if recent.iter().any(|a| a.tier == RepairTier::Elevated) {
            return ask(step, "an administrator prompt was already shown for this today");
        }
        if !request.window_visible {
            return defer("needs an administrator prompt, which is not raised over a hidden window");
        }
        return run(step, "the safe repairs did not help; this one needs administrator rights");
    }

    if !request.window_visible {
        return defer("waiting for the window: a repair that interrupts is not run out of sight");
    }
    if request.last_disruptive_at.as_ref().is_some_and(|last| ticks(&request.now) - ticks(last) < DISRUPTIVE_SPACING_TICKS) {
        return defer("another interrupting repair ran a moment ago");
    }
    run(step, "the safe repairs did not help")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::health::clock::shifted;
    use crate::health::repair_catalog;
    use crate::models::error_catalog;

    const NOW: &str = "2026-10-06T21:00:00+03:00";

    fn now() -> Stamp {
        Stamp(NOW.into())
    }

    fn start_platform() -> RepairStep {
        RepairStep::new("start-platform", RepairTier::Safe)
    }
    fn restart_platform() -> RepairStep {
        RepairStep::new("restart-platform", RepairTier::Disruptive)
    }
    fn enable_hypervisor() -> RepairStep {
        RepairStep::new("enable-hypervisor", RepairTier::Elevated)
    }

    fn request(ladder: Vec<RepairStep>) -> RepairRequest {
        RepairRequest {
            ladder,
            history: Vec::new(),
            mode: AutoRepairMode::Escalate,
            now: now(),
            game_running: false,
            window_visible: true,
            helper_connected: false,
            elevation_declined_this_run: false,
            automatic_repairs_last_hour: 0,
            last_disruptive_at: None,
        }
    }

    fn with_history(ladder: Vec<RepairStep>, history: Vec<RepairAttempt>) -> RepairRequest {
        RepairRequest { history, ..request(ladder) }
    }

    fn tried_as(step: &RepairStep, ago: i64, outcome: RepairOutcome, trigger: RepairTrigger) -> RepairAttempt {
        RepairAttempt {
            issue_key: "LAUNCH_FAILED".into(),
            repair_id: step.id.clone(),
            tier: step.tier,
            trigger,
            at: shifted(&now(), -ago),
            outcome,
            summary: "it did not help".into(),
        }
    }

    fn tried(step: &RepairStep, ago: i64) -> RepairAttempt {
        tried_as(step, ago, RepairOutcome::Failed, RepairTrigger::Background)
    }

    const MINUTES_5: i64 = 5 * TICKS_PER_MINUTE;

    #[test]
    fn switched_off_optima_repairs_nothing() {
        let decision = decide(&RepairRequest { mode: AutoRepairMode::Off, ..request(vec![start_platform()]) });

        assert_eq!(decision.verdict, RepairVerdict::Stop);
    }

    #[test]
    fn an_issue_without_a_ladder_is_not_optimas_to_repair() {
        assert_eq!(decide(&request(vec![])).verdict, RepairVerdict::Stop);
    }

    #[test]
    fn a_safe_repair_runs_unasked_even_with_the_window_hidden() {
        for mode in [AutoRepairMode::SafeOnly, AutoRepairMode::Escalate] {
            let decision = decide(&RepairRequest { mode, window_visible: false, ..request(vec![start_platform(), restart_platform()]) });

            assert_eq!((decision.verdict, decision.step), (RepairVerdict::Run, Some(start_platform())));
        }
    }

    #[test]
    fn nothing_runs_while_a_game_is_running() {
        for step in [start_platform(), restart_platform(), enable_hypervisor()] {
            let decision = decide(&RepairRequest { game_running: true, helper_connected: true, ..request(vec![step]) });

            assert_eq!(decision.verdict, RepairVerdict::Defer);
            assert!(decision.reason.contains("game"));
        }
    }

    #[test]
    fn a_safe_repair_gets_a_second_try_a_minute_later() {
        let ladder = || vec![start_platform(), restart_platform()];
        let too_soon = decide(&with_history(ladder(), vec![tried(&start_platform(), 10 * TICKS_PER_SECOND)]));
        let later = decide(&with_history(ladder(), vec![tried(&start_platform(), 2 * TICKS_PER_MINUTE)]));

        assert_eq!(too_soon.verdict, RepairVerdict::Defer);
        assert_eq!((later.verdict, later.step), (RepairVerdict::Run, Some(start_platform())));
    }

    #[test]
    fn the_next_rung_is_reached_only_when_the_one_below_was_used_up() {
        let ladder = || vec![start_platform(), restart_platform()];
        let once = decide(&with_history(ladder(), vec![tried(&start_platform(), MINUTES_5)]));
        let twice = decide(&with_history(ladder(), vec![tried(&start_platform(), 8 * TICKS_PER_MINUTE), tried(&start_platform(), MINUTES_5)]));

        assert_eq!(once.step, Some(start_platform()));
        assert_eq!((twice.verdict, twice.step), (RepairVerdict::Run, Some(restart_platform())));
    }

    #[test]
    fn a_repair_that_said_it_worked_still_counts_when_the_issue_is_back() {
        // The policy is only asked about open issues: a rung that reported success and left the
        // issue open, or open again, is a rung that did not help.
        let fixed = |ago| tried_as(&start_platform(), ago, RepairOutcome::Fixed, RepairTrigger::Background);
        let decision = decide(&with_history(vec![start_platform(), restart_platform()], vec![fixed(8 * TICKS_PER_MINUTE), fixed(MINUTES_5)]));

        assert_eq!(decision.step, Some(restart_platform()));
    }

    #[test]
    fn in_safe_only_mode_anything_more_waits_for_a_click() {
        for tier in [RepairTier::Disruptive, RepairTier::Elevated] {
            let step = RepairStep::new("x", tier);

            let decision = decide(&RepairRequest { mode: AutoRepairMode::SafeOnly, ..request(vec![step.clone()]) });

            assert_eq!((decision.verdict, decision.step), (RepairVerdict::AskUser, Some(step)));
        }
    }

    #[test]
    fn an_interrupting_repair_is_not_run_out_of_sight() {
        let hidden = decide(&RepairRequest { window_visible: false, ..request(vec![restart_platform()]) });
        let visible = decide(&request(vec![restart_platform()]));

        assert_eq!(hidden.verdict, RepairVerdict::Defer);
        assert_eq!((visible.verdict, visible.step), (RepairVerdict::Run, Some(restart_platform())));
    }

    #[test]
    fn interrupting_repairs_are_kept_ten_minutes_apart() {
        let after = |minutes: i64| RepairRequest { last_disruptive_at: Some(shifted(&now(), -minutes * TICKS_PER_MINUTE)), ..request(vec![restart_platform()]) };

        assert_eq!(decide(&after(3)).verdict, RepairVerdict::Defer);
        assert_eq!(decide(&after(11)).verdict, RepairVerdict::Run);
    }

    #[test]
    fn an_administrator_prompt_is_never_raised_over_a_hidden_window() {
        let decision = decide(&RepairRequest { window_visible: false, ..request(vec![enable_hypervisor()]) });

        assert_eq!(decision.verdict, RepairVerdict::Defer);
        assert!(decision.reason.contains("hidden window"));
    }

    #[test]
    fn a_declined_prompt_stops_the_ladder_until_the_player_asks() {
        let decision = decide(&RepairRequest { elevation_declined_this_run: true, ..request(vec![enable_hypervisor()]) });

        assert_eq!((decision.verdict, decision.step.clone()), (RepairVerdict::AskUser, Some(enable_hypervisor())));
        assert!(decision.reason.contains("declined"));
    }

    #[test]
    fn an_issue_gets_one_prompt_a_day() {
        let other = RepairStep::new("restart-helper", RepairTier::Elevated);

        let decision = decide(&with_history(vec![enable_hypervisor(), other.clone()], vec![tried(&enable_hypervisor(), 3 * TICKS_PER_HOUR)]));

        // The first elevated rung is used up; the second would be a second prompt the same day.
        assert_eq!((decision.verdict, decision.step), (RepairVerdict::AskUser, Some(other)));
    }

    #[test]
    fn with_the_helper_already_running_an_elevated_repair_prompts_for_nothing() {
        // No prompt will appear, so the rules about prompts do not apply; the ones about
        // interrupting still do.
        let connected = decide(&RepairRequest { helper_connected: true, elevation_declined_this_run: true, ..request(vec![enable_hypervisor()]) });
        let hidden = decide(&RepairRequest { helper_connected: true, window_visible: false, ..request(vec![enable_hypervisor()]) });

        assert_eq!((connected.verdict, connected.step), (RepairVerdict::Run, Some(enable_hypervisor())));
        assert_eq!(hidden.verdict, RepairVerdict::Defer);
    }

    #[test]
    fn a_repair_that_left_a_step_for_the_player_ends_the_ladder() {
        let decision = decide(&with_history(
            vec![start_platform(), restart_platform()],
            vec![tried_as(&start_platform(), MINUTES_5, RepairOutcome::NeedsUser, RepairTrigger::Background)],
        ));

        assert_eq!(decision.verdict, RepairVerdict::Stop);
    }

    #[test]
    fn six_repairs_an_hour_is_the_ceiling() {
        let after = |n| RepairRequest { automatic_repairs_last_hour: n, ..request(vec![start_platform()]) };

        assert_eq!(decide(&after(6)).verdict, RepairVerdict::Defer);
        assert_eq!(decide(&after(5)).verdict, RepairVerdict::Run);
    }

    #[test]
    fn what_was_tried_yesterday_no_longer_counts_against_a_rung() {
        let decision = decide(&with_history(
            vec![start_platform(), restart_platform()],
            vec![tried(&start_platform(), 30 * TICKS_PER_HOUR), tried(&start_platform(), 25 * TICKS_PER_HOUR)],
        ));

        assert_eq!(decision.step, Some(start_platform()));
    }

    #[test]
    fn what_the_player_ran_does_not_use_up_optimas_rungs() {
        let by_user = |ago| tried_as(&start_platform(), ago, RepairOutcome::Failed, RepairTrigger::User);
        let decision = decide(&with_history(vec![start_platform(), restart_platform()], vec![by_user(8 * TICKS_PER_MINUTE), by_user(MINUTES_5)]));

        assert_eq!(decision.step, Some(start_platform()));
    }

    #[test]
    fn when_every_rung_was_tried_optima_stops() {
        let decision = decide(&with_history(
            vec![start_platform(), restart_platform()],
            vec![
                tried(&start_platform(), 20 * TICKS_PER_MINUTE),
                tried(&start_platform(), 15 * TICKS_PER_MINUTE),
                tried(&restart_platform(), 12 * TICKS_PER_MINUTE),
            ],
        ));

        assert_eq!(decision.verdict, RepairVerdict::Stop);
    }

    #[test]
    fn every_issue_with_a_repair_plan_is_in_the_guide() {
        let missing: Vec<&str> = repair_catalog::codes().into_iter().filter(|c| error_catalog::find(c).is_none()).collect();

        assert!(missing.is_empty(), "repair plans for codes without a guide entry: {missing:?}");
    }

    #[test]
    fn a_repair_that_makes_a_choice_for_the_player_is_never_on_a_ladder() {
        // Restoring a three-week-old backup or keeping the current file is a decision, not a repair.
        let plan = repair_catalog::plan_for("VDD_RESTORE_PENDING");

        assert!(plan.ladder.is_empty());
        assert!(!plan.by_hand_only.is_empty());
    }
}
