//! WindowsWifiScanPause: holds one WLAN client session open for the length of a match and asks
//! each connected interface, through it, for media streaming mode and for background scanning off.
//! Media streaming mode is open to any program; Windows may refuse the scan setting to one without
//! administrator rights, and the hold says which it accepted.

use std::sync::Mutex;

use optima_core::abstractions::{WifiInterfaceHold, WifiScanPause};
use tracing::{debug, warn};

use crate::native::wlan::{self, WlanSession};

#[derive(Default)]
pub struct WindowsWifiScanPause {
    session: Mutex<Option<WlanSession>>,
}

impl WindowsWifiScanPause {
    pub fn new() -> Self {
        Self::default()
    }
}

impl WifiScanPause for WindowsWifiScanPause {
    fn hold(&self) -> Option<Vec<WifiInterfaceHold>> {
        let mut slot = self.session.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            match wlan::open() {
                Ok(s) => *slot = s,
                Err(e) => {
                    warn!(error = %e, "Wi-Fi session could not be opened");
                    return None;
                }
            }
        }
        let session = slot.as_ref()?;
        match wlan::connected_interfaces(session) {
            Ok(interfaces) => Some(
                interfaces
                    .into_iter()
                    .map(|(id, name)| WifiInterfaceHold {
                        name,
                        streaming_mode: wlan::set(session, id, wlan::MEDIA_STREAMING_MODE, true),
                        scan_paused: wlan::set(session, id, wlan::BACKGROUND_SCAN_ENABLED, false),
                    })
                    .collect(),
            ),
            Err(e) => {
                // The handle may have gone stale (the WLAN service restarted mid-match), and every
                // later call on it would fail the same way. Dropping it lets the next pass open a fresh one.
                warn!(error = %e, "Wi-Fi interfaces could not be listed");
                *slot = None;
                None
            }
        }
    }

    fn release(&self) {
        *self.session.lock().unwrap_or_else(|e| e.into_inner()) = None;
        debug!("Wi-Fi session closed");
    }
}
