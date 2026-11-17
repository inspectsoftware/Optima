//! The checks of the DEBUG page (Health/Checks). Each stands for an issue code where it can raise
//! one, so its pass closes that issue again.

pub mod environment;
pub mod host_tuning;
pub mod power_plan;
pub mod stale_display_restore;

pub use environment::{
    AdminPermissionsCheck, CriticalOpsCheck, DiskSpaceCheck, GooglePlayGamesCheck, GpuDriverCheck, OptimaOverheadCheck, RefreshRateCheck,
    VirtualDriverCheck, VirtualizationCheck, WindowsHypervisorCheck,
};
pub use host_tuning::{GpuInterruptModeCheck, HypervisorSchedulerCheck, MemoryIntegrityCheck};
pub use power_plan::{PowerPlanCheck, SelectedProfile};
pub use stale_display_restore::StaleDisplayRestoreCheck;

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;
    use crate::abstractions::{DiagnosticCheck, DriveSpace, GameDetector, ProcessUsage, ResourceProbe, check_scope};
    use crate::configuration::AppPaths;
    use crate::configuration::store::tests::TempDir;
    use crate::error::{Cancel, Result};
    use crate::health::clock::{TICKS_PER_HOUR, at_offset, offset_minutes, shifted, ticks, wall};
    use crate::health::engine::tests::TestClock;
    use crate::models::{DiagnosticResult, DiagnosticStatus, GooglePlayGamesInstallation, InstalledGame};

    #[derive(Default)]
    struct FakeDetector {
        platform: Mutex<Option<GooglePlayGamesInstallation>>,
        game: Mutex<Option<InstalledGame>>,
    }

    impl FakeDetector {
        fn found() -> Arc<Self> {
            Arc::new(Self {
                platform: Mutex::new(Some(GooglePlayGamesInstallation { protocol_handler_registered: true, ..Default::default() })),
                game: Mutex::new(Some(InstalledGame { package_id: "com.criticalforceentertainment.criticalops".into(), ..Default::default() })),
            })
        }
    }

    impl GameDetector for FakeDetector {
        fn detect_platform(&self) -> Result<Option<GooglePlayGamesInstallation>> {
            Ok(self.platform.lock().unwrap().clone())
        }
        fn detect_installed_games(&self) -> Result<Vec<InstalledGame>> {
            Ok(self.game.lock().unwrap().clone().into_iter().collect())
        }
        fn detect_target_game(&self) -> Result<Option<InstalledGame>> {
            Ok(self.game.lock().unwrap().clone())
        }
    }

    struct FakeResources {
        free_bytes: u64,
    }

    impl ResourceProbe for FakeResources {
        fn system_drive(&self) -> Result<DriveSpace> {
            Ok(DriveSpace { name: "C:\\".into(), available_bytes: self.free_bytes })
        }
        fn own_process(&self) -> Result<ProcessUsage> {
            Ok(ProcessUsage { total_processor_time: Duration::ZERO, working_set_bytes: 80 << 20, threads: 24 })
        }
        fn helper_working_sets(&self) -> Vec<u64> {
            Vec::new()
        }
    }

    fn run(check: &dyn DiagnosticCheck) -> DiagnosticResult {
        check.run(&Cancel::new()).unwrap()
    }

    struct Stale {
        dir: TempDir,
        paths: AppPaths,
        clock: TestClock,
        session_active: Arc<AtomicBool>,
    }

    impl Stale {
        fn new() -> Self {
            let dir = TempDir::new("checks");
            let paths = AppPaths::new(&dir.0);
            paths.ensure_created().unwrap();
            Self { dir, paths, clock: TestClock::at("2026-11-17T12:00:00+02:00"), session_active: Arc::default() }
        }

        fn check(&self) -> DiagnosticResult {
            let active = self.session_active.clone();
            run(&StaleDisplayRestoreCheck::new(&self.paths, move || active.load(Ordering::SeqCst), self.clock.clock()))
        }

        fn leave_marker(&self, age: i64) {
            let backup = self.paths.backups_directory.join("vdd_settings-1789554030.xml");
            fs::write(&self.paths.vdd_restore_marker_file, format!("{}\r\nC:\\VirtualDisplayDriver\\vdd_settings.xml\r\n", backup.display())).unwrap();
            let written = ticks(&self.clock.now()) - age;
            let file = fs::File::options().write(true).open(&self.paths.vdd_restore_marker_file).unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_nanos(written as u64 * 100)).unwrap();
        }
    }

    #[test]
    fn no_marker_means_no_restore_is_waiting() {
        let s = Stale::new();

        let result = s.check();

        assert_eq!((result.status, result.issue_code.as_deref()), (DiagnosticStatus::Pass, Some("VDD_RESTORE_PENDING")));
        assert!(s.dir.0.exists());
    }

    #[test]
    fn a_marker_that_is_weeks_old_is_a_restore_that_never_ran() {
        let s = Stale::new();
        s.leave_marker(20 * 24 * TICKS_PER_HOUR);

        let result = s.check();

        assert_eq!((result.status, result.issue_code.as_deref()), (DiagnosticStatus::Warning, Some("VDD_RESTORE_PENDING")));
        let now = s.clock.now();
        let day = wall(&at_offset(ticks(&shifted(&now, -20 * 24 * TICKS_PER_HOUR)), offset_minutes(&now))).date;
        assert!(result.reason.contains(&day), "{}", result.reason);
        // Which backup would overwrite which file: the decision the player has to make.
        assert!(result.details.contains("vdd_settings-1789554030.xml"));
        assert!(result.details.contains(r"would overwrite: C:\VirtualDisplayDriver\vdd_settings.xml"));
    }

    #[test]
    fn a_fresh_marker_belongs_to_a_session_that_is_running_or_just_ended() {
        let s = Stale::new();
        s.leave_marker(2 * TICKS_PER_HOUR);

        assert_eq!(s.check().status, DiagnosticStatus::Pass);
    }

    #[test]
    fn an_old_marker_is_not_stale_while_a_session_is_still_running() {
        // A session left running over a weekend: its marker is old and exactly where it should be.
        let s = Stale::new();
        s.leave_marker(3 * 24 * TICKS_PER_HOUR);
        s.session_active.store(true, Ordering::SeqCst);

        assert_eq!(s.check().status, DiagnosticStatus::Pass);
    }

    #[test]
    fn the_game_checks_name_the_issue_they_stand_for() {
        let detector = Arc::new(FakeDetector::default());

        let platform = run(&GooglePlayGamesCheck::new(detector.clone()));
        let game = run(&CriticalOpsCheck::new(detector));

        assert_eq!((platform.status, platform.issue_code.as_deref()), (DiagnosticStatus::Fail, Some("GPG_NOT_FOUND")));
        assert_eq!((game.status, game.issue_code.as_deref()), (DiagnosticStatus::Fail, Some("GAME_NOT_FOUND")));
    }

    #[test]
    fn a_found_game_passes_under_the_same_code_so_it_closes_the_issue() {
        let detector = FakeDetector::found();

        let game = run(&CriticalOpsCheck::new(detector.clone()));
        let platform = run(&GooglePlayGamesCheck::new(detector));

        assert_eq!((game.status, game.issue_code.as_deref()), (DiagnosticStatus::Pass, Some("GAME_NOT_FOUND")));
        assert_eq!((platform.status, platform.issue_code.as_deref()), (DiagnosticStatus::Pass, Some("GPG_NOT_FOUND")));
    }

    #[test]
    fn only_checks_that_are_quick_and_quiet_run_unasked() {
        let s = Stale::new();
        let detector = FakeDetector::found();
        let resources = Arc::new(FakeResources { free_bytes: 50 << 30 });
        let unasked: Vec<Box<dyn DiagnosticCheck>> = vec![
            Box::new(GooglePlayGamesCheck::new(detector.clone())),
            Box::new(CriticalOpsCheck::new(detector)),
            Box::new(DiskSpaceCheck::new(resources.clone())),
            Box::new(StaleDisplayRestoreCheck::new(&s.paths, || false, s.clock.clock())),
        ];
        for check in &unasked {
            assert_eq!(check.scope() & check_scope::STARTUP, check_scope::STARTUP, "{}", check.name());
        }

        // Half a second of CPU sampling behind the user's back is not quiet.
        assert_eq!(OptimaOverheadCheck::new(resources).scope(), check_scope::ON_DEMAND);
    }

    #[test]
    fn disk_space_is_advice_when_tight_and_an_issue_when_nearly_full() {
        let at = |gb: u64| run(&DiskSpaceCheck::new(Arc::new(FakeResources { free_bytes: gb << 30 })));

        let (roomy, tight, full) = (at(50), at(5), at(1));

        assert_eq!((roomy.status, roomy.issue_code.as_deref()), (DiagnosticStatus::Pass, Some("DISK_SPACE_LOW")));
        assert_eq!((tight.status, tight.issue_code.as_deref()), (DiagnosticStatus::Warning, None));
        assert_eq!((full.status, full.issue_code.as_deref()), (DiagnosticStatus::Fail, Some("DISK_SPACE_LOW")));
        assert_eq!(tight.reason, "5.0 GB free on C:\\");
    }

    #[test]
    fn optimas_own_cost_is_read_over_a_short_window() {
        let check = OptimaOverheadCheck::new(Arc::new(FakeResources { free_bytes: 0 })).with_sample_window(Duration::from_millis(5));

        let result = run(&check);

        assert_eq!(result.status, DiagnosticStatus::Pass);
        assert_eq!(result.reason, "Optima: 0.0% of one core, 80 MB resident, 24 threads; elevated helper: not running");
    }
}
