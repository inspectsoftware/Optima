//! Device nodes by name or hardware id (PnpDeviceLocator.cs), with Device Manager's problem code:
//! what the elevated helper is told to enable, disable or restart. Read through CfgMgr32 rather
//! than WMI's Win32_PnPEntity: the same present devices, names, hardware ids and codes.

use tracing::{error, info};
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::core::{HSTRING, PCWSTR};

use optima_core::text;

/// The hardware id the virtual display's root node is created with.
pub const VDD_HARDWARE_ID: &str = r"Root\MttVDD";

/// Device Manager's "disabled" code: the only problem that is a choice rather than a fault.
pub const PROBLEM_DISABLED: i32 = optima_core::detection::vdd_root_nodes::PROBLEM_DISABLED;

/// One device node. `problem_code` is Device Manager's code (0 = working); `enabled` only means
/// "not switched off": a node can be enabled and still broken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PnpDevice {
    pub instance_id: String,
    pub name: String,
    pub enabled: bool,
    pub problem_code: i32,
}

impl PnpDevice {
    pub fn new(instance_id: &str, name: &str, enabled: bool, problem_code: i32) -> Self {
        Self { instance_id: instance_id.into(), name: name.into(), enabled, problem_code }
    }

    pub fn healthy(&self) -> bool {
        self.problem_code == 0
    }
}

/// The name contains the marker, or one of the hardware ids is `VDD_HARDWARE_ID` (any case).
pub fn matches(name: &str, hardware_ids: &[String], name_contains: &str) -> bool {
    (!name_contains.is_empty() && text::contains_ignore_case(name, name_contains))
        || hardware_ids.iter().any(|h| text::eq_ignore_case(h, VDD_HARDWARE_ID))
}

/// Working nodes, then disabled ones (one switch from working), then broken ones; stable within each.
pub fn healthiest_first(mut devices: Vec<PnpDevice>) -> Vec<PnpDevice> {
    devices.sort_by_key(|d| match d.problem_code {
        0 => 0,
        PROBLEM_DISABLED => 1,
        _ => 2,
    });
    devices
}

#[derive(Debug, Default)]
pub struct PnpDeviceLocator;

impl PnpDeviceLocator {
    pub fn new() -> Self {
        Self
    }

    /// Every present display node whose name contains `name_contains` or whose hardware id is
    /// `VDD_HARDWARE_ID`. The hardware id matters because a node without a bound driver (code 28)
    /// has no friendly name, and would otherwise be invisible while it still blocks a reinstall.
    /// Healthiest first, so a caller taking the first gets the best node. Empty when the device
    /// list cannot be read (logged).
    pub fn find_display_devices(&self, name_contains: &str) -> Vec<PnpDevice> {
        let ids = match present_instance_ids() {
            Ok(ids) => ids,
            Err(code) => {
                error!(name = name_contains, configret = code, "PnP device query failed");
                return Vec::new();
            }
        };
        let mut devices = Vec::new();
        for id in ids {
            let mut node = 0u32;
            // SAFETY: an out pointer to a local and a NUL-terminated id.
            if unsafe { CM_Locate_DevNodeW(&mut node, &HSTRING::from(id.as_str()), CM_LOCATE_DEVNODE_NORMAL) } != CR_SUCCESS {
                continue;
            }
            // Root-enumerated nodes are included whatever their class: a failed install can leave one classless.
            let class = property(node, CM_DRP_CLASS).unwrap_or_default();
            if !text::eq_ignore_case(&class, "Display") && !id.to_ascii_uppercase().starts_with(r"ROOT\") {
                continue;
            }
            let name = property(node, CM_DRP_FRIENDLYNAME).or_else(|| property(node, CM_DRP_DEVICEDESC)).unwrap_or_default();
            let hardware_ids = property_list(node, CM_DRP_HARDWAREID);
            if !matches(&name, &hardware_ids, name_contains) {
                continue;
            }
            let code = problem_code(node);
            info!("Virtual display node {id} '{name}': problem code {code}");
            devices.push(PnpDevice::new(&id, &name, code != PROBLEM_DISABLED, code));
        }
        healthiest_first(devices)
    }
}

/// Win32_PnPEntity's ConfigManagerErrorCode: the problem number when the node has one.
fn problem_code(node: u32) -> i32 {
    let (mut status, mut problem) = (CM_DEVNODE_STATUS_FLAGS(0), CM_PROB(0));
    // SAFETY: out pointers to locals.
    if unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, node, 0) } != CR_SUCCESS {
        return 0;
    }
    if status.0 & DN_HAS_PROBLEM.0 != 0 { problem.0 as i32 } else { 0 }
}

fn present_instance_ids() -> Result<Vec<String>, u32> {
    loop {
        let mut len = 0u32;
        // SAFETY: an out pointer to a local; no filter.
        let cr = unsafe { CM_Get_Device_ID_List_SizeW(&mut len, PCWSTR::null(), CM_GETIDLIST_FILTER_PRESENT) };
        if cr != CR_SUCCESS {
            return Err(cr.0);
        }
        let mut buffer = vec![0u16; len as usize];
        // SAFETY: the buffer is the size the call above asked for.
        match unsafe { CM_Get_Device_ID_ListW(PCWSTR::null(), &mut buffer, CM_GETIDLIST_FILTER_PRESENT) } {
            CR_SUCCESS => return Ok(split_multi(&buffer)),
            // A device arrived between the two calls.
            CR_BUFFER_SMALL => continue,
            cr => return Err(cr.0),
        }
    }
}

fn split_multi(buffer: &[u16]) -> Vec<String> {
    buffer.split(|c| *c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
}

fn raw_property(node: u32, property: u32) -> Option<Vec<u16>> {
    let mut bytes = 0u32;
    // SAFETY: a size query (no buffer), then a buffer of the size it asked for.
    unsafe {
        let _ = CM_Get_DevNode_Registry_PropertyW(node, property, None, None, &mut bytes, 0);
        if bytes == 0 {
            return None;
        }
        let mut buffer = vec![0u16; (bytes as usize).div_ceil(2)];
        if CM_Get_DevNode_Registry_PropertyW(node, property, None, Some(buffer.as_mut_ptr().cast()), &mut bytes, 0) != CR_SUCCESS {
            return None;
        }
        Some(buffer)
    }
}

fn property(node: u32, property: u32) -> Option<String> {
    split_multi(&raw_property(node, property)?).into_iter().next()
}

fn property_list(node: u32, property: u32) -> Vec<String> {
    raw_property(node, property).map(|b| split_multi(&b)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_driverless_node_is_found_by_its_hardware_id_alone() {
        assert!(matches("", &[r"ROOT\MTTVDD".into()], "Virtual Display Driver"));
        assert!(matches("Virtual Display Driver by MTT", &[], "Virtual Display Driver"));
        assert!(!matches("NVIDIA GeForce", &[r"PCI\VEN_10DE".into()], "Virtual Display Driver"));
    }

    #[test]
    fn working_nodes_come_first_then_disabled_then_broken() {
        let sorted = healthiest_first(vec![
            PnpDevice::new("a", "x", true, 28),
            PnpDevice::new("b", "x", false, PROBLEM_DISABLED),
            PnpDevice::new("c", "x", true, 0),
            PnpDevice::new("d", "x", true, 43),
        ]);
        let ids: Vec<_> = sorted.iter().map(|d| d.instance_id.as_str()).collect();
        assert_eq!(ids, ["c", "b", "a", "d"]);
        assert!(sorted[0].healthy());
        assert!(!sorted[1].enabled);
        assert!(sorted[2].enabled && !sorted[2].healthy());
    }

    // Read-only: lists this PC's display nodes.
    #[test]
    fn this_pcs_display_adapters_are_listed() {
        let locator = PnpDeviceLocator::new();
        assert!(!present_instance_ids().unwrap().is_empty());
        // Every display adapter has a name; an empty marker matches by hardware id only.
        let all = locator.find_display_devices("a");
        assert!(all.iter().all(|d| !d.instance_id.is_empty()));
        assert!(locator.find_display_devices("").iter().all(|d| d.instance_id.to_ascii_uppercase().starts_with("ROOT\\")));
    }
}
