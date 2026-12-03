//! The crash-recovery contract (RecoveryService.cs): the snapshot is persisted before any change,
//! updated as the session goes, and restored best-effort: every step runs even when an earlier one
//! failed, failures are logged rather than returned, and what failed stays pending to be finished.

use std::sync::Arc;
use std::time::Duration;

use tracing::{debug, error, info, warn};

use crate::abstractions::{self, DisplayService, PowerProfileService, ProcessOptimizer, RestoreReport, VirtualDisplayProvider};
use crate::configuration::{AppPaths, JsonStore};
use crate::error::{Error, Result};
use crate::models::SystemStateSnapshot;

pub const DEFAULT_RETRY_DELAY: Duration = Duration::from_millis(400);

pub struct RecoveryService {
    paths: AppPaths,
    store: Arc<JsonStore>,
    display: Arc<dyn DisplayService>,
    power: Arc<dyn PowerProfileService>,
    virtual_display: Arc<dyn VirtualDisplayProvider>,
    process_optimizer: Arc<dyn ProcessOptimizer>,
    retry_delay: Duration,
}

impl RecoveryService {
    /// `retry_delay`: how long a failed step waits before its one second try (`DEFAULT_RETRY_DELAY`).
    pub fn new(
        paths: AppPaths,
        store: Arc<JsonStore>,
        display: Arc<dyn DisplayService>,
        power: Arc<dyn PowerProfileService>,
        virtual_display: Arc<dyn VirtualDisplayProvider>,
        process_optimizer: Arc<dyn ProcessOptimizer>,
        retry_delay: Duration,
    ) -> Self {
        Self { paths, store, display, power, virtual_display, process_optimizer, retry_delay }
    }

    /// One restore step, tried twice (once with `retry` false). Windows refuses a display or power
    /// change while another one is still settling, and the same call a moment later usually goes
    /// through. Only a cancellation is an error.
    fn attempt(&self, what: &str, retry: bool, action: impl Fn() -> Result<()>) -> Result<bool> {
        for attempt in 1.. {
            match action() {
                Ok(()) => {
                    info!("Restored {what}");
                    return Ok(true);
                }
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(e) if retry && attempt == 1 => {
                    debug!(error = %e, "Restoring {what} failed, trying once more");
                    std::thread::sleep(self.retry_delay);
                }
                Err(e) => {
                    error!(code = "restore-step-failed", error = %e, "Failed restoring {what}, continuing with remaining restore steps");
                    return Ok(false);
                }
            }
        }
        unreachable!()
    }
}

impl abstractions::RecoveryService for RecoveryService {
    fn save_pending(&self, snapshot: &SystemStateSnapshot) -> Result<()> {
        info!("Recovery snapshot persisted for profile {}", snapshot.profile_name);
        Ok(self.store.save(&self.paths.pending_snapshot_file, snapshot)?)
    }

    fn update_pending(&self, snapshot: &SystemStateSnapshot) -> Result<()> {
        Ok(self.store.save(&self.paths.pending_snapshot_file, snapshot)?)
    }

    fn pending(&self) -> Result<Option<SystemStateSnapshot>> {
        Ok(self.store.load(&self.paths.pending_snapshot_file)?)
    }

    fn restore(&self, snapshot: &SystemStateSnapshot) -> Result<RestoreReport> {
        info!("Restoring system state from snapshot created {}", snapshot.created_at.0);

        let mut failed = Vec::new();
        // What is still owed if something fails: the snapshot with every step that went through
        // struck out. A process that has exited has nothing left to restore, so those never stay.
        let mut left = SystemStateSnapshot { process_states: Vec::new(), ..snapshot.clone() };

        // Order matters: process tweaks first (cheap), then power, display mode, topology, and the
        // virtual display last, so the desktop never ends up parked on a display about to disappear.
        for p in &snapshot.process_states {
            let what = format!("process settings for {} ({})", p.process_name, p.process_id);
            self.attempt(&what, false, || self.process_optimizer.restore(p))?;
        }

        if let Some(scheme) = snapshot.previous_power_scheme {
            if self.attempt("power plan", true, || self.power.restore(scheme))? {
                left.previous_power_scheme = None;
            } else {
                failed.push("power plan".to_string());
            }
        }

        if let (Some(device), Some(mode)) = (&snapshot.changed_display_device, snapshot.original_display_mode) {
            if self.attempt(&format!("display mode on {device}"), true, || self.display.apply_mode(device, mode))? {
                left.changed_display_device = None;
                left.original_display_mode = None;
            } else {
                failed.push("display mode".to_string());
            }
        }

        if let Some(topology) = &snapshot.display_topology {
            if self.attempt("display topology", true, || self.display.restore_topology(topology))? {
                left.display_topology = None;
            } else {
                failed.push("display topology".to_string());
            }
        }

        let mut virtual_display_restored = true;
        if snapshot.virtual_display_enabled_by_us || snapshot.virtual_display_configured {
            virtual_display_restored &= self.attempt("virtual display", true, || self.virtual_display.restore_original_state())?;
        }
        // The provider only switches the device off when it remembers enabling it, and after a crash
        // it is a new instance that remembers nothing. The snapshot does. A no-op when already off.
        if snapshot.virtual_display_enabled_by_us {
            virtual_display_restored &= self.attempt("virtual display device", true, || self.virtual_display.disable_display())?;
        }
        if virtual_display_restored {
            left.virtual_display_enabled_by_us = false;
            left.virtual_display_configured = false;
        } else {
            failed.push("virtual display".to_string());
        }

        if failed.is_empty() {
            self.clear_pending()?;
            info!("Settings restored");
        } else {
            self.store.save(&self.paths.pending_snapshot_file, &left)?;
            warn!("Settings restored except {}; that part stays pending so it can be finished", failed.join(", "));
        }
        Ok(RestoreReport { failed })
    }

    fn clear_pending(&self) -> Result<()> {
        self.store.delete(&self.paths.pending_snapshot_file);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use super::*;
    use crate::abstractions::{DriverCapabilities, RecoveryService as _};
    use crate::configuration::store::tests::TempDir;
    use crate::error::{Cancel, Guid};
    use crate::models::{DisplayInfo, DisplayMode, PerformanceProfile, PowerPlanKind, PowerScheme, ProcessStateSnapshot};

    fn refused() -> Error {
        Error::other("SetDisplayConfig was refused")
    }

    /// Launch/Fakes.cs FakeDisplayService, the parts recovery uses.
    #[derive(Default)]
    struct FakeDisplay {
        log: Mutex<Vec<String>>,
        restored_topology: Mutex<Option<String>>,
        /// Returned by the next topology restores, one per call, before they start working again.
        restore_topology_errors: Mutex<VecDeque<Error>>,
    }

    impl DisplayService for FakeDisplay {
        fn displays(&self) -> Result<Vec<DisplayInfo>> {
            Ok(Vec::new())
        }
        fn supported_modes(&self, _: &str) -> Result<Vec<DisplayMode>> {
            Ok(Vec::new())
        }
        fn apply_mode(&self, device_name: &str, mode: DisplayMode) -> Result<()> {
            self.log.lock().unwrap().push(format!("apply:{device_name}:{mode:?}"));
            Ok(())
        }
        fn saved_mode(&self, _: &str) -> Result<Option<DisplayMode>> {
            Ok(None)
        }
        fn make_primary(&self, device_name: &str) -> Result<()> {
            self.log.lock().unwrap().push(format!("primary:{device_name}"));
            Ok(())
        }
        fn attach_to_desktop(&self, adapter: &str) -> Result<bool> {
            self.log.lock().unwrap().push(format!("attach:{adapter}"));
            Ok(true)
        }
        fn capture_topology(&self) -> Result<String> {
            self.log.lock().unwrap().push("capture".into());
            Ok("v1:topology".into())
        }
        fn restore_topology(&self, topology: &str) -> Result<()> {
            self.log.lock().unwrap().push("restoreTopology".into());
            if let Some(e) = self.restore_topology_errors.lock().unwrap().pop_front() {
                return Err(e);
            }
            *self.restored_topology.lock().unwrap() = Some(topology.into());
            Ok(())
        }
    }

    #[derive(Default)]
    struct FakePower {
        restored: Mutex<Option<Guid>>,
        log: Mutex<Vec<String>>,
    }

    impl PowerProfileService for FakePower {
        fn active_scheme(&self) -> Result<Guid> {
            Ok(Guid::parse("11111111-1111-1111-1111-111111111111").unwrap())
        }
        fn scheme_name(&self, _: Guid) -> Result<String> {
            Ok("Fake Plan".into())
        }
        fn list_schemes(&self) -> Result<Vec<PowerScheme>> {
            Ok(Vec::new())
        }
        fn apply(&self, kind: PowerPlanKind) -> Result<Guid> {
            self.log.lock().unwrap().push(format!("apply:{kind:?}"));
            self.active_scheme()
        }
        fn restore(&self, previous_scheme: Guid) -> Result<()> {
            self.log.lock().unwrap().push("restore".into());
            *self.restored.lock().unwrap() = Some(previous_scheme);
            Ok(())
        }
    }

    #[derive(Default)]
    struct FakeVirtualDisplay {
        log: Mutex<Vec<String>>,
    }

    impl VirtualDisplayProvider for FakeVirtualDisplay {
        fn name(&self) -> &str {
            "FakeVdd"
        }
        fn is_available(&self) -> Result<bool> {
            Ok(true)
        }
        fn capabilities(&self) -> Result<DriverCapabilities> {
            Ok(DriverCapabilities::default())
        }
        fn initialize(&self) -> Result<()> {
            Ok(())
        }
        fn create_display(&self) -> Result<()> {
            self.enable_display(&Cancel::new())
        }
        fn enable_display(&self, _: &Cancel) -> Result<()> {
            self.log.lock().unwrap().push("enable".into());
            Ok(())
        }
        fn disable_display(&self) -> Result<()> {
            self.log.lock().unwrap().push("disable".into());
            Ok(())
        }
        fn set_resolution(&self, _: i32, _: i32) -> Result<()> {
            Ok(())
        }
        fn set_refresh_rate(&self, _: i32) -> Result<()> {
            Ok(())
        }
        fn set_mode(&self, _: DisplayMode, _: &Cancel) -> Result<()> {
            Ok(())
        }
        fn supported_modes(&self) -> Result<Vec<DisplayMode>> {
            Ok(Vec::new())
        }
        fn current_mode(&self) -> Result<Option<DisplayMode>> {
            Ok(None)
        }
        fn is_display_active(&self) -> Result<bool> {
            Ok(false)
        }
        fn display_info(&self) -> Result<Option<DisplayInfo>> {
            Ok(None)
        }
        fn restore_original_state(&self) -> Result<()> {
            self.log.lock().unwrap().push("restoreOriginal".into());
            Ok(())
        }
    }

    #[derive(Default)]
    struct FakeProcessOptimizer {
        restored: Mutex<Vec<i32>>,
        restore_error: Mutex<Option<String>>,
    }

    impl ProcessOptimizer for FakeProcessOptimizer {
        fn apply(&self, process_id: i32, _: &PerformanceProfile) -> Result<Option<ProcessStateSnapshot>> {
            Ok(Some(ProcessStateSnapshot::new(process_id, "crosvm")))
        }
        fn reassert(&self, _: &ProcessStateSnapshot, _: &PerformanceProfile) -> Result<bool> {
            Ok(false)
        }
        fn restore(&self, snapshot: &ProcessStateSnapshot) -> Result<()> {
            self.restored.lock().unwrap().push(snapshot.process_id);
            match self.restore_error.lock().unwrap().clone() {
                Some(e) => Err(Error::Other(e)),
                None => Ok(()),
            }
        }
    }

    struct Fixture {
        _dir: TempDir,
        paths: AppPaths,
        store: Arc<JsonStore>,
        display: Arc<FakeDisplay>,
        power: Arc<FakePower>,
        virtual_display: Arc<FakeVirtualDisplay>,
        process_optimizer: Arc<FakeProcessOptimizer>,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = TempDir::new("rec");
            let paths = AppPaths::new(&dir.0);
            paths.ensure_created().unwrap();
            Self {
                _dir: dir,
                paths,
                store: Arc::new(JsonStore::new()),
                display: Arc::default(),
                power: Arc::default(),
                virtual_display: Arc::default(),
                process_optimizer: Arc::default(),
            }
        }

        /// A fresh instance is a fresh process.
        fn service(&self) -> RecoveryService {
            RecoveryService::new(
                self.paths.clone(),
                self.store.clone(),
                self.display.clone(),
                self.power.clone(),
                self.virtual_display.clone(),
                self.process_optimizer.clone(),
                Duration::ZERO,
            )
        }

        fn refuse_topology(&self, times: usize) {
            self.display.restore_topology_errors.lock().unwrap().extend((0..times).map(|_| refused()));
        }
    }

    fn snapshot() -> SystemStateSnapshot {
        SystemStateSnapshot::default()
    }

    fn new_guid() -> Option<Guid> {
        Guid::parse("44444444-4444-4444-4444-444444444444")
    }

    #[test]
    fn pending_round_trips_through_disk() {
        let f = Fixture::new();
        let s = SystemStateSnapshot {
            profile_name: "Competitive".into(),
            previous_power_scheme: Guid::parse("33333333-3333-3333-3333-333333333333"),
            display_topology: Some("v1:abc".into()),
            ..snapshot()
        };

        f.service().save_pending(&s).unwrap();
        let loaded = f.service().pending().unwrap().unwrap();

        assert_eq!(loaded.profile_name, "Competitive");
        assert_eq!(loaded.previous_power_scheme, s.previous_power_scheme);
        assert_eq!(loaded.display_topology.as_deref(), Some("v1:abc"));
    }

    #[test]
    fn restore_runs_every_recorded_step_and_clears_pending() {
        let f = Fixture::new();
        let service = f.service();
        let s = SystemStateSnapshot {
            profile_name: "Test".into(),
            previous_power_scheme: new_guid(),
            display_topology: Some("v1:xyz".into()),
            virtual_display_enabled_by_us: true,
            process_states: vec![ProcessStateSnapshot::new(99, "crosvm")],
            ..snapshot()
        };
        service.save_pending(&s).unwrap();

        service.restore(&s).unwrap();

        assert_eq!(*f.power.restored.lock().unwrap(), s.previous_power_scheme);
        assert_eq!(f.display.restored_topology.lock().unwrap().as_deref(), Some("v1:xyz"));
        assert!(f.virtual_display.log.lock().unwrap().contains(&"restoreOriginal".to_string()));
        assert_eq!(*f.process_optimizer.restored.lock().unwrap(), [99]);
        assert_eq!(service.pending().unwrap(), None);
    }

    #[test]
    fn the_restore_order_is_process_power_mode_topology_virtual_display() {
        let f = Fixture::new();
        let order = Arc::new(Mutex::new(Vec::new()));

        struct Spy<T>(Arc<T>, Arc<Mutex<Vec<&'static str>>>);
        impl PowerProfileService for Spy<FakePower> {
            fn active_scheme(&self) -> Result<Guid> {
                self.0.active_scheme()
            }
            fn scheme_name(&self, g: Guid) -> Result<String> {
                self.0.scheme_name(g)
            }
            fn list_schemes(&self) -> Result<Vec<PowerScheme>> {
                self.0.list_schemes()
            }
            fn apply(&self, kind: PowerPlanKind) -> Result<Guid> {
                self.0.apply(kind)
            }
            fn restore(&self, g: Guid) -> Result<()> {
                self.1.lock().unwrap().push("power");
                self.0.restore(g)
            }
        }
        impl ProcessOptimizer for Spy<FakeProcessOptimizer> {
            fn apply(&self, id: i32, p: &PerformanceProfile) -> Result<Option<ProcessStateSnapshot>> {
                self.0.apply(id, p)
            }
            fn reassert(&self, b: &ProcessStateSnapshot, p: &PerformanceProfile) -> Result<bool> {
                self.0.reassert(b, p)
            }
            fn restore(&self, s: &ProcessStateSnapshot) -> Result<()> {
                self.1.lock().unwrap().push("process");
                self.0.restore(s)
            }
        }
        let service = RecoveryService::new(
            f.paths.clone(),
            f.store.clone(),
            f.display.clone(),
            Arc::new(Spy(f.power.clone(), order.clone())),
            f.virtual_display.clone(),
            Arc::new(Spy(f.process_optimizer.clone(), order.clone())),
            Duration::ZERO,
        );
        let s = SystemStateSnapshot {
            previous_power_scheme: new_guid(),
            changed_display_device: Some(r"\\.\DISPLAY1".into()),
            original_display_mode: Some(DisplayMode::new(1920, 1080, 144)),
            display_topology: Some("v1:xyz".into()),
            virtual_display_enabled_by_us: true,
            process_states: vec![ProcessStateSnapshot::new(99, "crosvm")],
            ..snapshot()
        };

        assert!(service.restore(&s).unwrap().all_restored());

        // Display and virtual display calls land in their own logs: line them up after the spies'.
        let mut seen = order.lock().unwrap().clone();
        seen.extend(f.display.log.lock().unwrap().iter().map(|e| if e.starts_with("apply:") { "mode" } else { "topology" }));
        seen.extend(f.virtual_display.log.lock().unwrap().iter().map(|e| if e == "restoreOriginal" { "vdd" } else { "vdd off" }));
        assert_eq!(seen, ["process", "power", "mode", "topology", "vdd", "vdd off"]);
    }

    #[test]
    fn restore_empty_snapshot_does_nothing_but_clears() {
        let f = Fixture::new();
        let service = f.service();
        let s = SystemStateSnapshot { profile_name: "Nothing".into(), ..snapshot() };
        service.save_pending(&s).unwrap();

        service.restore(&s).unwrap();

        assert_eq!(*f.power.restored.lock().unwrap(), None);
        assert!(f.display.log.lock().unwrap().is_empty());
        assert!(f.virtual_display.log.lock().unwrap().is_empty());
        assert_eq!(service.pending().unwrap(), None);
    }

    #[test]
    fn restore_a_step_that_fails_once_is_tried_again_and_counts_as_restored() {
        let f = Fixture::new();
        let service = f.service();
        let s = SystemStateSnapshot { display_topology: Some("v1:xyz".into()), ..snapshot() };
        service.save_pending(&s).unwrap();
        f.refuse_topology(1);

        let report = service.restore(&s).unwrap();

        // Windows refuses a display change while another settles; a moment later it goes through.
        assert!(report.all_restored());
        assert_eq!(f.display.restored_topology.lock().unwrap().as_deref(), Some("v1:xyz"));
        assert_eq!(f.display.log.lock().unwrap().iter().filter(|e| *e == "restoreTopology").count(), 2);
        assert_eq!(service.pending().unwrap(), None);
    }

    #[test]
    fn restore_a_failed_step_stays_pending_and_only_that_step() {
        let f = Fixture::new();
        let service = f.service();
        let s = SystemStateSnapshot {
            profile_name: "Test".into(),
            previous_power_scheme: new_guid(),
            display_topology: Some("v1:xyz".into()),
            process_states: vec![ProcessStateSnapshot::new(99, "crosvm")],
            ..snapshot()
        };
        service.save_pending(&s).unwrap();
        f.refuse_topology(2);

        let report = service.restore(&s).unwrap();

        assert_eq!(report.failed, ["display topology"]);
        // The power plan did go back, and is not owed any more; the layout still is.
        assert_eq!(*f.power.restored.lock().unwrap(), s.previous_power_scheme);
        let left = service.pending().unwrap().unwrap();
        assert_eq!(left.display_topology.as_deref(), Some("v1:xyz"));
        assert_eq!(left.previous_power_scheme, None);
        assert!(left.process_states.is_empty());
    }

    #[test]
    fn restore_finished_later_puts_back_only_what_was_left() {
        let f = Fixture::new();
        let service = f.service();
        let s = SystemStateSnapshot { previous_power_scheme: new_guid(), display_topology: Some("v1:xyz".into()), ..snapshot() };
        service.save_pending(&s).unwrap();
        f.refuse_topology(2);
        service.restore(&s).unwrap();

        let report = service.restore(&service.pending().unwrap().unwrap()).unwrap();

        assert!(report.all_restored());
        assert_eq!(f.display.restored_topology.lock().unwrap().as_deref(), Some("v1:xyz"));
        // Once: switching the power plan a second time would undo whatever was chosen since.
        assert_eq!(f.power.log.lock().unwrap().iter().filter(|e| *e == "restore").count(), 1);
        assert_eq!(service.pending().unwrap(), None);
    }

    #[test]
    fn restore_a_process_that_is_gone_never_keeps_the_restore_pending() {
        let f = Fixture::new();
        let service = f.service();
        let s = SystemStateSnapshot { process_states: vec![ProcessStateSnapshot::new(99, "crosvm")], ..snapshot() };
        service.save_pending(&s).unwrap();
        *f.process_optimizer.restore_error.lock().unwrap() = Some("the process has exited".into());

        let report = service.restore(&s).unwrap();

        assert!(report.all_restored());
        assert_eq!(service.pending().unwrap(), None);
    }

    #[test]
    fn a_cancelled_step_stops_the_restore() {
        let f = Fixture::new();
        let service = f.service();
        let s = SystemStateSnapshot { display_topology: Some("v1:xyz".into()), ..snapshot() };
        service.save_pending(&s).unwrap();
        f.display.restore_topology_errors.lock().unwrap().push_back(Error::Cancelled);

        assert!(matches!(service.restore(&s), Err(Error::Cancelled)));
        assert!(service.pending().unwrap().is_some());
    }

    #[test]
    fn get_pending_no_file_returns_none() {
        assert_eq!(Fixture::new().service().pending().unwrap(), None);
    }
}
