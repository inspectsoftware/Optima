//! An in-memory virtual display for tests and developer mode (MockVirtualDisplayProvider.cs): the
//! whole state machine, with a failure that can be injected into one named operation.

use std::sync::Mutex;

use tracing::info;

use optima_core::abstractions::{DriverCapabilities, VirtualDisplayProvider};
use optima_core::error::{Cancel, Error, Result, UserFriendlyError};
use optima_core::models::{DisplayInfo, DisplayMode};
use optima_core::text;

pub const NAME: &str = "Mock virtual display";

struct State {
    initialized: bool,
    created: bool,
    enabled: bool,
    enabled_initially: bool,
    mode: DisplayMode,
    initial_mode: DisplayMode,
}

pub struct MockVirtualDisplayProvider {
    state: Mutex<State>,
    /// The operation (by method name: "initialize", "enable_display", ...) that fails.
    pub fail_operation: Mutex<Option<String>>,
    pub modes: Mutex<Vec<DisplayMode>>,
}

impl Default for MockVirtualDisplayProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl MockVirtualDisplayProvider {
    pub fn new() -> Self {
        let m = DisplayMode::new;
        Self {
            state: Mutex::new(State {
                initialized: false,
                created: false,
                enabled: false,
                enabled_initially: false,
                mode: m(1920, 1080, 60),
                initial_mode: m(1920, 1080, 60),
            }),
            fail_operation: Mutex::new(None),
            modes: Mutex::new(vec![
                m(1920, 1080, 60), m(1920, 1080, 144), m(1920, 1080, 165), m(1920, 1080, 240),
                m(2560, 1440, 60), m(2560, 1440, 144), m(2560, 1440, 165), m(2560, 1440, 240),
            ]),
        }
    }

    fn maybe_fail(&self, operation: &str) -> Result<()> {
        match &*self.fail_operation.lock().unwrap() {
            Some(op) if text::eq_ignore_case(op, operation) => Err(Error::other(format!("Mock failure injected in {operation}."))),
            _ => Ok(()),
        }
    }

    fn ensure_initialized(&self) -> Result<()> {
        if self.state.lock().unwrap().initialized { Ok(()) } else { Err(Error::other("initialize must be called first.")) }
    }
}

impl VirtualDisplayProvider for MockVirtualDisplayProvider {
    fn name(&self) -> &str {
        NAME
    }

    fn is_available(&self) -> Result<bool> {
        Ok(true)
    }

    fn capabilities(&self) -> Result<DriverCapabilities> {
        Ok(DriverCapabilities {
            supports_custom_modes: true,
            supports_refresh_rate_change: true,
            supports_gpu_pinning: false,
            supports_enable_disable: true,
            requires_elevation: false,
            ..Default::default()
        })
    }

    fn initialize(&self) -> Result<()> {
        self.maybe_fail("initialize")?;
        let mut s = self.state.lock().unwrap();
        s.initialized = true;
        s.enabled_initially = s.enabled;
        s.initial_mode = s.mode;
        info!("Mock virtual display initialized");
        Ok(())
    }

    fn create_display(&self) -> Result<()> {
        self.maybe_fail("create_display")?;
        self.ensure_initialized()?;
        self.state.lock().unwrap().created = true;
        info!("Virtual display created (mock)");
        Ok(())
    }

    fn enable_display(&self, _: &Cancel) -> Result<()> {
        self.maybe_fail("enable_display")?;
        self.ensure_initialized()?;
        let mut s = self.state.lock().unwrap();
        s.created = true;
        s.enabled = true;
        info!("Virtual display enabled (mock)");
        Ok(())
    }

    fn disable_display(&self) -> Result<()> {
        self.maybe_fail("disable_display")?;
        self.state.lock().unwrap().enabled = false;
        info!("Virtual display disabled (mock)");
        Ok(())
    }

    fn set_resolution(&self, width: i32, height: i32) -> Result<()> {
        super::set_resolution_keeping_rate(self, width, height)
    }

    fn set_refresh_rate(&self, refresh_rate: i32) -> Result<()> {
        super::set_refresh_rate_keeping_size(self, refresh_rate)
    }

    fn set_mode(&self, mode: DisplayMode, _: &Cancel) -> Result<()> {
        self.maybe_fail("set_mode")?;
        let mut s = self.state.lock().unwrap();
        if !s.enabled {
            return Err(Error::other("The virtual display is not enabled."));
        }
        if !self.modes.lock().unwrap().contains(&mode) {
            return Err(Error::optima(UserFriendlyError::new(
                "DISPLAY_MODE_UNSUPPORTED",
                &format!("{mode} is not supported by the mock driver."),
                "The requested mode is not in the mock driver's mode list.",
                &[],
            )));
        }
        s.mode = mode;
        info!("Resolution applied (mock): {mode}");
        Ok(())
    }

    fn supported_modes(&self) -> Result<Vec<DisplayMode>> {
        Ok(self.modes.lock().unwrap().clone())
    }

    fn current_mode(&self) -> Result<Option<DisplayMode>> {
        let s = self.state.lock().unwrap();
        Ok(s.enabled.then_some(s.mode))
    }

    fn is_display_active(&self) -> Result<bool> {
        let s = self.state.lock().unwrap();
        Ok(s.created && s.enabled)
    }

    fn display_info(&self) -> Result<Option<DisplayInfo>> {
        let s = self.state.lock().unwrap();
        Ok(s.enabled.then(|| DisplayInfo {
            adapter_name: "Mock Virtual Display Adapter".into(),
            current_mode: s.mode,
            is_active: true,
            ..DisplayInfo::new(r"\\.\MOCKDISPLAY1", "Mock Virtual Display")
        }))
    }

    fn restore_original_state(&self) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        s.enabled = s.enabled_initially;
        s.mode = s.initial_mode;
        info!("Mock virtual display state restored");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> MockVirtualDisplayProvider {
        let p = MockVirtualDisplayProvider::new();
        p.initialize().unwrap();
        p
    }

    #[test]
    fn full_lifecycle_enable_set_mode_disable() {
        let p = ready();
        p.enable_display(&Cancel::new()).unwrap();
        assert!(p.is_display_active().unwrap());

        p.set_mode(DisplayMode::new(1920, 1080, 240), &Cancel::new()).unwrap();
        assert_eq!(p.current_mode().unwrap(), Some(DisplayMode::new(1920, 1080, 240)));

        p.disable_display().unwrap();
        assert!(!p.is_display_active().unwrap());
        assert_eq!(p.current_mode().unwrap(), None);
    }

    #[test]
    fn set_mode_before_enable_fails() {
        assert!(matches!(ready().set_mode(DisplayMode::new(1920, 1080, 240), &Cancel::new()), Err(Error::Other(_))));
    }

    #[test]
    fn set_mode_unsupported_mode_is_a_friendly_error() {
        let p = ready();
        p.enable_display(&Cancel::new()).unwrap();
        match p.set_mode(DisplayMode::new(640, 480, 999), &Cancel::new()) {
            Err(Error::Optima(e)) => assert_eq!(e.code, "DISPLAY_MODE_UNSUPPORTED"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn enable_without_initialize_fails() {
        assert!(MockVirtualDisplayProvider::new().enable_display(&Cancel::new()).is_err());
    }

    #[test]
    fn restore_original_state_reverts_to_the_state_at_initialize() {
        let p = ready(); // captured state: disabled
        p.enable_display(&Cancel::new()).unwrap();
        p.set_mode(DisplayMode::new(2560, 1440, 165), &Cancel::new()).unwrap();

        p.restore_original_state().unwrap();

        assert!(!p.is_display_active().unwrap());
    }

    #[test]
    fn failure_injection_fails_the_named_operation() {
        let p = MockVirtualDisplayProvider::new();
        *p.fail_operation.lock().unwrap() = Some("Enable_Display".into());
        p.initialize().unwrap();
        assert!(p.enable_display(&Cancel::new()).is_err());
    }

    #[test]
    fn set_resolution_keeps_the_current_refresh_rate() {
        let p = ready();
        p.enable_display(&Cancel::new()).unwrap();
        p.set_mode(DisplayMode::new(1920, 1080, 240), &Cancel::new()).unwrap();

        p.set_resolution(2560, 1440).unwrap();

        assert_eq!(p.current_mode().unwrap(), Some(DisplayMode::new(2560, 1440, 240)));
        p.set_refresh_rate(144).unwrap();
        assert_eq!(p.current_mode().unwrap(), Some(DisplayMode::new(2560, 1440, 144)));
    }
}
