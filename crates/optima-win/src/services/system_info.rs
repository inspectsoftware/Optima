//! WindowsSystemInfoService: hardware and Windows inventory through WMI, plus the displays.

use std::sync::{Arc, Mutex};

use optima_core::abstractions::{DisplayService, SystemInfoService};
use optima_core::error::Result;
use optima_core::models::{GpuInfo, GpuVendor, SystemInventory, VirtualizationState};
use optima_core::text;
use serde::Deserialize;
use tracing::{debug, error, warn};
use wmi::{WMIConnection, WMIResult};

use crate::native::{process, version_string};

const OPTIONAL_FEATURES: [&str; 3] = ["Microsoft-Hyper-V", "VirtualMachinePlatform", "HypervisorPlatform"];

pub struct WindowsSystemInfoService {
    display: Arc<dyn DisplayService>,
    /// The WMI-heavy part (processor, graphics cards, Windows) cannot change while the app runs: it
    /// is built once, and callers that arrive while it is being built wait for that one build.
    inventory: Mutex<Option<SystemInventory>>,
    virtualization: Mutex<Option<VirtualizationState>>,
}

impl WindowsSystemInfoService {
    pub fn new(display: Arc<dyn DisplayService>) -> Self {
        Self { display, inventory: Mutex::new(None), virtualization: Mutex::new(None) }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Processor {
    name: Option<String>,
    number_of_cores: Option<i64>,
    number_of_logical_processors: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct VideoController {
    name: Option<String>,
    driver_version: Option<String>,
    #[serde(rename = "AdapterRAM")]
    adapter_ram: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct OperatingSystem {
    caption: Option<String>,
    build_number: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ProcessorVirtualization {
    virtualization_firmware_enabled: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ComputerSystem {
    hypervisor_present: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct OptionalFeature {
    name: Option<String>,
    install_state: Option<i64>,
}

pub fn classify_vendor(name: &str) -> GpuVendor {
    let has = |s| text::contains_ignore_case(name, s);
    if has("NVIDIA") || has("GeForce") {
        GpuVendor::Nvidia
    } else if has("AMD") || has("Radeon") {
        GpuVendor::Amd
    } else if has("Intel") {
        GpuVendor::Intel
    } else {
        GpuVendor::Unknown
    }
}

fn build_inventory() -> Result<SystemInventory> {
    let mut inventory = SystemInventory { windows_version: version_string(), ..Default::default() };
    let queried = (|| -> WMIResult<()> {
        let wmi = WMIConnection::new()?;
        for cpu in wmi.raw_query::<Processor>("SELECT Name, NumberOfCores, NumberOfLogicalProcessors FROM Win32_Processor")? {
            inventory.cpu_name = cpu.name.unwrap_or_default().trim().to_string();
            inventory.cpu_cores += cpu.number_of_cores.unwrap_or(0) as i32;
            inventory.cpu_threads += cpu.number_of_logical_processors.unwrap_or(0) as i32;
        }
        for gpu in wmi.raw_query::<VideoController>("SELECT Name, DriverVersion, AdapterRAM FROM Win32_VideoController")? {
            let name = gpu.name.unwrap_or_else(|| "Unknown GPU".into());
            inventory.gpus.push(GpuInfo {
                vendor: classify_vendor(&name),
                name,
                driver_version: gpu.driver_version.unwrap_or_default(),
                vram_bytes: gpu.adapter_ram.unwrap_or(0).max(0) as u64,
            });
        }
        inventory.total_ram_bytes = process::memory_status().map(|(total, _)| total).unwrap_or_default();
        for os in wmi.raw_query::<OperatingSystem>("SELECT Caption, Version, BuildNumber FROM Win32_OperatingSystem")? {
            if let Some(caption) = os.caption {
                inventory.windows_version = format!("{} (build {})", caption.trim(), os.build_number.unwrap_or_default());
            }
        }
        Ok(())
    })();
    if let Err(e) = queried {
        error!(error = %e, "WMI inventory query failed, returning partial inventory");
    }
    Ok(inventory)
}

fn query_virtualization() -> VirtualizationState {
    let (mut firmware, mut hypervisor_present) = (None, None);
    let queried = (|| -> WMIResult<()> {
        let wmi = WMIConnection::new()?;
        for cpu in wmi.raw_query::<ProcessorVirtualization>("SELECT VirtualizationFirmwareEnabled FROM Win32_Processor")? {
            firmware = cpu.virtualization_firmware_enabled;
        }
        for cs in wmi.raw_query::<ComputerSystem>("SELECT HypervisorPresent FROM Win32_ComputerSystem")? {
            hypervisor_present = cs.hypervisor_present;
        }
        Ok(())
    })();
    if let Err(e) = queried {
        warn!(error = %e, "WMI virtualization query failed");
    }
    // A running hypervisor hides the firmware switch, and needs it on.
    if hypervisor_present == Some(true) {
        firmware = Some(true);
    }
    let features = query_optional_features();
    VirtualizationState {
        firmware_virtualization_enabled: firmware,
        hypervisor_present,
        hyper_v_feature_enabled: features[0],
        virtual_machine_platform_enabled: features[1],
        windows_hypervisor_platform_enabled: features[2],
        hypervisor_launch_type: String::new(),
    }
}

/// One Win32_OptionalFeature sweep for every feature in `OPTIONAL_FEATURES`: a cold WMI round
/// trip costs hundreds of milliseconds each.
fn query_optional_features() -> [Option<bool>; 3] {
    let mut states = [None; 3];
    let filter = OPTIONAL_FEATURES.map(|f| format!("Name = '{f}'")).join(" OR ");
    let query = format!("SELECT Name, InstallState FROM Win32_OptionalFeature WHERE {filter}");
    match WMIConnection::new().and_then(|wmi| wmi.raw_query::<OptionalFeature>(&query)) {
        Ok(rows) => {
            for row in rows {
                if let Some(i) = row.name.and_then(|n| OPTIONAL_FEATURES.iter().position(|f| text::eq_ignore_case(f, &n))) {
                    states[i] = Some(row.install_state == Some(1));
                }
            }
            // The sweep succeeded, so a missing row means the feature does not exist here.
            states.map(|s| Some(s.unwrap_or(false)))
        }
        Err(e) => {
            debug!(error = %e, "Optional feature query failed; leaving the features unknown");
            states
        }
    }
}

impl SystemInfoService for WindowsSystemInfoService {
    fn inventory(&self) -> Result<SystemInventory> {
        // Three independent probes: a cold inventory costs the sum of them if run in sequence.
        // Displays and virtualization can change (a monitor plugged in, a feature enabled), so
        // those are asked for every time.
        let (inventory, displays, virtualization) = std::thread::scope(|s| {
            let displays = s.spawn(|| self.display.displays());
            let virtualization = s.spawn(|| self.virtualization_state());
            let inventory = (|| {
                let mut cached = self.inventory.lock().unwrap_or_else(|e| e.into_inner());
                if cached.is_none() {
                    *cached = Some(build_inventory()?);
                }
                Ok::<_, optima_core::Error>(cached.clone().unwrap_or_default())
            })();
            (inventory, displays.join().expect("display probe"), virtualization.join().expect("virtualization probe"))
        });
        Ok(SystemInventory { displays: displays?, virtualization: virtualization?, ..inventory? })
    }

    fn virtualization_state(&self) -> Result<VirtualizationState> {
        let mut cached = self.virtualization.lock().unwrap_or_else(|e| e.into_inner());
        Ok(cached.get_or_insert_with(query_virtualization).clone())
    }

    /// Drops the remembered virtualization probe; the next reader asks Windows again.
    fn invalidate_cache(&self) {
        *self.virtualization.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::WindowsDisplayService;

    #[test]
    fn graphics_vendors_are_told_by_name() {
        assert_eq!(classify_vendor("NVIDIA GeForce RTX 4070"), GpuVendor::Nvidia);
        assert_eq!(classify_vendor("AMD Radeon RX 7800 XT"), GpuVendor::Amd);
        assert_eq!(classify_vendor("Intel(R) UHD Graphics 770"), GpuVendor::Intel);
        assert_eq!(classify_vendor("Virtual Display Driver"), GpuVendor::Unknown);
    }

    #[test]
    fn the_real_inventory_describes_this_pc() {
        // Read-only: WMI and the display list.
        let service = WindowsSystemInfoService::new(Arc::new(WindowsDisplayService::new()));
        let inventory = service.inventory().unwrap();
        assert!(!inventory.cpu_name.is_empty());
        assert!(inventory.cpu_threads >= inventory.cpu_cores && inventory.cpu_cores > 0);
        assert!(inventory.total_ram_bytes > 0);
        assert!(inventory.windows_version.contains("(build "), "{}", inventory.windows_version);
        assert!(!inventory.displays.is_empty());
        assert!(inventory.virtualization.hyper_v_feature_enabled.is_some());
        service.invalidate_cache();
        assert_eq!(service.virtualization_state().unwrap(), inventory.virtualization);
    }
}
