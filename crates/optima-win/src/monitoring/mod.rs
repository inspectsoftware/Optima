//! The Windows parts of Optima.Monitoring: the hardware feed (CPU, memory, GPU through NVML or the
//! GPU Engine counters), network quality, frame timing through the elevated helper, and the app's
//! side of the BOOST memory cleaner.

pub mod etw_client;
pub mod gpu_engines;
pub mod hardware;
pub mod mock_metrics;
pub mod network;
pub mod nvml;
pub mod standby_cleaner;

pub use etw_client::EtwMetricsProviderClient;
pub use gpu_engines::GpuEngineCounters;
pub use hardware::HardwareMonitor;
pub use mock_metrics::MockMetricsProvider;
pub use network::{NetworkQualityMonitor, TcpEndpointSource};
pub use nvml::NvmlGpuReader;
pub use standby_cleaner::{StandbyCleanerService, StandbyCleanerState, StandbyCleanerStatus};
