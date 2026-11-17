//! StatusViewModel.cs: the environment status HOME shows and the rail's footer reads. Each row has
//! its own probe and none reads another's answer, so a refresh runs them side by side on worker
//! threads and costs the slowest instead of their sum. Rows reach the window through the event loop.
use std::sync::{Arc, Mutex};

use optima_core::abstractions::{DriverState, VirtualDisplayProvider};
use optima_core::models::{DisplayInfo, DisplayOverride, GameRuntimeState, GooglePlayGamesInstallation, InstalledGame};
use optima_core::monitoring::GamePresence;
use indexmap::IndexMap;
use slint::{ComponentHandle, Model, SharedString};

use crate::context::AppContext;
use crate::{MainWindow, StatusState};

#[allow(dead_code, reason = "Unknown is the rows' state before their first probe, set in ui/shell/state.slint")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusKind {
    Unknown = 0,
    Good = 1,
    Warning = 2,
    Bad = 3,
}

const GOOGLE_PLAY_GAMES: usize = 0;
const CRITICAL_OPS: usize = 1;
const VIRTUAL_DISPLAY: usize = 2;
const VIRTUALIZATION: usize = 3;
const DISPLAY: usize = 4;

pub struct Status {
    ctx: Arc<AppContext>,
    ui: slint::Weak<MainWindow>,
    last_driver_state: Mutex<Option<DriverState>>,
    pub detected_game: Mutex<Option<InstalledGame>>,
    pub detected_platform: Mutex<Option<GooglePlayGamesInstallation>>,
}

/// DisplayPresentation.CustomName: the name the user gave a display, if any.
pub fn custom_name(display: &DisplayInfo, overrides: &IndexMap<String, DisplayOverride>) -> Option<String> {
    let key = if display.device_path.is_empty() { &display.device_name } else { &display.device_path };
    overrides.get(key).and_then(|o| o.custom_name.clone()).filter(|n| !n.trim().is_empty())
}

pub fn virtual_display_row(driver: DriverState, active: Option<bool>) -> (String, StatusKind) {
    match (driver, active) {
        (DriverState::Installed, Some(true)) => ("ACTIVE".into(), StatusKind::Good),
        (DriverState::Installed, _) => ("READY".into(), StatusKind::Good),
        (DriverState::NotInstalledPackageAvailable, _) => ("NOT INSTALLED".into(), StatusKind::Warning),
        (DriverState::NotInstalledNoPackage, _) => ("NO DRIVER".into(), StatusKind::Warning),
    }
}

impl Status {
    pub fn new(ctx: Arc<AppContext>, ui: slint::Weak<MainWindow>) -> Arc<Self> {
        let status = Arc::new(Self {
            ctx,
            ui,
            last_driver_state: Mutex::default(),
            detected_game: Mutex::default(),
            detected_platform: Mutex::default(),
        });
        let me = Arc::downgrade(&status);
        status.ctx.presence.add_presence_handler(Box::new(move |change| {
            if let Some(me) = me.upgrade() {
                me.set_game_running(change.current == GamePresence::InGame);
            }
        }));
        status
    }

    fn set(&self, row: usize, value: String, kind: StatusKind) {
        let _ = self.ui.upgrade_in_event_loop(move |ui| {
            let rows = ui.global::<StatusState>().get_rows();
            if let Some(mut r) = rows.row_data(row) {
                r.value = SharedString::from(value);
                r.kind = kind as i32;
                rows.set_row_data(row, r);
            }
        });
    }

    fn set_game_running(&self, running: bool) {
        let _ = self.ui.upgrade_in_event_loop(move |ui| ui.global::<StatusState>().set_game_running(running));
    }

    /// Every row, each probe on a thread of its own. Returns at once.
    pub fn refresh(self: &Arc<Self>) {
        let jobs: [fn(&Status); 4] = [Self::refresh_detection, Self::refresh_driver_and_display, Self::refresh_virtualization, Self::refresh_game_state];
        for job in jobs {
            let me = self.clone();
            std::thread::spawn(move || job(&me));
        }
    }

    /// The rows that change while Optima runs: the virtual display, the display mode, the game.
    pub fn refresh_live(&self) {
        self.refresh_virtual_display();
        self.refresh_display_readout();
        self.set_game_running(self.ctx.presence.current() == GamePresence::InGame);
    }

    fn refresh_detection(&self) {
        let platform = match self.ctx.detector.detect_platform() {
            Ok(p) => p,
            Err(e) => return tracing::error!(error = %e, "Status refresh failed"),
        };
        let (value, kind) = match &platform {
            None => ("NOT FOUND", StatusKind::Bad),
            Some(p) if p.service_running => ("READY", StatusKind::Good),
            Some(_) => ("INSTALLED", StatusKind::Good),
        };
        self.set(GOOGLE_PLAY_GAMES, value.into(), kind);
        *self.detected_platform.lock().unwrap() = platform;

        let game = self.ctx.detector.detect_target_game().unwrap_or_else(|e| {
            tracing::error!(error = %e, "Status refresh failed");
            None
        });
        let (value, kind) = if game.is_none() { ("NOT INSTALLED", StatusKind::Bad) } else { ("INSTALLED", StatusKind::Good) };
        self.set(CRITICAL_OPS, value.into(), kind);
        *self.detected_game.lock().unwrap() = game;
    }

    /// One after the other: both rows talk to the virtual display provider.
    fn refresh_driver_and_display(&self) {
        match self.ctx.driver.state() {
            Ok(state) => *self.last_driver_state.lock().unwrap() = Some(state),
            Err(e) => tracing::error!(error = %e, "Status refresh failed"),
        }
        self.refresh_virtual_display();
        self.refresh_display_readout();
    }

    fn refresh_virtualization(&self) {
        match self.ctx.system_info.virtualization_state() {
            Ok(v) => {
                let on = v.hypervisor_present == Some(true) || v.firmware_virtualization_enabled == Some(true);
                self.set(VIRTUALIZATION, if on { "ENABLED" } else { "DISABLED" }.into(), if on { StatusKind::Good } else { StatusKind::Bad });
            }
            Err(e) => tracing::error!(error = %e, "Status refresh failed"),
        }
    }

    fn refresh_game_state(&self) {
        match self.ctx.process_monitor.game_state() {
            Ok(state) => self.set_game_running(state == GameRuntimeState::Running),
            Err(e) => tracing::error!(error = %e, "Status refresh failed"),
        }
    }

    fn refresh_virtual_display(&self) {
        let known = *self.last_driver_state.lock().unwrap();
        let driver = match known.map(Ok).unwrap_or_else(|| self.ctx.driver.state()) {
            Ok(d) => d,
            Err(e) => return tracing::debug!(error = %e, "Live status refresh failed"),
        };
        *self.last_driver_state.lock().unwrap() = Some(driver);
        let active = (driver == DriverState::Installed).then(|| self.ctx.virtual_display.is_display_active().unwrap_or(false));
        let (value, kind) = virtual_display_row(driver, active);
        self.set(VIRTUAL_DISPLAY, value, kind);
    }

    fn refresh_display_readout(&self) {
        let overrides = self.ctx.settings.get().display_overrides;
        match self.ctx.virtual_display.display_info() {
            Ok(Some(info)) => {
                let name = custom_name(&info, &overrides).unwrap_or_else(|| "virtual".into());
                let value = if info.current_mode.is_valid() { format!("{} on {name}", info.current_mode) } else { format!("idle on {name}") };
                self.set(DISPLAY, value, StatusKind::Good);
            }
            Ok(None) => match self.ctx.system_info.inventory() {
                Ok(inventory) => {
                    let primary = inventory.displays.iter().find(|d| d.is_primary).or_else(|| inventory.displays.iter().find(|d| d.is_active));
                    match primary {
                        Some(d) => {
                            let name = custom_name(d, &overrides).unwrap_or_else(|| "primary".into());
                            self.set(DISPLAY, format!("{} on {name}", d.current_mode), StatusKind::Good);
                        }
                        None => self.set(DISPLAY, "UNKNOWN".into(), StatusKind::Warning),
                    }
                }
                Err(e) => tracing::debug!(error = %e, "Live status refresh failed"),
            },
            Err(e) => tracing::debug!(error = %e, "Live status refresh failed"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_virtual_display_row_says_what_the_driver_allows() {
        assert_eq!(virtual_display_row(DriverState::Installed, Some(true)), ("ACTIVE".into(), StatusKind::Good));
        assert_eq!(virtual_display_row(DriverState::Installed, Some(false)), ("READY".into(), StatusKind::Good));
        assert_eq!(virtual_display_row(DriverState::NotInstalledPackageAvailable, None), ("NOT INSTALLED".into(), StatusKind::Warning));
        assert_eq!(virtual_display_row(DriverState::NotInstalledNoPackage, None), ("NO DRIVER".into(), StatusKind::Warning));
    }

    #[test]
    fn a_display_is_named_by_its_path_then_its_device() {
        let display = DisplayInfo { device_path: "path-1".into(), ..DisplayInfo::new(r"\\.\DISPLAY1", "Desk monitor") };
        let mut overrides = IndexMap::new();
        overrides.insert("path-1".to_string(), DisplayOverride { custom_name: Some("Desk".into()), ..Default::default() });
        assert_eq!(custom_name(&display, &overrides).as_deref(), Some("Desk"));
        let unnamed = DisplayInfo { device_path: String::new(), ..display };
        assert_eq!(custom_name(&unnamed, &overrides), None);
    }
}
