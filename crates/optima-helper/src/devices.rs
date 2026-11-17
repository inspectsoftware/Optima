//! Creates and removes root-enumerated device nodes through SetupAPI (DeviceInstaller.cs): the work
//! `devcon install` does, done in-process so no WDK tool has to be shipped.

use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::core::{BOOL, HSTRING, PCWSTR};

use optima_core::detection::vdd_root_nodes::Node;
use optima_core::text;

const ERROR_NO_MORE_ITEMS: u32 = 259;

/// The Win32 code behind a failed call (Marshal.GetLastWin32Error), as SetupAPI set it.
fn win32_code(e: &windows::core::Error) -> u32 {
    let h = e.code().0 as u32;
    if h & 0xFFFF_0000 == 0x8007_0000 { h & 0xFFFF } else { h }
}

/// Enables a device by instance id. The CONFIGRET, 0 on success.
pub fn enable_device(instance_id: &str) -> u32 {
    let mut node = 0u32;
    // SAFETY: an out pointer to a local and a NUL-terminated id.
    unsafe {
        let located = CM_Locate_DevNodeW(&mut node, &HSTRING::from(instance_id), CM_LOCATE_DEVNODE_NORMAL);
        if located != CR_SUCCESS { located.0 } else { CM_Enable_DevNode(node, 0).0 }
    }
}

/// Disables then enables a device once, which makes Windows start the driver again: what Device
/// Manager's disable/enable does for a node stuck after a failed start. The enable runs even when
/// the disable was refused, so a restart never leaves the device switched off. Both CONFIGRETs.
pub fn restart_device(instance_id: &str) -> (u32, u32) {
    let mut node = 0u32;
    // SAFETY: as above.
    unsafe {
        let located = CM_Locate_DevNodeW(&mut node, &HSTRING::from(instance_id), CM_LOCATE_DEVNODE_NORMAL);
        if located != CR_SUCCESS {
            return (located.0, located.0);
        }
        let disabled = CM_Disable_DevNode(node, CM_DISABLE_UI_NOT_OK);
        (disabled.0, CM_Enable_DevNode(node, 0).0)
    }
}

/// Every present root node carrying the hardware id, with its Device Manager problem code (0 when
/// working, -1 when Windows will not say, so an unreadable node is never taken for a working one)
/// and whether a driver is bound to it. Root nodes of any class: a node whose driver install failed
/// can be left without the Display class.
pub fn root_devices(hardware_id: &str) -> Vec<Node> {
    let mut nodes = Vec::new();
    // A list that would not open has no nodes.
    let _ = for_each_root_device(hardware_id, |set, data| {
        let mut buffer = [0u16; 400];
        let mut length = 0u32;
        // SAFETY: the set and data come from the enumeration; the buffer's length is passed.
        let instance_id = match unsafe { SetupDiGetDeviceInstanceIdW(set, data, Some(&mut buffer), Some(&mut length)) } {
            Ok(()) => String::from_utf16_lossy(&buffer[..(length as usize).saturating_sub(1).min(buffer.len())]),
            Err(_) => format!("devinst {}", data.DevInst),
        };
        let (mut status, mut number) = (CM_DEVNODE_STATUS_FLAGS(0), CM_PROB(0));
        // SAFETY: out pointers to locals.
        let problem = if unsafe { CM_Get_DevNode_Status(&mut status, &mut number, data.DevInst, 0) } != CR_SUCCESS {
            -1
        } else if status.0 & DN_HAS_PROBLEM.0 != 0 {
            number.0 as i32
        } else {
            0
        };
        // A bound driver has a driver key; a node Windows found no driver for has none.
        let mut driver_key_size = 0u32;
        // SAFETY: a size query, no buffer.
        let _ = unsafe { SetupDiGetDeviceRegistryPropertyW(set, data, SPDRP_DRIVER, None, None, Some(&mut driver_key_size)) };
        nodes.push(Node::new(&instance_id, problem, driver_key_size > 0));
    });
    nodes
}

/// A new Display-class root node with the hardware id, then the package bound to it. Ok(reboot
/// required), or the error to report.
pub fn create_root_device(hardware_id: &str, inf_path: &str) -> Result<bool, String> {
    // SAFETY: the set is destroyed below; every buffer outlives the call it is passed to.
    unsafe {
        let set = SetupDiCreateDeviceInfoList(Some(&GUID_DEVCLASS_DISPLAY), None)
            .map_err(|e| format!("SetupDiCreateDeviceInfoList failed ({}).", win32_code(&e)))?;
        let registered = (|| {
            let mut data = SP_DEVINFO_DATA { cbSize: size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
            SetupDiCreateDeviceInfoW(set, &HSTRING::from("Display"), &GUID_DEVCLASS_DISPLAY, PCWSTR::null(), None, DICD_GENERATE_ID, Some(&mut data))
                .map_err(|e| format!("SetupDiCreateDeviceInfo failed ({}).", win32_code(&e)))?;
            SetupDiSetDeviceRegistryPropertyW(set, &mut data, SPDRP_HARDWAREID, Some(&multi_sz(hardware_id)))
                .map_err(|e| format!("Setting the hardware id failed ({}).", win32_code(&e)))?;
            SetupDiCallClassInstaller(DIF_REGISTERDEVICE, set, Some(&data))
                .map_err(|e| format!("Registering the device failed ({}).", win32_code(&e)))
        })();
        let _ = SetupDiDestroyDeviceInfoList(set);
        registered?;

        let mut reboot = BOOL(0);
        UpdateDriverForPlugAndPlayDevicesW(None, &HSTRING::from(hardware_id), &HSTRING::from(inf_path), INSTALLFLAG_FORCE, Some(&mut reboot)).map_err(|e| {
            format!(
                "Binding the driver to the device failed (0x{:08X}). The package is most likely unsigned, signed by a publisher this machine does not trust, or not applicable to this version of Windows.",
                win32_code(&e)
            )
        })?;
        Ok(reboot.as_bool())
    }
}

/// Removes every present root node carrying the hardware id: Ok(nodes removed), or an error when the
/// device list could not be opened. A vetoed or reboot-deferred removal leaves its node and is not
/// counted.
pub fn remove_root_devices(hardware_id: &str) -> Result<i32, String> {
    let mut removed = 0;
    let opened = for_each_root_device(hardware_id, |set, data| {
        // SAFETY: the set and data come from the enumeration.
        if unsafe { SetupDiCallClassInstaller(DIF_REMOVE, set, Some(data)) }.is_ok() {
            removed += 1;
        }
    });
    opened.map(|()| removed).map_err(|code| format!("SetupDiGetClassDevs failed ({code})."))
}

/// Runs `action` on every present root node carrying the hardware id, whatever its class. The Win32
/// code when the device list could not be opened.
fn for_each_root_device(hardware_id: &str, mut action: impl FnMut(HDEVINFO, &SP_DEVINFO_DATA)) -> Result<(), u32> {
    // SAFETY: the set is destroyed below; `data` is sized for the API.
    unsafe {
        let set = SetupDiGetClassDevsW(None, &HSTRING::from("ROOT"), None, DIGCF_PRESENT | DIGCF_ALLCLASSES).map_err(|e| win32_code(&e))?;
        for index in 0.. {
            let mut data = SP_DEVINFO_DATA { cbSize: size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
            if let Err(e) = SetupDiEnumDeviceInfo(set, index, &mut data) {
                if win32_code(&e) == ERROR_NO_MORE_ITEMS {
                    break;
                }
                continue;
            }
            if matches_hardware_id(set, &data, hardware_id) {
                action(set, &data);
            }
        }
        let _ = SetupDiDestroyDeviceInfoList(set);
    }
    Ok(())
}

fn matches_hardware_id(set: HDEVINFO, data: &SP_DEVINFO_DATA, hardware_id: &str) -> bool {
    let mut required = 0u32;
    // SAFETY: a size query, then a buffer of the size it asked for.
    unsafe {
        let _ = SetupDiGetDeviceRegistryPropertyW(set, data, SPDRP_HARDWAREID, None, None, Some(&mut required));
        if required == 0 {
            return false;
        }
        let mut buffer = vec![0u8; required as usize];
        if SetupDiGetDeviceRegistryPropertyW(set, data, SPDRP_HARDWAREID, None, Some(&mut buffer), None).is_err() {
            return false;
        }
        parse_multi_sz(&buffer).iter().any(|id| text::eq_ignore_case(id, hardware_id))
    }
}

/// A REG_MULTI_SZ of one string: the UTF-16 text and two NULs.
fn multi_sz(value: &str) -> Vec<u8> {
    value.encode_utf16().chain([0, 0]).flat_map(u16::to_le_bytes).collect()
}

fn parse_multi_sz(buffer: &[u8]) -> Vec<String> {
    let units: Vec<u16> = buffer.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
    units.split(|u| *u == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardware_ids_round_trip_as_multi_sz() {
        let bytes = multi_sz(r"Root\MttVDD");
        assert_eq!(bytes.len(), (11 + 2) * 2);
        assert_eq!(parse_multi_sz(&bytes), [r"Root\MttVDD"]);
        let two: Vec<u8> = "a\0b\0\0".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(parse_multi_sz(&two), ["a", "b"]);
    }

    #[test]
    fn a_failed_call_gives_the_win32_code() {
        let e = windows::core::Error::from_hresult(windows::core::HRESULT::from_win32(259));
        assert_eq!(win32_code(&e), 259);
        let setup = windows::core::Error::from_hresult(windows::core::HRESULT(0xE000_020Bu32 as i32));
        assert_eq!(win32_code(&setup), 0xE000_020B);
    }

    // Read-only: lists this PC's root nodes; a hardware id nothing carries has none.
    #[test]
    fn root_nodes_are_listed_by_hardware_id() {
        assert!(root_devices(r"Root\OptimaNoSuchDevice").is_empty());
        // Not found, so nothing is enabled.
        assert_ne!(enable_device(r"ROOT\OPTIMA_NO_SUCH_DEVICE\0000"), 0);
    }

    // Changes this PC: creates and removes a virtual display device node. Elevated, by hand only.
    #[test]
    #[ignore]
    fn a_root_node_is_created_and_removed() {
        let inf = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\drivers\VirtualDisplayDriver\x64\MttVDD.inf");
        create_root_device(r"Root\MttVDD", &inf.to_string_lossy()).unwrap();
        assert!(!root_devices(r"Root\MttVDD").is_empty());
        assert!(remove_root_devices(r"Root\MttVDD").unwrap() >= 1);
    }
}
