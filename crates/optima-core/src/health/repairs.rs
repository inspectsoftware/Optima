//! The repairs Optima can run (Health/Repairs/Repairs.cs). `enable-hypervisor` lives with the app,
//! as it did in 0.8.8 (a catalog action run through the helper).

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use super::{Issue, RepairAction, RepairOutcome, RepairResult, RepairTier};
use crate::abstractions::{PlatformControl, RecoveryService};
use crate::configuration::AppPaths;
use crate::error::{Cancel, Error, Result};

/// Starts Google Play Games when it is not running. It is what the error guide tells the player to
/// do after a failed launch, and it does nothing at all when the platform is already up.
pub struct StartPlatformRepair {
    platform: Arc<dyn PlatformControl>,
}

impl StartPlatformRepair {
    pub fn new(platform: Arc<dyn PlatformControl>) -> Self {
        Self { platform }
    }
}

impl RepairAction for StartPlatformRepair {
    fn id(&self) -> &str {
        "start-platform"
    }
    fn title(&self) -> &str {
        "start Google Play Games"
    }
    fn changes(&self) -> &str {
        "Starts Google Play Games if it is not running. Nothing is stopped or closed."
    }
    fn tier(&self) -> RepairTier {
        RepairTier::Safe
    }

    fn run(&self, _issue: &Issue, _cancel: &Cancel) -> Result<RepairResult> {
        let running = self.platform.count_running()?;
        if running > 0 {
            return Ok(RepairResult::new(RepairOutcome::NotNeeded, format!("Google Play Games is already running ({running} processes).")));
        }
        Ok(if self.platform.start()? {
            RepairResult::new(RepairOutcome::Fixed, "Google Play Games was not running and has been started.")
        } else {
            RepairResult::new(RepairOutcome::Failed, "Google Play Games was not found, so there was nothing to start.")
        })
    }
}

/// Stops Google Play Games and starts it again. It ends a running game with it, which is why it is
/// never on a ladder that runs while one is on, and never automatic unless the player chose that.
pub struct RestartPlatformRepair {
    platform: Arc<dyn PlatformControl>,
    /// How long the platform gets to finish stopping before it is started again.
    settle: Duration,
}

impl RestartPlatformRepair {
    pub fn new(platform: Arc<dyn PlatformControl>) -> Self {
        Self { platform, settle: Duration::from_millis(1500) }
    }

    pub fn with_settle(mut self, settle: Duration) -> Self {
        self.settle = settle;
        self
    }
}

impl RepairAction for RestartPlatformRepair {
    fn id(&self) -> &str {
        "restart-platform"
    }
    fn title(&self) -> &str {
        "restart Google Play Games"
    }
    fn changes(&self) -> &str {
        "Stops every Google Play Games process and starts it again. A running game is closed with it."
    }
    fn tier(&self) -> RepairTier {
        RepairTier::Disruptive
    }

    fn run(&self, _issue: &Issue, cancel: &Cancel) -> Result<RepairResult> {
        let stopped = self.platform.stop()?;
        if !cancel.sleep(self.settle) {
            return Err(Error::Cancelled);
        }
        Ok(if self.platform.start()? {
            RepairResult::new(RepairOutcome::Fixed, format!("Stopped {stopped} process(es) and started Google Play Games again."))
        } else {
            RepairResult::new(RepairOutcome::Failed, format!("Stopped {stopped} process(es); Google Play Games was not found to start again."))
        })
    }
}

/// Runs what is left of a restore that did not finish. The steps that failed are kept on disk, so
/// this puts back exactly those and nothing that was already put back.
pub struct RetryRestoreRepair {
    recovery: Arc<dyn RecoveryService>,
}

impl RetryRestoreRepair {
    pub fn new(recovery: Arc<dyn RecoveryService>) -> Self {
        Self { recovery }
    }
}

impl RepairAction for RetryRestoreRepair {
    fn id(&self) -> &str {
        "retry-restore"
    }
    fn title(&self) -> &str {
        "try the restore again"
    }
    fn changes(&self) -> &str {
        "Puts back the system settings a session changed and could not restore: display layout, power plan, the virtual display. Switching the virtual display off can ask for administrator rights."
    }
    /// The display steps go through the elevated helper when the direct way is refused.
    fn tier(&self) -> RepairTier {
        RepairTier::Elevated
    }

    fn run(&self, _issue: &Issue, _cancel: &Cancel) -> Result<RepairResult> {
        let Some(pending) = self.recovery.pending()? else {
            return Ok(RepairResult::new(RepairOutcome::NotNeeded, "Nothing is waiting to be restored."));
        };
        let report = self.recovery.restore(&pending)?;
        Ok(if report.all_restored() {
            RepairResult::new(RepairOutcome::Fixed, "Everything that was left has been put back.")
        } else {
            RepairResult::new(RepairOutcome::Failed, format!("Still not restored: {}.", report.failed.join(", ")))
        })
    }
}

/// Drops a pending restore of the virtual display's settings file: the file stays as it is now.
/// Only ever run by hand, because the other answer, restoring the old backup, is just as valid and
/// only the player knows which one is right. The backup itself is not deleted.
pub struct DiscardDisplayRestoreRepair {
    marker: PathBuf,
    backups: PathBuf,
}

impl DiscardDisplayRestoreRepair {
    pub fn new(paths: &AppPaths) -> Self {
        Self { marker: paths.vdd_restore_marker_file.clone(), backups: paths.backups_directory.clone() }
    }
}

impl RepairAction for DiscardDisplayRestoreRepair {
    fn id(&self) -> &str {
        "discard-display-restore"
    }
    fn title(&self) -> &str {
        "keep the settings file as it is"
    }
    fn changes(&self) -> &str {
        "Deletes the marker, so the next virtual display session leaves the settings file alone. The backup stays in the backups folder."
    }
    fn tier(&self) -> RepairTier {
        RepairTier::Safe
    }

    fn run(&self, _issue: &Issue, _cancel: &Cancel) -> Result<RepairResult> {
        if !self.marker.exists() {
            return Ok(RepairResult::new(RepairOutcome::NotNeeded, "No restore is pending any more."));
        }
        fs::remove_file(&self.marker)?;
        Ok(RepairResult::new(
            RepairOutcome::Fixed,
            format!("The marker is gone and the settings file is untouched. The backup is still in {}.", self.backups.display()),
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::abstractions::RestoreReport;
    use crate::configuration::store::tests::TempDir;
    use crate::health::IssueSeverity;
    use crate::json::Stamp;
    use crate::models::SystemStateSnapshot;

    fn an_issue() -> Issue {
        Issue::new("LAUNCH_FAILED", "LAUNCH_FAILED", IssueSeverity::Error, "Could not start Critical Ops", Stamp::now())
    }

    #[derive(Default)]
    struct FakePlatform {
        running: Mutex<i32>,
        not_installed: bool,
        calls: Mutex<Vec<&'static str>>,
    }

    impl FakePlatform {
        fn calls(&self) -> Vec<&'static str> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl PlatformControl for FakePlatform {
        fn count_running(&self) -> Result<i32> {
            Ok(*self.running.lock().unwrap())
        }
        fn start(&self) -> Result<bool> {
            self.calls.lock().unwrap().push("start");
            if !self.not_installed {
                *self.running.lock().unwrap() = 4;
            }
            Ok(!self.not_installed)
        }
        fn stop(&self) -> Result<i32> {
            self.calls.lock().unwrap().push("stop");
            Ok(std::mem::take(&mut *self.running.lock().unwrap()))
        }
    }

    /// The recovery journal as RecoveryService keeps it: what is pending, and the steps that will
    /// not go back.
    #[derive(Default)]
    struct FakeRecovery {
        pending: Mutex<Option<SystemStateSnapshot>>,
        refused: Vec<String>,
        restored: Mutex<Vec<SystemStateSnapshot>>,
    }

    impl RecoveryService for FakeRecovery {
        fn save_pending(&self, snapshot: &SystemStateSnapshot) -> Result<()> {
            *self.pending.lock().unwrap() = Some(snapshot.clone());
            Ok(())
        }
        fn update_pending(&self, snapshot: &SystemStateSnapshot) -> Result<()> {
            self.save_pending(snapshot)
        }
        fn pending(&self) -> Result<Option<SystemStateSnapshot>> {
            Ok(self.pending.lock().unwrap().clone())
        }
        fn restore(&self, snapshot: &SystemStateSnapshot) -> Result<RestoreReport> {
            self.restored.lock().unwrap().push(snapshot.clone());
            if self.refused.is_empty() {
                self.clear_pending()?;
            }
            Ok(RestoreReport { failed: self.refused.clone() })
        }
        fn clear_pending(&self) -> Result<()> {
            *self.pending.lock().unwrap() = None;
            Ok(())
        }
    }

    fn run(repair: &dyn RepairAction) -> RepairResult {
        repair.run(&an_issue(), &Cancel::new()).unwrap()
    }

    #[test]
    fn a_platform_that_is_not_running_is_started() {
        let platform = Arc::new(FakePlatform::default());

        let result = run(&StartPlatformRepair::new(platform.clone()));

        assert_eq!(result.outcome, RepairOutcome::Fixed);
        assert_eq!(platform.calls(), ["start"]);
    }

    #[test]
    fn a_platform_that_is_running_is_left_exactly_as_it_is() {
        let platform = Arc::new(FakePlatform { running: Mutex::new(5), ..Default::default() });

        let result = run(&StartPlatformRepair::new(platform.clone()));

        // Safe means safe: with the platform up, and maybe a game in it, it touches nothing.
        assert_eq!(result.outcome, RepairOutcome::NotNeeded);
        assert!(platform.calls().is_empty());
    }

    #[test]
    fn a_platform_that_is_not_installed_cannot_be_started() {
        let platform = Arc::new(FakePlatform { not_installed: true, ..Default::default() });

        assert_eq!(run(&StartPlatformRepair::new(platform)).outcome, RepairOutcome::Failed);
    }

    #[test]
    fn a_restart_stops_first_and_says_how_much_it_stopped() {
        let platform = Arc::new(FakePlatform { running: Mutex::new(7), ..Default::default() });

        let result = run(&RestartPlatformRepair::new(platform.clone()).with_settle(Duration::ZERO));

        assert_eq!(result.outcome, RepairOutcome::Fixed);
        assert_eq!(platform.calls(), ["stop", "start"]);
        assert!(result.summary.contains("Stopped 7 process(es)"));
    }

    #[test]
    fn what_a_repair_asks_of_the_player_is_said_on_its_face() {
        let platform = Arc::new(FakePlatform::default());
        let start = StartPlatformRepair::new(platform.clone());
        let restart = RestartPlatformRepair::new(platform);
        let retry = RetryRestoreRepair::new(Arc::new(FakeRecovery::default()));

        assert_eq!(start.tier(), RepairTier::Safe);
        assert_eq!(restart.tier(), RepairTier::Disruptive);
        // It can switch the virtual display off through the elevated helper.
        assert_eq!(retry.tier(), RepairTier::Elevated);
        assert!(restart.changes().contains("A running game is closed"));
    }

    #[test]
    fn with_nothing_pending_there_is_no_restore_to_try_again() {
        assert_eq!(run(&RetryRestoreRepair::new(Arc::new(FakeRecovery::default()))).outcome, RepairOutcome::NotNeeded);
    }

    #[test]
    fn a_restore_that_was_left_unfinished_is_finished() {
        let recovery = Arc::new(FakeRecovery::default());
        recovery.save_pending(&SystemStateSnapshot { display_topology: Some("v1:xyz".into()), ..Default::default() }).unwrap();

        let result = run(&RetryRestoreRepair::new(recovery.clone()));

        assert_eq!(result.outcome, RepairOutcome::Fixed);
        assert_eq!(recovery.restored.lock().unwrap()[0].display_topology.as_deref(), Some("v1:xyz"));
        assert_eq!(recovery.pending().unwrap(), None);
    }

    #[test]
    fn a_restore_that_still_fails_says_what_is_still_owed() {
        let recovery = Arc::new(FakeRecovery { refused: vec!["display topology".into()], ..Default::default() });
        recovery.save_pending(&SystemStateSnapshot { display_topology: Some("v1:xyz".into()), ..Default::default() }).unwrap();

        let result = run(&RetryRestoreRepair::new(recovery.clone()));

        assert_eq!(result.outcome, RepairOutcome::Failed);
        assert_eq!(result.summary, "Still not restored: display topology.");
        assert!(recovery.pending().unwrap().is_some());
    }

    #[test]
    fn discarding_a_pending_display_restore_keeps_the_backup() {
        let dir = TempDir::new("repair");
        let paths = AppPaths::new(&dir.0);
        paths.ensure_created().unwrap();
        let backup = paths.backups_directory.join("vdd_settings-1789554030.xml");
        fs::write(&backup, "<vdd_settings />").unwrap();
        fs::write(&paths.vdd_restore_marker_file, format!("{}\r\nC:\\VirtualDisplayDriver\\vdd_settings.xml\r\n", backup.display())).unwrap();
        let repair = DiscardDisplayRestoreRepair::new(&paths);

        let result = run(&repair);

        assert_eq!(result.outcome, RepairOutcome::Fixed);
        assert!(!paths.vdd_restore_marker_file.exists());
        // Only the instruction to restore is dropped. The thing that could be restored stays.
        assert!(backup.exists());
        assert_eq!(run(&repair).outcome, RepairOutcome::NotNeeded);
    }
}
