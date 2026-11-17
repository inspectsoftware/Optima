//! The persisted models of `Optima.Core.Models` that config.json and profiles.json hold. Field
//! order is the file's order (golden: tests/golden/populated-config.json).

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::json::{Stamp, stj_enum};
use crate::text;

pub const DEFAULT_BOT_URL: &str = "https://optimabot-production.up.railway.app";

/// BackgroundDemotionService.DefaultProcessNames
pub const DEFAULT_DEMOTE_PROCESS_NAMES: [&str; 14] = [
    "chrome", "msedge", "firefox", "opera", "brave", "steam", "steamwebhelper", "EpicGamesLauncher",
    "EpicWebHelper", "Battle.net", "RiotClientServices", "OneDrive", "GoogleDriveFS", "Dropbox",
];

stj_enum! {
    /// How far the Debug page goes on its own with what it finds.
    pub enum AutoRepairMode { Off, SafeOnly, Escalate }
}

stj_enum! {
    /// Which line Discord renders as the status above the player's name.
    pub enum PresenceStatusDisplay { Name, Details, State }
}

stj_enum! {
    pub enum PowerPlanKind { Unchanged, Balanced, HighPerformance, UltimatePerformance }
}

stj_enum! {
    /// BelowNormal and Idle are never offered for the game; they let a process found at one of
    /// them be restored to it.
    pub enum ProcessPriorityLevel { Unchanged, Normal, AboveNormal, High, BelowNormal, Idle }
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// config.json. Fields not in the file come from `Default`; unknown fields are ignored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppSettings {
    pub first_run_completed: bool,
    pub selected_profile_name: String,
    pub game_priority: String,
    pub boost_priority_guard_enabled: bool,
    /// The master switch as 0.8.0 and 0.8.1 saved it; written only while true. .NET writes it in
    /// this slot, where the never-saved `BoostEnabled` property sits.
    #[serde(rename = "boostEnabled", skip_serializing_if = "is_false")]
    pub older_release_closed_with_boost_on: bool,
    /// BOOST's master switch. Never in the file: every start begins with Boost off.
    #[serde(skip)]
    pub boost_enabled: bool,
    pub boost_standby_cleaner_enabled: bool,
    pub boost_standby_free_below_mb: i32,
    pub boost_standby_above_mb: i32,
    pub boost_timer_resolution_enabled: bool,
    pub boost_timer_resolution: String,
    pub boost_demote_background_enabled: bool,
    pub boost_demote_process_names: Vec<String>,
    pub boost_keep_cores_awake: bool,
    pub boost_gpu_high_performance: bool,
    pub boost_core_placement: bool,
    pub boost_wifi_scan_paused: bool,
    pub boost_gpu_priority_high: bool,
    pub boost_power_floor: bool,
    pub boost_game_path: Option<String>,
    pub boost_gpu_leftover_checked: bool,
    pub theme: String,
    pub accent_color: String,
    pub player_ign: String,
    pub player_account_id: Option<i64>,
    pub saved_accounts: Vec<PlayerAccount>,
    /// None: never edited, the default layout applies. Empty: a deliberately empty HOME.
    pub home_widgets: Option<Vec<String>>,
    pub auto_relaunch_on_crash: bool,
    pub last_auto_relaunch_at: Option<Stamp>,
    pub session_tweak_game_bar_off: bool,
    pub session_tweak_fse_off: bool,
    pub discord_presence_enabled: bool,
    pub discord_presence_in_launcher: bool,
    pub discord_presence_detail: String,
    pub discord_presence_options: Option<DiscordPresenceOptions>,
    pub discord_application_id: String,
    pub discord_bot_url: String,
    pub discord_bot_url_migrated: bool,
    pub discord_bot_webhook_url: String,
    pub discord_bot_link_tag: String,
    pub discord_bot_linked_player: String,
    pub discord_bot_linked_at: Option<Stamp>,
    pub discord_bot_link_enrolled: bool,
    pub last_known_game_version: String,
    pub developer_mode: bool,
    pub minimum_log_level: String,
    pub auto_repair: AutoRepairMode,
    pub virtual_display_provider: String,
    pub virtual_display_enabled: Option<bool>,
    pub virtual_display_awaits_driver: bool,
    pub virtual_display_width: i32,
    pub virtual_display_height: i32,
    pub virtual_display_refresh_rate: i32,
    pub driver_restart_asked_at: Option<Stamp>,
    pub ask_about_driver_on_exit: bool,
    pub enable_frametime_capture: bool,
    pub cached_gpg_install_directory: Option<String>,
    pub cached_game_launch_uri: Option<String>,
    pub vdd_settings_path: Option<String>,
    pub display_overrides: IndexMap<String, DisplayOverride>,
    pub hide_inactive_displays: bool,
    pub keep_in_tray_on_close: bool,
    pub check_for_updates_at_start: bool,
    pub follow_windows_motion: bool,
    pub animations: Option<String>,
    pub rail_collapsed: bool,
    pub start_with_windows: bool,
    pub boost_at_start: bool,
    pub network_reference_host: String,
    pub enable_watch_mode: bool,
    pub use_mock_metrics_provider: bool,
    pub last_crash_seen_at: Option<Stamp>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            first_run_completed: false,
            selected_profile_name: "Default".into(),
            game_priority: "Unchanged".into(),
            boost_priority_guard_enabled: true,
            older_release_closed_with_boost_on: false,
            boost_enabled: false,
            boost_standby_cleaner_enabled: false,
            boost_standby_free_below_mb: 1024,
            boost_standby_above_mb: 1024,
            boost_timer_resolution_enabled: false,
            boost_timer_resolution: "1.0".into(),
            boost_demote_background_enabled: false,
            boost_demote_process_names: DEFAULT_DEMOTE_PROCESS_NAMES.iter().map(|s| s.to_string()).collect(),
            boost_keep_cores_awake: false,
            boost_gpu_high_performance: false,
            boost_core_placement: false,
            boost_wifi_scan_paused: false,
            boost_gpu_priority_high: false,
            boost_power_floor: false,
            boost_game_path: None,
            boost_gpu_leftover_checked: false,
            theme: "Dark".into(),
            accent_color: "#E8B45A".into(),
            player_ign: String::new(),
            player_account_id: None,
            saved_accounts: Vec::new(),
            home_widgets: None,
            auto_relaunch_on_crash: false,
            last_auto_relaunch_at: None,
            session_tweak_game_bar_off: false,
            session_tweak_fse_off: false,
            discord_presence_enabled: true,
            discord_presence_in_launcher: true,
            discord_presence_detail: "Standard".into(),
            discord_presence_options: None,
            discord_application_id: "1543421664904351794".into(),
            discord_bot_url: DEFAULT_BOT_URL.into(),
            discord_bot_url_migrated: false,
            discord_bot_webhook_url: String::new(),
            discord_bot_link_tag: String::new(),
            discord_bot_linked_player: String::new(),
            discord_bot_linked_at: None,
            discord_bot_link_enrolled: false,
            last_known_game_version: String::new(),
            developer_mode: false,
            minimum_log_level: "Information".into(),
            auto_repair: AutoRepairMode::Escalate,
            virtual_display_provider: "Auto".into(),
            virtual_display_enabled: None,
            virtual_display_awaits_driver: false,
            virtual_display_width: 1920,
            virtual_display_height: 1080,
            virtual_display_refresh_rate: 240,
            driver_restart_asked_at: None,
            ask_about_driver_on_exit: true,
            enable_frametime_capture: true,
            cached_gpg_install_directory: None,
            cached_game_launch_uri: None,
            vdd_settings_path: None,
            display_overrides: IndexMap::new(),
            hide_inactive_displays: false,
            keep_in_tray_on_close: false,
            check_for_updates_at_start: true,
            follow_windows_motion: true,
            animations: None,
            rail_collapsed: false,
            start_with_windows: false,
            boost_at_start: false,
            network_reference_host: "1.1.1.1".into(),
            enable_watch_mode: false,
            use_mock_metrics_provider: false,
            last_crash_seen_at: None,
        }
    }
}

impl AppSettings {
    /// The settings as the Boost services see them: with the master switch off every feature reads
    /// as off, while the stored ticks stay as the user left them.
    pub fn boost_effective(&self) -> AppSettings {
        if self.boost_enabled {
            return self.clone();
        }
        AppSettings {
            boost_priority_guard_enabled: false,
            boost_standby_cleaner_enabled: false,
            boost_timer_resolution_enabled: false,
            boost_demote_background_enabled: false,
            boost_keep_cores_awake: false,
            boost_gpu_high_performance: false,
            boost_core_placement: false,
            boost_wifi_scan_paused: false,
            boost_gpu_priority_high: false,
            boost_power_floor: false,
            ..self.clone()
        }
    }

    /// The explicit chooser result, else the legacy three-step detail; unknown text reads as Standard.
    pub fn effective_presence_options(&self) -> DiscordPresenceOptions {
        if let Some(options) = &self.discord_presence_options {
            return options.clone();
        }
        if self.discord_presence_detail.eq_ignore_ascii_case("Minimal") {
            DiscordPresenceOptions::minimal()
        } else if self.discord_presence_detail.eq_ignore_ascii_case("Full") {
            DiscordPresenceOptions { show_ranked_rating: true, ..Default::default() }
        } else {
            DiscordPresenceOptions::default()
        }
    }

    /// The display part of a launch, as the Display page has it. Never the main screen.
    pub fn effective_display(&self) -> DisplayProfile {
        DisplayProfile {
            virtual_display: self.virtual_display_enabled == Some(true),
            width: self.virtual_display_width,
            height: self.virtual_display_height,
            refresh_rate: self.virtual_display_refresh_rate,
            make_primary: false,
        }
    }

    /// "System", "On" or "Off", whichever of the two settings it came from.
    pub fn effective_animations(&self) -> &str {
        match &self.animations {
            Some(a) => a,
            None if self.follow_windows_motion => "System",
            None => "On",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DiscordPresenceOptions {
    pub show_player_name: bool,
    pub show_rank: bool,
    pub show_rank_emblem: bool,
    pub show_ranked_record: bool,
    pub show_ranked_rating: bool,
    pub show_elapsed_time: bool,
    pub status_display: PresenceStatusDisplay,
}

impl Default for DiscordPresenceOptions {
    /// The old Standard card: name, rank and record.
    fn default() -> Self {
        Self {
            show_player_name: true,
            show_rank: true,
            show_rank_emblem: true,
            show_ranked_record: true,
            show_ranked_rating: false,
            show_elapsed_time: true,
            status_display: PresenceStatusDisplay::Details,
        }
    }
}

impl DiscordPresenceOptions {
    /// The game and the timer: no name, no rank, no record.
    pub fn minimal() -> Self {
        Self {
            show_player_name: false,
            show_rank: false,
            show_rank_emblem: false,
            show_ranked_record: false,
            show_ranked_rating: false,
            ..Default::default()
        }
    }
}

/// One saved player identity. `displayName` is written to the file too (.NET writes every
/// readable property) and ignored on reading.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PlayerAccount {
    pub key: String,
    pub ign: String,
    pub account_id: Option<i64>,
    pub label: Option<String>,
}

impl Default for PlayerAccount {
    fn default() -> Self {
        Self { key: new_key(), ign: String::new(), account_id: None, label: None }
    }
}

/// `Guid.NewGuid().ToString("N")`: 32 lowercase hex digits.
// shortcut: std's per-process random hash seeds, not a v4 GUID; it only has to be unique in one file.
fn new_key() -> String {
    use std::hash::{BuildHasher, RandomState};
    use std::time::SystemTime;
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let a = RandomState::new().hash_one(now);
    let b = RandomState::new().hash_one((now, a));
    format!("{a:016x}{b:016x}")
}

impl Serialize for PlayerAccount {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Written<'a> {
            key: &'a str,
            ign: &'a str,
            account_id: Option<i64>,
            label: Option<&'a str>,
            display_name: String,
        }
        Written {
            key: &self.key,
            ign: &self.ign,
            account_id: self.account_id,
            label: self.label.as_deref(),
            display_name: self.display_name(),
        }
        .serialize(s)
    }
}

impl PlayerAccount {
    /// The label, else the name, else the id.
    pub fn display_name(&self) -> String {
        match &self.label {
            Some(l) if !l.trim().is_empty() => l.clone(),
            _ if !self.ign.is_empty() => self.ign.clone(),
            _ => self.account_id.map(|id| id.to_string()).unwrap_or_default(),
        }
    }

    /// Two ids decide it on their own; without both, the names have to agree.
    pub fn matches(&self, ign: &str, account_id: Option<i64>) -> bool {
        match (self.account_id, account_id) {
            (Some(id), Some(other)) => id == other,
            _ => !self.ign.trim().is_empty() && text::eq_ignore_case(self.ign.trim(), ign.trim()),
        }
    }

    /// The same player, already holding all of that identity: its id, and its name (exactly, when
    /// `exact_name` says the name came from the API).
    pub fn holds(&self, ign: &str, account_id: Option<i64>, exact_name: bool) -> bool {
        self.matches(ign, account_id)
            && (account_id.is_none() || self.account_id == account_id)
            && (ign.trim().is_empty()
                || if exact_name {
                    self.ign.trim() == ign.trim()
                } else {
                    text::eq_ignore_case(self.ign.trim(), ign.trim())
                })
    }
}

/// Optima-only presentation overrides for one display. `isEmpty` is written too and ignored on reading.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DisplayOverride {
    pub custom_name: Option<String>,
    pub sort_index: Option<i32>,
    pub hidden: bool,
}

impl DisplayOverride {
    pub fn is_empty(&self) -> bool {
        self.custom_name.as_deref().is_none_or(|n| n.trim().is_empty()) && self.sort_index.is_none() && !self.hidden
    }
}

impl Serialize for DisplayOverride {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Written<'a> {
            custom_name: Option<&'a str>,
            sort_index: Option<i32>,
            hidden: bool,
            is_empty: bool,
        }
        Written {
            custom_name: self.custom_name.as_deref(),
            sort_index: self.sort_index,
            hidden: self.hidden,
            is_empty: self.is_empty(),
        }
        .serialize(s)
    }
}

/// A concrete display mode (resolution + refresh rate).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DisplayMode {
    pub width: i32,
    pub height: i32,
    pub refresh_rate: i32,
}

impl DisplayMode {
    pub const fn new(width: i32, height: i32, refresh_rate: i32) -> Self {
        Self { width, height, refresh_rate }
    }

    pub fn is_valid(&self) -> bool {
        self.width >= 640 && self.height >= 480 && (24..=500).contains(&self.refresh_rate)
    }
}

impl std::fmt::Display for DisplayMode {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}x{} @ {} Hz", self.width, self.height, self.refresh_rate)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DisplayProfile {
    pub virtual_display: bool,
    pub width: i32,
    pub height: i32,
    pub refresh_rate: i32,
    pub make_primary: bool,
}

impl Default for DisplayProfile {
    fn default() -> Self {
        Self { virtual_display: false, width: 1920, height: 1080, refresh_rate: 60, make_primary: false }
    }
}

impl DisplayProfile {
    pub fn mode(&self) -> DisplayMode {
        DisplayMode::new(self.width, self.height, self.refresh_rate)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PerformanceProfile {
    pub power_plan: PowerPlanKind,
    pub priority: ProcessPriorityLevel,
    pub disable_power_throttling: bool,
    pub cpu_affinity_mask: u64,
    pub cleanup_process_names: Vec<String>,
}

impl Default for PerformanceProfile {
    fn default() -> Self {
        Self {
            power_plan: PowerPlanKind::Unchanged,
            priority: ProcessPriorityLevel::Unchanged,
            disable_power_throttling: false,
            cpu_affinity_mask: 0,
            cleanup_process_names: Vec::new(),
        }
    }
}

/// A complete, user-selectable launch profile. A file without a name is not a profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchProfile {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub display: DisplayProfile,
    #[serde(default)]
    pub performance: PerformanceProfile,
    #[serde(default)]
    pub is_built_in: bool,
}

impl LaunchProfile {
    pub fn named(name: &str) -> Self {
        Self {
            name: name.into(),
            description: String::new(),
            display: DisplayProfile::default(),
            performance: PerformanceProfile::default(),
            is_built_in: false,
        }
    }
}

/// Aggregated frametime statistics for a session or benchmark run.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SessionStats {
    pub average_fps: f64,
    pub one_percent_low_fps: f64,
    pub point_one_percent_low_fps: f64,
    pub average_frametime_ms: f64,
    pub p95_frametime_ms: f64,
    pub p99_frametime_ms: f64,
    pub sample_count: i32,
}

impl SessionStats {
    pub fn has_data(&self) -> bool {
        self.sample_count > 0
    }
}

stj_enum! {
    /// How a session was started.
    pub enum LaunchKind { Play, Watch, Benchmark }
}

/// One live ping result against one target.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NetworkQualitySample {
    pub ping_ms: f64,
    pub jitter_ms: f64,
    pub packet_loss_pct: f64,
    pub target: String,
    pub is_reference_host: bool,
}

/// Whole-session network quality, kept with the session row.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct NetworkQualityStats {
    pub average_ping_ms: f64,
    pub jitter_ms: f64,
    pub packet_loss_pct: f64,
    pub sample_count: i32,
}

impl NetworkQualityStats {
    pub fn has_data(&self) -> bool {
        self.sample_count > 0
    }
}

/// A completed session in history.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionRecord {
    pub id: i64,
    pub profile_name: String,
    pub game_package_id: String,
    pub started_at: Option<Stamp>,
    pub duration: std::time::Duration,
    pub stats: SessionStats,
    pub fps_samples: Vec<f64>,
    pub tweak_ids: Vec<String>,
    pub profile_hash: String,
    pub launch_kind: LaunchKind,
    pub network: Option<NetworkQualityStats>,
    pub game_version: Option<String>,
    /// What the run moved on the player's public profile, when the API showed it.
    pub stats_delta: Option<crate::stats::CopsProfileDelta>,
    /// The player's current season when the run started: what a later refresh measures against.
    pub stats_baseline: Option<crate::stats::CopsSeasonStats>,
    /// Which Boost switches were on and which worked. None for sessions saved before this was
    /// kept: they are left out of the comparison rather than counted as Boost off.
    pub boost: Option<crate::boost::BoostSessionRecord>,
}

impl SessionRecord {
    pub fn new(profile_name: &str, game_package_id: &str) -> Self {
        Self {
            id: 0,
            profile_name: profile_name.into(),
            game_package_id: game_package_id.into(),
            started_at: None,
            duration: std::time::Duration::ZERO,
            stats: SessionStats::default(),
            fps_samples: Vec::new(),
            tweak_ids: Vec::new(),
            profile_hash: String::new(),
            launch_kind: LaunchKind::Play,
            network: None,
            game_version: None,
            stats_delta: None,
            stats_baseline: None,
            boost: None,
        }
    }
}

/// Result of comparing two groups of sessions (benchmark mode).
#[derive(Debug, Clone, PartialEq)]
pub struct BenchmarkComparison {
    pub profile_a: String,
    pub profile_b: String,
    pub stats_a: SessionStats,
    pub stats_b: SessionStats,
    pub average_fps_delta: f64,
    pub is_statistically_meaningful: bool,
    pub verdict: String,
}

/// Per-run benchmark result: each completed run's average FPS is one observation.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PerRunComparison {
    pub profile_a: String,
    pub profile_b: String,
    pub runs_a: i32,
    pub runs_b: i32,
    pub mean_fps_a: f64,
    pub mean_fps_b: f64,
    pub average_fps_delta: f64,
    pub t_statistic: f64,
    pub degrees_of_freedom: f64,
    pub is_statistically_meaningful: bool,
    pub is_underpowered: bool,
    pub verdict: String,
}

/// One Critical Ops match in history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchRecord {
    pub id: i64,
    pub session_id: Option<i64>,
    pub started_at: Option<Stamp>,
    pub mode: String,
    pub result: String,
    pub kills: Option<i64>,
    pub deaths: Option<i64>,
    pub assists: Option<i64>,
    pub map: Option<String>,
    /// "manual" unless a reader found it.
    pub source: String,
    pub note: Option<String>,
}

pub mod error_catalog;
pub mod setting_explanations;
mod system;
pub mod tweak_catalog;
mod tweaks;
pub use error_catalog::ErrorCatalogEntry;
pub use setting_explanations::SettingExplanation;
pub use system::*;
pub use tweaks::*;
