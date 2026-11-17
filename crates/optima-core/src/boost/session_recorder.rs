//! Which Boost switches did something during a session (BoostSessionRecorder.cs), and the record
//! the session history keeps of it.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::launch::{BackgroundDemotionStatus, GameExtrasStatus, PriorityGuardStatus, TimerResolutionStatus, WifiScanStatus};
use crate::models::AppSettings;

/// One Boost switch as the session history knows it: the stored key, the name the page shows,
/// and where its switch is in the settings.
pub struct BoostFeature {
    pub key: &'static str,
    pub name: &'static str,
    pub is_on: fn(&AppSettings) -> bool,
}

/// BoostFeatures: every switch's key.
pub mod features {
    pub const PRIORITY: &str = "priority";
    pub const STANDBY: &str = "standby";
    pub const TIMER: &str = "timer";
    pub const DEMOTE: &str = "demote";
    pub const WIFI: &str = "wifi";
    pub const CORES: &str = "cores";
    pub const PLACEMENT: &str = "placement";
    pub const POWER_FLOOR: &str = "powerFloor";
    pub const GPU: &str = "gpu";
    pub const GPU_PRIORITY: &str = "gpuPriority";
}

/// Every Boost switch, in the order of the BOOST page's cards.
pub const ALL_FEATURES: [BoostFeature; 10] = [
    BoostFeature { key: features::PRIORITY, name: "Priority guard", is_on: |s| s.boost_priority_guard_enabled },
    BoostFeature { key: features::STANDBY, name: "Memory cleaner", is_on: |s| s.boost_standby_cleaner_enabled },
    BoostFeature { key: features::TIMER, name: "Timer resolution", is_on: |s| s.boost_timer_resolution_enabled },
    BoostFeature { key: features::DEMOTE, name: "Programs held back", is_on: |s| s.boost_demote_background_enabled },
    BoostFeature { key: features::WIFI, name: "Wi-Fi scans paused", is_on: |s| s.boost_wifi_scan_paused },
    BoostFeature { key: features::CORES, name: "Core parking off", is_on: |s| s.boost_keep_cores_awake },
    BoostFeature { key: features::PLACEMENT, name: "Best cores for the game", is_on: |s| s.boost_core_placement },
    BoostFeature { key: features::POWER_FLOOR, name: "Power floor", is_on: |s| s.boost_power_floor },
    BoostFeature { key: features::GPU, name: "High-performance adapter", is_on: |s| s.boost_gpu_high_performance },
    BoostFeature { key: features::GPU_PRIORITY, name: "Higher GPU priority", is_on: |s| s.boost_gpu_priority_high },
];

/// What Boost had on during one saved session, and which of those switches actually did something
/// in it. Kept apart because a switch can be on and still do nothing (cores already unparked, the
/// card refusing a priority, no helper); such a session tells nothing about the switch either way.
/// Stored as the sessions.db `boost` column: `{"Player":"","On":[],"Applied":[]}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct BoostSessionRecord {
    /// Who was tracked when the session ended (`player_key`), so one player's sessions are compared with each other only.
    pub player: String,
    /// The feature keys whose switch was on, with the master switch on as well.
    pub on: Vec<String>,
    /// Of `on`, the ones whose service reported itself working during the session.
    pub applied: Vec<String>,
}

#[derive(Default)]
struct State {
    now: HashMap<String, bool>,
    seen: HashSet<String>,
    recording: bool,
    on_at_begin: Option<HashSet<&'static str>>,
    purges: Option<i32>,
}

/// Remembers which switches did something during the session the launch is running. The statuses
/// at the session's end are no good for this (the game has left and every boost has let go), so
/// each status change is watched as it happens: a switch counts as applied if its service reported
/// itself working at any point between `begin` and `end`, or already was when the session began.
#[derive(Default)]
pub struct BoostSessionRecorder {
    state: Mutex<State>,
}

/// The tracked player as one string: the account id when there is one, the name otherwise, empty
/// when nobody is tracked.
pub fn player_key(settings: &AppSettings) -> String {
    match settings.player_account_id {
        Some(id) if id > 0 => id.to_string(),
        _ => settings.player_ign.trim().to_lowercase(),
    }
}

/// The keys a tracked player's sessions can carry: the id and the name both. A player tracked
/// while the stats lookup was down is stored under the name until the id is found.
pub fn player_keys(settings: &AppSettings) -> Vec<String> {
    let key = player_key(settings);
    let name = settings.player_ign.trim().to_lowercase();
    if !name.is_empty() && name != key { vec![key, name] } else { vec![key] }
}

fn on_in(settings: &AppSettings) -> Vec<&'static str> {
    let effective = settings.boost_effective();
    ALL_FEATURES.iter().filter(|f| (f.is_on)(&effective)).map(|f| f.key).collect()
}

impl BoostSessionRecorder {
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Starts a session's record, with what is already working counted in. The switches on now are
    /// kept, so one turned on or off while the game ran is known at `end`.
    pub fn begin(&self, settings: Option<&AppSettings>) {
        let mut s = self.state();
        s.on_at_begin = settings.map(|settings| on_in(settings).into_iter().collect());
        let working: Vec<String> = s.now.iter().filter(|(_, on)| **on).map(|(k, _)| k.clone()).collect();
        s.seen.clear();
        s.seen.extend(working);
        s.recording = true;
    }

    /// Whether one switch's service is doing something right now.
    pub fn observe(&self, feature: &str, applied: bool) {
        Self::observe_in(&mut self.state(), feature, applied);
    }

    fn observe_in(s: &mut State, feature: &str, applied: bool) {
        s.now.insert(feature.to_string(), applied);
        if applied && s.recording {
            s.seen.insert(feature.to_string());
        }
    }

    // The same tests the BOOST page's pills use for "working". The guard stands down while an Optima
    // session keeps the priority itself, and every saved session is one, so it only counts when it held.
    pub fn observe_priority_guard(&self, status: &PriorityGuardStatus) {
        self.observe(features::PRIORITY, status.enabled && !status.session_owned && status.process_count > 0);
    }

    pub fn observe_timer(&self, status: &TimerResolutionStatus) {
        self.observe(features::TIMER, status.enabled && status.holding);
    }

    pub fn observe_demotion(&self, status: &BackgroundDemotionStatus) {
        self.observe(features::DEMOTE, status.enabled && status.process_count > 0);
    }

    pub fn observe_wifi(&self, status: &WifiScanStatus) {
        self.observe(features::WIFI, status.enabled && status.held());
    }

    /// Cores already awake (a High Performance plan) and a power floor the plan already has are
    /// left out on purpose: the sessions with the switch off had the same, so they are not "with" it.
    pub fn observe_extras(&self, status: &GameExtrasStatus) {
        let mut s = self.state();
        Self::observe_in(&mut s, features::CORES, status.cores_enabled && status.cores_held);
        Self::observe_in(&mut s, features::PLACEMENT, status.placement_enabled && status.placement_applied);
        Self::observe_in(&mut s, features::POWER_FLOOR, status.power_floor_enabled && status.power_floor_held);
        Self::observe_in(&mut s, features::GPU, status.gpu_enabled && status.gpu_applied && !status.gpu_already_set);
        Self::observe_in(&mut s, features::GPU_PRIORITY, status.gpu_priority_enabled && status.gpu_priority_raised > 0);
    }

    /// The memory cleaner, from its state and the helper's count of purges. Running is not enough:
    /// with plenty of free memory it watches a whole match and never purges, as a session with it
    /// off does too. So it counts only when the count goes up while it runs.
    pub fn observe_cleaner(&self, running: bool, purges: i32) {
        let mut s = self.state();
        let purged = s.purges.is_some_and(|before| purges > before);
        s.purges = Some(purges);
        Self::observe_in(&mut s, features::STANDBY, running && purged);
    }

    /// Ends the record and returns it. None without settings: a session whose switches are not
    /// known is left out, not counted as all off. A switch on at one end and off at the other is
    /// in `on` but never in `applied`: the session was partly with it and partly without.
    pub fn end(&self, settings: Option<&AppSettings>) -> Option<BoostSessionRecord> {
        let mut s = self.state();
        s.recording = false;
        let settings = settings?;
        let at_end = on_in(settings);
        let at_begin: HashSet<&str> = s.on_at_begin.clone().unwrap_or_else(|| at_end.iter().copied().collect());
        Some(BoostSessionRecord {
            player: player_key(settings),
            on: ALL_FEATURES
                .iter()
                .map(|f| f.key)
                .filter(|k| at_begin.contains(k) || at_end.contains(k))
                .map(String::from)
                .collect(),
            applied: at_end.iter().filter(|k| at_begin.contains(*k) && s.seen.contains(**k)).map(|k| k.to_string()).collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::features::*;
    use super::*;

    fn all_on() -> AppSettings {
        AppSettings {
            boost_enabled: true,
            boost_priority_guard_enabled: true,
            boost_standby_cleaner_enabled: true,
            boost_timer_resolution_enabled: true,
            boost_demote_background_enabled: true,
            boost_wifi_scan_paused: true,
            boost_keep_cores_awake: true,
            boost_core_placement: true,
            boost_power_floor: true,
            boost_gpu_high_performance: true,
            boost_gpu_priority_high: true,
            player_ign: " Someone ".into(),
            ..AppSettings::default()
        }
    }

    fn timer(holding: bool) -> TimerResolutionStatus {
        TimerResolutionStatus { enabled: true, holding, requested_ms: 1.0, applied_ms: holding.then_some(1.0), current_ms: 1.0, reaches_game: true }
    }

    fn gpu_on(already_set: bool) -> GameExtrasStatus {
        GameExtrasStatus { gpu_enabled: true, gpu_applied: true, game_path: Some("game.exe".into()), gpu_already_set: already_set, ..Default::default() }
    }

    fn demoting() -> BackgroundDemotionStatus {
        BackgroundDemotionStatus { enabled: true, game_on_screen: true, process_count: 4, program_count: 2, demoted: Vec::new() }
    }

    fn guard(session_owned: bool) -> PriorityGuardStatus {
        PriorityGuardStatus { enabled: true, wanted: crate::models::ProcessPriorityLevel::High, process_count: 1, session_owned, ..Default::default() }
    }

    #[test]
    fn a_switch_that_worked_once_during_the_session_counts_as_applied_even_after_it_let_go() {
        let r = BoostSessionRecorder::new();
        r.begin(None);
        r.observe_timer(&timer(true));
        r.observe_timer(&timer(false));
        let record = r.end(Some(&all_on())).unwrap();
        assert!(record.applied.iter().any(|k| k == TIMER));
        assert!(!record.applied.iter().any(|k| k == GPU));
        assert_eq!(record.on.len(), ALL_FEATURES.len());
    }

    #[test]
    fn what_was_already_working_when_the_session_began_is_counted_and_what_worked_before_only_is_not() {
        let r = BoostSessionRecorder::new();
        r.observe_extras(&gpu_on(false));
        r.observe(STANDBY, true);
        r.observe(STANDBY, false);
        r.begin(None);
        assert_eq!(r.end(Some(&all_on())).unwrap().applied, [GPU]);
    }

    #[test]
    fn changes_outside_a_session_are_not_recorded() {
        let r = BoostSessionRecorder::new();
        r.begin(None);
        r.end(Some(&all_on()));
        r.observe(STANDBY, true);
        r.observe(STANDBY, false);
        r.begin(None);
        assert!(r.end(Some(&all_on())).unwrap().applied.is_empty());
    }

    #[test]
    fn with_the_master_switch_off_nothing_is_on_and_nothing_counts_as_applied() {
        let r = BoostSessionRecorder::new();
        r.begin(None);
        r.observe_demotion(&demoting());
        let record = r.end(Some(&AppSettings { boost_enabled: false, ..all_on() })).unwrap();
        assert!(record.on.is_empty() && record.applied.is_empty());
    }

    #[test]
    fn without_settings_the_session_has_no_record() {
        let r = BoostSessionRecorder::new();
        r.begin(None);
        assert_eq!(r.end(None), None);
    }

    #[test]
    fn each_status_maps_to_its_switch_only_when_it_really_did_something() {
        let r = BoostSessionRecorder::new();
        r.begin(None);
        // The guard standing down for the session, cores already awake and a floor the plan
        // already had do nothing a session with the switch off would not have had too.
        r.observe_priority_guard(&guard(true));
        r.observe_extras(&GameExtrasStatus {
            cores_enabled: true,
            cores_already_awake: true,
            power_floor_enabled: true,
            power_floor_already_set: true,
            ..Default::default()
        });
        assert!(r.end(Some(&all_on())).unwrap().applied.is_empty());

        r.begin(None);
        r.observe_priority_guard(&guard(false));
        r.observe_demotion(&BackgroundDemotionStatus { process_count: 3, program_count: 1, ..demoting() });
        r.observe_wifi(&WifiScanStatus {
            enabled: true,
            game_on_screen: true,
            has_wifi: true,
            interfaces: vec![crate::abstractions::WifiInterfaceHold { name: "Wi-Fi".into(), streaming_mode: true, scan_paused: false }],
        });
        r.observe_extras(&GameExtrasStatus {
            cores_enabled: true,
            cores_held: true,
            placement_enabled: true,
            placement_applied: true,
            gpu_priority_enabled: true,
            gpu_priority_raised: 1,
            power_floor_enabled: true,
            power_floor_held: true,
            ..gpu_on(false)
        });
        let record = r.end(Some(&all_on())).unwrap();

        assert_eq!(record.applied, [PRIORITY, DEMOTE, WIFI, CORES, PLACEMENT, POWER_FLOOR, GPU, GPU_PRIORITY]);
    }

    #[test]
    fn a_high_performance_preference_the_player_set_themselves_does_not_count_as_applied() {
        let r = BoostSessionRecorder::new();
        r.begin(None);
        r.observe_extras(&gpu_on(true));

        assert!(!r.end(Some(&all_on())).unwrap().applied.iter().any(|k| k == GPU));
    }

    #[test]
    fn a_switch_that_is_off_does_not_count_as_applied_whatever_its_service_says() {
        let r = BoostSessionRecorder::new();
        r.begin(None);
        r.observe(GPU, true);
        let record = r.end(Some(&AppSettings { boost_gpu_high_performance: false, ..all_on() })).unwrap();
        assert!(!record.on.iter().any(|k| k == GPU));
        assert!(!record.applied.iter().any(|k| k == GPU));
    }

    #[test]
    fn the_player_is_the_account_id_when_known_and_the_trimmed_lower_case_name_otherwise() {
        assert_eq!(player_key(&all_on()), "someone");
        assert_eq!(player_key(&AppSettings { player_account_id: Some(123), ..all_on() }), "123");
        assert_eq!(player_key(&AppSettings { player_account_id: Some(0), ..all_on() }), "someone");
    }

    #[test]
    fn a_switch_turned_off_before_the_session_ended_counts_as_neither_on_nor_off() {
        let r = BoostSessionRecorder::new();
        r.begin(Some(&all_on()));
        r.observe_timer(&timer(true));
        let record = r.end(Some(&AppSettings { boost_enabled: false, ..all_on() })).unwrap();
        assert!(record.on.iter().any(|k| k == TIMER));
        assert_eq!(record.on.len(), ALL_FEATURES.len());
        assert!(record.applied.is_empty());
    }

    #[test]
    fn a_switch_turned_on_during_the_session_counts_as_neither_on_nor_off_even_if_it_worked() {
        let r = BoostSessionRecorder::new();
        r.begin(Some(&AppSettings { boost_timer_resolution_enabled: false, ..all_on() }));
        r.observe_timer(&timer(true));
        r.observe_demotion(&demoting());
        let record = r.end(Some(&all_on())).unwrap();
        assert!(record.on.iter().any(|k| k == TIMER));
        assert_eq!(record.applied, [DEMOTE]);
    }

    #[test]
    fn the_memory_cleaner_counts_only_when_it_purged_while_running_not_for_watching_alone() {
        let r = BoostSessionRecorder::new();
        r.observe_cleaner(true, 4); // purges from an earlier match
        r.begin(None);
        r.observe_cleaner(true, 4);
        assert!(r.end(Some(&all_on())).unwrap().applied.is_empty());

        r.begin(None);
        r.observe_cleaner(true, 5);
        r.observe_cleaner(true, 5);
        assert_eq!(r.end(Some(&all_on())).unwrap().applied, [STANDBY]);

        r.begin(None);
        r.observe_cleaner(false, 6);
        assert!(r.end(Some(&all_on())).unwrap().applied.is_empty());
    }

    #[test]
    fn the_players_keys_are_the_id_and_the_name_or_just_one_when_they_are_the_same() {
        assert_eq!(player_keys(&AppSettings { player_account_id: Some(123), ..all_on() }), ["123", "someone"]);
        assert_eq!(player_keys(&all_on()), ["someone"]);
        assert_eq!(player_keys(&AppSettings { player_account_id: Some(123), player_ign: " ".into(), ..all_on() }), ["123"]);
    }

    #[test]
    fn two_records_with_the_same_content_are_equal() {
        let a = BoostSessionRecord { player: "p".into(), on: vec!["gpu".into()], applied: vec!["gpu".into()] };
        assert_eq!(a, a.clone());
        assert_ne!(a, BoostSessionRecord { applied: vec![], ..a.clone() });
    }

    #[test]
    fn the_record_is_written_as_0_8_8_writes_it() {
        let r = BoostSessionRecord { player: "123".into(), on: vec!["timer".into(), "gpu".into()], applied: vec!["timer".into()] };
        let text = String::from_utf8(crate::json::to_compact(&r)).unwrap();
        assert_eq!(text, r#"{"Player":"123","On":["timer","gpu"],"Applied":["timer"]}"#);
        assert_eq!(serde_json::from_str::<BoostSessionRecord>(&text).unwrap(), r);
    }
}
