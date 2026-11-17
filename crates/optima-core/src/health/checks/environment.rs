//! The environment checks of DEBUG (EnvironmentChecks.cs). Everything they ask of Windows goes
//! through the platform traits.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::abstractions::{
    DiagnosticCheck, DisplayService, DriverInstaller, DriverState, ElevationBroker, GameDetector, ResourceProbe, SystemInfoService,
    VirtualDisplayProvider, check_scope,
};
use crate::error::{Cancel, Error, Result};
use crate::models::{DiagnosticResult, DiagnosticStatus, VirtualizationState};
use crate::text;

fn result(name: &str, status: DiagnosticStatus, reason: impl Into<String>, fix: impl Into<String>, code: Option<&str>) -> DiagnosticResult {
    DiagnosticResult { reason: reason.into(), recommended_fix: fix.into(), issue_code: code.map(String::from), ..DiagnosticResult::new(name, status) }
}

/// .NET's `bool.ToString()`.
fn dotnet_bool(value: bool) -> &'static str {
    if value { "True" } else { "False" }
}

pub struct VirtualizationCheck {
    system_info: Arc<dyn SystemInfoService>,
}

impl VirtualizationCheck {
    pub fn new(system_info: Arc<dyn SystemInfoService>) -> Self {
        Self { system_info }
    }
}

impl DiagnosticCheck for VirtualizationCheck {
    fn name(&self) -> &str {
        "Virtualization"
    }
    fn order(&self) -> i32 {
        10
    }
    fn scope(&self) -> u8 {
        check_scope::STARTUP
    }

    fn run(&self, _cancel: &Cancel) -> Result<DiagnosticResult> {
        let state = self.system_info.virtualization_state()?;
        Ok(if state.hypervisor_present == Some(true) {
            result(self.name(), DiagnosticStatus::Pass, "A hypervisor is running, so hardware virtualization is active.", "", Some("VIRTUALIZATION_OFF"))
        } else if state.firmware_virtualization_enabled == Some(true) {
            result(
                self.name(),
                DiagnosticStatus::Warning,
                "Virtualization is enabled in firmware but no hypervisor is running.",
                "Enable Virtual Machine Platform / Windows Hypervisor Platform in Windows optional features, then restart.",
                None,
            )
        } else {
            result(
                self.name(),
                DiagnosticStatus::Fail,
                "Hardware virtualization looks disabled.",
                "Enable virtualization (Intel VT-x / AMD-V / SVM) in the BIOS/UEFI firmware settings. This cannot be changed from Windows.",
                Some("VIRTUALIZATION_OFF"),
            )
        })
    }
}

pub struct WindowsHypervisorCheck {
    system_info: Arc<dyn SystemInfoService>,
}

impl WindowsHypervisorCheck {
    pub fn new(system_info: Arc<dyn SystemInfoService>) -> Self {
        Self { system_info }
    }

    fn describe(s: &VirtualizationState) -> String {
        let mut parts = Vec::new();
        if s.hyper_v_feature_enabled == Some(true) {
            parts.push("Hyper-V");
        }
        if s.virtual_machine_platform_enabled == Some(true) {
            parts.push("Virtual Machine Platform");
        }
        if s.windows_hypervisor_platform_enabled == Some(true) {
            parts.push("Windows Hypervisor Platform");
        }
        if parts.is_empty() {
            parts.push("hypervisor running");
        }
        format!("Enabled: {}.", parts.join(", "))
    }
}

impl DiagnosticCheck for WindowsHypervisorCheck {
    fn name(&self) -> &str {
        "Windows Hypervisor"
    }
    fn order(&self) -> i32 {
        20
    }
    fn scope(&self) -> u8 {
        check_scope::STARTUP
    }

    fn run(&self, _cancel: &Cancel) -> Result<DiagnosticResult> {
        let s = self.system_info.virtualization_state()?;
        let any_platform = [s.virtual_machine_platform_enabled, s.windows_hypervisor_platform_enabled, s.hyper_v_feature_enabled, s.hypervisor_present]
            .contains(&Some(true));
        Ok(if any_platform {
            result(self.name(), DiagnosticStatus::Pass, Self::describe(&s), "", Some("HYPERVISOR_OFF"))
        } else {
            result(
                self.name(),
                DiagnosticStatus::Fail,
                "No Windows hypervisor feature (Hyper-V / Virtual Machine Platform / Windows Hypervisor Platform) is enabled.",
                "Turn on 'Virtual Machine Platform' in Windows Features (OptionalFeatures.exe) and restart. Google Play Games requires it.",
                Some("HYPERVISOR_OFF"),
            )
        })
    }
}

pub struct GooglePlayGamesCheck {
    detector: Arc<dyn GameDetector>,
}

impl GooglePlayGamesCheck {
    pub fn new(detector: Arc<dyn GameDetector>) -> Self {
        Self { detector }
    }
}

impl DiagnosticCheck for GooglePlayGamesCheck {
    fn name(&self) -> &str {
        "Google Play Games"
    }
    fn order(&self) -> i32 {
        30
    }
    fn scope(&self) -> u8 {
        check_scope::STARTUP
    }

    fn run(&self, _cancel: &Cancel) -> Result<DiagnosticResult> {
        let Some(platform) = self.detector.detect_platform()? else {
            return Ok(result(
                self.name(),
                DiagnosticStatus::Fail,
                "Google Play Games for PC was not found.",
                "Install Google Play Games from Google's website, or set its install folder manually in Settings.",
                Some("GPG_NOT_FOUND"),
            ));
        };
        let registered = platform.protocol_handler_registered;
        let service = if platform.service_running { " (service running)." } else { " (service not running)." };
        Ok(DiagnosticResult {
            details: format!("Bootstrapper: {}\nClient: {}\nEmulator: {}", platform.bootstrapper_path, platform.client_path, platform.emulator_path),
            // Found is found: a pass here closes the issue, and the protocol warning stays advice.
            ..result(
                self.name(),
                if registered { DiagnosticStatus::Pass } else { DiagnosticStatus::Warning },
                format!("Version {} at {}{service}", platform.version, platform.install_directory),
                if registered { "" } else { "The googleplaygames:// protocol is not registered. Open Google Play Games once to repair it." },
                registered.then_some("GPG_NOT_FOUND"),
            )
        })
    }
}

pub struct CriticalOpsCheck {
    detector: Arc<dyn GameDetector>,
}

impl CriticalOpsCheck {
    pub fn new(detector: Arc<dyn GameDetector>) -> Self {
        Self { detector }
    }
}

impl DiagnosticCheck for CriticalOpsCheck {
    fn name(&self) -> &str {
        "Critical Ops"
    }
    fn order(&self) -> i32 {
        40
    }
    fn scope(&self) -> u8 {
        check_scope::STARTUP
    }

    fn run(&self, _cancel: &Cancel) -> Result<DiagnosticResult> {
        Ok(match self.detector.detect_target_game()? {
            None => result(
                self.name(),
                DiagnosticStatus::Fail,
                "Critical Ops is not installed in Google Play Games.",
                "Open Google Play Games and install Critical Ops.",
                Some("GAME_NOT_FOUND"),
            ),
            Some(game) => DiagnosticResult {
                details: format!("Launch URI: {}\nShortcut: {}", game.launch_uri, game.shortcut_path),
                ..result(self.name(), DiagnosticStatus::Pass, format!("Installed ({}).", game.package_id), "", Some("GAME_NOT_FOUND"))
            },
        })
    }
}

pub struct VirtualDriverCheck {
    provider: Arc<dyn VirtualDisplayProvider>,
    installer: Arc<dyn DriverInstaller>,
    /// The folder next to Optima.exe a driver package ships in, named in the fix.
    bundled_driver_folder: String,
}

impl VirtualDriverCheck {
    pub fn new(provider: Arc<dyn VirtualDisplayProvider>, installer: Arc<dyn DriverInstaller>, bundled_driver_folder: &str) -> Self {
        Self { provider, installer, bundled_driver_folder: bundled_driver_folder.into() }
    }
}

impl DiagnosticCheck for VirtualDriverCheck {
    fn name(&self) -> &str {
        "Virtual display"
    }
    fn order(&self) -> i32 {
        50
    }

    fn run(&self, _cancel: &Cancel) -> Result<DiagnosticResult> {
        let state = self.installer.state()?;
        if state != DriverState::Installed {
            let available = state == DriverState::NotInstalledPackageAvailable;
            return Ok(result(
                self.name(),
                DiagnosticStatus::Warning,
                if available {
                    "No virtual display device is present, but a driver package is bundled and ready to install."
                } else {
                    "No virtual display device is present and no driver package is bundled, so the mock provider will be used."
                },
                if available {
                    "Open the Display page and choose Install Driver (one administrator prompt).".to_string()
                } else {
                    format!("Add a driver package to the '{}' folder next to Optima.exe, or install one yourself.", self.bundled_driver_folder)
                },
                None,
            ));
        }

        if !self.provider.is_available()? {
            return Ok(result(
                self.name(),
                DiagnosticStatus::Warning,
                "A display device exists but the driver is not responding, so the mock provider will be used.",
                "Reinstall the virtual display driver from the Display page.",
                None,
            ));
        }

        let active = self.provider.is_display_active()?;
        let c = self.provider.capabilities()?;
        Ok(DiagnosticResult {
            details: format!(
                "Custom modes: {}, GPU pinning: {}, needs admin: {}",
                dotnet_bool(c.supports_custom_modes),
                dotnet_bool(c.supports_gpu_pinning),
                dotnet_bool(c.requires_elevation)
            ),
            ..result(
                self.name(),
                DiagnosticStatus::Pass,
                format!("{} detected{}", self.provider.name(), if active { " (display active)." } else { " (display currently off)." }),
                "",
                None,
            )
        })
    }
}

pub struct RefreshRateCheck {
    display_service: Arc<dyn DisplayService>,
}

impl RefreshRateCheck {
    pub fn new(display_service: Arc<dyn DisplayService>) -> Self {
        Self { display_service }
    }
}

impl DiagnosticCheck for RefreshRateCheck {
    fn name(&self) -> &str {
        "Refresh Rate"
    }
    fn order(&self) -> i32 {
        60
    }

    fn run(&self, _cancel: &Cancel) -> Result<DiagnosticResult> {
        let best = self.display_service.displays()?.iter().filter(|d| d.is_active).map(|d| d.current_mode.refresh_rate).max().unwrap_or(0);
        Ok(result(
            self.name(),
            if best >= 120 { DiagnosticStatus::Pass } else { DiagnosticStatus::Warning },
            if best > 0 { format!("Fastest active display runs at {best} Hz.") } else { "No active display detected.".into() },
            if best >= 120 { "" } else { "Use a Competitive profile with the virtual display to run the game at a high refresh rate." },
            None,
        ))
    }
}

pub struct GpuDriverCheck {
    system_info: Arc<dyn SystemInfoService>,
}

impl GpuDriverCheck {
    pub fn new(system_info: Arc<dyn SystemInfoService>) -> Self {
        Self { system_info }
    }
}

impl DiagnosticCheck for GpuDriverCheck {
    fn name(&self) -> &str {
        "GPU Driver"
    }
    fn order(&self) -> i32 {
        70
    }

    fn run(&self, _cancel: &Cancel) -> Result<DiagnosticResult> {
        let inventory = self.system_info.inventory()?;
        let real: Vec<String> = inventory
            .gpus
            .iter()
            .filter(|g| !text::contains_ignore_case(&g.name, "Virtual"))
            .map(|g| format!("{} (driver {})", g.name, g.driver_version))
            .collect();
        Ok(if real.is_empty() {
            result(self.name(), DiagnosticStatus::Fail, "No GPU was detected.", "Check Device Manager and reinstall the graphics driver.", None)
        } else {
            result(self.name(), DiagnosticStatus::Pass, real.join("; "), "", None)
        })
    }
}

const GB: f64 = 1024.0 * 1024.0 * 1024.0;
const MB: f64 = 1024.0 * 1024.0;

pub struct DiskSpaceCheck {
    probe: Arc<dyn ResourceProbe>,
}

impl DiskSpaceCheck {
    pub fn new(probe: Arc<dyn ResourceProbe>) -> Self {
        Self { probe }
    }
}

impl DiagnosticCheck for DiskSpaceCheck {
    fn name(&self) -> &str {
        "Disk Space"
    }
    fn order(&self) -> i32 {
        80
    }
    fn scope(&self) -> u8 {
        check_scope::STARTUP
    }

    fn run(&self, _cancel: &Cancel) -> Result<DiagnosticResult> {
        let drive = self.probe.system_drive()?;
        let free_gb = drive.available_bytes as f64 / GB;
        let status = if free_gb >= 10.0 {
            DiagnosticStatus::Pass
        } else if free_gb >= 3.0 {
            DiagnosticStatus::Warning
        } else {
            DiagnosticStatus::Fail
        };
        Ok(result(
            self.name(),
            status,
            format!("{free_gb:.1} GB free on {}", drive.name),
            if free_gb >= 10.0 { "" } else { "Free up disk space. Game updates and the emulator image need room." },
            // Tight is advice; nearly full is a fault, and room again closes it.
            (!(3.0..10.0).contains(&free_gb)).then_some("DISK_SPACE_LOW"),
        ))
    }
}

pub struct AdminPermissionsCheck {
    elevation: Arc<dyn ElevationBroker>,
    /// Optima.Watchdog.exe next to the main executable.
    helper_path: PathBuf,
}

impl AdminPermissionsCheck {
    pub fn new(elevation: Arc<dyn ElevationBroker>, helper_path: PathBuf) -> Self {
        Self { elevation, helper_path }
    }
}

impl DiagnosticCheck for AdminPermissionsCheck {
    fn name(&self) -> &str {
        "Administrator Permissions"
    }
    fn order(&self) -> i32 {
        90
    }
    fn scope(&self) -> u8 {
        check_scope::STARTUP
    }

    fn run(&self, _cancel: &Cancel) -> Result<DiagnosticResult> {
        let present = self.helper_path.is_file();
        let reason = if self.elevation.current_process_is_elevated() {
            "The app is running elevated (works, but not required)."
        } else if present {
            "Running non-elevated with the elevated helper available (recommended setup)."
        } else {
            "The elevated helper executable is missing, so device toggling and frametime capture will be unavailable."
        };
        Ok(result(
            self.name(),
            if present { DiagnosticStatus::Pass } else { DiagnosticStatus::Warning },
            reason,
            if present { "" } else { "Reinstall or rebuild the application so Optima.Watchdog.exe sits next to the main executable." },
            Some("HELPER_MISSING"),
        ))
    }
}

/// Optima's own cost, measured the way a user would see it in Task Manager: this process, plus the
/// elevated helper when it happens to be running. It is here so a slow machine can be blamed on the
/// right thing, and so a regression in idle cost surfaces as a warning on this page rather than as
/// "Optima makes my game stutter" in a bug report.
pub struct OptimaOverheadCheck {
    probe: Arc<dyn ResourceProbe>,
    sample_window: Duration,
}

impl OptimaOverheadCheck {
    const WARNING_CPU_PERCENT: f64 = 5.0;
    const FAIL_CPU_PERCENT: f64 = 20.0;
    const WARNING_MEMORY_MB: f64 = 500.0;
    const FAIL_MEMORY_MB: f64 = 1000.0;

    pub fn new(probe: Arc<dyn ResourceProbe>) -> Self {
        Self { probe, sample_window: Duration::from_millis(400) }
    }

    pub fn with_sample_window(mut self, window: Duration) -> Self {
        self.sample_window = window;
        self
    }

    /// CPU over a short window, as a share of one core: an instant reading of a mostly idle app says nothing.
    fn sample(&self, cancel: &Cancel) -> Result<(f64, crate::abstractions::ProcessUsage)> {
        let started = Instant::now();
        let before = self.probe.own_process()?;
        if !cancel.sleep(self.sample_window) {
            return Err(Error::Cancelled);
        }
        let after = self.probe.own_process()?;
        let elapsed = started.elapsed().as_secs_f64() * 1000.0;
        if elapsed <= 0.0 {
            return Ok((0.0, after));
        }
        let cpu = after.total_processor_time.saturating_sub(before.total_processor_time).as_secs_f64() * 1000.0;
        Ok(((cpu / elapsed * 100.0).clamp(0.0, 100.0), after))
    }
}

impl DiagnosticCheck for OptimaOverheadCheck {
    fn name(&self) -> &str {
        "Optima Overhead"
    }
    fn order(&self) -> i32 {
        100
    }

    fn run(&self, cancel: &Cancel) -> Result<DiagnosticResult> {
        let (cpu, usage) = self.sample(cancel)?;
        let memory_mb = usage.working_set_bytes as f64 / MB;
        let mut reason = format!("Optima: {cpu:.1}% of one core, {memory_mb:.0} MB resident, {} threads", usage.threads);
        let helpers = self.probe.helper_working_sets();
        if helpers.is_empty() {
            reason.push_str("; elevated helper: not running");
        } else {
            let helper_mb: f64 = helpers.iter().map(|b| *b as f64 / MB).sum();
            reason.push_str(&format!("; elevated helper: {helper_mb:.0} MB"));
        }

        let status = if cpu >= Self::FAIL_CPU_PERCENT || memory_mb >= Self::FAIL_MEMORY_MB {
            DiagnosticStatus::Fail
        } else if cpu >= Self::WARNING_CPU_PERCENT || memory_mb >= Self::WARNING_MEMORY_MB {
            DiagnosticStatus::Warning
        } else {
            DiagnosticStatus::Pass
        };
        let fix = if status == DiagnosticStatus::Pass {
            ""
        } else {
            "Close and reopen Optima; if the numbers stay this high while nothing is running, report the readings in the log on the Debug page so the cost can be tracked down."
        };
        Ok(result(self.name(), status, reason, fix, None))
    }
}
