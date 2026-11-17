//! The models of Optima.Core.Models that describe the PC, the platform and the game, and the
//! recovery snapshot (recovery/pending-session.json, written by JsonStore in camelCase).

use serde::{Deserialize, Serialize};

use super::{DisplayMode, ProcessPriorityLevel};
use crate::error::Guid;
use crate::json::{Stamp, stj_enum};

/// detection.json: how Google Play Games and the game are found. Every field may be overridden.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DetectionRules {
    pub uninstall_key_paths: Vec<String>,
    pub uninstall_display_name_pattern: String,
    pub known_install_folders: Vec<String>,
    pub protocol_scheme: String,
    pub platform_process_patterns: Vec<String>,
    pub emulator_process_patterns: Vec<String>,
    pub game_package_id: String,
    pub game_window_title_pattern: String,
    pub shortcut_folders: Vec<String>,
    pub manual_install_path: Option<String>,
    pub custom_launch_command: Option<String>,
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

impl Default for DetectionRules {
    fn default() -> Self {
        Self {
            uninstall_key_paths: strings(&[
                r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
                r"HKCU\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
            ]),
            uninstall_display_name_pattern: "^Google Play Games".into(),
            known_install_folders: strings(&[r"%ProgramFiles%\Google\Play Games", r"%ProgramFiles(x86)%\Google\Play Games"]),
            protocol_scheme: "googleplaygames".into(),
            platform_process_patterns: strings(&["^GooglePlayGamesServices$", "^Bootstrapper$", "^client$", "^Service$"]),
            emulator_process_patterns: strings(&["^crosvm$"]),
            game_package_id: "com.criticalforceentertainment.criticalops".into(),
            game_window_title_pattern: "Critical Ops".into(),
            shortcut_folders: strings(&[
                r"%APPDATA%\Microsoft\Windows\Start Menu\Programs\Google Play Games",
                r"%ProgramData%\Microsoft\Windows\Start Menu\Programs\Google Play Games",
                r"%USERPROFILE%\Desktop",
            ]),
            manual_install_path: None,
            custom_launch_command: None,
        }
    }
}

stj_enum! {
    pub enum DiagnosticStatus { Pass, Warning, Fail, Skipped }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticResult {
    pub check_name: String,
    pub status: DiagnosticStatus,
    pub reason: String,
    pub recommended_fix: String,
    pub details: String,
    pub issue_code: Option<String>,
}

impl DiagnosticResult {
    pub fn new(check_name: &str, status: DiagnosticStatus) -> Self {
        Self {
            check_name: check_name.into(),
            status,
            reason: String::new(),
            recommended_fix: String::new(),
            details: String::new(),
            issue_code: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VirtualizationState {
    pub firmware_virtualization_enabled: Option<bool>,
    pub hypervisor_present: Option<bool>,
    pub hyper_v_feature_enabled: Option<bool>,
    pub virtual_machine_platform_enabled: Option<bool>,
    pub windows_hypervisor_platform_enabled: Option<bool>,
    pub hypervisor_launch_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryIntegrityReading {
    pub security_services_running: Option<Vec<i32>>,
    pub registry_enabled: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HypervisorSchedulerReading {
    pub kind: i32,
    pub logged_at: Stamp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuInterruptReading {
    pub name: String,
    pub instance_id: String,
    pub msi_supported: Option<i32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GooglePlayGamesInstallation {
    pub install_directory: String,
    pub version: String,
    pub bootstrapper_path: String,
    pub client_path: String,
    pub emulator_path: String,
    pub protocol_handler_registered: bool,
    pub service_running: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstalledGame {
    pub package_id: String,
    pub display_name: String,
    pub launch_uri: String,
    pub shortcut_path: String,
    pub icon_path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameRuntimeState {
    NotRunning,
    Starting,
    Running,
    Exited,
}

/// One attached display and its current mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayInfo {
    pub device_name: String,
    pub friendly_name: String,
    pub adapter_name: String,
    pub device_path: String,
    pub current_mode: DisplayMode,
    pub is_primary: bool,
    pub is_active: bool,
    /// Windows lists a source per output an adapter declares, also where no monitor hangs off it.
    pub has_monitor: bool,
}

impl DisplayInfo {
    pub fn new(device_name: &str, friendly_name: &str) -> Self {
        Self {
            device_name: device_name.into(),
            friendly_name: friendly_name.into(),
            adapter_name: String::new(),
            device_path: String::new(),
            current_mode: DisplayMode::new(0, 0, 0),
            is_primary: false,
            is_active: false,
            has_monitor: true,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GpuVendor {
    #[default]
    Unknown,
    Nvidia,
    Amd,
    Intel,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GpuInfo {
    pub name: String,
    pub driver_version: String,
    pub vram_bytes: u64,
    pub vendor: GpuVendor,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemInventory {
    pub cpu_name: String,
    pub cpu_cores: i32,
    pub cpu_threads: i32,
    pub gpus: Vec<GpuInfo>,
    pub total_ram_bytes: u64,
    pub windows_version: String,
    pub displays: Vec<DisplayInfo>,
    pub virtualization: VirtualizationState,
}

/// One hardware reading (about once a second).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct HardwareMetrics {
    /// Unix ticks (100 ns).
    pub timestamp: i64,
    pub cpu_utilization_percent: f64,
    pub gpu_utilization_percent: f64,
    pub gpu_memory_used_bytes: u64,
    pub gpu_temperature_celsius: Option<f64>,
    pub gpu_clock_mhz: Option<f64>,
    pub ram_used_bytes: u64,
    pub ram_total_bytes: u64,
    pub game_cpu_percent: f64,
    pub game_ram_bytes: u64,
    pub current_frametime_ms: Option<f64>,
}

/// DisplayMode as JsonStore writes it: .NET adds the computed `isValid`, ignored on reading.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WrittenMode {
    width: i32,
    height: i32,
    refresh_rate: i32,
    #[serde(default, skip_deserializing)]
    is_valid: bool,
}

impl Serialize for DisplayMode {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        WrittenMode { width: self.width, height: self.height, refresh_rate: self.refresh_rate, is_valid: self.is_valid() }.serialize(s)
    }
}

impl<'de> Deserialize<'de> for DisplayMode {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let m = WrittenMode::deserialize(d)?;
        Ok(DisplayMode::new(m.width, m.height, m.refresh_rate))
    }
}

/// What a session changed, saved before it changes anything, so a crash still restores the PC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SystemStateSnapshot {
    pub created_at: Stamp,
    pub profile_name: String,
    pub previous_power_scheme: Option<Guid>,
    pub virtual_display_enabled_by_us: bool,
    pub virtual_display_configured: bool,
    pub vdd_settings_backup_path: Option<String>,
    pub display_topology: Option<String>,
    pub changed_display_device: Option<String>,
    pub original_display_mode: Option<DisplayMode>,
    pub process_states: Vec<ProcessStateSnapshot>,
}

impl Default for SystemStateSnapshot {
    fn default() -> Self {
        Self {
            created_at: Stamp::now(),
            profile_name: String::new(),
            previous_power_scheme: None,
            virtual_display_enabled_by_us: false,
            virtual_display_configured: false,
            vdd_settings_backup_path: None,
            display_topology: None,
            changed_display_device: None,
            original_display_mode: None,
            process_states: Vec::new(),
        }
    }
}

/// A process as Optima found it, to put it back exactly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessStateSnapshot {
    pub process_id: i32,
    pub process_name: String,
    #[serde(default = "unchanged")]
    pub original_priority: ProcessPriorityLevel,
    #[serde(default)]
    pub original_affinity_mask: u64,
    #[serde(default)]
    pub power_throttling_was_enabled: bool,
    #[serde(default)]
    pub start_time: Option<Stamp>,
}

fn unchanged() -> ProcessPriorityLevel {
    ProcessPriorityLevel::Unchanged
}

impl ProcessStateSnapshot {
    pub fn new(process_id: i32, process_name: &str) -> Self {
        Self {
            process_id,
            process_name: process_name.into(),
            original_priority: ProcessPriorityLevel::Unchanged,
            original_affinity_mask: 0,
            power_throttling_was_enabled: false,
            start_time: None,
        }
    }
}

/// One Windows power plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PowerScheme {
    pub id: Guid,
    pub name: String,
}

/// One logical processor as the CPU-set API describes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogicalCpu {
    pub id: u32,
    pub group: u16,
    pub logical_index: u8,
    pub core: u8,
    pub last_level_cache: u8,
    pub efficiency_class: u8,
    pub scheduling_class: u8,
    pub reserved: bool,
    pub l3_bytes: i64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;

    #[test]
    fn the_0_8_8_recovery_snapshot_shape_round_trips() {
        let written = "{\r\n  \"createdAt\": \"2026-11-13T13:55:42.0668597+00:00\",\r\n  \"profileName\": \"Default\",\r\n  \"previousPowerScheme\": null,\r\n  \"virtualDisplayEnabledByUs\": false,\r\n  \"virtualDisplayConfigured\": false,\r\n  \"vddSettingsBackupPath\": null,\r\n  \"displayTopology\": null,\r\n  \"changedDisplayDevice\": null,\r\n  \"originalDisplayMode\": null,\r\n  \"processStates\": []\r\n}";
        let s: SystemStateSnapshot = json::from_slice(written.as_bytes()).unwrap().unwrap();
        assert_eq!(String::from_utf8(json::to_indented(&s)).unwrap(), written);

        let full = SystemStateSnapshot {
            previous_power_scheme: Guid::parse("381b4222-f694-41f0-9685-ff5bb260df2e"),
            original_display_mode: Some(DisplayMode::new(1920, 1080, 240)),
            process_states: vec![ProcessStateSnapshot { original_priority: ProcessPriorityLevel::High, ..ProcessStateSnapshot::new(42, "crosvm") }],
            ..s
        };
        let text = String::from_utf8(json::to_indented(&full)).unwrap();
        assert!(text.contains("\"previousPowerScheme\": \"381b4222-f694-41f0-9685-ff5bb260df2e\""));
        assert!(text.contains("\"refreshRate\": 240,\r\n    \"isValid\": true"));
        assert!(text.contains("\"originalPriority\": \"High\""));
        let back: SystemStateSnapshot = json::from_slice(text.as_bytes()).unwrap().unwrap();
        assert_eq!(back, full);
    }
}
