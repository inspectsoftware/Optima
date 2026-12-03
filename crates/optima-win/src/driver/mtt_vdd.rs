//! The MikeTheTech-style IddCx "Virtual Display Driver" (MttVddProvider.cs): its modes are declared
//! in vdd_settings.xml (edited in place, the original backed up first), it re-reads them when
//! RELOAD_DRIVER is written to \\.\pipe\MTTVirtualDisplayPipe, its device is switched on and off
//! through the elevated helper, and the Windows-side mode switch goes through DisplayService
//! (for the session only, never to the registry).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tracing::{error, info, warn};

use optima_core::abstractions::{DisplayService, DriverCapabilities, ElevationBroker, VirtualDisplayMaintenance, VirtualDisplayProvider};
use optima_core::configuration::driver_settings::DEFAULT_XML;
use optima_core::configuration::vdd_settings::VddSettingsDocument;
use optima_core::configuration::{AppPaths, SettingsService};
use optima_core::error::{Cancel, Error, Result, UserFriendlyError};
use optima_core::ipc::{IpcCommand, IpcRequest};
use optima_core::models::{DisplayInfo, DisplayMode};
use optima_core::text;

use crate::pnp::{PROBLEM_DISABLED, PnpDevice, PnpDeviceLocator};

pub const NAME: &str = "Virtual display driver";
pub const PIPE_NAME: &str = "MTTVirtualDisplayPipe";
pub const DEVICE_NAME_MARKER: &str = "Virtual Display Driver";
const RELOAD_COMMAND: &str = "RELOAD_DRIVER";

// How often the wait loops look again. A look is one display enumeration, about a millisecond, and
// the display attaches a few hundred milliseconds after the device is enabled or the driver
// reloads, so a coarser step is time added to every virtual display launch.
const WAIT_POLL: Duration = Duration::from_millis(100);

/// What turning the display on does about the device's problem code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceAction {
    None,
    Enable,
    Restart,
    Fail,
}

/// 0 needs nothing; 22 is switched off and gets switched on; a start failure (10, 31, 43) gets one
/// restart; everything else (no driver, a pending restart, a blocked signature) is not helped by a
/// restart and fails at once with `problem_error`.
pub fn action_for(problem_code: i32) -> DeviceAction {
    match problem_code {
        0 => DeviceAction::None,
        PROBLEM_DISABLED => DeviceAction::Enable,
        10 | 31 | 43 => DeviceAction::Restart,
        _ => DeviceAction::Fail,
    }
}

/// Device Manager's codes for a node with no driver bound to it: only a reinstall helps.
pub fn has_no_driver(problem_code: i32) -> bool {
    matches!(problem_code, 1 | 18 | 28)
}

fn fail(code: &str, title: &str, explanation: &str, fixes: &[&str]) -> Error {
    Error::optima(UserFriendlyError::new(code, title, explanation, fixes))
}

/// The error for a device that cannot be used as it is, with what to do about its code.
pub fn problem_error(problem_code: i32) -> Error {
    if has_no_driver(problem_code) {
        return Error::optima(UserFriendlyError::new(
            "VDD_DEVICE_NO_DRIVER",
            "The virtual display device has no driver.",
            &format!("Windows lists the device but did not bind the driver to it (problem code {problem_code})."),
            &["Reinstall the virtual display driver from the Display page"],
        ));
    }
    match problem_code {
        14 => Error::optima(UserFriendlyError::new(
            "VDD_RESTART_NEEDED",
            "Windows needs a restart before the virtual display can work.",
            "The driver was installed or changed, and Windows finishes that only at the next restart (problem code 14).",
            &["Restart the PC, then press PLAY again"],
        )),
        52 => Error::optima(UserFriendlyError::new(
            "VDD_DRIVER_BLOCKED",
            "Windows blocked the virtual display driver.",
            "Windows could not verify the driver's digital signature and would not load it (problem code 52).",
            &["Reinstall the virtual display driver from the Display page", "Check whether security software is blocking the driver"],
        )),
        _ => Error::optima(UserFriendlyError::new(
            "VDD_DEVICE_FAILED",
            &format!("The virtual display device is not working (problem code {problem_code})."),
            &format!("Device Manager reports problem code {problem_code} for the virtual display device."),
            &["Reinstall the virtual display driver from the Display page", "Look the code up in Device Manager under Display adapters"],
        )),
    }
}

fn is_ours(display: &DisplayInfo) -> bool {
    text::contains_ignore_case(&display.adapter_name, DEVICE_NAME_MARKER)
}

/// Whether a display of this driver is the main screen, which it must never be.
pub fn is_main_screen(displays: &[DisplayInfo]) -> bool {
    displays.iter().any(|d| d.is_primary && is_ours(d))
}

/// The mode to fall back to when the settings file cannot be written: the same size at the
/// nearest rate, else the nearest size.
pub fn closest_advertised_mode(advertised: &[DisplayMode], requested: DisplayMode) -> Option<DisplayMode> {
    let rate_gap = |m: &DisplayMode| (m.refresh_rate - requested.refresh_rate).abs();
    let same_size = advertised.iter().filter(|m| m.width == requested.width && m.height == requested.height).min_by_key(|m| rate_gap(m));
    same_size
        .or_else(|| {
            let area = |w: i32, h: i32| w as i64 * h as i64;
            advertised.iter().min_by_key(|m| ((area(m.width, m.height) - area(requested.width, requested.height)).abs(), rate_gap(m)))
        })
        .copied()
}

fn is_mode_applied(current: Option<DisplayMode>, requested: DisplayMode) -> bool {
    current.is_some_and(|m| m.width == requested.width && m.height == requested.height && (m.refresh_rate - requested.refresh_rate).abs() <= 1)
}

struct State {
    original_settings_xml: Option<Vec<u8>>,
    backup_path: Option<PathBuf>,
    settings_changed: bool,
    device_was_enabled_initially: bool,
    display_was_active_initially: bool,
    we_enabled_device: bool,
    enabled_instance_id: Option<String>,
}

pub struct MttVddProvider {
    display: Arc<dyn DisplayService>,
    elevation: Arc<dyn ElevationBroker>,
    devices: Arc<PnpDeviceLocator>,
    settings: Arc<SettingsService>,
    paths: AppPaths,
    state: Mutex<State>,
}

/// The direct write to the driver's pipe failed: nobody answered in time, or Windows refused.
enum PipeWrite {
    Timeout,
    Refused(std::io::Error),
}

impl MttVddProvider {
    pub fn new(
        display: Arc<dyn DisplayService>,
        elevation: Arc<dyn ElevationBroker>,
        devices: Arc<PnpDeviceLocator>,
        settings: Arc<SettingsService>,
        paths: AppPaths,
    ) -> Self {
        Self {
            display,
            elevation,
            devices,
            settings,
            paths,
            state: Mutex::new(State {
                original_settings_xml: None,
                backup_path: None,
                settings_changed: false,
                device_was_enabled_initially: true,
                display_was_active_initially: false,
                we_enabled_device: false,
                enabled_instance_id: None,
            }),
        }
    }

    /// The backup of vdd_settings.xml while this session's edit is in it.
    pub fn settings_backup_path(&self) -> Option<PathBuf> {
        let s = self.state.lock().unwrap();
        if s.settings_changed { s.backup_path.clone() } else { None }
    }

    fn settings_path(&self) -> Result<String> {
        Ok(super::settings_location(self.settings.get()?.vdd_settings_path.as_deref()).0)
    }

    fn marker_path(&self) -> &Path {
        &self.paths.vdd_restore_marker_file
    }

    fn find_devices(&self) -> Vec<PnpDevice> {
        self.devices.find_display_devices(DEVICE_NAME_MARKER)
    }

    /// The healthiest virtual display node (every node is logged by the locator), or VDD_NOT_INSTALLED.
    fn probe_device(&self) -> Result<PnpDevice> {
        self.find_devices().into_iter().next().ok_or_else(|| {
            fail(
                "VDD_NOT_INSTALLED",
                "No virtual display driver device was found.",
                "The Virtual Display Driver does not appear in Device Manager.",
                &["Install the Virtual Display Driver", "Check Device Manager under Display adapters"],
            )
        })
    }

    fn throw_if_main_screen(&self) -> Result<()> {
        if is_main_screen(&self.display.displays()?) {
            return Err(Error::optima(UserFriendlyError::new(
                "VDD_BECAME_MAIN_SCREEN",
                "The virtual display became the main screen.",
                "Windows made the virtual display the main screen when it was added, and it could not be moved back.",
                &[
                    "In Windows Settings > System > Display, select your own monitor and choose Make this my main display",
                    "Run Check my setup on the Display page again",
                ],
            )));
        }
        Ok(())
    }

    fn wait_for_display_state(&self, active: bool, timeout: Duration, cancel: &Cancel) -> Result<bool> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.is_display_active()? == active {
                return Ok(true);
            }
            if !cancel.sleep(WAIT_POLL) {
                return Err(Error::Cancelled);
            }
        }
        Ok(false)
    }

    fn wait_for_advertised_mode(&self, mode: DisplayMode, timeout: Duration, cancel: &Cancel) -> Result<bool> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(display) = self.display_info()?
                && self.display.supported_modes(&display.device_name)?.contains(&mode)
            {
                return Ok(true);
            }
            if !cancel.sleep(WAIT_POLL) {
                return Err(Error::Cancelled);
            }
        }
        Ok(false)
    }

    fn send_device_command(&self, command: IpcCommand, instance_id: &str, cancel: &Cancel) -> Result<()> {
        if !self.elevation.ensure_started(cancel)? {
            return Err(fail(
                "ELEVATION_DECLINED",
                "Administrator access is needed to switch the virtual display.",
                "Enabling or disabling the virtual display device requires the elevated helper.",
                &["Approve the administrator prompt when launching", "Or enable the Virtual Display Driver manually in Device Manager"],
            ));
        }
        let response = self.elevation.send(IpcRequest::new(command).arg("instanceId", instance_id), cancel)?;
        if !response.success {
            return Err(Error::optima(UserFriendlyError::new(
                "DEVICE_TOGGLE_FAILED",
                "Windows refused to change the virtual display device.",
                &response.error,
                &["Check the device in Device Manager under Display adapters", "Reinstall the virtual display driver"],
            )));
        }
        Ok(())
    }

    fn disable_device(&self, instance_id: &str) -> Result<()> {
        let restore = Cancel::new();
        self.send_device_command(IpcCommand::DisableDevice, instance_id, &restore)?;
        self.wait_for_display_state(false, Duration::from_secs(10), &restore)?;
        info!("Virtual display disabled");
        Ok(())
    }

    /// Adds the mode to vdd_settings.xml and reloads the driver; the mode to apply (the closest one
    /// already advertised when the file cannot be written).
    fn make_driver_advertise_mode(&self, mode: DisplayMode, cancel: &Cancel) -> Result<DisplayMode> {
        let settings_path = self.settings_path()?;
        if !Path::new(&settings_path).is_file() {
            return Ok(mode);
        }
        let mut document = VddSettingsDocument::load(Path::new(&settings_path))?;
        // Taken before ensure_mode adds the mode in memory: the fallback has to choose among what
        // the driver really advertises.
        let advertised = document.advertised_modes();
        match self.write_mode_and_reload(&mut document, mode, &settings_path, cancel) {
            Err(Error::Io(e)) => {
                let Some(closest) = closest_advertised_mode(&advertised, mode) else {
                    let mut error = UserFriendlyError::new(
                        "VDD_SETTINGS_LOCKED",
                        "The driver settings file could not be updated.",
                        &format!("Writing {settings_path} requires administrator access and no similar mode is available."),
                        &[
                            "Run the app once as administrator to add the mode",
                            &format!("Or add {}x{} @ {} Hz to the settings file manually", mode.width, mode.height, mode.refresh_rate),
                        ],
                    );
                    error.developer_details = e.to_string();
                    return Err(Error::optima(error));
                };
                warn!(error = %e, "Cannot update vdd_settings.xml without elevation, using closest advertised mode {closest} instead of {mode}");
                Ok(closest)
            }
            other => other.map(|()| mode),
        }
    }

    fn write_mode_and_reload(&self, document: &mut VddSettingsDocument, mode: DisplayMode, settings_path: &str, cancel: &Cancel) -> Result<()> {
        if document.ensure_mode(mode)? {
            let backup = self.state.lock().unwrap().backup_path.clone();
            if let Some(backup) = backup {
                std::fs::write(self.marker_path(), format!("{}\r\n{settings_path}\r\n", backup.display()))?;
            }
            if let Err(e) = document.save(Path::new(settings_path)) {
                // Nothing was changed, so there is nothing for the marker to restore.
                self.try_delete_marker();
                return Err(e.into());
            }
            self.state.lock().unwrap().settings_changed = true;
            info!("Added {mode} to vdd_settings.xml, reloading driver");
        }
        self.reload_driver()?;
        if !self.wait_for_advertised_mode(mode, Duration::from_secs(10), cancel)? {
            warn!("Driver still does not advertise {mode} after a reload; applying it anyway");
        }
        Ok(())
    }

    fn verify_mode_applied(&self, requested: DisplayMode, cancel: &Cancel) -> Result<()> {
        for attempt in 0..2 {
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                if is_mode_applied(self.current_mode()?, requested) {
                    return Ok(());
                }
                if !cancel.sleep(WAIT_POLL) {
                    return Err(Error::Cancelled);
                }
            }
            if attempt == 0
                && let Some(shown) = self.display_info()?
            {
                warn!("Virtual display settled at {} instead of {requested}; re-applying", shown.current_mode);
                self.display.apply_mode(&shown.device_name, requested)?;
            }
        }
        let actual = self.current_mode()?.map_or_else(|| "an unknown mode".to_string(), |m| m.to_string());
        Err(Error::optima(UserFriendlyError::new(
            "VDD_MODE_NOT_APPLIED",
            &format!("The virtual display is running at {actual} instead of {requested}."),
            "Windows accepted the mode change but the driver reverted to its own preferred mode.",
            &["Apply the mode again", "Check the refresh rates listed in vdd_settings.xml, then reload the driver"],
        )))
    }

    fn restore_settings_from_marker(&self) {
        let marker = self.marker_path();
        if !marker.is_file() {
            return;
        }
        let restored = (|| -> std::io::Result<bool> {
            let text = std::fs::read_to_string(marker)?;
            let lines: Vec<&str> = text.lines().collect();
            if lines.len() >= 2 && Path::new(lines[0]).is_file() {
                std::fs::copy(lines[0], lines[1])?;
                info!("vdd_settings.xml restored from crash-recovery backup {}", lines[0]);
                return Ok(true);
            }
            Ok(false)
        })();
        match restored {
            Ok(true) => {
                self.try_delete_marker();
                // The file is back, which is what the marker was for. A driver that is not there to
                // reload reads it when it next loads, and must not fail the launch that got here.
                if let Err(e) = self.reload_driver() {
                    warn!(error = %e, "The driver did not reload after vdd_settings.xml was restored");
                }
            }
            Ok(false) => self.try_delete_marker(),
            Err(e) => error!(error = %e, "Crash-recovery restore of vdd_settings.xml failed, marker kept for the next attempt"),
        }
    }

    fn try_delete_marker(&self) {
        let _ = std::fs::remove_file(self.marker_path());
    }

    /// The driver advertises no modes at all without this file, and it is easy to end up without
    /// one: the installer writes it when it installs the driver, but a package installed by other
    /// means (a manual Device Manager install, or a copy restored from a backup) leaves none. So the
    /// missing file is created here too, through the same elevated helper command the install uses.
    fn ensure_default_settings_file(&self, settings_path: &str) -> Result<()> {
        if !self.elevation.ensure_started(&Cancel::new())? {
            warn!("No driver settings file at {settings_path} and administrator access was declined, so the driver has no modes yet");
            return Ok(());
        }
        let request = IpcRequest::new(IpcCommand::EnsureVddSettings).arg("path", settings_path).arg("content", DEFAULT_XML);
        let response = self.elevation.send(request, &Cancel::new())?;
        if response.success {
            info!("Default driver settings written to {settings_path}");
        } else {
            warn!("Could not create the driver settings file at {settings_path}: {}", response.error);
        }
        Ok(())
    }
}

/// `\\.\pipe\` lists the driver's control pipe while the driver runs.
fn pipe_exists() -> bool {
    std::fs::read_dir(r"\\.\pipe\").is_ok_and(|entries| {
        entries.flatten().any(|e| text::eq_ignore_case(&e.file_name().to_string_lossy(), PIPE_NAME))
    })
}

/// The command in UTF-16 with its NUL, as the driver reads it. Waits up to three seconds for the
/// pipe, as NamedPipeClientStream.ConnectAsync(3 s) did.
fn write_pipe_direct(command: &str) -> std::result::Result<(), PipeWrite> {
    const NOT_FOUND: i32 = 2;
    const PIPE_BUSY: i32 = 231;
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut pipe = loop {
        match std::fs::OpenOptions::new().write(true).open(format!(r"\\.\pipe\{PIPE_NAME}")) {
            Ok(pipe) => break pipe,
            Err(e) if matches!(e.raw_os_error(), Some(NOT_FOUND | PIPE_BUSY)) => {
                if Instant::now() >= deadline {
                    return Err(PipeWrite::Timeout);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(PipeWrite::Refused(e)),
        }
    };
    let bytes: Vec<u8> = command.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    pipe.write_all(&bytes).map_err(PipeWrite::Refused)
}

impl VirtualDisplayMaintenance for MttVddProvider {
    fn reload_driver(&self) -> Result<()> {
        match write_pipe_direct(RELOAD_COMMAND) {
            Ok(()) => {
                info!("RELOAD_DRIVER sent to the virtual display driver");
                return Ok(());
            }
            // Nobody answered, which is a driver that is not loaded. Access denied comes at once, so
            // the helper has nothing to add here: it would wait out the same three seconds behind
            // an administrator prompt and fail the same way.
            Err(PipeWrite::Timeout) => {
                let mut error = UserFriendlyError::new(
                    "VDD_PIPE_FAILED",
                    "The virtual display driver is not running.",
                    "Its control pipe did not answer within three seconds, so there was no driver to tell to reload.",
                    &["Enable the virtual display from the Display page, then try again", "Reinstall the virtual display driver from the Display page"],
                );
                error.developer_details = "The pipe did not open within 3 seconds.".into();
                return Err(Error::optima(error));
            }
            Err(PipeWrite::Refused(e)) => warn!(error = %e, "Direct pipe write failed, retrying through the elevated helper"),
        }

        if !self.elevation.ensure_started(&Cancel::new())? {
            return Err(fail(
                "VDD_PIPE_DENIED",
                "Could not signal the virtual display driver.",
                "Writing to the driver control pipe requires administrator access, and the elevated helper is not available.",
                &["Approve the administrator prompt when it appears", "Check that the Virtual Display Driver service is running"],
            ));
        }
        let request = IpcRequest::new(IpcCommand::WriteVddPipe).arg("pipeName", PIPE_NAME).arg("command", RELOAD_COMMAND);
        let response = self.elevation.send(request, &Cancel::new())?;
        if !response.success {
            return Err(fail("VDD_PIPE_FAILED", "The virtual display driver did not accept the reload request.", &response.error, &[]));
        }
        Ok(())
    }
}

impl VirtualDisplayProvider for MttVddProvider {
    fn name(&self) -> &str {
        NAME
    }

    fn is_available(&self) -> Result<bool> {
        Ok(Path::new(&self.settings_path()?).is_file() || pipe_exists() || !self.find_devices().is_empty())
    }

    fn capabilities(&self) -> Result<DriverCapabilities> {
        Ok(DriverCapabilities {
            supports_custom_modes: true,
            supports_refresh_rate_change: true,
            supports_gpu_pinning: true,
            supports_enable_disable: true,
            requires_elevation: true,
            ..Default::default()
        })
    }

    fn initialize(&self) -> Result<()> {
        self.restore_settings_from_marker();

        let settings = self.settings.get()?;
        let (settings_path, source) = super::settings_location(settings.vdd_settings_path.as_deref());
        info!("Virtual display settings file: {settings_path} (from {source})");
        let path = Path::new(&settings_path);
        if !path.is_file() {
            self.ensure_default_settings_file(&settings_path)?;
        }

        if path.is_file() && self.state.lock().unwrap().original_settings_xml.is_none() {
            let original = std::fs::read(path)?;
            std::fs::create_dir_all(&self.paths.backups_directory)?;
            let seconds = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let backup = self.paths.backups_directory.join(format!("vdd_settings-{seconds}.xml"));
            std::fs::write(&backup, &original)?;
            let mut s = self.state.lock().unwrap();
            s.original_settings_xml = Some(original);
            s.backup_path = Some(backup);
        }

        let devices = self.find_devices();
        // The first node is the one enable_display acts on, so it is the one whose state is put back.
        let enabled = devices.first().is_none_or(|d| d.enabled);
        let active = self.is_display_active()?;
        {
            let mut s = self.state.lock().unwrap();
            s.device_was_enabled_initially = enabled;
            s.display_was_active_initially = active;
        }
        info!("Virtual display driver initialized (device enabled: {enabled}, display active: {active}, settings: {settings_path})");
        Ok(())
    }

    fn create_display(&self) -> Result<()> {
        self.enable_display(&Cancel::new())
    }

    /// Turns the display on according to what Device Manager says about the device: switched off is
    /// switched on, a start failure gets one restart, and a fault no restart fixes is reported by its
    /// own code at once instead of after a 15-second wait for a display that cannot come.
    fn enable_display(&self, cancel: &Cancel) -> Result<()> {
        if self.is_display_active()? {
            return Ok(());
        }

        let mut device = self.probe_device()?;
        match action_for(device.problem_code) {
            DeviceAction::None => {}
            DeviceAction::Enable => {
                self.send_device_command(IpcCommand::EnableDevice, &device.instance_id, cancel)?;
                let mut s = self.state.lock().unwrap();
                s.we_enabled_device = true;
                s.enabled_instance_id = Some(device.instance_id.clone());
            }
            DeviceAction::Restart => {
                // A start failure is often a driver that came up before something it needs; starting
                // it again once is what a disable and enable in Device Manager does by hand.
                warn!("Virtual display device {} has problem code {}; restarting it once", device.instance_id, device.problem_code);
                match self.send_device_command(IpcCommand::RestartDevice, &device.instance_id, cancel) {
                    Err(Error::Optima(e)) if e.code == "DEVICE_TOGGLE_FAILED" => {
                        // Half a restart: the disable went through and the enable did not. The device
                        // must end switched on, as it started, and the error must name its code
                        // rather than "could not toggle".
                        warn!(error = %e.explanation, "Restarting virtual display device {} did not fully succeed; checking its state", device.instance_id);
                        if self.probe_device()?.problem_code == PROBLEM_DISABLED {
                            self.send_device_command(IpcCommand::EnableDevice, &device.instance_id, cancel)?;
                        }
                    }
                    other => other?,
                }
                let code_before_restart = device.problem_code;
                device = self.probe_device()?;
                if !device.healthy() {
                    return Err(problem_error(if device.problem_code == PROBLEM_DISABLED { code_before_restart } else { device.problem_code }));
                }
            }
            DeviceAction::Fail => return Err(problem_error(device.problem_code)),
        }

        if self.wait_for_display_state(true, Duration::from_secs(5), cancel)? {
            self.throw_if_main_screen()?;
            info!("Virtual display created and attached to the desktop");
            return Ok(());
        }

        // The device can fail while it starts, and its code names the problem better than "no display".
        let device = self.probe_device()?;
        if !device.healthy() {
            return Err(problem_error(device.problem_code));
        }

        // Windows keeps a display it once saw detached as detached. Attaching puts it to the right of
        // the desktop, never as the main screen, and only until Windows next changes the layout.
        if self.display.attach_to_desktop(DEVICE_NAME_MARKER)? {
            info!("The virtual display was present but off the desktop; attached it");
        }
        if self.wait_for_display_state(true, Duration::from_secs(10), cancel)? {
            // Active is not success: an attach that came up as the main screen and could not be taken
            // back is still active, and must fail the session rather than run it there.
            self.throw_if_main_screen()?;
            info!("Virtual display created and attached to the desktop");
            return Ok(());
        }

        // A display that is there but off the desktop is Windows' layout, which a driver reload does
        // not touch; no display at all is the driver offering none, which a reload can fix. Only a
        // source with a monitor is a display: an empty output on the adapter is the driver offering none.
        let sources: Vec<DisplayInfo> = self.display.displays()?.into_iter().filter(is_ours).collect();
        for source in &sources {
            info!("Virtual display source {}: monitor {}, attached {}", source.device_name, source.has_monitor, source.is_active);
        }
        if sources.iter().any(|d| d.has_monitor) {
            return Err(fail(
                "VDD_NOT_ATTACHED",
                "Windows did not add the virtual display to the desktop.",
                "The driver is working and its display is there, but Windows kept it off the desktop and did not accept attaching it.",
                &[
                    "In Windows Settings > System > Display, choose Extend desktop to this display for the virtual display",
                    "Run Check my setup on the Display page again",
                ],
            ));
        }
        Err(fail(
            "VDD_NO_DISPLAY",
            "The virtual display did not appear.",
            "The driver device is working but it offered Windows no display.",
            &[
                "Press Reload driver in Check my setup on the Display page",
                "Check vdd_settings.xml has a monitor count of at least 1",
                "Reinstall the virtual display driver",
            ],
        ))
    }

    fn disable_display(&self) -> Result<()> {
        // A node with no driver is skipped: disabling it only turns its code into 22, which then reads
        // as an installed driver and hides the reinstall that is the only fix.
        match self.find_devices().into_iter().find(|d| d.enabled && !has_no_driver(d.problem_code)) {
            Some(device) => self.disable_device(&device.instance_id),
            None => Ok(()),
        }
    }

    fn set_resolution(&self, width: i32, height: i32) -> Result<()> {
        super::set_resolution_keeping_rate(self, width, height)
    }

    fn set_refresh_rate(&self, refresh_rate: i32) -> Result<()> {
        super::set_refresh_rate_keeping_size(self, refresh_rate)
    }

    fn set_mode(&self, mode: DisplayMode, cancel: &Cancel) -> Result<()> {
        let mut display = self.display_info()?.ok_or_else(|| {
            fail(
                "VDD_NO_DISPLAY",
                "The virtual display is not active.",
                "A display mode can only be applied while the virtual display is attached.",
                &["Enable the virtual display first"],
            )
        })?;

        // 1. Make sure the driver actually advertises the mode. The Windows mode list of the live
        //    display is the source of truth here, not vdd_settings.xml: the file can list a mode the
        //    driver never loaded (edited by an earlier session that never reloaded, or restored
        //    behind the driver's back), and trusting it skips the reload, after which Windows quietly
        //    lands on whatever the driver prefers instead (e.g. its 999 Hz placeholder mode).
        let mut mode = mode;
        if !self.display.supported_modes(&display.device_name)?.contains(&mode) {
            mode = self.make_driver_advertise_mode(mode, cancel)?;
            display = self.display_info()?.ok_or_else(|| {
                fail(
                    "VDD_NO_DISPLAY",
                    "The virtual display did not come back after the driver reload.",
                    "The driver was reloaded to pick up the new mode but its display never re-attached.",
                    &["Enable the virtual display again from the Display page"],
                )
            })?;
        }

        // 2. Apply the mode on the Windows side (for the session; never persisted to the registry).
        self.display.apply_mode(&display.device_name, mode)?;
        self.verify_mode_applied(mode, cancel)
    }

    fn supported_modes(&self) -> Result<Vec<DisplayMode>> {
        if let Some(display) = self.display_info()? {
            let plausible: Vec<DisplayMode> = self.display.supported_modes(&display.device_name)?.into_iter().filter(|m| m.is_valid()).collect();
            if !plausible.is_empty() {
                return Ok(plausible);
            }
        }
        let settings_path = self.settings_path()?;
        if !Path::new(&settings_path).is_file() {
            return Ok(Vec::new());
        }
        Ok(VddSettingsDocument::load(Path::new(&settings_path))?.advertised_modes())
    }

    fn current_mode(&self) -> Result<Option<DisplayMode>> {
        Ok(self.display_info()?.map(|d| d.current_mode))
    }

    fn is_display_active(&self) -> Result<bool> {
        Ok(self.display_info()?.is_some())
    }

    fn display_info(&self) -> Result<Option<DisplayInfo>> {
        Ok(self.display.displays()?.into_iter().find(|d| d.is_active && is_ours(d)))
    }

    fn restore_original_state(&self) -> Result<()> {
        let (changed, original) = {
            let s = self.state.lock().unwrap();
            (s.settings_changed, s.original_settings_xml.clone())
        };
        match original.filter(|_| changed) {
            Some(original) => {
                let settings_path = self.settings_path()?;
                match std::fs::write(&settings_path, original) {
                    Ok(()) => {
                        self.state.lock().unwrap().settings_changed = false;
                        self.try_delete_marker();
                        info!("vdd_settings.xml restored from backup");
                        // The file is back; a driver that will not reload must not stop the device
                        // below from being switched off again.
                        if let Err(e) = self.reload_driver() {
                            warn!(error = %e, "The driver did not reload after vdd_settings.xml was restored");
                        }
                    }
                    Err(e) => {
                        let backup = self.state.lock().unwrap().backup_path.clone();
                        error!(error = %e, "Could not restore vdd_settings.xml, backup remains at {}", backup.map(|b| b.display().to_string()).unwrap_or_default());
                    }
                }
            }
            None => self.restore_settings_from_marker(),
        }

        let (we_enabled, enabled_initially, instance) = {
            let s = self.state.lock().unwrap();
            (s.we_enabled_device, s.device_was_enabled_initially, s.enabled_instance_id.clone())
        };
        if we_enabled && !enabled_initially {
            // The node this session switched on, not whichever is on first: with several nodes the
            // first "enabled" one can be another that was on from the start.
            match instance {
                Some(id) => self.disable_device(&id)?,
                None => self.disable_display()?,
            }
            let mut s = self.state.lock().unwrap();
            s.we_enabled_device = false;
            s.enabled_instance_id = None;
        }
        Ok(())
    }

    fn device_was_enabled_initially(&self) -> bool {
        self.state.lock().unwrap().device_was_enabled_initially
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use optima_core::models::error_catalog;

    const ADVERTISED: [DisplayMode; 5] = [
        DisplayMode::new(1920, 1080, 60),
        DisplayMode::new(1920, 1080, 144),
        DisplayMode::new(1920, 1080, 244),
        DisplayMode::new(2560, 1440, 144),
        DisplayMode::new(2560, 1440, 244),
    ];

    #[test]
    fn closest_advertised_mode_same_resolution_picks_the_nearest_refresh() {
        assert_eq!(closest_advertised_mode(&ADVERTISED, DisplayMode::new(1920, 1080, 240)), Some(DisplayMode::new(1920, 1080, 244)));
    }

    #[test]
    fn closest_advertised_mode_unknown_resolution_picks_the_nearest_area() {
        assert_eq!(closest_advertised_mode(&ADVERTISED, DisplayMode::new(2560, 1600, 165)), Some(DisplayMode::new(2560, 1440, 144)));
    }

    #[test]
    fn closest_advertised_mode_empty_list_is_none() {
        assert_eq!(closest_advertised_mode(&[], DisplayMode::new(1920, 1080, 240)), None);
    }

    #[test]
    fn closest_advertised_mode_exact_match_is_itself() {
        assert_eq!(closest_advertised_mode(&ADVERTISED, DisplayMode::new(1920, 1080, 144)), Some(DisplayMode::new(1920, 1080, 144)));
    }

    #[test]
    fn action_for_each_problem_code() {
        use DeviceAction::*;
        for (code, expected) in [(0, None), (22, Enable), (10, Restart), (31, Restart), (43, Restart), (1, Fail), (14, Fail), (28, Fail), (52, Fail), (19, Fail)] {
            assert_eq!(action_for(code), expected, "{code}");
        }
    }

    #[test]
    fn problem_error_names_the_fault() {
        for (code, expected) in [
            (1, "VDD_DEVICE_NO_DRIVER"),
            (18, "VDD_DEVICE_NO_DRIVER"),
            (28, "VDD_DEVICE_NO_DRIVER"),
            (14, "VDD_RESTART_NEEDED"),
            (52, "VDD_DRIVER_BLOCKED"),
            (43, "VDD_DEVICE_FAILED"),
            (19, "VDD_DEVICE_FAILED"),
        ] {
            let Error::Optima(error) = problem_error(code) else { panic!("{code}") };
            assert_eq!(error.code, expected);
            assert!(error_catalog::find(expected).is_some());
            assert!(format!("{} {}", error.title, error.explanation).contains(&code.to_string()));
        }
    }

    #[test]
    fn is_main_screen_only_for_this_drivers_primary_display() {
        for (adapter, primary, expected) in [("Virtual Display Driver", true, true), ("Virtual Display Driver", false, false), ("NVIDIA GeForce RTX 4070", true, false)] {
            let own = DisplayInfo { adapter_name: "Intel UHD".into(), is_primary: !primary, ..DisplayInfo::new(r"\.\DISPLAY1", "Own") };
            let other = DisplayInfo { adapter_name: adapter.into(), is_primary: primary, ..DisplayInfo::new(r"\.\DISPLAY2", "Other") };
            assert_eq!(is_main_screen(&[own, other]), expected, "{adapter} {primary}");
        }
    }

    #[test]
    fn a_mode_within_one_hertz_counts_as_applied() {
        let wanted = DisplayMode::new(1920, 1080, 144);
        assert!(is_mode_applied(Some(DisplayMode::new(1920, 1080, 143)), wanted));
        assert!(!is_mode_applied(Some(DisplayMode::new(1920, 1080, 142)), wanted));
        assert!(!is_mode_applied(None, wanted));
    }

    /// The provider on a PC with no displays and a settings file of its own in a temp folder.
    pub(crate) fn provider_with_own_settings_file() -> (MttVddProvider, Arc<crate::test_fakes::FakeBroker>, PathBuf, Arc<SettingsService>) {
        use crate::test_fakes::{FakeBroker, NoDisplays, temp_settings};
        let (settings, paths) = temp_settings();
        let file = paths.root.join("vdd_settings.xml");
        std::fs::write(&file, DEFAULT_XML).unwrap();
        let mut s = settings.get().unwrap();
        s.vdd_settings_path = Some(file.to_string_lossy().into_owned());
        settings.save(s).unwrap();
        let broker = Arc::new(FakeBroker::default());
        let provider = MttVddProvider::new(Arc::new(NoDisplays), broker.clone(), Arc::new(PnpDeviceLocator::new()), settings.clone(), paths);
        (provider, broker, file, settings)
    }

    #[test]
    fn initialize_backs_the_settings_file_up_and_a_session_without_edits_restores_nothing() {
        let (provider, broker, file, _) = provider_with_own_settings_file();
        provider.initialize().unwrap();

        let backups: Vec<_> = std::fs::read_dir(&provider.paths.backups_directory).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(backups.len(), 1);
        assert!(backups[0].starts_with("vdd_settings-") && backups[0].ends_with(".xml"), "{backups:?}");
        assert_eq!(std::fs::read_to_string(provider.paths.backups_directory.join(&backups[0])).unwrap(), DEFAULT_XML);
        assert_eq!(provider.settings_backup_path(), None, "nothing edited yet");

        // No display: the modes come from the file, and no mode can be applied.
        assert!(!provider.is_display_active().unwrap());
        assert_eq!(provider.supported_modes().unwrap().len(), 24);
        assert!(matches!(provider.set_mode(DisplayMode::new(1920, 1080, 60), &Cancel::new()), Err(Error::Optima(e)) if e.code == "VDD_NO_DISPLAY"));
        assert!(provider.is_available().unwrap());

        provider.restore_original_state().unwrap();
        assert_eq!(std::fs::read_to_string(file).unwrap(), DEFAULT_XML);
        assert!(broker.sent().is_empty());
    }

    // The crash-recovery marker names a backup and the file it came from; the next start copies it
    // back and then sends RELOAD_DRIVER to the real driver pipe. By hand only.
    #[test]
    #[ignore]
    fn a_marker_left_by_a_crash_puts_the_backup_back() {
        let (provider, _, file, _) = provider_with_own_settings_file();
        let backup = provider.paths.backups_directory.join("vdd_settings-1.xml");
        std::fs::write(&backup, "<vdd_settings/>").unwrap();
        std::fs::write(provider.marker_path(), format!("{}\r\n{}\r\n", backup.display(), file.display())).unwrap();
        provider.initialize().unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "<vdd_settings/>");
        assert!(!provider.marker_path().exists());
    }

    // Read-only: lists \\.\pipe\.
    #[test]
    fn the_pipe_list_can_be_read() {
        let _ = pipe_exists();
        assert!(std::fs::read_dir(r"\\.\pipe\").is_ok());
    }

    // Writes RELOAD_DRIVER to the real driver pipe: the driver reloads its settings. By hand only.
    #[test]
    #[ignore]
    fn reload_driver_reaches_the_real_driver() {
        assert!(write_pipe_direct(RELOAD_COMMAND).is_ok());
    }

    #[test]
    fn a_cancelled_session_stops_the_display_waits_at_once() {
        let (provider, ..) = provider_with_own_settings_file();
        let cancel = Cancel::new();
        cancel.cancel();
        let started = Instant::now();
        assert!(matches!(provider.wait_for_display_state(true, Duration::from_secs(10), &cancel), Err(Error::Cancelled)));
        assert!(matches!(provider.wait_for_advertised_mode(DisplayMode::new(1920, 1080, 240), Duration::from_secs(10), &cancel), Err(Error::Cancelled)));
        assert!(matches!(provider.verify_mode_applied(DisplayMode::new(1920, 1080, 240), &cancel), Err(Error::Cancelled)));
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
