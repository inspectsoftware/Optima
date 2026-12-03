//! Optima.Core.Abstractions: what the core asks of the platform. Synchronous traits (the app runs
//! long work on worker threads); a C# event is an `add_*_handler`; `IAsyncDisposable` is `Drop`.

use std::collections::{BTreeMap, HashSet};
use std::net::IpAddr;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::{Cancel, Guid, Result, UserFriendlyError};
use crate::ipc::{IpcEvent, IpcRequest, IpcResponse};
use crate::json::Stamp;
use crate::models::*;
use crate::stats::{CopsProfileDelta, CopsSeasonStats};

pub type Handler<T> = Box<dyn Fn(&T) + Send + Sync>;

pub trait BackgroundCleanupService: Send + Sync {
    /// Working-set bytes per running process name.
    fn estimate_impact(&self, process_names: &[String]) -> Result<BTreeMap<String, u64>>;
    /// Closes exactly the listed applications; returns the names closed.
    fn close(&self, process_names: &[String], cancel: &Cancel) -> Result<Vec<String>>;
}

pub trait BackgroundDemoter: Send + Sync {
    fn demote(&self, process_names: &[String], already_demoted: &HashSet<i32>) -> Result<Vec<ProcessStateSnapshot>>;
    fn is_still_running(&self, demoted: &ProcessStateSnapshot) -> bool;
}

/// When a check runs, as flags: on demand always, plus at start and/or before a launch.
pub mod check_scope {
    pub const ON_DEMAND: u8 = 0;
    pub const STARTUP: u8 = 1;
    pub const PREFLIGHT: u8 = 2;
}

pub trait DiagnosticCheck: Send + Sync {
    fn name(&self) -> &str;
    fn order(&self) -> i32;
    fn scope(&self) -> u8 {
        check_scope::ON_DEMAND
    }
    fn run(&self, cancel: &Cancel) -> Result<DiagnosticResult>;
}

pub trait DisplayService: Send + Sync {
    fn displays(&self) -> Result<Vec<DisplayInfo>>;
    fn supported_modes(&self, device_name: &str) -> Result<Vec<DisplayMode>>;
    /// Tested first (CDS_TEST), then applied for the session only, never to the registry.
    fn apply_mode(&self, device_name: &str, mode: DisplayMode) -> Result<()>;
    fn saved_mode(&self, device_name: &str) -> Result<Option<DisplayMode>>;
    fn make_primary(&self, device_name: &str) -> Result<()>;
    fn attach_to_desktop(&self, adapter_name_contains: &str) -> Result<bool>;
    fn capture_topology(&self) -> Result<String>;
    fn restore_topology(&self, topology: &str) -> Result<()>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriverState {
    Installed,
    NotInstalledPackageAvailable,
    NotInstalledNoPackage,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DriverPackageInfo {
    pub inf_path: String,
    pub hardware_id: String,
    pub provider: String,
    pub display_name: String,
    pub has_catalog: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverInstallResult {
    pub success: bool,
    pub error: Option<UserFriendlyError>,
    pub restart_required: bool,
}

impl DriverInstallResult {
    pub fn ok(restart_required: bool) -> Self {
        Self { success: true, error: None, restart_required }
    }

    pub fn fail(error: UserFriendlyError) -> Self {
        Self { success: false, error: Some(error), restart_required: false }
    }
}

pub trait DriverInstaller: Send + Sync {
    fn find_bundled_package(&self) -> Option<DriverPackageInfo>;
    fn state(&self) -> Result<DriverState>;
    fn install(&self, cancel: &Cancel) -> Result<DriverInstallResult>;
    fn uninstall(&self, cancel: &Cancel) -> Result<DriverInstallResult>;
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ElevationStartFailure {
    #[default]
    None,
    Declined,
    HelperMissing,
    Timeout,
}

/// The elevated helper, started on first need.
pub trait ElevationBroker: Send + Sync {
    fn is_connected(&self) -> bool;
    fn last_start_failure(&self) -> ElevationStartFailure {
        ElevationStartFailure::None
    }
    fn current_process_is_elevated(&self) -> bool;
    fn ensure_started(&self, cancel: &Cancel) -> Result<bool>;
    fn send(&self, request: IpcRequest, cancel: &Cancel) -> Result<IpcResponse>;
    fn add_event_handler(&self, handler: Handler<IpcEvent>);
}

pub trait GameDetector: Send + Sync {
    fn detect_platform(&self) -> Result<Option<GooglePlayGamesInstallation>>;
    fn detect_installed_games(&self) -> Result<Vec<InstalledGame>>;
    fn detect_target_game(&self) -> Result<Option<InstalledGame>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningProcess {
    pub process_id: i32,
    pub started_at: Option<Stamp>,
}

/// One thread's own CPU sets, with its creation time (a FILETIME), which tells it from a later
/// thread given its id. In recovery/boost-placement.json.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadCpuSets {
    pub thread_id: i32,
    pub created_at: i64,
    pub cpu_set_ids: Vec<u32>,
}

/// recovery/boost-coreparking.json.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoreParkingSnapshot {
    pub scheme: Guid,
    pub ac_min_cores_percent: u32,
    pub dc_min_cores_percent: u32,
}

/// What raising the power floor changed; a value already where the floor wants it is none.
/// recovery/boost-power-floor.json.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PowerFloorSnapshot {
    pub scheme: Guid,
    pub ac_min_processor_percent: Option<u32>,
    pub ac_usb_suspend: Option<u32>,
    pub dc_usb_suspend: Option<u32>,
}

impl PowerFloorSnapshot {
    pub const FULL_SPEED: u32 = 100;
    pub const SUSPEND_OFF: u32 = 0;

    /// None when nothing needed changing.
    pub fn of(scheme: Guid, ac_min_processor_percent: u32, ac_usb_suspend: u32, dc_usb_suspend: u32) -> Option<Self> {
        let s = Self {
            scheme,
            ac_min_processor_percent: (ac_min_processor_percent < Self::FULL_SPEED).then_some(ac_min_processor_percent),
            ac_usb_suspend: (ac_usb_suspend != Self::SUSPEND_OFF).then_some(ac_usb_suspend),
            dc_usb_suspend: (dc_usb_suspend != Self::SUSPEND_OFF).then_some(dc_usb_suspend),
        };
        (s.ac_min_processor_percent.is_some() || s.ac_usb_suspend.is_some() || s.dc_usb_suspend.is_some()).then_some(s)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuPriorityResult {
    Done,
    Refused,
    Unavailable,
}

/// The Windows calls behind Boost's features.
pub trait GameExtras: Send + Sync {
    fn keep_cores_unparked(&self) -> Option<CoreParkingSnapshot>;
    fn restore_core_parking(&self, snapshot: &CoreParkingSnapshot);
    fn raise_power_floor(&self) -> Option<PowerFloorSnapshot>;
    fn restore_power_floor(&self, snapshot: &PowerFloorSnapshot);
    fn process_path(&self, process_id: i32) -> Option<String>;
    fn gpu_preference(&self, executable_path: &str) -> Option<String>;
    fn set_gpu_preference(&self, executable_path: &str, preference: Option<&str>);
    fn read_processors(&self) -> Vec<LogicalCpu>;
    fn place_process(&self, process_id: i32, cpu_set_ids: Option<&[u32]>) -> bool;
    fn read_placement(&self, process_id: i32) -> Option<Vec<u32>>;
    fn read_thread_placement(&self, process_id: i32) -> Vec<ThreadCpuSets>;
    fn place_thread(&self, process_id: i32, thread: &ThreadCpuSets, cpu_set_ids: &[u32]) -> bool;
    fn count_pinned_threads(&self, process_id: i32, logical_processors: &[i32]) -> i32;
    fn find_processes(&self, names: &[String]) -> Vec<RunningProcess>;
    fn start_time_of(&self, process_id: i32) -> Option<Stamp>;
    /// The result and, when Done, the priority class.
    fn read_gpu_priority(&self, process_id: i32) -> (GpuPriorityResult, i32);
    fn set_gpu_priority(&self, process_id: i32, priority_class: i32) -> GpuPriorityResult;
}

pub trait GameLauncher: Send + Sync {
    fn name(&self) -> &str;
    fn order(&self) -> i32;
    fn can_launch(&self, game: &InstalledGame) -> Result<bool>;
    fn launch(&self, game: &InstalledGame) -> Result<bool>;
}

pub trait HostTuningProbe: Send + Sync {
    fn read_memory_integrity(&self) -> Result<MemoryIntegrityReading>;
    fn read_hypervisor_scheduler(&self) -> Result<Option<HypervisorSchedulerReading>>;
    fn read_gpu_interrupts(&self) -> Result<Vec<GpuInterruptReading>>;
}

/// What a launch can lean on when a step goes wrong (ILaunchSupport). Optional: a launch without it
/// behaves as it always did, and nothing here may ever make a launch fail that would otherwise
/// have worked.
pub trait LaunchSupport: Send + Sync {
    /// Runs before anything on the system is changed: the quick checks, so that a problem this
    /// session is about to run into is on the issue list first. Bounded; a slow check is left
    /// behind rather than waited for. `Error::Cancelled` only when `cancel` was set.
    fn preflight(&self, cancel: &Cancel) -> Result<()>;
    /// Tries the one repair that can make a failed step worth running again, for the error code
    /// the step failed with. True when a repair ran and the step should be given its second try.
    fn try_repair(&self, code: &str, cancel: &Cancel) -> Result<bool>;
}

/// The system drive and its free space, for the Disk Space check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveSpace {
    /// The drive's root as `DriveInfo.Name` gives it ("C:\").
    pub name: String,
    /// Bytes free for this user (`AvailableFreeSpace`).
    pub available_bytes: u64,
}

/// Optima's own process as Task Manager would show it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessUsage {
    /// CPU time used so far, in all threads.
    pub total_processor_time: Duration,
    pub working_set_bytes: u64,
    pub threads: u32,
}

/// What the Disk Space and Optima Overhead checks read from Windows.
pub trait ResourceProbe: Send + Sync {
    /// The drive Windows is installed on.
    fn system_drive(&self) -> Result<DriveSpace>;
    fn own_process(&self) -> Result<ProcessUsage>;
    /// The working set of each running Optima.Watchdog process.
    fn helper_working_sets(&self) -> Vec<u64>;
}

pub trait RemoteEndpointSource: Send + Sync {
    fn remote_endpoints(&self, process_ids: &[i32]) -> Result<Vec<IpAddr>>;
}

pub trait NetworkQualityMonitor: Send + Sync {
    fn latest(&self) -> Option<NetworkQualitySample>;
    fn add_sample_handler(&self, handler: Handler<NetworkQualitySample>);
    fn start(&self, process_ids: &[i32]) -> Result<()>;
    fn stop(&self) -> Option<NetworkQualityStats>;
}

pub trait PerformanceMonitor: Send + Sync {
    fn latest(&self) -> Option<HardwareMetrics>;
    fn add_metrics_handler(&self, handler: Handler<HardwareMetrics>);
    fn set_game_process_ids(&self, process_ids: &[i32]);
    fn start(&self) -> Result<()>;
    fn stop(&self);
}

/// Frame timing for a session (ETW through the helper, or the mock).
pub trait PerformanceMetricsProvider: Send + Sync {
    fn name(&self) -> &str;
    fn is_available(&self) -> Result<bool>;
    fn start(&self, process_ids: &[i32]) -> Result<()>;
    fn stop(&self);
    fn session_stats(&self) -> SessionStats;
    fn fps_samples(&self) -> Vec<f64>;
}

pub trait PlatformControl: Send + Sync {
    fn count_running(&self) -> Result<i32>;
    fn start(&self) -> Result<bool>;
    fn stop(&self) -> Result<i32>;
}

pub trait PowerProfileService: Send + Sync {
    fn active_scheme(&self) -> Result<Guid>;
    fn scheme_name(&self, scheme: Guid) -> Result<String>;
    fn list_schemes(&self) -> Result<Vec<PowerScheme>>;
    /// Activates the plan the kind means here; returns the plan that was active before.
    fn apply(&self, kind: PowerPlanKind) -> Result<Guid>;
    fn restore(&self, previous_scheme: Guid) -> Result<()>;
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TrackedProcessKind {
    #[default]
    Other,
    Platform,
    Emulator,
    GameWindow,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedProcess {
    pub process_id: i32,
    pub name: String,
    pub main_window_title: String,
    pub kind: TrackedProcessKind,
    pub started_at: Option<Stamp>,
}

pub trait ProcessMonitor: Send + Sync {
    fn tracked_processes(&self) -> Result<Vec<TrackedProcess>>;
    fn game_state(&self) -> Result<GameRuntimeState>;
    fn wait_for_game_start(&self, timeout: Duration, cancel: &Cancel) -> Result<Option<i32>>;
    fn wait_for_game_exit(&self, cancel: &Cancel) -> Result<()>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameKillResult {
    pub killed: bool,
    pub message: String,
}

pub trait GameTerminator: Send + Sync {
    fn kill_game(&self) -> Result<GameKillResult>;
}

pub trait ProcessOptimizer: Send + Sync {
    fn apply(&self, process_id: i32, profile: &PerformanceProfile) -> Result<Option<ProcessStateSnapshot>>;
    /// Puts back what something else changed since; true when it had to.
    fn reassert(&self, baseline: &ProcessStateSnapshot, profile: &PerformanceProfile) -> Result<bool>;
    fn restore(&self, snapshot: &ProcessStateSnapshot) -> Result<()>;
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestoreReport {
    pub failed: Vec<String>,
}

impl RestoreReport {
    pub fn all_restored(&self) -> bool {
        self.failed.is_empty()
    }
}

pub trait RecoveryService: Send + Sync {
    fn save_pending(&self, snapshot: &SystemStateSnapshot) -> Result<()>;
    fn update_pending(&self, snapshot: &SystemStateSnapshot) -> Result<()>;
    fn pending(&self) -> Result<Option<SystemStateSnapshot>>;
    fn restore(&self, snapshot: &SystemStateSnapshot) -> Result<RestoreReport>;
    fn clear_pending(&self) -> Result<()>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionEndBoundary {
    pub has_next_session: bool,
    pub baseline: Option<CopsSeasonStats>,
}

pub trait SessionStore: Send + Sync {
    fn initialize(&self) -> Result<()>;
    fn save_session(&self, record: &SessionRecord) -> Result<i64>;
    fn sessions(&self, limit: usize) -> Result<Vec<SessionRecord>>;
    /// The list without the per-second samples, where the store can leave them out.
    fn session_summaries(&self, limit: usize) -> Result<Vec<SessionRecord>> {
        self.sessions(limit)
    }
    fn sessions_by_profile(&self, profile_name: &str) -> Result<Vec<SessionRecord>>;
    fn sessions_by_ids(&self, ids: &[i64]) -> Result<Vec<SessionRecord>>;
    fn attach_stats(&self, delta: Option<&CopsProfileDelta>, baseline: Option<&CopsSeasonStats>, window_start: &Stamp) -> Result<Option<i64>>;
    fn update_stats_delta(&self, session_id: i64, delta: &CopsProfileDelta) -> Result<bool>;
    fn session_end_boundary(&self, session_id: i64) -> Result<SessionEndBoundary>;
    fn save_match(&self, record: &MatchRecord) -> Result<i64>;
    fn update_match(&self, record: &MatchRecord) -> Result<()>;
    fn delete_match(&self, match_id: i64) -> Result<()>;
    fn matches(&self, limit: usize) -> Result<Vec<MatchRecord>>;
}

pub trait SystemInfoService: Send + Sync {
    fn inventory(&self) -> Result<SystemInventory>;
    fn virtualization_state(&self) -> Result<VirtualizationState>;
    fn invalidate_cache(&self) {}
}

pub trait TimerResolution: Send + Sync {
    fn windows_build(&self) -> i32;
    fn global_requests_enabled(&self) -> bool;
    fn current_ms(&self) -> f64;
    /// Holds a resolution (100 ns units); the one granted in ms, or none when refused.
    fn hold(&self, hundred_nanoseconds: u32) -> Option<f64>;
    fn release(&self);
    fn honor_requests_of(&self, process_id: i32);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TweakState {
    pub definition: TweakDefinition,
    pub status: TweakStatus,
}

pub trait TweakService: Send + Sync {
    fn states(&self) -> Result<Vec<TweakState>>;
    fn set_enabled(&self, tweak_id: &str, enable: bool) -> Result<TweakState>;
    fn captured_ids(&self) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
}

pub trait VirtualDisplayMaintenance: Send + Sync {
    fn reload_driver(&self) -> Result<()>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverCapabilities {
    pub supports_custom_modes: bool,
    pub supports_refresh_rate_change: bool,
    pub supports_gpu_pinning: bool,
    pub supports_enable_disable: bool,
    pub requires_elevation: bool,
    pub max_displays: i32,
}

impl Default for DriverCapabilities {
    fn default() -> Self {
        Self {
            supports_custom_modes: false,
            supports_refresh_rate_change: false,
            supports_gpu_pinning: false,
            supports_enable_disable: false,
            requires_elevation: false,
            max_displays: 1,
        }
    }
}

pub trait VirtualDisplayProvider: Send + Sync {
    fn name(&self) -> &str;
    fn is_available(&self) -> Result<bool>;
    fn capabilities(&self) -> Result<DriverCapabilities>;
    fn initialize(&self) -> Result<()>;
    fn create_display(&self) -> Result<()>;
    fn enable_display(&self, cancel: &Cancel) -> Result<()>;
    fn disable_display(&self) -> Result<()>;
    fn set_resolution(&self, width: i32, height: i32) -> Result<()>;
    fn set_refresh_rate(&self, refresh_rate: i32) -> Result<()>;
    fn set_mode(&self, mode: DisplayMode, cancel: &Cancel) -> Result<()>;
    fn supported_modes(&self) -> Result<Vec<DisplayMode>>;
    fn current_mode(&self) -> Result<Option<DisplayMode>>;
    fn is_display_active(&self) -> Result<bool>;
    fn display_info(&self) -> Result<Option<DisplayInfo>>;
    fn restore_original_state(&self) -> Result<()>;
    fn device_was_enabled_initially(&self) -> bool {
        false
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiInterfaceHold {
    pub name: String,
    pub streaming_mode: bool,
    pub scan_paused: bool,
}

pub trait WifiScanPause: Send + Sync {
    fn hold(&self) -> Option<Vec<WifiInterfaceHold>>;
    fn release(&self);
}

pub trait RegistryProbe: Send + Sync {
    fn value(&self, key_path: &str, value_name: &str) -> Option<String>;
    fn sub_key_names(&self, key_path: &str) -> Vec<String>;
}

pub trait FileSystemProbe: Send + Sync {
    fn file_exists(&self, path: &str) -> bool;
    fn directory_exists(&self, path: &str) -> bool;
    fn enumerate_files(&self, directory: &str, pattern: &str) -> Vec<String>;
    fn read_all_text(&self, path: &str) -> Option<String>;
}

pub trait ProcessProbe: Send + Sync {
    fn processes(&self) -> Vec<(i32, String)>;
}

pub trait ShortcutResolver: Send + Sync {
    fn extract_uri(&self, shortcut_path: &str) -> Option<String>;
    fn display_name(&self, shortcut_path: &str) -> Option<String>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_power_floor_already_at_the_floor_is_nothing_to_restore() {
        let g = Guid(1);
        assert_eq!(PowerFloorSnapshot::of(g, 100, 0, 0), None);
        let s = PowerFloorSnapshot::of(g, 5, 0, 2).unwrap();
        assert_eq!((s.ac_min_processor_percent, s.ac_usb_suspend, s.dc_usb_suspend), (Some(5), None, Some(2)));
    }
}
