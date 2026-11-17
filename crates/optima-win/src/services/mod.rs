//! Optima.Platform.Windows.Services: each one implements its `optima_core::abstractions` trait.

pub mod background_cleanup;
pub mod background_demoter;
pub mod display;
pub mod endpoint_discovery;
pub mod game_extras;
pub mod game_terminator;
pub mod host_tuning_probe;
pub mod platform_control;
pub mod power_profile;
pub mod process_monitor;
pub mod process_optimizer;
pub mod system_info;
pub mod timer_resolution;
pub mod tweaks;
pub mod wifi_scan_pause;

pub use background_cleanup::WindowsBackgroundCleanupService;
pub use background_demoter::WindowsBackgroundDemoter;
pub use display::WindowsDisplayService;
pub use endpoint_discovery::WindowsEndpointDiscovery;
pub use game_extras::WindowsGameExtras;
pub use game_terminator::WindowsGameTerminator;
pub use host_tuning_probe::WindowsHostTuningProbe;
pub use platform_control::WindowsPlatformControl;
pub use power_profile::WindowsPowerProfileService;
pub use process_monitor::WindowsProcessMonitor;
pub use process_optimizer::WindowsProcessOptimizer;
pub use system_info::WindowsSystemInfoService;
pub use timer_resolution::WindowsTimerResolution;
pub use tweaks::WindowsTweakService;
pub use wifi_scan_pause::WindowsWifiScanPause;
