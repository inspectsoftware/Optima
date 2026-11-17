//! WindowsDisplayService: EnumDisplayDevices / EnumDisplaySettingsEx / ChangeDisplaySettingsEx for
//! per-device modes, and the CCD API (QueryDisplayConfig / SetDisplayConfig) for whole-topology
//! snapshot and restore. No change is ever written to the registry: every one lasts until it is
//! put back, or until the next sign-in.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use optima_core::abstractions::DisplayService;
use optima_core::error::{Error, Result};
use optima_core::models::{DisplayInfo, DisplayMode};
use optima_core::text;
use tracing::{debug, error, info, warn};
use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
    SDC_ALLOW_CHANGES, SDC_APPLY, SDC_USE_SUPPLIED_DISPLAY_CONFIG, SET_DISPLAY_CONFIG_FLAGS, SetDisplayConfig,
};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};
use windows::Win32::Graphics::Gdi::{
    CDS_TEST, CDS_TYPE, ChangeDisplaySettingsExW, DEVMODEW, DISP_CHANGE, DISP_CHANGE_SUCCESSFUL, DISPLAY_DEVICE_ATTACHED_TO_DESKTOP,
    DISPLAY_DEVICE_MIRRORING_DRIVER, DISPLAY_DEVICE_PRIMARY_DEVICE, DISPLAY_DEVICEW, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH,
    DM_POSITION, ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_FLAGS, ENUM_DISPLAY_SETTINGS_MODE, ENUM_REGISTRY_SETTINGS,
    EnumDisplayDevicesW, EnumDisplaySettingsExW,
};
use windows::core::PCWSTR;

use crate::native::{friendly, from_wide, os_error, pcwstr, wide};

const EDD_GET_DEVICE_INTERFACE_NAME: u32 = 0x1;

#[derive(Default)]
pub struct WindowsDisplayService;

impl WindowsDisplayService {
    pub fn new() -> Self {
        Self
    }
}

fn new_devmode() -> DEVMODEW {
    DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() }
}

/// EnumDisplayDevices: an adapter source (`device` none) or the first monitor of one.
fn display_device(device: Option<&str>, index: u32, flags: u32) -> Option<DISPLAY_DEVICEW> {
    let mut d = DISPLAY_DEVICEW { cb: size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
    let name = device.map(wide);
    let p = name.as_deref().map_or(PCWSTR::null(), pcwstr);
    unsafe { EnumDisplayDevicesW(p, index, &mut d, flags) }.as_bool().then_some(d)
}

fn adapters() -> impl Iterator<Item = DISPLAY_DEVICEW> {
    (0..).map_while(|i| display_device(None, i, 0))
}

fn mode_of(device: &str, index: ENUM_DISPLAY_SETTINGS_MODE) -> Option<DEVMODEW> {
    let name = wide(device);
    let mut mode = new_devmode();
    unsafe { EnumDisplaySettingsExW(pcwstr(&name), index, &mut mode, ENUM_DISPLAY_SETTINGS_FLAGS(0)) }.as_bool().then_some(mode)
}

fn change(device: &str, mode: &DEVMODEW, flags: CDS_TYPE) -> DISP_CHANGE {
    let name = wide(device);
    unsafe { ChangeDisplaySettingsExW(pcwstr(&name), Some(mode), None, flags, None) }
}

fn display_mode(m: &DEVMODEW) -> DisplayMode {
    DisplayMode::new(m.dmPelsWidth as i32, m.dmPelsHeight as i32, m.dmDisplayFrequency as i32)
}

fn position(m: &DEVMODEW) -> (i32, i32) {
    let p = unsafe { m.Anonymous1.Anonymous2.dmPosition };
    (p.x, p.y)
}

/// Whether a GDI source has a monitor child, which is what makes it a display rather than an empty output.
fn has_monitor(device: &str) -> bool {
    display_device(Some(device), 0, 0).is_some()
}

/// The size to attach a display with: its last one if Windows remembers it, else 1080p, else the first it offers.
fn attach_mode(device: &str) -> DEVMODEW {
    if let Some(m) = mode_of(device, ENUM_REGISTRY_SETTINGS)
        && m.dmPelsWidth > 0
        && m.dmPelsHeight > 0
    {
        return m;
    }
    let mut first = None;
    for i in 0.. {
        let Some(candidate) = mode_of(device, ENUM_DISPLAY_SETTINGS_MODE(i)) else { break };
        if candidate.dmPelsWidth == 1920 && candidate.dmPelsHeight == 1080 {
            return candidate;
        }
        first.get_or_insert(candidate);
    }
    first.unwrap_or_else(new_devmode)
}

/// Whether a GDI device is on the desktop and whether it is the main screen, as Windows reports it now.
fn device_state(device: &str) -> (bool, bool) {
    adapters()
        .find(|a| text::eq_ignore_case(&from_wide(&a.DeviceName), device))
        .map_or((false, false), |a| ((a.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP).0 != 0, (a.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE).0 != 0))
}

type Topology = (Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>);

fn query_active_topology() -> Result<Topology> {
    for _ in 0..3 {
        let (mut path_count, mut mode_count) = (0, 0);
        let sized = unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count) };
        if sized != ERROR_SUCCESS {
            return Err(os_error("GetDisplayConfigBufferSizes failed", sized.0));
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        let queried = unsafe {
            QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut path_count, paths.as_mut_ptr(), &mut mode_count, modes.as_mut_ptr(), None)
        };
        if queried == ERROR_SUCCESS {
            paths.truncate(path_count as usize);
            modes.truncate(mode_count as usize);
            return Ok((paths, modes));
        }
        if queried != ERROR_INSUFFICIENT_BUFFER {
            return Err(os_error("QueryDisplayConfig failed", queried.0));
        }
    }
    Err(Error::other("Display configuration kept changing while being captured."))
}

fn set_display_config(paths: &[DISPLAYCONFIG_PATH_INFO], modes: &[DISPLAYCONFIG_MODE_INFO], flags: SET_DISPLAY_CONFIG_FLAGS) -> i32 {
    unsafe { SetDisplayConfig(Some(paths), Some(modes), flags) }
}

/// Where in `modes` the desktop of a GDI device ("\\.\DISPLAY3") is described.
fn source_mode_index((paths, modes): &Topology, device: &str) -> Option<usize> {
    for path in paths {
        let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
        source.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
        source.header.size = size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
        source.header.adapterId = path.sourceInfo.adapterId;
        source.header.id = path.sourceInfo.id;
        if unsafe { DisplayConfigGetDeviceInfo(&mut source.header) } != 0 || !text::eq_ignore_case(&from_wide(&source.viewGdiDeviceName), device) {
            continue;
        }
        let index = unsafe { path.sourceInfo.Anonymous.modeInfoIdx } as usize;
        return (index < modes.len() && modes[index].infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE).then_some(index);
    }
    None
}

fn source_position(modes: &[DISPLAYCONFIG_MODE_INFO], index: usize) -> (i32, i32) {
    let p = unsafe { modes[index].Anonymous.sourceMode.position };
    (p.x, p.y)
}

fn primary_failed(explanation: String, details: String) -> Error {
    friendly("DISPLAY_PRIMARY_FAILED", "Windows refused to change the primary display.", &explanation, details, &[])
}

/// Makes one display the main screen for now: the one whose desktop starts at 0,0, which is where
/// Windows opens a program that has no place of its own yet, the game included. Every active
/// desktop is moved by the same amount, so the displays keep their places relative to each other.
fn move_primary(device: &str) -> Result<()> {
    let mut topology = query_active_topology()?;
    let Some(target) = source_mode_index(&topology, device) else {
        return Err(friendly(
            "DISPLAY_NOT_ACTIVE",
            "That display is not active.",
            &format!("{device} is not part of the desktop right now, so it cannot become the main screen."),
            "",
            &[],
        ));
    };
    let (dx, dy) = source_position(&topology.1, target);
    if (dx, dy) == (0, 0) {
        return Ok(());
    }
    for mode in topology.1.iter_mut().filter(|m| m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE) {
        let p = unsafe { &mut mode.Anonymous.sourceMode.position };
        p.x -= dx;
        p.y -= dy;
    }
    let result = set_display_config(&topology.0, &topology.1, SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES);
    if result != 0 {
        return Err(primary_failed(
            format!("SetDisplayConfig returned {result} while moving {device} to 0,0."),
            os_error("SetDisplayConfig", result as u32).to_string(),
        ));
    }
    // Asked again instead of taken on trust: Windows may accept a layout and adjust it.
    let after = query_active_topology()?;
    if source_mode_index(&after, device).is_none_or(|i| source_position(&after.1, i) != (0, 0)) {
        return Err(primary_failed(format!("The new layout was accepted, but {device} is not at 0,0 afterwards."), String::new()));
    }
    info!(device, "Display is now the primary display");
    Ok(())
}

/// Takes the main screen back from a display that was just attached and detaches it. The old main
/// screen goes back to 0,0 first through the same unsaved SetDisplayConfig move `make_primary`
/// uses, because ChangeDisplaySettingsEx refuses to detach the primary device. Every step is
/// checked, and an error is logged if the display is still the main screen at the end.
fn undo_primary(device: &str, old_primary: Option<&str>) {
    if let Some(old) = old_primary
        && let Err(e) = move_primary(old)
    {
        // Any failure: QueryDisplayConfig fails while the layout settles, and the detach below must still run.
        error!(device, old, error = %e, "Display came up as the main screen and the old one could not be made the main screen again");
    }
    let mut off = new_devmode();
    off.dmFields = DM_POSITION | DM_PELSWIDTH | DM_PELSHEIGHT;
    let detach = change(device, &off, CDS_TYPE(0)).0;
    let (still_attached, still_primary) = device_state(device);
    if still_primary {
        error!(device, detach, "Display came up as the main screen and is STILL the main screen");
    } else {
        warn!(device, old = old_primary, detach, still_attached, "Display came up as the main screen; the old one is the main screen again");
    }
}

impl DisplayService for WindowsDisplayService {
    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        let mut displays = Vec::new();
        for adapter in adapters() {
            if (adapter.StateFlags & DISPLAY_DEVICE_MIRRORING_DRIVER).0 != 0 {
                continue;
            }
            let name = from_wide(&adapter.DeviceName);
            let attached = (adapter.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP).0 != 0;
            let mode = if attached { mode_of(&name, ENUM_CURRENT_SETTINGS) } else { None };
            let monitor = display_device(Some(&name), 0, EDD_GET_DEVICE_INTERFACE_NAME);
            let adapter_name = from_wide(&adapter.DeviceString);
            let monitor_name = monitor.as_ref().map(|m| from_wide(&m.DeviceString)).filter(|s| !s.trim().is_empty());
            displays.push(DisplayInfo {
                friendly_name: monitor_name.unwrap_or_else(|| adapter_name.clone()),
                device_path: from_wide(&monitor.as_ref().unwrap_or(&adapter).DeviceID),
                is_primary: (adapter.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE).0 != 0,
                is_active: attached,
                has_monitor: monitor.is_some(),
                current_mode: mode.as_ref().map_or(DisplayMode::new(0, 0, 0), display_mode),
                adapter_name,
                device_name: name,
            });
        }
        Ok(displays)
    }

    fn supported_modes(&self, device_name: &str) -> Result<Vec<DisplayMode>> {
        let mut modes: Vec<DisplayMode> = Vec::new();
        for i in 0.. {
            let Some(m) = mode_of(device_name, ENUM_DISPLAY_SETTINGS_MODE(i)) else { break };
            let mode = display_mode(&m);
            if !modes.contains(&mode) {
                modes.push(mode);
            }
        }
        modes.sort_by(|a, b| b.width.cmp(&a.width).then(b.refresh_rate.cmp(&a.refresh_rate)));
        Ok(modes)
    }

    fn apply_mode(&self, device_name: &str, mode: DisplayMode) -> Result<()> {
        let mut dev = new_devmode();
        dev.dmPelsWidth = mode.width as u32;
        dev.dmPelsHeight = mode.height as u32;
        dev.dmDisplayFrequency = mode.refresh_rate as u32;
        dev.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;

        if change(device_name, &dev, CDS_TEST) != DISP_CHANGE_SUCCESSFUL {
            return Err(friendly(
                "DISPLAY_MODE_UNSUPPORTED",
                &format!("{mode} is not supported on {device_name}."),
                "Windows rejected the requested resolution or refresh rate for this display.",
                "",
                &[
                    "Pick one of the resolutions offered on the Display page",
                    "If this is the virtual display, add the mode to the driver's settings and reload the driver",
                ],
            ));
        }
        // dwFlags 0: a dynamic, non-persistent change (never CDS_UPDATEREGISTRY).
        let result = change(device_name, &dev, CDS_TYPE(0));
        if result != DISP_CHANGE_SUCCESSFUL {
            return Err(friendly(
                "DISPLAY_ACCESS_DENIED",
                "Unable to change the display configuration.",
                &format!("Windows returned code {} while applying {mode} to {device_name}.", result.0),
                "",
                &[
                    "Close other display-control utilities and try again",
                    "Reinstall the virtual display driver",
                    "Check the display adapter in Device Manager",
                ],
            ));
        }
        info!(%mode, device = device_name, "Resolution applied");
        Ok(())
    }

    fn saved_mode(&self, device_name: &str) -> Result<Option<DisplayMode>> {
        Ok(mode_of(device_name, ENUM_REGISTRY_SETTINGS).filter(|m| m.dmPelsWidth != 0 && m.dmPelsHeight != 0).map(|m| display_mode(&m)))
    }

    /// Applied without saving it to Windows' own database: it lasts until the session puts the
    /// captured layout back, or until the next sign-in.
    fn make_primary(&self, device_name: &str) -> Result<()> {
        move_primary(device_name)
    }

    /// Puts a present-but-detached display on the desktop, to the right of everything already there.
    ///
    /// Done with ChangeDisplaySettingsEx on that one device rather than SetDisplayConfig: it touches
    /// no other display, so the main screen and every other position stay exactly as they are, and
    /// with dwFlags 0 the change is dynamic only. Attaching through SetDisplayConfig would mean
    /// rebuilding the whole path set from QDC_ALL_PATHS, and its topology shortcuts read from and
    /// write to Windows' saved layouts.
    ///
    /// The position is never 0,0 while another display is attached, so Windows has no reason to
    /// make it the main screen. If it does anyway, the old main screen is moved back first and the
    /// display detached again, and false returned: the virtual display must never be the main screen.
    ///
    /// Only a source with a monitor child counts: Windows lists one GDI source per output an adapter
    /// declares, including outputs where the driver has not (yet) created a monitor.
    fn attach_to_desktop(&self, adapter_name_contains: &str) -> Result<bool> {
        let (mut target, mut old_primary) = (None, None);
        let (mut right_edge, mut any_attached) = (0, false);
        for adapter in adapters() {
            if (adapter.StateFlags & DISPLAY_DEVICE_MIRRORING_DRIVER).0 != 0 {
                continue;
            }
            let name = from_wide(&adapter.DeviceName);
            let matches = text::contains_ignore_case(&from_wide(&adapter.DeviceString), adapter_name_contains);
            if (adapter.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP).0 == 0 {
                if target.is_none() && matches && has_monitor(&name) {
                    target = Some(name);
                }
                continue;
            }
            if matches {
                return Ok(true);
            }
            any_attached = true;
            if (adapter.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE).0 != 0 {
                old_primary = Some(name.clone());
            }
            if let Some(current) = mode_of(&name, ENUM_CURRENT_SETTINGS) {
                right_edge = right_edge.max(position(&current).0 + current.dmPelsWidth as i32);
            }
        }
        let Some(target) = target else {
            info!(adapter = adapter_name_contains, "No detached display with a monitor on a matching adapter");
            return Ok(false);
        };
        if !any_attached {
            // Nothing to extend from: attaching would make it the main screen by definition.
            warn!(device = target, "Display not attached: no other display is on the desktop");
            return Ok(false);
        }

        let mut dev = attach_mode(&target);
        dev.Anonymous1.Anonymous2.dmPosition.x = right_edge;
        dev.Anonymous1.Anonymous2.dmPosition.y = 0;
        dev.dmFields = DM_POSITION | DM_PELSWIDTH | DM_PELSHEIGHT;
        // dwFlags 0: dynamic, non-persistent (never CDS_UPDATEREGISTRY, never CDS_SET_PRIMARY).
        let result = change(&target, &dev, CDS_TYPE(0)).0;

        let (attached, primary) = device_state(&target);
        if primary {
            undo_primary(&target, old_primary.as_deref());
            return Ok(false);
        }
        info!(device = target, x = right_edge, width = dev.dmPelsWidth, height = dev.dmPelsHeight, result, attached, "Attach display");
        Ok(attached)
    }

    fn capture_topology(&self) -> Result<String> {
        let (paths, modes) = query_active_topology()?;
        let blob = format!("v1:{}:{}:{}", paths.len(), STANDARD.encode(as_bytes(&paths)), STANDARD.encode(as_bytes(&modes)));
        debug!(paths = paths.len(), modes = modes.len(), "Display topology captured");
        Ok(blob)
    }

    fn restore_topology(&self, topology: &str) -> Result<()> {
        let (paths, modes) = parse_topology(topology)?;
        let mut result = set_display_config(&paths, &modes, SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG);
        if result != 0 {
            debug!(code = result, "Exact topology restore failed; retrying with SDC_ALLOW_CHANGES");
            result = set_display_config(&paths, &modes, SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES);
        }
        if result != 0 {
            return Err(friendly(
                "DISPLAY_RESTORE_FAILED",
                "Unable to restore the previous display layout.",
                &format!("SetDisplayConfig returned {result}. The saved layout may reference a display that is no longer connected."),
                os_error("SetDisplayConfig", result as u32).to_string(),
                &["Reconnect any display that was attached when the session started", "Use Windows Settings > Display to rearrange displays manually"],
            ));
        }
        info!("Display topology restored");
        Ok(())
    }
}

/// The structs' raw bytes, as 0.8.8's MemoryMarshal.AsBytes wrote them into the snapshot.
fn as_bytes<T: Copy>(items: &[T]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(items.as_ptr().cast(), std::mem::size_of_val(items)) }
}

fn from_bytes<T: Copy + Default>(bytes: &[u8]) -> Result<Vec<T>> {
    let size = size_of::<T>();
    if !bytes.len().is_multiple_of(size) {
        return Err(Error::other("Unrecognized topology snapshot format."));
    }
    let mut items = vec![T::default(); bytes.len() / size];
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), items.as_mut_ptr().cast::<u8>(), bytes.len()) };
    Ok(items)
}

/// "v1:<path count>:<base64 paths>:<base64 modes>", which 0.8.8's recovery journal may hold too.
fn parse_topology(topology: &str) -> Result<Topology> {
    let parts: Vec<&str> = topology.splitn(4, ':').collect();
    if parts.len() != 4 || parts[0] != "v1" {
        return Err(Error::other("Unrecognized topology snapshot format."));
    }
    let decode = |s: &str| STANDARD.decode(s).map_err(|e| Error::other(format!("Unrecognized topology snapshot format: {e}")));
    Ok((from_bytes(&decode(parts[2])?)?, from_bytes(&decode(parts[3])?)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ccd_structs_have_the_layout_0_8_8_wrote() {
        // The topology snapshot in a 0.8.8 recovery journal is these bytes.
        assert_eq!(size_of::<DISPLAYCONFIG_PATH_INFO>(), 72);
        assert_eq!(size_of::<DISPLAYCONFIG_MODE_INFO>(), 64);
    }

    #[test]
    fn a_captured_topology_parses_back_to_the_same_structs() {
        // Read-only: QueryDisplayConfig, nothing applied.
        let blob = WindowsDisplayService::new().capture_topology().unwrap();
        let (paths, modes) = parse_topology(&blob).unwrap();
        let (now_paths, now_modes) = query_active_topology().unwrap();
        assert!(blob.starts_with(&format!("v1:{}:", paths.len())));
        assert_eq!(as_bytes(&paths), as_bytes(&now_paths));
        assert_eq!(as_bytes(&modes), as_bytes(&now_modes));
        assert!(parse_topology("v2:0::").is_err());
        assert!(parse_topology("v1:1:AAA=:").is_err());
    }

    #[test]
    fn the_displays_and_their_modes_can_be_listed() {
        // Read-only. A desktop session has at least one active display, and it offers its current mode.
        let service = WindowsDisplayService::new();
        let displays = service.displays().unwrap();
        let active: Vec<_> = displays.iter().filter(|d| d.is_active).collect();
        assert!(!active.is_empty());
        assert_eq!(active.iter().filter(|d| d.is_primary).count(), 1);
        let primary = active.iter().find(|d| d.is_primary).unwrap();
        assert!(primary.device_name.starts_with(r"\\.\DISPLAY"));
        let modes = service.supported_modes(&primary.device_name).unwrap();
        assert!(modes.contains(&primary.current_mode));
        assert!(modes.windows(2).all(|w| w[0].width >= w[1].width));
        // The primary is at 0,0 already: making it primary changes nothing.
        let topology = query_active_topology().unwrap();
        let index = source_mode_index(&topology, &primary.device_name).unwrap();
        assert_eq!(source_position(&topology.1, index), (0, 0));
    }

    #[test]
    #[ignore = "switches this PC's display mode and puts it back (the 0.8.8 LiveCheck)"]
    fn a_mode_switch_is_tested_applied_and_restored() {
        let service = WindowsDisplayService::new();
        let primary = service.displays().unwrap().into_iter().find(|d| d.is_primary).unwrap();
        let before = primary.current_mode;
        let topology = service.capture_topology().unwrap();
        let other = service.supported_modes(&primary.device_name).unwrap().into_iter().find(|m| *m != before && m.is_valid()).unwrap();
        service.apply_mode(&primary.device_name, other).unwrap();
        let during = service.displays().unwrap().into_iter().find(|d| d.device_name == primary.device_name).unwrap().current_mode;
        service.apply_mode(&primary.device_name, before).unwrap();
        service.restore_topology(&topology).unwrap();
        assert_eq!(during, other);
        let after = service.displays().unwrap().into_iter().find(|d| d.device_name == primary.device_name).unwrap().current_mode;
        assert_eq!(after, before);
        assert!(matches!(service.apply_mode(&primary.device_name, DisplayMode::new(7, 7, 7)), Err(Error::Optima(e)) if e.code == "DISPLAY_MODE_UNSUPPORTED"));
    }
}
