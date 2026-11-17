//! WindowsHostTuningProbe: reads Memory Integrity, the hypervisor scheduler and the graphics cards'
//! interrupt mode. Only reads: WMI queries, one event log query and registry keys opened
//! read-only. A source that fails is left unknown and the check says so, rather than guessing.

use optima_core::abstractions::HostTuningProbe;
use optima_core::error::Result;
use optima_core::json::Stamp;
use optima_core::models::{GpuInterruptReading, HypervisorSchedulerReading, MemoryIntegrityReading};
use serde::Deserialize;
use tracing::debug;
use windows::Win32::System::EventLog::{EVT_HANDLE, EvtClose, EvtNext, EvtQuery, EvtQueryChannelPath, EvtQueryReverseDirection, EvtRender, EvtRenderEventXml};
use windows::core::w;
use wmi::WMIConnection;

use crate::native::registry::{self, Key, LOCAL_MACHINE};

const HVCI_KEY: &str = r"SYSTEM\CurrentControlSet\Control\DeviceGuard\Scenarios\HypervisorEnforcedCodeIntegrity";
const MSI_SUB_KEY: &str = r"Device Parameters\Interrupt Management\MessageSignaledInterruptProperties";

#[derive(Default)]
pub struct WindowsHostTuningProbe;

impl WindowsHostTuningProbe {
    pub fn new() -> Self {
        Self
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct DeviceGuard {
    security_services_running: Option<Vec<i64>>,
}

#[derive(Deserialize)]
struct PnpEntity {
    #[serde(rename = "PNPDeviceID")]
    pnp_device_id: Option<String>,
    #[serde(rename = "Name")]
    name: Option<String>,
}

/// The newest "hypervisor scheduler type" event (Hyper-V-Hypervisor, id 2) as XML.
fn newest_scheduler_event() -> windows::core::Result<Option<String>> {
    struct Handle(EVT_HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            let _ = unsafe { EvtClose(self.0) };
        }
    }
    let query = w!("*[System[Provider[@Name='Microsoft-Windows-Hyper-V-Hypervisor'] and EventID=2]]");
    // Newest first, so the first record read is the one that counts.
    let results = Handle(unsafe { EvtQuery(None, w!("System"), query, EvtQueryChannelPath.0 | EvtQueryReverseDirection.0) }?);
    let mut events = [0isize; 1];
    let mut returned = 0;
    if unsafe { EvtNext(results.0, &mut events, 0, 0, &mut returned) }.is_err() || returned == 0 {
        return Ok(None);
    }
    let event = Handle(EVT_HANDLE(events[0]));
    let (mut used, mut count) = (0, 0);
    let _ = unsafe { EvtRender(None, event.0, EvtRenderEventXml.0, 0, None, &mut used, &mut count) };
    let mut buffer = vec![0u16; (used as usize).div_ceil(2)];
    unsafe { EvtRender(None, event.0, EvtRenderEventXml.0, used, Some(buffer.as_mut_ptr().cast()), &mut used, &mut count) }?;
    Ok(Some(crate::native::from_wide(&buffer)))
}

/// The scheduler type (the event's first value) and when it was logged, from the event's XML.
fn scheduler_reading(xml: &str) -> Option<HypervisorSchedulerReading> {
    let after = |text: &str, marker: &str| text.find(marker).map(|i| i + marker.len());
    let time_at = after(xml, "SystemTime=")?;
    let quote = xml[time_at..].chars().next()?;
    let time = xml[time_at + 1..].split(quote).next()?;
    let data = &xml[after(xml, "<EventData>").or_else(|| after(xml, "<UserData>"))?..];
    let value_start = after(data, "<Data").and_then(|i| data[i..].find('>').map(|j| i + j + 1))?;
    let value = data[value_start..].split('<').next()?.trim();
    let kind = match value.strip_prefix("0x").or_else(|| value.strip_prefix("0X")) {
        Some(hex) => i64::from_str_radix(hex, 16).ok()? as i32,
        None => value.parse::<i64>().ok()? as i32,
    };
    let ticks = Stamp(time.to_string()).unix_ticks()?;
    Some(HypervisorSchedulerReading { kind, logged_at: Stamp::from_unix_ticks(ticks) })
}

impl HostTuningProbe for WindowsHostTuningProbe {
    fn read_memory_integrity(&self) -> Result<MemoryIntegrityReading> {
        let running = WMIConnection::with_namespace_path(r"root\Microsoft\Windows\DeviceGuard")
            .and_then(|c| c.raw_query::<DeviceGuard>("SELECT SecurityServicesRunning FROM Win32_DeviceGuard"))
            .map(|rows| rows.into_iter().last().map(|g| g.security_services_running.unwrap_or_default().into_iter().map(|v| v as i32).collect()))
            .unwrap_or_else(|e| {
                debug!(error = %e, "Device Guard query failed; reading Memory Integrity from the registry only");
                None
            });
        let enabled = registry::value(LOCAL_MACHINE, HVCI_KEY, "Enabled").and_then(|v| v.as_dword());
        Ok(MemoryIntegrityReading { security_services_running: running, registry_enabled: enabled })
    }

    fn read_hypervisor_scheduler(&self) -> Result<Option<HypervisorSchedulerReading>> {
        match newest_scheduler_event() {
            Ok(xml) => Ok(xml.as_deref().and_then(scheduler_reading)),
            Err(e) => {
                // Access denied on the System log, or no such log: the type stays unknown.
                debug!(error = %e, "Could not read the hypervisor scheduler type from the System log");
                Ok(None)
            }
        }
    }

    fn read_gpu_interrupts(&self) -> Result<Vec<GpuInterruptReading>> {
        let rows = match WMIConnection::new().and_then(|c| c.raw_query::<PnpEntity>("SELECT PNPDeviceID, Name FROM Win32_PnPEntity WHERE PNPClass = 'Display'")) {
            Ok(rows) => rows,
            Err(e) => {
                debug!(error = %e, "Display adapter query failed");
                return Ok(Vec::new());
            }
        };
        let mut adapters = Vec::new();
        for entity in rows {
            let id = entity.pnp_device_id.unwrap_or_default();
            // Only a card on the PCI bus raises interrupts; a virtual display is a software device.
            if !id.get(..4).is_some_and(|p| p.eq_ignore_ascii_case(r"PCI\")) {
                continue;
            }
            let msi = match Key::try_open(LOCAL_MACHINE, &format!(r"SYSTEM\CurrentControlSet\Enum\{id}\{MSI_SUB_KEY}")) {
                Ok(key) => key.and_then(|k| k.value("MSISupported")).and_then(|v| v.as_dword()),
                Err(e) => {
                    // A driver that locks its own key down: left out rather than listed as
                    // line-based, which an unreadable key would otherwise look like.
                    debug!(adapter = id, error = %e, "Could not read the interrupt mode");
                    continue;
                }
            };
            adapters.push(GpuInterruptReading { name: entity.name.unwrap_or_else(|| id.clone()), instance_id: id, msi_supported: msi });
        }
        Ok(adapters)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_real_probe_reads_this_pc_without_failing() {
        // Read-only: WMI, one event log query and registry keys opened for reading.
        let probe = WindowsHostTuningProbe::new();
        probe.read_memory_integrity().unwrap();
        probe.read_hypervisor_scheduler().unwrap();
        let gpus = probe.read_gpu_interrupts().unwrap();
        assert!(gpus.iter().all(|g| g.instance_id.to_uppercase().starts_with(r"PCI\")));
    }

    #[test]
    fn the_scheduler_type_and_time_come_from_the_event_xml() {
        let xml = "<Event><System><Provider Name='Microsoft-Windows-Hyper-V-Hypervisor'/><EventID>2</EventID><TimeCreated SystemTime='2026-11-10T08:12:13.1234567Z'/></System><EventData><Data Name='SchedulerType'>0x4</Data></EventData></Event>";
        let reading = scheduler_reading(xml).unwrap();
        assert_eq!(reading.kind, 4);
        assert_eq!(reading.logged_at, Stamp("2026-11-10T08:12:13.1234567+00:00".into()));
        assert_eq!(scheduler_reading(&xml.replace("0x4", "3")).unwrap().kind, 3);
        assert_eq!(scheduler_reading(&xml.replace("0x4", "core")), None);
    }
}
