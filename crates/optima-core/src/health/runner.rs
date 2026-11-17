//! Runs repairs (RepairRunner.cs): the ones the player asks for, and the ones the policy allows
//! unasked. One at a time, each written down before anything else happens, and each followed by
//! the check that proves whether it worked where the issue has one.
//!
//! Driving it: call `evaluate` on a worker whenever the issue list changes (the engine's changed
//! handler) and whenever the moment changes without the list changing (the game closed, the window
//! came back, the mode was switched). C# subscribed itself to the engine; here the app wires it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tracing::{debug, info, warn};

use super::clock::{Clock, TICKS_PER_HOUR, ticks, wall};
use super::policy::{self, RepairRequest, RepairStep, RepairVerdict};
use super::{ExceptionDetail, Issue, IssueEngine, IssueState, RepairAction, RepairAttempt, RepairOutcome, RepairResult, RepairTier, RepairTrigger, repair_catalog};
use crate::abstractions::Handler;
use crate::error::{Cancel, Error, Result};
use crate::models::{AutoRepairMode, DiagnosticStatus};
use crate::text;

/// What the policy needs to know about the moment, asked for fresh at every decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RepairEnvironment {
    pub mode: AutoRepairMode,
    pub game_running: bool,
    pub window_visible: bool,
    pub helper_connected: bool,
    pub elevation_declined_this_run: bool,
}

/// A repair that interrupts or asks for administrator rights says so before it runs, and the
/// player gets a few seconds to stop it. True when it should go ahead. Blocks for those seconds.
pub type Announce = Box<dyn Fn(&Issue, &dyn RepairAction, &Cancel) -> bool + Send + Sync>;

pub struct RepairRunner {
    issues: Arc<IssueEngine>,
    actions: Vec<Arc<dyn RepairAction>>,
    environment: Box<dyn Fn() -> RepairEnvironment + Send + Sync>,
    clock: Clock,
    announce: Option<Announce>,
    one: Mutex<()>,
    evaluating: AtomicBool,
    again: AtomicBool,
    attempted: Mutex<Vec<Handler<RepairAttempt>>>,
}

impl RepairRunner {
    pub fn new(
        issues: Arc<IssueEngine>,
        actions: Vec<Arc<dyn RepairAction>>,
        environment: impl Fn() -> RepairEnvironment + Send + Sync + 'static,
        clock: Clock,
        announce: Option<Announce>,
    ) -> Self {
        Self {
            issues,
            actions,
            environment: Box::new(environment),
            clock,
            announce,
            one: Mutex::new(()),
            evaluating: AtomicBool::new(false),
            again: AtomicBool::new(false),
            attempted: Mutex::default(),
        }
    }

    /// Hears every repair that ran, asked for or not, on whatever thread ran it.
    pub fn add_attempted_handler(&self, handler: Handler<RepairAttempt>) {
        self.attempted.lock().unwrap_or_else(|e| e.into_inner()).push(handler);
    }

    fn action(&self, id: &str) -> Option<&Arc<dyn RepairAction>> {
        self.actions.iter().find(|a| text::eq_ignore_case(a.id(), id))
    }

    /// What a repair is called on its button; the id itself for one that is not registered here.
    pub fn title_for(&self, repair_id: &str) -> String {
        self.action(repair_id).map_or_else(|| repair_id.to_string(), |a| a.title().to_string())
    }

    /// The repairs an issue offers as buttons: its ladder, then the ones only ever run by hand.
    pub fn actions_for(&self, issue: &Issue) -> Vec<Arc<dyn RepairAction>> {
        repair_catalog::plan_for(&issue.code).all().filter_map(|id| self.action(id).cloned()).collect()
    }

    /// One pass over the open issues: for each with a ladder, ask the policy and do what it says. A
    /// pass asked for while one runs is not lost: the running one goes round again.
    pub fn evaluate(&self, cancel: &Cancel) {
        if self.evaluating.swap(true, Ordering::SeqCst) {
            self.again.store(true, Ordering::SeqCst);
            return;
        }
        loop {
            loop {
                self.again.store(false, Ordering::SeqCst);
                if let Err(e) = self.pass(cancel) {
                    if !matches!(e, Error::Cancelled) {
                        warn!(error = %e, "Looking for something to repair failed");
                    }
                    break;
                }
                if !self.again.load(Ordering::SeqCst) {
                    break;
                }
            }
            self.evaluating.store(false, Ordering::SeqCst);
            // Asked for between the loop's last look and the line above: nobody is running any
            // more, so this caller goes round once more unless another one took over.
            if !self.again.swap(false, Ordering::SeqCst) || cancel.is_cancelled() || self.evaluating.swap(true, Ordering::SeqCst) {
                return;
            }
        }
    }

    fn pass(&self, cancel: &Cancel) -> Result<()> {
        for issue in self.issues.issues() {
            if matches!(issue.state, IssueState::Open | IssueState::NeedsUser) {
                self.consider(&issue, cancel)?;
            }
        }
        Ok(())
    }

    fn consider(&self, issue: &Issue, cancel: &Cancel) -> Result<()> {
        let ladder: Vec<RepairStep> = repair_catalog::plan_for(&issue.code)
            .ladder
            .iter()
            .filter_map(|id| self.action(id))
            .map(|a| RepairStep::new(a.id(), a.tier()))
            .collect();
        if ladder.is_empty() {
            return Ok(());
        }

        let environment = (self.environment)();
        let now = (self.clock)();
        let all = self.issues.attempts();
        let unasked: Vec<&RepairAttempt> = all.iter().filter(|a| a.trigger == RepairTrigger::Background).collect();
        let decision = policy::decide(&RepairRequest {
            ladder,
            history: all.iter().filter(|a| a.issue_key == issue.key).cloned().collect(),
            mode: environment.mode,
            game_running: environment.game_running,
            window_visible: environment.window_visible,
            helper_connected: environment.helper_connected,
            elevation_declined_this_run: environment.elevation_declined_this_run,
            automatic_repairs_last_hour: unasked.iter().filter(|a| ticks(&now) - ticks(&a.at) < TICKS_PER_HOUR).count(),
            last_disruptive_at: unasked.iter().filter(|a| a.tier != RepairTier::Safe).max_by_key(|a| ticks(&a.at)).map(|a| a.at.clone()),
            now,
        });

        match decision.verdict {
            RepairVerdict::Run => {
                let Some(action) = decision.step.and_then(|s| self.action(&s.id).cloned()) else { return Ok(()) };
                if action.tier() != RepairTier::Safe && !self.announce_first(issue, action.as_ref(), cancel) {
                    return Ok(());
                }
                self.run_core(issue, action.as_ref(), RepairTrigger::Background, cancel)?;
            }
            RepairVerdict::AskUser => self.issues.set_state(&issue.key, IssueState::NeedsUser, &decision.reason),
            RepairVerdict::Defer => self.issues.set_state(&issue.key, IssueState::Open, &decision.reason),
            RepairVerdict::Stop => {}
        }
        Ok(())
    }

    /// Stopping a repair is an answer, and it is kept: the attempt is written down as left to the
    /// player, which ends the ladder until they press the button.
    fn announce_first(&self, issue: &Issue, action: &dyn RepairAction, cancel: &Cancel) -> bool {
        let Some(announce) = &self.announce else { return true };
        if !announce(issue, action, cancel) {
            self.issues.record_attempt(RepairAttempt {
                issue_key: issue.key.clone(),
                repair_id: action.id().into(),
                tier: action.tier(),
                trigger: RepairTrigger::Background,
                at: (self.clock)(),
                outcome: RepairOutcome::NeedsUser,
                summary: "You stopped it before it ran.".into(),
            });
            self.issues.set_state(&issue.key, IssueState::NeedsUser, &format!("You stopped \"{}\". It is on the card when you want it.", action.title()));
            return false;
        }
        // A few seconds passed. If a game started in them, the repair waits like any other.
        if (self.environment)().game_running {
            self.issues.set_state(&issue.key, IssueState::Open, "waiting for the game to close: nothing is repaired while it runs");
            return false;
        }
        true
    }

    /// Runs a repair the player asked for. No policy: the click is the permission.
    pub fn run(&self, issue_key: &str, repair_id: &str, cancel: &Cancel) -> Result<RepairResult> {
        let issue = self.issues.issues().into_iter().find(|i| i.key == issue_key);
        match (issue, self.action(repair_id).cloned()) {
            (Some(issue), Some(action)) => self.run_core(&issue, action.as_ref(), RepairTrigger::User, cancel),
            _ => Ok(RepairResult::new(RepairOutcome::NotNeeded, "The issue is no longer on the list.")),
        }
    }

    fn run_core(&self, issue: &Issue, action: &dyn RepairAction, trigger: RepairTrigger, cancel: &Cancel) -> Result<RepairResult> {
        let _one = self.one.lock().unwrap_or_else(|e| e.into_inner());
        cancel.check()?;
        self.issues.set_state(&issue.key, IssueState::Repairing, &format!("{}…", action.title()));

        let result = match action.run(issue, cancel) {
            Ok(result) => result,
            Err(Error::Cancelled) => {
                // Nothing looks at an issue marked as being repaired, so one left that way by a
                // cancel would say "repairing" for good.
                self.issues.set_state(&issue.key, IssueState::Open, "the repair was cancelled");
                return Err(Error::Cancelled);
            }
            Err(e) => {
                warn!(repair = action.id(), error = %e, "Repair failed to run");
                RepairResult::new(RepairOutcome::Failed, ExceptionDetail::capture(&e).summary())
            }
        };

        let attempt = RepairAttempt {
            issue_key: issue.key.clone(),
            repair_id: action.id().into(),
            tier: action.tier(),
            trigger,
            at: (self.clock)(),
            outcome: result.outcome,
            summary: result.summary.clone(),
        };
        self.issues.record_attempt(attempt.clone());
        info!(repair = action.id(), issue = %issue.code, trigger = trigger.name(), outcome = result.outcome.name(), summary = %result.summary, "Repair ran");

        let plan = repair_catalog::plan_for(&issue.code);
        let mut state = match result.outcome {
            RepairOutcome::Fixed | RepairOutcome::NotNeeded => IssueState::Repaired,
            RepairOutcome::NeedsUser => IssueState::NeedsUser,
            RepairOutcome::Failed => IssueState::Open,
        };
        if result.outcome == RepairOutcome::NotNeeded && plan.verify_check.is_none() {
            // "Nothing needed doing" changed nothing, and with no check to ask there is no reason
            // to call the issue repaired. It stays open for the next step of the ladder.
            state = IssueState::Open;
        }
        let mut still_there = false;
        if state == IssueState::Repaired
            && let Some(check) = plan.verify_check
        {
            // The repair's own word is not the proof; the check that raised the issue is.
            let verified = self.issues.run_check(check, cancel)?;
            still_there = verified.is_some_and(|r| matches!(r.status, DiagnosticStatus::Warning | DiagnosticStatus::Fail));
            if still_there {
                state = IssueState::Open;
            }
        }

        self.issues.set_state(&issue.key, state, &self.describe(action, trigger, &result, still_there));
        for handler in self.attempted.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            handler(&attempt);
        }
        debug!(repair = action.id(), "Repair recorded");
        Ok(result)
    }

    fn describe(&self, action: &dyn RepairAction, trigger: RepairTrigger, result: &RepairResult, still_there: bool) -> String {
        let who = if trigger == RepairTrigger::Background { "Optima ran" } else { "You ran" };
        let at = wall(&(self.clock)());
        let outcome = match result.outcome {
            RepairOutcome::Fixed if still_there => "it ran, and the check still fails",
            RepairOutcome::Fixed => "done",
            RepairOutcome::NotNeeded => "nothing needed doing",
            RepairOutcome::NeedsUser => "the rest is yours",
            RepairOutcome::Failed => "it did not work",
        };
        format!("{who} \"{}\" at {}: {outcome}. {}", action.title(), at.hours_minutes(), result.summary).trim_end().to_string()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;
    use crate::abstractions::DiagnosticCheck;
    use crate::configuration::JsonStore;
    use crate::configuration::store::tests::TempDir;
    use crate::health::IssueStateFile;
    use crate::health::clock::TICKS_PER_MINUTE;
    use crate::health::engine::tests::{TestClock, failing};
    use crate::models::DiagnosticResult;

    pub struct FakeRepair {
        id: String,
        title: String,
        tier: RepairTier,
        runs: AtomicUsize,
        pub result: Mutex<RepairResult>,
        pub fails_with: Mutex<Option<String>>,
    }

    impl FakeRepair {
        fn new(id: &str, tier: RepairTier) -> Arc<Self> {
            Arc::new(Self {
                id: id.into(),
                title: id.replace('-', " "),
                tier,
                runs: AtomicUsize::new(0),
                result: Mutex::new(RepairResult::new(RepairOutcome::Fixed, "done by the fake")),
                fails_with: Mutex::new(None),
            })
        }
        fn runs(&self) -> usize {
            self.runs.load(Ordering::SeqCst)
        }
    }

    impl RepairAction for FakeRepair {
        fn id(&self) -> &str {
            &self.id
        }
        fn title(&self) -> &str {
            &self.title
        }
        fn changes(&self) -> &str {
            "nothing, it is a fake"
        }
        fn tier(&self) -> RepairTier {
            self.tier
        }
        fn run(&self, _issue: &Issue, _cancel: &Cancel) -> Result<RepairResult> {
            self.runs.fetch_add(1, Ordering::SeqCst);
            match self.fails_with.lock().unwrap().clone() {
                Some(message) => Err(Error::other(message)),
                None => Ok(self.result.lock().unwrap().clone()),
            }
        }
    }

    struct StatusCheck {
        name: &'static str,
        code: &'static str,
        status: Mutex<DiagnosticStatus>,
    }

    impl DiagnosticCheck for StatusCheck {
        fn name(&self) -> &str {
            self.name
        }
        fn order(&self) -> i32 {
            1
        }
        fn run(&self, _cancel: &Cancel) -> Result<DiagnosticResult> {
            Ok(DiagnosticResult {
                reason: "says the fake".into(),
                issue_code: Some(self.code.into()),
                ..DiagnosticResult::new(self.name, *self.status.lock().unwrap())
            })
        }
    }

    struct Fixture {
        dir: TempDir,
        store: Arc<JsonStore>,
        clock: TestClock,
        environment: Arc<Mutex<RepairEnvironment>>,
        start: Arc<FakeRepair>,
        restart: Arc<FakeRepair>,
        enable: Arc<FakeRepair>,
        discard: Arc<FakeRepair>,
        hypervisor: Arc<StatusCheck>,
        pending_restore: Arc<StatusCheck>,
        /// What the player answers when a repair announces itself.
        answer: Arc<AtomicBool>,
        announced: Arc<Mutex<Vec<String>>>,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                dir: TempDir::new("repairs"),
                store: Arc::new(JsonStore::new()),
                clock: TestClock::at("2026-10-06T21:00:00+03:00"),
                environment: Arc::new(Mutex::new(RepairEnvironment {
                    mode: AutoRepairMode::SafeOnly,
                    game_running: false,
                    window_visible: true,
                    helper_connected: false,
                    elevation_declined_this_run: false,
                })),
                start: FakeRepair::new("start-platform", RepairTier::Safe),
                restart: FakeRepair::new("restart-platform", RepairTier::Disruptive),
                enable: FakeRepair::new("enable-hypervisor", RepairTier::Elevated),
                discard: FakeRepair::new("discard-display-restore", RepairTier::Safe),
                hypervisor: Arc::new(StatusCheck { name: "Windows Hypervisor", code: "HYPERVISOR_OFF", status: Mutex::new(DiagnosticStatus::Fail) }),
                pending_restore: Arc::new(StatusCheck { name: "Pending Display Restore", code: "VDD_RESTORE_PENDING", status: Mutex::new(DiagnosticStatus::Fail) }),
                answer: Arc::new(AtomicBool::new(true)),
                announced: Arc::default(),
            }
        }

        fn set(&self, change: impl FnOnce(&mut RepairEnvironment)) {
            change(&mut self.environment.lock().unwrap());
        }

        fn environment(&self) -> impl Fn() -> RepairEnvironment + Send + Sync + 'static {
            let environment = self.environment.clone();
            move || *environment.lock().unwrap()
        }

        fn announcer(&self) -> Announce {
            let (answer, announced) = (self.answer.clone(), self.announced.clone());
            Box::new(move |_, action, _| {
                announced.lock().unwrap().push(action.id().to_string());
                answer.load(Ordering::SeqCst)
            })
        }

        fn new_run(&self) -> (Arc<IssueEngine>, RepairRunner) {
            let engine = Arc::new(
                IssueEngine::new(
                    IssueStateFile::new(self.store.clone(), self.dir.0.join("issues.json")),
                    vec![self.hypervisor.clone(), self.pending_restore.clone()],
                    self.clock.clock(),
                )
                .with_notify_delay(std::time::Duration::ZERO),
            );
            let actions: Vec<Arc<dyn RepairAction>> = vec![self.start.clone(), self.restart.clone(), self.enable.clone(), self.discard.clone()];
            let runner = RepairRunner::new(engine.clone(), actions, self.environment(), self.clock.clock(), Some(self.announcer()));
            (engine, runner)
        }

        fn announced(&self) -> Vec<String> {
            self.announced.lock().unwrap().clone()
        }

        /// Two safe tries used up, and the issue back once more.
        fn up_to_the_interrupting_rung(&self) -> (Arc<IssueEngine>, RepairRunner) {
            self.set(|e| e.mode = AutoRepairMode::Escalate);
            let (engine, runner) = self.new_run();
            for _ in 0..2 {
                engine.report(&failing("LAUNCH_FAILED"));
                runner.evaluate(&Cancel::new());
                self.clock.advance(2 * TICKS_PER_MINUTE);
            }
            engine.report(&failing("LAUNCH_FAILED"));
            (engine, runner)
        }
    }

    fn single(engine: &IssueEngine) -> Issue {
        let issues = engine.issues();
        assert_eq!(issues.len(), 1, "{issues:?}");
        issues.into_iter().next().unwrap()
    }

    #[test]
    fn a_safe_repair_runs_by_itself_when_the_issue_appears() {
        let f = Fixture::new();
        let (engine, runner) = f.new_run();
        engine.report(&failing("LAUNCH_FAILED"));

        runner.evaluate(&Cancel::new());

        assert_eq!((f.start.runs(), f.restart.runs()), (1, 0));
        let issue = single(&engine);
        assert_eq!(issue.state, IssueState::Repaired);
        assert!(issue.repair_note.starts_with("Optima ran \"start platform\" at 21:00: done."), "{}", issue.repair_note);
        // Still on the list, so what was done can be seen; no longer counted as a problem.
        assert!(!issue.needs_attention());

        let attempts = engine.attempts();
        assert_eq!(attempts.len(), 1);
        let a = &attempts[0];
        assert_eq!(
            (a.issue_key.as_str(), a.repair_id.as_str(), a.trigger, a.outcome),
            ("LAUNCH_FAILED", "start-platform", RepairTrigger::Background, RepairOutcome::Fixed)
        );
    }

    #[test]
    fn when_the_issue_comes_back_the_ladder_is_climbed_one_rung_at_a_time() {
        let f = Fixture::new();
        f.set(|e| e.mode = AutoRepairMode::Escalate);
        let (engine, runner) = f.new_run();

        engine.report(&failing("LAUNCH_FAILED"));
        runner.evaluate(&Cancel::new());
        assert_eq!((f.start.runs(), f.restart.runs()), (1, 0));

        // It failed again two minutes later: the safe repair gets its second try.
        f.clock.advance(2 * TICKS_PER_MINUTE);
        engine.report(&failing("LAUNCH_FAILED"));
        assert_eq!(single(&engine).state, IssueState::Open);
        runner.evaluate(&Cancel::new());
        assert_eq!((f.start.runs(), f.restart.runs()), (2, 0));

        // And again: the safe rung is used up, so the interrupting one is next.
        f.clock.advance(2 * TICKS_PER_MINUTE);
        engine.report(&failing("LAUNCH_FAILED"));
        runner.evaluate(&Cancel::new());
        assert_eq!((f.start.runs(), f.restart.runs()), (2, 1));

        // And once more: nothing is left for Optima to try, and it does not loop.
        f.clock.advance(2 * TICKS_PER_MINUTE);
        engine.report(&failing("LAUNCH_FAILED"));
        runner.evaluate(&Cancel::new());
        assert_eq!((f.start.runs(), f.restart.runs()), (2, 1));
        assert!(single(&engine).needs_attention());
    }

    #[test]
    fn in_safe_only_mode_the_interrupting_rung_waits_on_the_card_for_a_click() {
        let f = Fixture::new();
        let (engine, runner) = f.new_run();
        for _ in 0..3 {
            engine.report(&failing("LAUNCH_FAILED"));
            runner.evaluate(&Cancel::new());
            f.clock.advance(2 * TICKS_PER_MINUTE);
        }

        assert_eq!((f.start.runs(), f.restart.runs()), (2, 0));
        let issue = single(&engine);
        assert_eq!(issue.state, IssueState::NeedsUser);
        assert!(issue.repair_note.contains("waits for you"));
    }

    #[test]
    fn nothing_runs_while_the_game_is_running_and_it_runs_once_the_game_closes() {
        let f = Fixture::new();
        f.set(|e| e.game_running = true);
        let (engine, runner) = f.new_run();
        engine.report(&failing("LAUNCH_FAILED"));

        runner.evaluate(&Cancel::new());
        assert_eq!(f.start.runs(), 0);
        assert!(single(&engine).repair_note.contains("game"));

        f.set(|e| e.game_running = false);
        runner.evaluate(&Cancel::new());
        assert_eq!(f.start.runs(), 1);
    }

    #[test]
    fn a_repair_the_player_starts_runs_whatever_the_mode() {
        let f = Fixture::new();
        f.set(|e| e.mode = AutoRepairMode::Off);
        let (engine, runner) = f.new_run();
        engine.report(&failing("LAUNCH_FAILED"));
        runner.evaluate(&Cancel::new());
        assert_eq!(f.start.runs(), 0);

        let result = runner.run("LAUNCH_FAILED", "restart-platform", &Cancel::new()).unwrap();

        assert_eq!(result.outcome, RepairOutcome::Fixed);
        assert_eq!(f.restart.runs(), 1);
        assert_eq!(engine.attempts().iter().map(|a| a.trigger).collect::<Vec<_>>(), [RepairTrigger::User]);
        assert!(single(&engine).repair_note.starts_with("You ran \"restart platform\""));
    }

    #[test]
    fn a_repair_is_proved_by_the_check_not_by_its_own_word() {
        let f = Fixture::new();
        let (engine, runner) = f.new_run();
        engine.report(&failing("HYPERVISOR_OFF"));

        // The repair says it worked. The check that raised the issue still fails.
        runner.run("HYPERVISOR_OFF", "enable-hypervisor", &Cancel::new()).unwrap();
        let issue = single(&engine);
        assert_eq!(issue.state, IssueState::Open);
        assert!(issue.repair_note.contains("the check still fails"));
        assert!(issue.needs_attention());

        *f.hypervisor.status.lock().unwrap() = DiagnosticStatus::Pass;
        runner.run("HYPERVISOR_OFF", "enable-hypervisor", &Cancel::new()).unwrap();
        assert_eq!(single(&engine).state, IssueState::Repaired);
    }

    #[test]
    fn a_repair_that_fails_to_run_is_a_failed_attempt_not_a_crash() {
        let f = Fixture::new();
        let (engine, runner) = f.new_run();
        *f.start.fails_with.lock().unwrap() = Some("the bootstrapper is gone".into());
        engine.report(&failing("LAUNCH_FAILED"));

        runner.evaluate(&Cancel::new());

        let attempts = engine.attempts();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].outcome, RepairOutcome::Failed);
        assert!(attempts[0].summary.contains("the bootstrapper is gone"));
        let issue = single(&engine);
        assert_eq!(issue.state, IssueState::Open);
        assert!(issue.repair_note.contains("it did not work"));
    }

    #[test]
    fn a_repair_that_is_only_ever_run_by_hand_is_never_run_unasked() {
        let f = Fixture::new();
        f.set(|e| e.mode = AutoRepairMode::Escalate);
        let (engine, runner) = f.new_run();
        engine.report(&failing("VDD_RESTORE_PENDING"));

        runner.evaluate(&Cancel::new());
        assert_eq!(f.discard.runs(), 0);

        // Offered as a button, and it runs when pressed. The check then proves it.
        let buttons: Vec<String> = runner.actions_for(&single(&engine)).iter().map(|a| a.id().to_string()).collect();
        assert_eq!(buttons, ["discard-display-restore"]);
        *f.pending_restore.status.lock().unwrap() = DiagnosticStatus::Pass;
        runner.run("VDD_RESTORE_PENDING", "discard-display-restore", &Cancel::new()).unwrap();
        assert_eq!(f.discard.runs(), 1);
        assert_eq!(single(&engine).state, IssueState::Repaired);
    }

    #[test]
    fn an_issue_offers_its_ladder_and_its_by_hand_repairs_as_buttons() {
        let f = Fixture::new();
        let (engine, runner) = f.new_run();
        engine.report(&failing("GAME_START_TIMEOUT"));
        engine.report(&failing("GAME_NOT_FOUND"));

        let buttons = |code: &str| -> Vec<String> {
            let issue = engine.issues().into_iter().find(|i| i.code == code).unwrap();
            runner.actions_for(&issue).iter().map(|a| a.id().to_string()).collect()
        };

        assert_eq!(buttons("GAME_START_TIMEOUT"), ["start-platform", "restart-platform"]);
        assert!(buttons("GAME_NOT_FOUND").is_empty());

        // On a timeout the platform is usually sitting on a sign-in: stopping it is never automatic.
        f.set(|e| e.mode = AutoRepairMode::Escalate);
        for _ in 0..4 {
            runner.evaluate(&Cancel::new());
            f.clock.advance(2 * TICKS_PER_MINUTE);
            engine.report(&failing("GAME_START_TIMEOUT"));
        }
        assert_eq!(f.restart.runs(), 0);
    }

    #[test]
    fn what_was_tried_is_remembered_by_the_next_run() {
        let f = Fixture::new();
        let (engine, runner) = f.new_run();
        engine.report(&failing("LAUNCH_FAILED"));
        runner.evaluate(&Cancel::new());
        f.clock.advance(2 * TICKS_PER_MINUTE);
        engine.report(&failing("LAUNCH_FAILED"));
        runner.evaluate(&Cancel::new());
        assert_eq!(f.start.runs(), 2);

        // Optima is restarted and the launch fails again: the safe rung is not tried as if it were new.
        let (next_engine, next_runner) = f.new_run();
        next_engine.start();
        assert_eq!(next_engine.attempts().len(), 2);
        f.clock.advance(30 * TICKS_PER_MINUTE);
        next_engine.report(&failing("LAUNCH_FAILED"));
        next_runner.evaluate(&Cancel::new());

        assert_eq!(f.start.runs(), 2);
        assert_eq!(single(&next_engine).state, IssueState::NeedsUser);
    }

    #[test]
    fn a_safe_repair_needs_no_announcement_and_an_interrupting_one_says_so_first() {
        let f = Fixture::new();
        let (_engine, runner) = f.up_to_the_interrupting_rung();
        assert!(f.announced().is_empty());

        runner.evaluate(&Cancel::new());

        assert_eq!(f.announced(), ["restart-platform"]);
        assert_eq!(f.restart.runs(), 1);
    }

    #[test]
    fn a_repair_the_player_stops_does_not_run_and_is_not_offered_again_unasked() {
        let f = Fixture::new();
        let (engine, runner) = f.up_to_the_interrupting_rung();
        f.answer.store(false, Ordering::SeqCst);

        runner.evaluate(&Cancel::new());

        assert_eq!(f.restart.runs(), 0);
        let issue = single(&engine);
        assert_eq!(issue.state, IssueState::NeedsUser);
        assert!(issue.repair_note.starts_with("You stopped \"restart platform\""));

        // The answer was no. Asking again a few minutes later would be nagging.
        f.answer.store(true, Ordering::SeqCst);
        f.clock.advance(30 * TICKS_PER_MINUTE);
        engine.report(&failing("LAUNCH_FAILED"));
        runner.evaluate(&Cancel::new());
        assert_eq!(f.restart.runs(), 0);
        assert_eq!(f.announced().len(), 1);

        // The button still works.
        runner.run("LAUNCH_FAILED", "restart-platform", &Cancel::new()).unwrap();
        assert_eq!(f.restart.runs(), 1);
    }

    #[test]
    fn a_game_that_starts_during_the_announcement_stops_the_repair() {
        let f = Fixture::new();
        let (engine, _runner) = f.up_to_the_interrupting_rung();
        let announced = Arc::new(AtomicBool::new(false));
        let (seen, environment) = (announced.clone(), f.environment());
        let flag = announced.clone();
        let actions: Vec<Arc<dyn RepairAction>> = vec![f.start.clone(), f.restart.clone()];
        let watching = RepairRunner::new(
            engine.clone(),
            actions,
            move || RepairEnvironment { game_running: seen.load(Ordering::SeqCst), ..environment() },
            f.clock.clock(),
            Some(Box::new(move |_, _, _| {
                flag.store(true, Ordering::SeqCst);
                true
            })),
        );

        watching.evaluate(&Cancel::new());

        assert!(announced.load(Ordering::SeqCst));
        assert_eq!(f.restart.runs(), 0);
        assert!(single(&engine).repair_note.contains("game"));
    }

    #[test]
    fn a_repair_the_player_asks_for_is_not_announced_to_them() {
        let f = Fixture::new();
        let (engine, runner) = f.new_run();
        engine.report(&failing("LAUNCH_FAILED"));

        runner.run("LAUNCH_FAILED", "restart-platform", &Cancel::new()).unwrap();

        assert!(f.announced().is_empty());
        assert_eq!(f.restart.runs(), 1);
    }

    #[test]
    fn every_repair_that_ran_is_announced() {
        let f = Fixture::new();
        let (engine, runner) = f.new_run();
        let heard = Arc::new(Mutex::new(Vec::new()));
        let sink = heard.clone();
        runner.add_attempted_handler(Box::new(move |a: &RepairAttempt| sink.lock().unwrap().push(a.repair_id.clone())));
        engine.report(&failing("LAUNCH_FAILED"));

        runner.evaluate(&Cancel::new());
        runner.run("LAUNCH_FAILED", "restart-platform", &Cancel::new()).unwrap();

        assert_eq!(*heard.lock().unwrap(), ["start-platform", "restart-platform"]);
    }

    #[test]
    fn an_unknown_issue_or_repair_is_nothing_to_do() {
        let f = Fixture::new();
        let (_engine, runner) = f.new_run();

        let result = runner.run("LAUNCH_FAILED", "start-platform", &Cancel::new()).unwrap();

        assert_eq!(result.outcome, RepairOutcome::NotNeeded);
        assert_eq!(runner.title_for("start-platform"), "start platform");
        assert_eq!(runner.title_for("not-registered"), "not-registered");
    }
}
