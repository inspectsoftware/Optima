//! WlanNative: a client session with the WLAN AutoConfig service, its interfaces, and the two
//! interface settings Boost asks for. These functions return their error code rather than
//! setting the last error.

use optima_core::error::Result;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::NetworkManagement::WiFi::{
    WLAN_INTERFACE_INFO_LIST, WLAN_INTF_OPCODE, WlanCloseHandle, WlanEnumInterfaces, WlanFreeMemory, WlanOpenHandle,
    WlanSetInterface, wlan_interface_state_connected, wlan_intf_opcode_background_scan_enabled,
    wlan_intf_opcode_media_streaming_mode,
};
use windows::core::GUID;

use super::{from_wide, os_error};

const ERROR_SUCCESS: u32 = 0;
// WLAN AutoConfig is not running, which is what a PC without a Wi-Fi adapter usually looks like.
const ERROR_SERVICE_NOT_ACTIVE: u32 = 1062;
// The client version for Windows Vista and later.
const CLIENT_VERSION: u32 = 2;

// Both settings are documented as per-client: background scanning is off "if at least one client
// disables it" and media streaming mode on "if at least one client enables it", and a disconnect
// resets both. Neither is a stored interface setting, so each is Optima's request for as long as
// its session is open, and closing the session (or the process ending) withdraws it. That is why
// neither needs a ledger.
pub const BACKGROUND_SCAN_ENABLED: WLAN_INTF_OPCODE = wlan_intf_opcode_background_scan_enabled;
pub const MEDIA_STREAMING_MODE: WLAN_INTF_OPCODE = wlan_intf_opcode_media_streaming_mode;

/// A WLAN client session, closed on drop (or by Windows when the process ends).
pub struct WlanSession(HANDLE);

// The client handle is a session id with the service, usable from any thread.
unsafe impl Send for WlanSession {}

impl Drop for WlanSession {
    fn drop(&mut self) {
        unsafe { WlanCloseHandle(self.0, None) };
    }
}

// shortcut: wlanapi.dll is imported at load time, so a Windows Server without the Wireless LAN
// feature would not start Optima at all (0.8.8 caught DllNotFoundException); load it with
// LoadLibrary if Optima ever has to run there.

/// Opens a client session, or none when this PC has no Wi-Fi (the WLAN service is not running).
pub fn open() -> Result<Option<WlanSession>> {
    let (mut negotiated, mut handle) = (0, HANDLE::default());
    match unsafe { WlanOpenHandle(CLIENT_VERSION, None, &mut negotiated, &mut handle) } {
        ERROR_SUCCESS => Ok(Some(WlanSession(handle))),
        ERROR_SERVICE_NOT_ACTIVE => Ok(None),
        code => Err(os_error("Opening a Wi-Fi session failed", code)),
    }
}

/// The interfaces connected to a network right now, with their descriptions.
pub fn connected_interfaces(session: &WlanSession) -> Result<Vec<(GUID, String)>> {
    let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
    let code = unsafe { WlanEnumInterfaces(session.0, None, &mut list) };
    if code != ERROR_SUCCESS {
        return Err(os_error("Listing the Wi-Fi interfaces failed", code));
    }
    let connected = unsafe {
        let count = (*list).dwNumberOfItems as usize;
        std::slice::from_raw_parts((*list).InterfaceInfo.as_ptr(), count)
            .iter()
            .filter(|i| i.isState == wlan_interface_state_connected)
            .map(|i| (i.InterfaceGuid, from_wide(&i.strInterfaceDescription)))
            .collect()
    };
    unsafe { WlanFreeMemory(list.cast()) };
    Ok(connected)
}

/// Sets a BOOL interface setting for this session. False when Windows refused it.
pub fn set(session: &WlanSession, interface: GUID, opcode: WLAN_INTF_OPCODE, value: bool) -> bool {
    let data = i32::from(value);
    let code = unsafe { WlanSetInterface(session.0, &interface, opcode, size_of::<i32>() as u32, (&data as *const i32).cast(), None) };
    code == ERROR_SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_real_wlan_service_can_be_listed_without_changing_anything() {
        // Opens a session and lists the connected interfaces, and sets nothing. On a PC without
        // Wi-Fi there is no session to open.
        let Some(session) = open().unwrap() else { return };
        for (id, name) in connected_interfaces(&session).unwrap() {
            assert_ne!(id, GUID::zeroed());
            assert!(!name.trim().is_empty() && !name.contains('\0'));
        }
    }
}
