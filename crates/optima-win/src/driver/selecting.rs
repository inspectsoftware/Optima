//! Routes the virtual display calls to the configured provider (SelectingVirtualDisplayProvider.cs):
//! "Auto" is the real driver, and in developer mode falls back to the mock when the driver is not
//! there; "MttVdd" / "Mock" force one. The choice is made on first use and again after a settings
//! change (the app calls `settings_changed` where C# listened to SettingsChanged).

use std::sync::{Arc, Mutex};

use tracing::info;

use optima_core::abstractions::{DriverCapabilities, VirtualDisplayMaintenance, VirtualDisplayProvider};
use optima_core::configuration::SettingsService;
use optima_core::error::{Cancel, Result};
use optima_core::models::{DisplayInfo, DisplayMode};

use super::{MockVirtualDisplayProvider, MttVddProvider};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Choice {
    Real,
    Mock,
}

pub struct SelectingVirtualDisplayProvider {
    real: Arc<MttVddProvider>,
    mock: Arc<MockVirtualDisplayProvider>,
    settings: Arc<SettingsService>,
    selected: Mutex<Option<Choice>>,
}

impl SelectingVirtualDisplayProvider {
    pub fn new(real: Arc<MttVddProvider>, mock: Arc<MockVirtualDisplayProvider>, settings: Arc<SettingsService>) -> Self {
        Self { real, mock, settings, selected: Mutex::new(None) }
    }

    /// Settings changed: choose again on next use.
    pub fn settings_changed(&self) {
        *self.selected.lock().unwrap() = None;
    }

    fn provider(&self, choice: Choice) -> &dyn VirtualDisplayProvider {
        match choice {
            Choice::Real => self.real.as_ref(),
            Choice::Mock => self.mock.as_ref(),
        }
    }

    fn choose(&self) -> Result<Choice> {
        // Held while choosing, so two first uses agree on one provider.
        let mut selected = self.selected.lock().unwrap();
        if let Some(choice) = *selected {
            return Ok(choice);
        }
        let settings = self.settings.get()?;
        let choice = match settings.virtual_display_provider.to_uppercase().as_str() {
            "MTTVDD" => Choice::Real,
            "MOCK" => Choice::Mock,
            // The stand-in is a developer's tool. For a player without the driver it reported a
            // display that was "active" and modes that "applied" while nothing existed; the real
            // provider says what is true, that the driver is not installed.
            _ if !settings.developer_mode || self.real.is_available()? => Choice::Real,
            _ => Choice::Mock,
        };
        info!("Virtual display provider selected: {}", self.provider(choice).name());
        *selected = Some(choice);
        Ok(choice)
    }

    pub fn active_provider(&self) -> Result<&dyn VirtualDisplayProvider> {
        Ok(self.provider(self.choose()?))
    }
}

impl VirtualDisplayMaintenance for SelectingVirtualDisplayProvider {
    /// The real driver reloads; the mock has nothing that can get stuck.
    fn reload_driver(&self) -> Result<()> {
        match self.choose()? {
            Choice::Real => self.real.reload_driver(),
            Choice::Mock => Ok(()),
        }
    }
}

impl VirtualDisplayProvider for SelectingVirtualDisplayProvider {
    fn name(&self) -> &str {
        match *self.selected.lock().unwrap() {
            Some(choice) => self.provider(choice).name(),
            None => "(not selected yet)",
        }
    }

    fn is_available(&self) -> Result<bool> {
        self.active_provider()?.is_available()
    }

    fn capabilities(&self) -> Result<DriverCapabilities> {
        self.active_provider()?.capabilities()
    }

    fn initialize(&self) -> Result<()> {
        self.active_provider()?.initialize()
    }

    fn create_display(&self) -> Result<()> {
        self.active_provider()?.create_display()
    }

    fn enable_display(&self, cancel: &Cancel) -> Result<()> {
        self.active_provider()?.enable_display(cancel)
    }

    fn disable_display(&self) -> Result<()> {
        self.active_provider()?.disable_display()
    }

    fn set_resolution(&self, width: i32, height: i32) -> Result<()> {
        self.active_provider()?.set_resolution(width, height)
    }

    fn set_refresh_rate(&self, refresh_rate: i32) -> Result<()> {
        self.active_provider()?.set_refresh_rate(refresh_rate)
    }

    fn set_mode(&self, mode: DisplayMode, cancel: &Cancel) -> Result<()> {
        self.active_provider()?.set_mode(mode, cancel)
    }

    fn supported_modes(&self) -> Result<Vec<DisplayMode>> {
        self.active_provider()?.supported_modes()
    }

    fn current_mode(&self) -> Result<Option<DisplayMode>> {
        self.active_provider()?.current_mode()
    }

    fn is_display_active(&self) -> Result<bool> {
        self.active_provider()?.is_display_active()
    }

    fn display_info(&self) -> Result<Option<DisplayInfo>> {
        self.active_provider()?.display_info()
    }

    fn restore_original_state(&self) -> Result<()> {
        self.active_provider()?.restore_original_state()
    }

    fn device_was_enabled_initially(&self) -> bool {
        self.selected.lock().unwrap().is_some_and(|c| self.provider(c).device_was_enabled_initially())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::mtt_vdd::tests::provider_with_own_settings_file;

    #[test]
    fn the_setting_picks_the_provider_and_a_change_picks_again() {
        let (real, _, _, settings) = provider_with_own_settings_file();
        let selecting = SelectingVirtualDisplayProvider::new(Arc::new(real), Arc::new(MockVirtualDisplayProvider::new()), settings.clone());
        assert_eq!(selecting.name(), "(not selected yet)");

        // Auto outside developer mode is the real driver, whether it is there or not.
        assert!(selecting.capabilities().unwrap().requires_elevation);
        assert_eq!(selecting.name(), super::super::mtt_vdd::NAME);

        settings.update(|s| AppSettings { virtual_display_provider: "mock".into(), ..s }).unwrap();
        assert_eq!(selecting.name(), super::super::mtt_vdd::NAME, "kept until told the settings changed");
        selecting.settings_changed();
        assert!(!selecting.capabilities().unwrap().requires_elevation);
        assert_eq!(selecting.name(), super::super::mock::NAME);
        selecting.reload_driver().unwrap();
    }

    use optima_core::models::AppSettings;
}
