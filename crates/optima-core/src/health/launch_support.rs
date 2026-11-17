//! The launch's side of the debugging center (LaunchSupport.cs): the quick checks before a
//! session, and one repair-and-retry for a step that failed with a fault a repair is known for.

use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use tracing::{debug, info, warn};

use super::clock::Clock;
use super::{IssueEngine, RepairAttempt, RepairOutcome, RepairResult, RepairTier, RepairTrigger};
use crate::abstractions::{LaunchSupport, VirtualDisplayMaintenance, check_scope};
use crate::error::{Cancel, Error, Result};
use crate::text;

pub const RELOAD_DRIVER_REPAIR: &str = "reload-display-driver";

/// How long the checks before a launch may take in all. The launch does not wait longer.
pub const PREFLIGHT_BUDGET: Duration = Duration::from_secs(3);

pub struct HealthLaunchSupport {
    issues: Arc<IssueEngine>,
    display: Arc<dyn VirtualDisplayMaintenance>,
    clock: Clock,
    preflight_budget: Duration,
}

impl HealthLaunchSupport {
    pub fn new(issues: Arc<IssueEngine>, display: Arc<dyn VirtualDisplayMaintenance>, clock: Clock) -> Self {
        Self { issues, display, clock, preflight_budget: PREFLIGHT_BUDGET }
    }

    pub fn with_preflight_budget(mut self, budget: Duration) -> Self {
        self.preflight_budget = budget;
        self
    }
}

impl LaunchSupport for HealthLaunchSupport {
    /// The scan runs on a thread of its own, so a check that hangs is left behind with its cancel
    /// set instead of holding up the launch.
    fn preflight(&self, cancel: &Cancel) -> Result<()> {
        let budget = Cancel::new();
        let (done, finished) = mpsc::channel();
        let (issues, scan) = (self.issues.clone(), budget.clone());
        std::thread::spawn(move || {
            let _ = done.send(issues.scan(check_scope::PREFLIGHT, &scan));
        });

        let end = Instant::now() + self.preflight_budget;
        loop {
            if cancel.is_cancelled() {
                budget.cancel();
                return Err(Error::Cancelled);
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                budget.cancel();
                // The player pressed PLAY; the list being a check short is better than the game being late.
                debug!("The checks before the launch ran out of time and were left behind");
                return Ok(());
            }
            match finished.recv_timeout(left.min(Duration::from_millis(50))) {
                Ok(Err(Error::Cancelled)) | Ok(Ok(())) | Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                Ok(Err(e)) => return Err(e),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }

    fn try_repair(&self, code: &str, _cancel: &Cancel) -> Result<bool> {
        if !text::eq_ignore_case(code, "VDD_NO_DISPLAY") {
            return Ok(false);
        }

        let result = match self.display.reload_driver() {
            Ok(()) => RepairResult::new(
                RepairOutcome::Fixed,
                "The virtual display did not appear, so the driver was told to reload its settings; the step is being tried again.",
            ),
            // The reload has faults of its own (the pipe refused, the prompt declined). Then the
            // step keeps the error it failed with, which is the one that names the real problem.
            Err(Error::Optima(e)) => {
                warn!(error_code = %e.code, error = %e.title, "Reloading the virtual display driver failed; the launch step is not retried");
                RepairResult::new(RepairOutcome::Failed, e.title.clone())
            }
            Err(e) => return Err(e),
        };

        // Written down like any other repair, so it shows in the history: the launch that worked
        // on its second try should not look, afterwards, like a launch where nothing happened.
        self.issues.record_attempt(RepairAttempt {
            issue_key: code.into(),
            repair_id: RELOAD_DRIVER_REPAIR.into(),
            tier: RepairTier::Elevated,
            trigger: RepairTrigger::Launch,
            at: (self.clock)(),
            outcome: result.outcome,
            summary: result.summary.clone(),
        });
        info!(repair = RELOAD_DRIVER_REPAIR, issue = code, trigger = "Launch", outcome = result.outcome.name(), summary = %result.summary, "Repair ran");
        Ok(result.outcome == RepairOutcome::Fixed)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::abstractions::DiagnosticCheck;
    use crate::configuration::JsonStore;
    use crate::configuration::store::tests::TempDir;
    use crate::error::UserFriendlyError;
    use crate::health::IssueStateFile;
    use crate::health::clock::utc_clock;
    use crate::health::engine::tests::{FakeCheck, failing};

    #[derive(Default)]
    struct FakeMaintenance {
        reloads: AtomicUsize,
        fails_with: Mutex<Option<UserFriendlyError>>,
    }

    impl VirtualDisplayMaintenance for FakeMaintenance {
        fn reload_driver(&self) -> Result<()> {
            self.reloads.fetch_add(1, Ordering::SeqCst);
            match self.fails_with.lock().unwrap().clone() {
                Some(e) => Err(Error::optima(e)),
                None => Ok(()),
            }
        }
    }

    struct Fixture {
        dir: TempDir,
        display: Arc<FakeMaintenance>,
    }

    impl Fixture {
        fn new() -> Self {
            Self { dir: TempDir::new("launchsupport"), display: Arc::default() }
        }

        fn create(&self, budget: Duration, checks: Vec<Arc<dyn DiagnosticCheck>>) -> (Arc<IssueEngine>, HealthLaunchSupport) {
            let engine = Arc::new(
                IssueEngine::new(IssueStateFile::new(Arc::new(JsonStore::new()), self.dir.0.join("issues.json")), checks, utc_clock())
                    .with_notify_delay(Duration::ZERO),
            );
            let support = HealthLaunchSupport::new(engine.clone(), self.display.clone(), utc_clock()).with_preflight_budget(budget);
            (engine, support)
        }

        fn reloads(&self) -> usize {
            self.display.reloads.load(Ordering::SeqCst)
        }
    }

    /// A check that runs until it is cancelled.
    fn hangs() -> Arc<FakeCheck> {
        FakeCheck::new("Power Plan", check_scope::PREFLIGHT, |cancel| {
            cancel.sleep(Duration::from_secs(3600));
            cancel.check()?;
            Ok(failing("POWER_PLAN_UNAVAILABLE"))
        })
    }

    #[test]
    fn a_display_that_did_not_appear_gets_a_driver_reload_and_a_second_try() {
        let f = Fixture::new();
        let (engine, support) = f.create(PREFLIGHT_BUDGET, vec![]);

        assert!(support.try_repair("VDD_NO_DISPLAY", &Cancel::new()).unwrap());

        assert_eq!(f.reloads(), 1);
        // Written down like any other repair, as one a launch ran.
        let attempts = engine.attempts();
        assert_eq!(attempts.len(), 1);
        let a = &attempts[0];
        assert_eq!(
            (a.issue_key.as_str(), a.repair_id.as_str(), a.trigger, a.outcome),
            ("VDD_NO_DISPLAY", RELOAD_DRIVER_REPAIR, RepairTrigger::Launch, RepairOutcome::Fixed)
        );
    }

    #[test]
    fn a_fault_a_reload_cannot_cure_is_not_retried() {
        for code in ["VDD_NOT_INSTALLED", "LAUNCH_FAILED", "DISPLAY_MODE_UNSUPPORTED"] {
            let f = Fixture::new();
            let (engine, support) = f.create(PREFLIGHT_BUDGET, vec![]);

            assert!(!support.try_repair(code, &Cancel::new()).unwrap());

            assert_eq!(f.reloads(), 0);
            assert!(engine.attempts().is_empty());
        }
    }

    #[test]
    fn a_reload_that_fails_leaves_the_step_with_its_own_error() {
        let f = Fixture::new();
        let (engine, support) = f.create(PREFLIGHT_BUDGET, vec![]);
        *f.display.fails_with.lock().unwrap() =
            Some(UserFriendlyError::new("VDD_PIPE_DENIED", "Could not signal the virtual display driver.", "The prompt was declined.", &[]));

        assert!(!support.try_repair("VDD_NO_DISPLAY", &Cancel::new()).unwrap());

        assert_eq!(engine.attempts().iter().map(|a| a.outcome).collect::<Vec<_>>(), [RepairOutcome::Failed]);
    }

    #[test]
    fn before_a_launch_only_the_checks_meant_for_it_run() {
        let f = Fixture::new();
        let before = FakeCheck::new("Power Plan", check_scope::STARTUP | check_scope::PREFLIGHT, |_| Ok(failing("POWER_PLAN_UNAVAILABLE")));
        let startup_only = FakeCheck::new("Virtualization", check_scope::STARTUP, |_| Ok(failing("VIRTUALIZATION_OFF")));
        let (engine, support) = f.create(Duration::from_secs(10), vec![before.clone(), startup_only.clone()]);

        support.preflight(&Cancel::new()).unwrap();

        assert_eq!((before.runs(), startup_only.runs()), (1, 0));
        assert_eq!(engine.issues().iter().map(|i| i.code.as_str()).collect::<Vec<_>>(), ["POWER_PLAN_UNAVAILABLE"]);
    }

    #[test]
    fn a_check_that_hangs_is_left_behind_not_waited_for() {
        let f = Fixture::new();
        let check = hangs();
        let (_, support) = f.create(Duration::from_millis(50), vec![check.clone()]);

        // The player pressed PLAY: this must come back, and without an error.
        let started = Instant::now();
        support.preflight(&Cancel::new()).unwrap();

        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(check.runs(), 1);
    }

    #[test]
    fn a_cancelled_launch_cancels_its_checks_too() {
        let f = Fixture::new();
        let (_, support) = f.create(Duration::from_secs(300), vec![hangs()]);
        let cancel = Cancel::new();
        let later = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            later.cancel();
        });

        assert!(matches!(support.preflight(&cancel), Err(Error::Cancelled)));
    }
}
