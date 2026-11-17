//! Settings of Windows that cost frame rate but are the player's to choose (HostTuningChecks.cs):
//! listed as notes or information, never touched.

use std::sync::Arc;

use crate::abstractions::{DiagnosticCheck, HostTuningProbe, check_scope};
use crate::error::{Cancel, Result};
use crate::health::clock::wall;
use crate::models::{DiagnosticResult, DiagnosticStatus};

/// Whether Windows' Memory Integrity is on. It is a security feature, not a fault: it often costs
/// some frame rate, and whether that is worth the protection is the player's call. So the check
/// says both sides and lists it as a note, and Optima never touches the setting.
pub struct MemoryIntegrityCheck {
    probe: Arc<dyn HostTuningProbe>,
}

impl MemoryIntegrityCheck {
    /// The SecurityServicesRunning value that stands for Memory Integrity (hypervisor-enforced code integrity).
    pub const HVCI_SERVICE: i32 = 2;

    pub fn new(probe: Arc<dyn HostTuningProbe>) -> Self {
        Self { probe }
    }
}

const CODE_MEMORY_INTEGRITY: &str = "MEMORY_INTEGRITY_ON";
const CODE_SCHEDULER: &str = "HYPERVISOR_SCHEDULER_NOT_ROOT";

impl DiagnosticCheck for MemoryIntegrityCheck {
    fn name(&self) -> &str {
        "Memory Integrity"
    }
    fn order(&self) -> i32 {
        22
    }
    fn scope(&self) -> u8 {
        check_scope::STARTUP
    }

    fn run(&self, _cancel: &Cancel) -> Result<DiagnosticResult> {
        let reading = self.probe.read_memory_integrity()?;
        let running = reading.security_services_running.as_ref().map(|s| s.contains(&Self::HVCI_SERVICE));
        let services = match &reading.security_services_running {
            Some(s) => format!("{{{}}}", s.iter().map(i32::to_string).collect::<Vec<_>>().join(", ")),
            None => "could not be read".into(),
        };
        let enabled = reading.registry_enabled.map_or_else(|| "not set".to_string(), |v| v.to_string());
        let details = format!(
            "Win32_DeviceGuard SecurityServicesRunning: {services}\nDeviceGuard\\Scenarios\\HypervisorEnforcedCodeIntegrity Enabled: {enabled}"
        );
        let base = |status, reason: &str, code: Option<&str>| DiagnosticResult {
            reason: reason.into(),
            details: details.clone(),
            issue_code: code.map(String::from),
            ..DiagnosticResult::new(self.name(), status)
        };

        if running.is_none() && reading.registry_enabled.is_none() {
            return Ok(base(DiagnosticStatus::Skipped, "Windows did not say whether Memory Integrity is on.", None));
        }

        // Device Guard was asked and says it is not running, so it costs nothing now even when the
        // setting is on: either it starts with the next restart, or this PC cannot run it
        // (virtualization off in the firmware, or a driver it blocks).
        if running == Some(false) && reading.registry_enabled == Some(1) {
            return Ok(base(
                DiagnosticStatus::Pass,
                "Memory Integrity is switched on but not running, so it costs no frame rate now. It starts after a restart, unless this PC cannot run it.",
                Some(CODE_MEMORY_INTEGRITY),
            ));
        }

        if running == Some(true) || reading.registry_enabled == Some(1) {
            let reason = if running == Some(true) {
                "Memory Integrity is on. It stops drivers that were tampered with from loading, and it often costs some frame rate."
            } else {
                // Device Guard could not be asked, so the setting is all there is to go on.
                "Memory Integrity is switched on and starts with Windows. It stops drivers that were tampered with from loading, and it often costs some frame rate."
            };
            return Ok(DiagnosticResult {
                recommended_fix: "Nothing is wrong. Keeping it is your choice: Windows Security > Device security > Core isolation turns it off or on, with a restart. Optima never changes it.".into(),
                ..base(DiagnosticStatus::Warning, reason, Some(CODE_MEMORY_INTEGRITY))
            });
        }

        Ok(base(DiagnosticStatus::Pass, "Memory Integrity is off.", Some(CODE_MEMORY_INTEGRITY)))
    }
}

/// Which scheduler the hypervisor started with. Client Windows uses the root scheduler, where every
/// virtual processor of the game's emulator is an ordinary Windows thread that Windows places, and
/// that is what lets core placement reach the game. Under the classic or core scheduler the
/// hypervisor places them itself, out of Windows' reach.
pub struct HypervisorSchedulerCheck {
    probe: Arc<dyn HostTuningProbe>,
}

impl HypervisorSchedulerCheck {
    pub const ROOT_SCHEDULER: i32 = 4;

    pub fn new(probe: Arc<dyn HostTuningProbe>) -> Self {
        Self { probe }
    }

    pub fn describe(kind: i32) -> String {
        match kind {
            1 => "classic (SMT off)".into(),
            2 => "classic".into(),
            3 => "core".into(),
            Self::ROOT_SCHEDULER => "root".into(),
            _ => format!("unknown (0x{kind:X})"),
        }
    }
}

impl DiagnosticCheck for HypervisorSchedulerCheck {
    fn name(&self) -> &str {
        "Hypervisor Scheduler"
    }
    fn order(&self) -> i32 {
        24
    }
    fn scope(&self) -> u8 {
        check_scope::STARTUP
    }

    fn run(&self, _cancel: &Cancel) -> Result<DiagnosticResult> {
        let Some(reading) = self.probe.read_hypervisor_scheduler()? else {
            return Ok(DiagnosticResult {
                reason: "Windows' System log holds no scheduler type from the hypervisor. It is written each time the hypervisor starts.".into(),
                ..DiagnosticResult::new(self.name(), DiagnosticStatus::Skipped)
            });
        };

        let logged = wall(&reading.logged_at);
        let details = format!(
            "System log, Microsoft-Windows-Hyper-V-Hypervisor event 2 at {} {}: scheduler type 0x{:X}",
            logged.date,
            logged.hours_minutes(),
            reading.kind
        );
        Ok(if reading.kind == Self::ROOT_SCHEDULER {
            DiagnosticResult {
                reason: "The hypervisor uses the root scheduler, so core placement reaches the game's virtual processors.".into(),
                details,
                issue_code: Some(CODE_SCHEDULER.into()),
                ..DiagnosticResult::new(self.name(), DiagnosticStatus::Pass)
            }
        } else {
            DiagnosticResult {
                reason: format!(
                    "The hypervisor uses the {} scheduler, so it places the game's virtual processors itself and core placement may not reach the game.",
                    Self::describe(reading.kind)
                ),
                recommended_fix: "Nothing needs repairing. A Hyper-V or server setup usually chose it; client Windows is built for the root scheduler.".into(),
                details,
                issue_code: Some(CODE_SCHEDULER.into()),
                ..DiagnosticResult::new(self.name(), DiagnosticStatus::Warning)
            }
        })
    }
}

/// How each graphics card raises its interrupts: message-signaled (MSI) or the older line-based
/// way. Shown for information only. The driver picks the mode, and changing it by hand needs a
/// restart and can stop the card from starting, so there is no fix to offer and no issue to raise.
pub struct GpuInterruptModeCheck {
    probe: Arc<dyn HostTuningProbe>,
}

impl GpuInterruptModeCheck {
    pub fn new(probe: Arc<dyn HostTuningProbe>) -> Self {
        Self { probe }
    }

    pub fn describe(msi_supported: Option<i32>) -> String {
        match msi_supported {
            Some(1) => "MSI on (MSISupported = 1)".into(),
            None => "line-based (MSISupported not set)".into(),
            Some(v) => format!("line-based (MSISupported = {v})"),
        }
    }
}

impl DiagnosticCheck for GpuInterruptModeCheck {
    fn name(&self) -> &str {
        "GPU Interrupt Mode"
    }
    fn order(&self) -> i32 {
        75
    }

    fn run(&self, _cancel: &Cancel) -> Result<DiagnosticResult> {
        let adapters = self.probe.read_gpu_interrupts()?;
        if adapters.is_empty() {
            return Ok(DiagnosticResult { reason: "No graphics card was found to read.".into(), ..DiagnosticResult::new(self.name(), DiagnosticStatus::Skipped) });
        }

        let line_based: Vec<&str> = adapters.iter().filter(|a| a.msi_supported != Some(1)).map(|a| a.name.as_str()).collect();
        Ok(DiagnosticResult {
            reason: if line_based.is_empty() {
                "Every graphics card uses message-signaled interrupts (MSI).".into()
            } else {
                format!(
                    "Line-based interrupts: {}. For information only: the driver chooses the mode, and changing it by hand needs a restart and can stop the card from starting, so Optima leaves it alone.",
                    line_based.join(", ")
                )
            },
            details: adapters.iter().map(|a| format!("{}: {} ({})", a.name, Self::describe(a.msi_supported), a.instance_id)).collect::<Vec<_>>().join("\n"),
            ..DiagnosticResult::new(self.name(), DiagnosticStatus::Pass)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::health::IssueSeverity;
    use crate::health::log_rules::severity_for;
    use crate::json::Stamp;
    use crate::models::{GpuInterruptReading, HypervisorSchedulerReading, MemoryIntegrityReading};

    struct FakeProbe {
        memory_integrity: Mutex<MemoryIntegrityReading>,
        scheduler: Mutex<Option<HypervisorSchedulerReading>>,
        gpus: Mutex<Vec<GpuInterruptReading>>,
    }

    impl FakeProbe {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                memory_integrity: Mutex::new(MemoryIntegrityReading { security_services_running: None, registry_enabled: None }),
                scheduler: Mutex::new(None),
                gpus: Mutex::default(),
            })
        }

        fn memory_integrity(&self, running: Option<Vec<i32>>, enabled: Option<i32>) {
            *self.memory_integrity.lock().unwrap() = MemoryIntegrityReading { security_services_running: running, registry_enabled: enabled };
        }

        fn scheduler(&self, kind: i32) {
            *self.scheduler.lock().unwrap() = Some(HypervisorSchedulerReading { kind, logged_at: Stamp("2026-11-13T08:30:00+02:00".into()) });
        }

        fn gpu(&self, name: &str, instance_id: &str, msi: Option<i32>) {
            self.gpus.lock().unwrap().push(GpuInterruptReading { name: name.into(), instance_id: instance_id.into(), msi_supported: msi });
        }
    }

    impl HostTuningProbe for FakeProbe {
        fn read_memory_integrity(&self) -> Result<MemoryIntegrityReading> {
            Ok(self.memory_integrity.lock().unwrap().clone())
        }
        fn read_hypervisor_scheduler(&self) -> Result<Option<HypervisorSchedulerReading>> {
            Ok(self.scheduler.lock().unwrap().clone())
        }
        fn read_gpu_interrupts(&self) -> Result<Vec<GpuInterruptReading>> {
            Ok(self.gpus.lock().unwrap().clone())
        }
    }

    fn run(check: &dyn DiagnosticCheck) -> DiagnosticResult {
        check.run(&Cancel::new()).unwrap()
    }

    #[test]
    fn memory_integrity_running_is_a_note_that_names_where_to_choose_and_that_optima_leaves_it() {
        let probe = FakeProbe::new();
        probe.memory_integrity(Some(vec![MemoryIntegrityCheck::HVCI_SERVICE]), Some(1));

        let result = run(&MemoryIntegrityCheck::new(probe));

        assert_eq!((result.status, result.issue_code.as_deref()), (DiagnosticStatus::Warning, Some("MEMORY_INTEGRITY_ON")));
        assert!(result.reason.contains("frame rate"));
        assert!(result.recommended_fix.contains("Core isolation"));
        assert!(result.recommended_fix.contains("never changes it"));
        assert!(result.details.contains("SecurityServicesRunning: {2}"));
        assert_eq!(severity_for("MEMORY_INTEGRITY_ON", IssueSeverity::Warning), IssueSeverity::Note);
    }

    #[test]
    fn memory_integrity_switched_on_but_shown_not_running_passes_and_says_it_costs_nothing_now() {
        let probe = FakeProbe::new();
        probe.memory_integrity(Some(vec![]), Some(1));

        let result = run(&MemoryIntegrityCheck::new(probe));

        assert_eq!((result.status, result.issue_code.as_deref()), (DiagnosticStatus::Pass, Some("MEMORY_INTEGRITY_ON")));
        assert!(result.reason.contains("not running"));
    }

    #[test]
    fn memory_integrity_switched_on_counts_as_on_when_device_guard_cannot_be_asked() {
        let probe = FakeProbe::new();
        probe.memory_integrity(None, Some(1));

        let result = run(&MemoryIntegrityCheck::new(probe));

        assert_eq!(result.status, DiagnosticStatus::Warning);
        assert!(result.reason.contains("starts with Windows"));
    }

    #[test]
    fn memory_integrity_read_from_the_registry_alone_when_device_guard_cannot_be_asked() {
        let probe = FakeProbe::new();
        probe.memory_integrity(None, Some(0));

        let result = run(&MemoryIntegrityCheck::new(probe));

        assert_eq!((result.status, result.issue_code.as_deref()), (DiagnosticStatus::Pass, Some("MEMORY_INTEGRITY_ON")));
        assert!(result.details.contains("could not be read"));
    }

    #[test]
    fn memory_integrity_is_skipped_when_neither_source_answers() {
        assert_eq!(run(&MemoryIntegrityCheck::new(FakeProbe::new())).status, DiagnosticStatus::Skipped);
    }

    #[test]
    fn the_root_scheduler_passes_and_closes_the_note() {
        let probe = FakeProbe::new();
        probe.scheduler(HypervisorSchedulerCheck::ROOT_SCHEDULER);

        let result = run(&HypervisorSchedulerCheck::new(probe));

        assert_eq!((result.status, result.issue_code.as_deref()), (DiagnosticStatus::Pass, Some("HYPERVISOR_SCHEDULER_NOT_ROOT")));
        assert!(result.details.contains("scheduler type 0x4"));
        assert!(result.details.contains("event 2 at 2026-11-13 08:30:"));
    }

    #[test]
    fn another_scheduler_is_a_note_that_core_placement_may_not_reach_the_game() {
        let probe = FakeProbe::new();
        probe.scheduler(3);

        let result = run(&HypervisorSchedulerCheck::new(probe));

        assert_eq!((result.status, result.issue_code.as_deref()), (DiagnosticStatus::Warning, Some("HYPERVISOR_SCHEDULER_NOT_ROOT")));
        assert!(result.reason.contains("core scheduler"));
        assert!(result.reason.contains("core placement may not reach the game"));
        assert_eq!(severity_for("HYPERVISOR_SCHEDULER_NOT_ROOT", IssueSeverity::Warning), IssueSeverity::Note);
    }

    #[test]
    fn no_logged_scheduler_is_skipped() {
        assert_eq!(run(&HypervisorSchedulerCheck::new(FakeProbe::new())).status, DiagnosticStatus::Skipped);
    }

    #[test]
    fn scheduler_types_are_named() {
        for (kind, name) in [(1, "classic (SMT off)"), (2, "classic"), (3, "core"), (4, "root"), (9, "unknown (0x9)")] {
            assert_eq!(HypervisorSchedulerCheck::describe(kind), name);
        }
    }

    #[test]
    fn gpus_on_msi_pass_with_an_evidence_line_each() {
        let probe = FakeProbe::new();
        probe.gpu("RTX", r"PCI\VEN_10DE", Some(1));
        probe.gpu("Radeon", r"PCI\VEN_1002", Some(1));

        let result = run(&GpuInterruptModeCheck::new(probe));

        assert_eq!(result.status, DiagnosticStatus::Pass);
        assert_eq!(result.issue_code, None);
        assert!(result.reason.contains("Every graphics card"));
        assert_eq!(result.details.split('\n').count(), 2);
        assert!(result.details.contains(r"RTX: MSI on (MSISupported = 1) (PCI\VEN_10DE)"));
    }

    #[test]
    fn a_line_based_gpu_is_information_never_a_fix_or_an_issue() {
        let probe = FakeProbe::new();
        probe.gpu("Old card", r"PCI\VEN_1234", None);
        probe.gpu("Turned off", r"PCI\VEN_5678", Some(0));

        let result = run(&GpuInterruptModeCheck::new(probe));

        assert_eq!(result.status, DiagnosticStatus::Pass);
        assert_eq!(result.issue_code, None);
        assert!(result.recommended_fix.is_empty());
        assert!(result.reason.contains("Old card, Turned off"));
        assert!(result.details.contains("line-based (MSISupported not set)"));
        assert!(result.details.contains("line-based (MSISupported = 0)"));
    }

    #[test]
    fn no_gpu_is_skipped() {
        assert_eq!(run(&GpuInterruptModeCheck::new(FakeProbe::new())).status, DiagnosticStatus::Skipped);
    }

    #[test]
    fn the_notes_run_unasked_and_the_gpu_read_waits_to_be_asked() {
        let probe = FakeProbe::new();
        assert_eq!(MemoryIntegrityCheck::new(probe.clone()).scope(), check_scope::STARTUP);
        assert_eq!(HypervisorSchedulerCheck::new(probe.clone()).scope(), check_scope::STARTUP);
        assert_eq!(GpuInterruptModeCheck::new(probe).scope(), check_scope::ON_DEMAND);
    }
}
