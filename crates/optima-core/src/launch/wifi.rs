//! While the game is on screen, keeps Windows from scanning for other Wi-Fi networks, which it
//! does about once a minute even while connected and which shows as a regular ping spike in a
//! match (WifiScanService.cs). The requests belong to Optima's session with the WLAN service, so
//! closing it when the game leaves, the switch goes off or Optima closes takes them back, and a
//! crash takes them back with the process. That is why there is no ledger here.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tracing::{debug, info};

use super::{SettingsSource, crosses_in_game, every, lock, lock_within, on_presence};
use crate::abstractions::{Handler, WifiInterfaceHold, WifiScanPause};
use crate::error::Cancel;
use crate::monitoring::{GamePresence, GamePresenceService};

/// How often the requests are made again mid-match. A disconnect drops both, and Wi-Fi does drop
/// and reconnect, so an interface that came back is held again within this long.
pub const WIFI_SCAN_INTERVAL: Duration = Duration::from_secs(30);

/// What the Wi-Fi pause is doing right now, for the BOOST page. `has_wifi` is false when this PC
/// has no Wi-Fi at all; `interfaces` lists the connected ones Optima holds, with what Windows
/// accepted on each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiScanStatus {
    pub enabled: bool,
    pub game_on_screen: bool,
    pub has_wifi: bool,
    pub interfaces: Vec<WifiInterfaceHold>,
}

impl WifiScanStatus {
    /// Windows accepted at least one of the two requests on at least one interface.
    pub fn held(&self) -> bool {
        self.interfaces.iter().any(|i| i.streaming_mode || i.scan_paused)
    }
}

pub struct WifiScanService {
    wifi: Arc<dyn WifiScanPause>,
    presence: Arc<GamePresenceService>,
    settings: SettingsSource,
    interval: Duration,
    /// One pass at a time; true while a session with the WLAN service is open.
    open: Mutex<bool>,
    status: Mutex<WifiScanStatus>,
    handlers: Mutex<Vec<Handler<WifiScanStatus>>>,
    stop: Mutex<Option<Cancel>>,
    disposed: AtomicBool,
}

impl WifiScanService {
    pub fn new(wifi: Arc<dyn WifiScanPause>, presence: Arc<GamePresenceService>, settings: SettingsSource, interval: Duration) -> Self {
        Self {
            wifi,
            presence,
            settings,
            interval,
            open: Mutex::new(false),
            status: Mutex::new(WifiScanStatus { enabled: false, game_on_screen: false, has_wifi: true, interfaces: Vec::new() }),
            handlers: Mutex::default(),
            stop: Mutex::default(),
            disposed: AtomicBool::new(false),
        }
    }

    pub fn status(&self) -> WifiScanStatus {
        lock(&self.status).clone()
    }

    pub fn add_status_handler(&self, handler: Handler<WifiScanStatus>) {
        lock(&self.handlers).push(handler);
    }

    pub fn start(self: &Arc<Self>) {
        let mut stop = lock(&self.stop);
        if stop.is_some() {
            return;
        }
        let cancel = Cancel::new();
        *stop = Some(cancel.clone());
        on_presence(&self.presence, self, crosses_in_game, Self::sync);
        every(self, self.interval, &cancel, Self::sync);
    }

    /// One pass: hold every connected interface while the game is on screen, let go otherwise.
    pub fn sync(&self) {
        let mut open = lock(&self.open);
        let enabled = (self.settings)().is_some_and(|s| s.boost_wifi_scan_paused);
        let in_game = self.presence.current() == GamePresence::InGame;
        let mut has_wifi = true;
        let mut held = Vec::new();
        // Never after dispose: a session opened then would have nothing left to close it.
        if enabled && in_game && !self.disposed.load(Ordering::SeqCst) {
            *open = true;
            let interfaces = self.wifi.hold();
            has_wifi = interfaces.is_some();
            held = interfaces.unwrap_or_default();
            if held != lock(&self.status).interfaces {
                let said: Vec<String> = held
                    .iter()
                    .map(|i| {
                        format!(
                            "{} (streaming mode {}, background scan {})",
                            i.name,
                            if i.streaming_mode { "on" } else { "refused" },
                            if i.scan_paused { "off" } else { "refused" }
                        )
                    })
                    .collect();
                info!(interfaces = %if said.is_empty() { "no connected interface".to_string() } else { said.join("; ") }, "Wi-Fi held for the game");
            }
        } else {
            self.close(&mut open);
        }
        let status = WifiScanStatus { enabled, game_on_screen: in_game, has_wifi, interfaces: held };
        *lock(&self.status) = status.clone();
        for handler in lock(&self.handlers).iter() {
            handler(&status);
        }
    }

    fn close(&self, open: &mut bool) {
        if !*open {
            return;
        }
        self.wifi.release();
        *open = false;
        info!("Wi-Fi let go: Windows scans as usual again");
    }

    /// Bounded, as the other boosts are: a pass stuck in the WLAN service must not hold up the exit,
    /// and its session is not closed from under it. It ends with the process anyway.
    pub fn dispose(&self) {
        self.disposed.store(true, Ordering::SeqCst);
        if let Some(stop) = lock(&self.stop).take() {
            stop.cancel();
        }
        match lock_within(&self.open, Duration::from_secs(2)) {
            Some(mut open) => self.close(&mut open),
            None => debug!("Wi-Fi could not be let go on exit"),
        }
    }
}

impl Drop for WifiScanService {
    fn drop(&mut self) {
        self.dispose();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::fakes::*;
    use crate::models::{AppSettings, GameRuntimeState};

    fn hold(name: &str, streaming_mode: bool, scan_paused: bool) -> WifiInterfaceHold {
        WifiInterfaceHold { name: name.into(), streaming_mode, scan_paused }
    }

    struct FakeWifi {
        interfaces: Mutex<Option<Vec<WifiInterfaceHold>>>,
        holds: Mutex<usize>,
        releases: Mutex<usize>,
        open: Mutex<bool>,
    }

    impl Default for FakeWifi {
        fn default() -> Self {
            Self { interfaces: Mutex::new(Some(vec![hold("Wi-Fi 6E", true, false)])), holds: Mutex::default(), releases: Mutex::default(), open: Mutex::default() }
        }
    }

    impl WifiScanPause for FakeWifi {
        fn hold(&self) -> Option<Vec<WifiInterfaceHold>> {
            *self.holds.lock().unwrap() += 1;
            set(&self.open, true);
            get(&self.interfaces)
        }
        fn release(&self) {
            *self.releases.lock().unwrap() += 1;
            set(&self.open, false);
        }
    }

    struct Fixture {
        wifi: Arc<FakeWifi>,
        presence: Arc<GamePresenceService>,
        settings: Arc<Mutex<AppSettings>>,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                wifi: Arc::default(),
                presence: Arc::new(GamePresenceService::new(Arc::new(FakeProcessMonitor::default()))),
                settings: Arc::new(Mutex::new(AppSettings { boost_enabled: true, boost_wifi_scan_paused: true, ..Default::default() })),
            }
        }

        fn create(&self) -> WifiScanService {
            let settings = self.settings.clone();
            WifiScanService::new(self.wifi.clone(), self.presence.clone(), Box::new(move || Some(get(&settings).boost_effective())), WIFI_SCAN_INTERVAL)
        }

        fn game_on_screen(&self) {
            self.presence.apply_state(GameRuntimeState::Running, crate::json::unix_ticks_now());
        }

        fn game_leaves(&self) {
            // The presence service debounces an exit over several polls.
            for _ in 0..5 {
                if self.presence.current() != GamePresence::InGame {
                    break;
                }
                self.presence.apply_state(GameRuntimeState::NotRunning, crate::json::unix_ticks_now());
            }
        }
    }

    #[test]
    fn nothing_is_asked_of_windows_without_the_game() {
        let f = Fixture::new();
        let service = f.create();

        service.sync();

        assert_eq!(get(&f.wifi.holds), 0);
        assert_eq!(get(&f.wifi.releases), 0);
        assert!(!service.status().held());
    }

    #[test]
    fn with_the_game_on_screen_every_connected_interface_is_held_and_the_status_says_what_windows_accepted() {
        let f = Fixture::new();
        set(&f.wifi.interfaces, Some(vec![hold("Wi-Fi 6E", true, false), hold("USB Wi-Fi", false, true)]));
        f.game_on_screen();
        let service = f.create();

        service.sync();

        assert!(get(&f.wifi.open));
        let status = service.status();
        assert!(status.enabled && status.game_on_screen && status.has_wifi && status.held());
        assert_eq!(Some(status.interfaces), get(&f.wifi.interfaces));
    }

    #[test]
    fn each_pass_asks_again_so_an_interface_that_reconnected_is_held_again() {
        let f = Fixture::new();
        f.game_on_screen();
        let service = f.create();
        service.sync();

        set(&f.wifi.interfaces, Some(vec![]));
        service.sync();
        set(&f.wifi.interfaces, Some(vec![hold("Wi-Fi 6E", true, true)]));
        service.sync();

        assert_eq!(get(&f.wifi.holds), 3);
        assert!(service.status().held());
    }

    #[test]
    fn when_the_game_leaves_the_session_is_closed() {
        let f = Fixture::new();
        f.game_on_screen();
        let service = f.create();
        service.sync();

        f.game_leaves();
        service.sync();
        service.sync();

        assert!(!get(&f.wifi.open));
        // Closed once, not at every pass after.
        assert_eq!(get(&f.wifi.releases), 1);
        assert!(!service.status().held());
    }

    #[test]
    fn switched_off_mid_game_the_session_is_closed() {
        let f = Fixture::new();
        f.game_on_screen();
        let service = f.create();
        service.sync();

        f.settings.lock().unwrap().boost_wifi_scan_paused = false;
        service.sync();

        assert!(!get(&f.wifi.open));
        assert!(!service.status().enabled);
    }

    #[test]
    fn boost_off_keeps_the_switch_from_doing_anything() {
        let f = Fixture::new();
        f.settings.lock().unwrap().boost_enabled = false;
        f.game_on_screen();
        let service = f.create();

        service.sync();

        assert_eq!(get(&f.wifi.holds), 0);
        assert!(!service.status().enabled);
    }

    #[test]
    fn a_pc_without_wifi_says_so_and_holds_nothing() {
        let f = Fixture::new();
        set(&f.wifi.interfaces, None);
        f.game_on_screen();
        let service = f.create();

        service.sync();

        let status = service.status();
        assert!(!status.has_wifi);
        assert!(status.interfaces.is_empty());
        assert!(!status.held());
    }

    #[test]
    fn not_connected_over_wifi_holds_nothing_but_still_has_wifi() {
        let f = Fixture::new();
        set(&f.wifi.interfaces, Some(vec![]));
        f.game_on_screen();
        let service = f.create();

        service.sync();

        let status = service.status();
        assert!(status.has_wifi);
        assert!(status.interfaces.is_empty());
        assert!(!status.held());
    }

    #[test]
    fn an_interface_where_windows_refused_both_does_not_count_as_held() {
        let f = Fixture::new();
        set(&f.wifi.interfaces, Some(vec![hold("Wi-Fi", false, false)]));
        f.game_on_screen();
        let service = f.create();

        service.sync();

        assert_eq!(service.status().interfaces.len(), 1);
        assert!(!service.status().held());
    }

    #[test]
    fn closing_optima_closes_the_session_and_no_pass_after_opens_another() {
        let f = Fixture::new();
        f.game_on_screen();
        let service = f.create();
        service.sync();

        service.dispose();
        service.sync();

        assert!(!get(&f.wifi.open));
        assert_eq!(get(&f.wifi.holds), 1);
    }

    #[test]
    fn the_master_switch_off_turns_the_wifi_pause_off() {
        assert!(!AppSettings { boost_wifi_scan_paused: true, ..Default::default() }.boost_effective().boost_wifi_scan_paused);
        assert!(AppSettings { boost_enabled: true, boost_wifi_scan_paused: true, ..Default::default() }.boost_effective().boost_wifi_scan_paused);
    }
}
