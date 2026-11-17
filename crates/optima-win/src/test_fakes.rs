//! Hand-written fakes for the tests (tests/Optima.Tests/Launch/Fakes.cs and the cleaner's broker).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use optima_core::abstractions::{DisplayService, ElevationBroker, ElevationStartFailure, Handler};
use optima_core::configuration::{AppPaths, JsonStore, SettingsService};
use optima_core::error::{Cancel, Result};
use optima_core::ipc::{IpcArgs, IpcEvent, IpcRequest, IpcResponse};
use optima_core::models::{DisplayInfo, DisplayMode};

/// An elevated helper that is there or is not. A prompt (a start asked for while it is not there)
/// connects it only when `connect_on_prompt` says the prompt is accepted.
#[derive(Default)]
pub struct FakeBroker {
    pub connected: AtomicBool,
    pub connect_on_prompt: AtomicBool,
    pub last_failure: Mutex<ElevationStartFailure>,
    /// What every request answers with.
    pub reply: Mutex<IpcArgs>,
    prompts: AtomicU32,
    sent: Mutex<Vec<IpcRequest>>,
    handlers: Mutex<Vec<Handler<IpcEvent>>>,
}

impl FakeBroker {
    pub fn set_connected(&self, value: bool) {
        self.connected.store(value, Ordering::SeqCst);
    }

    pub fn prompts(&self) -> u32 {
        self.prompts.load(Ordering::SeqCst)
    }

    pub fn sent(&self) -> Vec<IpcRequest> {
        self.sent.lock().unwrap().clone()
    }

    pub fn raise(&self, event: IpcEvent) {
        for h in self.handlers.lock().unwrap().iter() {
            h(&event);
        }
    }
}

impl ElevationBroker for FakeBroker {
    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    fn last_start_failure(&self) -> ElevationStartFailure {
        *self.last_failure.lock().unwrap()
    }

    fn current_process_is_elevated(&self) -> bool {
        false
    }

    fn ensure_started(&self, _cancel: &Cancel) -> Result<bool> {
        if !self.is_connected() {
            self.prompts.fetch_add(1, Ordering::SeqCst);
            if self.connect_on_prompt.load(Ordering::SeqCst) {
                self.set_connected(true);
            }
        }
        Ok(self.is_connected())
    }

    fn send(&self, request: IpcRequest, _cancel: &Cancel) -> Result<IpcResponse> {
        self.sent.lock().unwrap().push(request);
        Ok(IpcResponse { success: self.is_connected(), data: self.reply.lock().unwrap().clone(), ..Default::default() })
    }

    fn add_event_handler(&self, handler: Handler<IpcEvent>) {
        self.handlers.lock().unwrap().push(handler);
    }
}

/// A PC with no displays.
pub struct NoDisplays;

impl DisplayService for NoDisplays {
    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        Ok(Vec::new())
    }
    fn supported_modes(&self, _device_name: &str) -> Result<Vec<DisplayMode>> {
        Ok(Vec::new())
    }
    fn apply_mode(&self, _device_name: &str, _mode: DisplayMode) -> Result<()> {
        Ok(())
    }
    fn saved_mode(&self, _device_name: &str) -> Result<Option<DisplayMode>> {
        Ok(None)
    }
    fn make_primary(&self, _device_name: &str) -> Result<()> {
        Ok(())
    }
    fn attach_to_desktop(&self, _adapter_name_contains: &str) -> Result<bool> {
        Ok(false)
    }
    fn capture_topology(&self) -> Result<String> {
        Ok(String::new())
    }
    fn restore_topology(&self, _topology: &str) -> Result<()> {
        Ok(())
    }
}

/// Settings in a fresh data folder of their own (left in %TEMP%; nothing in it matters).
pub fn temp_settings() -> (Arc<SettingsService>, AppPaths) {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let root: PathBuf = std::env::temp_dir().join(format!("optima-win-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
    let paths = AppPaths::new(root);
    paths.ensure_created().unwrap();
    (Arc::new(SettingsService::new(&paths, &JsonStore::new())), paths)
}
