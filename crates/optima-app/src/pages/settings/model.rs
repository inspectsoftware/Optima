//! SettingsViewModel.cs and SettingsView.xaml.cs without a window: the rows and their search, the
//! section list, the form the save bar compares, the PLAYER card's decisions and the one-line
//! summaries. Everything here is tested; settings.rs puts it on screen.
use optima_core::configuration::settings_search_matches;
use optima_core::linking::{self, link_code};
use optima_core::models::{AppSettings, DetectionRules, DiscordPresenceOptions, PlayerAccount, PresenceStatusDisplay};
use optima_core::stats::{CopsLookupResult, CopsLookupStatus, CopsPlayerProfile, looks_like_placeholder_profile, tracked_player_query};
use optima_core::text;
use optima_core::theming::{accent, motion_policy};

// ---------------------------------------------------------------- the page

pub struct Section {
    pub key: &'static str,
    pub label: &'static str,
    pub blurb: &'static str,
}

pub const SECTIONS: [Section; 6] = [
    Section { key: "player", label: "Player", blurb: "One tracked player. HOME, sessions and Discord follow whoever is tracked here." },
    Section { key: "appearance", label: "Appearance", blurb: "Applies the moment you save." },
    Section { key: "discord", label: "Discord", blurb: "What your Discord card shows, and the OptimaBot link." },
    Section { key: "game", label: "Game & watchdog", blurb: "What Optima does when the game starts or dies on its own." },
    Section { key: "general", label: "General", blurb: "Start-up, tray, updates, capture and the ping target." },
    Section { key: "advanced", label: "Advanced", blurb: "For unusual installs and for debugging. Empty means automatic." },
];

/// The cards: their section and their header.
pub const CARDS: [(usize, &str); 9] = [
    (0, "TRACKED PLAYER"),
    (1, "LOOK"),
    (2, "PRESENCE"),
    (2, "OPTIMABOT"),
    (3, "WATCHDOG"),
    (4, "APP"),
    (4, "CAPTURE"),
    (5, "PATHS"),
    (5, "DEBUGGING"),
];

/// One SettingRow of the page: its card, label, hint and info. The page shows them by index
/// (ui/pages/settings.slint), so a row's texts live here once and the search reads the same ones.
pub struct Row {
    pub card: usize,
    pub header: &'static str,
    pub hint: &'static str,
    pub info: Option<&'static str>,
}

const fn row(card: usize, header: &'static str, hint: &'static str, info: Option<&'static str>) -> Row {
    Row { card, header, hint, info }
}

/// Rows whose hint is not fixed: the card fields, the bot link and the VDD file.
pub const ROW_CARD_FIELDS: usize = 7;
pub const ROW_BOT_LINK: usize = 9;
pub const ROW_VDD_FILE: usize = 21;

pub const ROWS: [Row; 26] = [
    row(0, "In-game name or account ID", "Track sets who Optima follows.", None),
    row(0, "Saved in Optima", "Click a name to track that player.", Some("Saved players are also in the switcher at the top of the window. Stats come from Critical Force's public profile API: an ID is exact and survives a rename, a name is looked up as typed.")),
    row(1, "Theme", "Dark or light surfaces.", None),
    row(1, "Accent", "Buttons, markers and highlights.", Some("Pick a preset or type your own colour as a hex code, #RRGGBB. The square at the end shows what applies when you save.")),
    row(1, "Animations", "Nothing moves while a game runs, whatever is chosen.", Some("As Windows follows Settings, Accessibility, Visual effects. Off makes everything arrive at once.")),
    row(2, "Game activity", "Show Critical Ops on your profile while you play.", None),
    row(2, "Launcher activity", "Also show Optima while you browse it.", None),
    row(2, "Card fields", "", Some("Pick which facts the card carries: your name, rank, emblem, ranked record, rating and the session timer, and which line Discord shows as your status. Nothing is sent while game activity is off.")),
    row(2, "Application ID", "Optima's own app. Clear it to keep presence off.", Some("Change it only to use your own Discord application. Presence goes to the Discord app on this PC; the only request over the network asks discord.com which artwork the application has.")),
    row(3, "Bot link", "", Some("Run /link with OptimaBot in Discord, then type the code it sends you into the window this button opens. Optima links the tracked player, so your own card needs no name and carries a linked badge. To undo it, run the bot's unlink command.")),
    row(3, "Tracker webhook", "Optional. New matches post to this channel.", Some("Paste a Discord channel webhook (channel settings, Integrations, Webhooks) and OptimaBot posts your new matches and rank changes there as a report image. Clear it to link without tracking. Send test posts a sample through the bot, so the channel can be checked before a match.")),
    row(4, "Auto-attach", "Apply the profile when the game starts outside Optima.", Some("The whole profile applies, the virtual display included, so the screen can change when the game is detected. With the virtual display on and Optima's helper not running yet, that moment can also bring one administrator prompt; a No stands until Optima is started again. Everything is put back when the game exits.")),
    row(4, "Crash relaunch", "Relaunch once if the game dies in its first five minutes.", Some("A normal quit is never relaunched: only a game that dies on its own early in a session is started again, once, with the same profile.")),
    row(5, "Keep in tray", "Closing the window keeps Optima running.", None),
    row(5, "Start with Windows", "Start minimised to the tray at sign-in.", None),
    row(5, "Boost at start", "Turn Boost on by itself each time Optima opens.", Some("Arms the same features the BOOST dial does. A feature that needs the administrator prompt waits until you press 'start the helper' on its card in BOOST.")),
    row(5, "Update automatically", "Checks GitHub at start and every 6 hours, and installs a new version when the game is not running.", None),
    row(6, "Display provider", "Which virtual display driver to use.", None),
    row(6, "Frametime capture", "FPS through event tracing; needs the helper.", None),
    row(6, "Reference host", "Pinged when no game server answers.", None),
    row(7, "Play Games folder", "Leave empty to detect it.", Some("A fallback for unusual installs, so a Google Play Games update can be followed without a new Optima.")),
    row(7, "VDD settings file", "", None),
    row(7, "Custom launch command", "Placeholders {uri} and {package}.", Some("The last way to start the game, tried when the others fail.")),
    row(8, "Log level", "Lowest level written to the log.", None),
    row(8, "Developer mode", "Show the Developer page (Alt+D).", None),
    row(8, "Mock fps provider", "Synthetic fps data, after a restart.", None),
];

/// What the page shows for a query: each row, each card, each section's count and whether it is
/// on screen, and whether nothing is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Visibility {
    pub rows: Vec<bool>,
    pub cards: Vec<bool>,
    pub counts: Vec<usize>,
    pub sections: Vec<bool>,
    pub no_matches: bool,
}

/// SettingsView.ShowSections. The card and section names count too: "discord" or "watchdog"
/// names a whole section, and no row says it. `hints` are the rows' hints as shown.
pub fn visibility(query: &str, selected: Option<usize>, hints: &[String]) -> Visibility {
    let searching = !query.trim().is_empty();
    let rows: Vec<bool> = ROWS
        .iter()
        .zip(hints)
        .map(|(r, hint)| {
            let (section, card) = CARDS[r.card];
            settings_search_matches(query, &[Some(r.header), Some(hint), r.info, Some(card), Some(SECTIONS[section].label)])
        })
        .collect();
    let cards: Vec<bool> = (0..CARDS.len()).map(|c| ROWS.iter().zip(&rows).any(|(r, shown)| r.card == c && *shown)).collect();
    let counts: Vec<usize> = (0..SECTIONS.len()).map(|s| ROWS.iter().zip(&rows).filter(|(r, shown)| CARDS[r.card].0 == s && **shown).count()).collect();
    let sections: Vec<bool> = (0..SECTIONS.len()).map(|s| if searching { counts[s] > 0 } else { selected == Some(s) }).collect();
    let no_matches = !sections.iter().any(|s| *s);
    Visibility { rows, cards, counts, sections, no_matches }
}

/// The section list and the find box (OnSelectedSectionChanged, OnSearchTextChanged): the open
/// section is none while the box has words; clearing it opens the last one again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Nav {
    pub selected: Option<usize>,
    pub last: Option<usize>,
    pub search: String,
}

impl Default for Nav {
    fn default() -> Self {
        Self { selected: Some(0), last: Some(0), search: String::new() }
    }
}

impl Nav {
    pub fn set_search(&mut self, text: &str) {
        self.search = text.to_string();
        if !text.trim().is_empty() {
            self.selected = None;
        } else if self.selected.is_none() {
            self.selected = Some(self.last.unwrap_or(0));
        }
    }

    /// A section picked in the list: it ends a search. Picking nothing (WPF's Ctrl+click) keeps one open.
    pub fn select(&mut self, section: Option<usize>) {
        match section {
            None if self.search.trim().is_empty() => self.selected = Some(self.last.unwrap_or(0)),
            None => self.selected = None,
            Some(s) => {
                self.selected = Some(s);
                self.last = Some(s);
                self.search.clear();
            }
        }
    }
}

// ---------------------------------------------------------------- the options

pub const THEME_OPTIONS: [&str; 2] = ["Dark", "Light"];
/// In the order of motion_policy::MODES: System, On, Off.
pub const ANIMATION_OPTIONS: [&str; 3] = ["As Windows", "Always", "Off"];
pub const PROVIDER_OPTIONS: [&str; 3] = ["Auto", "MttVdd", "Mock"];
pub const LOG_LEVEL_OPTIONS: [&str; 5] = ["Trace", "Debug", "Information", "Warning", "Error"];

pub const ACCENT_PRESETS: [(&str, &str); 6] = [
    ("Gold", "#E8B45A"),
    ("Frost", "#6FB7E8"),
    ("Mint", "#7FD6A4"),
    ("Rose", "#E88A9E"),
    ("Violet", "#A98BE8"),
    ("Slate", "#C7CFDD"),
];

/// The option's index, -1 when the value is none of them (a list shows nothing chosen then, as
/// WPF's did, and the value is kept as it is).
pub fn index_of(options: &[&str], value: &str) -> i32 {
    options.iter().position(|o| *o == value).map_or(-1, |i| i as i32)
}

/// The animation setting as its label: the mode's position in MODES, the first when unknown.
pub fn animation_label(mode: &str) -> &'static str {
    ANIMATION_OPTIONS[motion_policy::MODES.iter().position(|m| text::eq_ignore_case(m, mode)).unwrap_or(0)]
}

pub fn animation_mode(label: &str) -> &'static str {
    motion_policy::MODES[ANIMATION_OPTIONS.iter().position(|l| *l == label).unwrap_or(0)]
}

/// The swatch the accent box names, ringed (the box's text trimmed, any case).
pub fn preset_selected(preset_hex: &str, typed: &str) -> bool {
    text::eq_ignore_case(preset_hex, typed.trim())
}

/// HexToBrushConverter: the colour, or grey when the text is not one.
pub fn hex_argb(hex: &str) -> u32 {
    accent::try_parse(Some(hex)).unwrap_or(0xFF80_8080)
}

// ---------------------------------------------------------------- the form

/// Every value the save bar watches, as the page has it. Strings as typed; `normalized` is what
/// is compared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Form {
    pub theme: String,
    pub accent_color: String,
    pub discord_presence_enabled: bool,
    pub discord_presence_in_launcher: bool,
    pub discord_options: DiscordPresenceOptions,
    pub discord_application_id: String,
    pub discord_bot_url: String,
    pub discord_bot_webhook_url: String,
    pub provider: String,
    pub enable_frametime_capture: bool,
    pub log_level: String,
    pub developer_mode: bool,
    pub keep_in_tray_on_close: bool,
    pub check_for_updates_at_start: bool,
    /// One of ANIMATION_OPTIONS.
    pub animations: String,
    pub start_with_windows: bool,
    pub boost_at_start: bool,
    pub network_reference_host: String,
    pub enable_watch_mode: bool,
    pub auto_relaunch_on_crash: bool,
    pub use_mock_metrics_provider: bool,
    pub vdd_settings_path: String,
    pub manual_install_path: String,
    pub custom_launch_command: String,
}

fn blank_or(value: &str, default: &str) -> String {
    if value.trim().is_empty() { default.to_string() } else { value.trim().to_string() }
}

impl Form {
    /// InitializeAsync.
    pub fn load(s: &AppSettings, rules: &DetectionRules) -> Self {
        Self {
            theme: s.theme.clone(),
            accent_color: s.accent_color.clone(),
            discord_presence_enabled: s.discord_presence_enabled,
            discord_presence_in_launcher: s.discord_presence_in_launcher,
            discord_options: s.effective_presence_options(),
            discord_application_id: s.discord_application_id.clone(),
            discord_bot_url: if s.discord_bot_url.trim().is_empty() { linking::DEFAULT_BASE_URL.into() } else { s.discord_bot_url.clone() },
            discord_bot_webhook_url: s.discord_bot_webhook_url.clone(),
            provider: s.virtual_display_provider.clone(),
            enable_frametime_capture: s.enable_frametime_capture,
            log_level: s.minimum_log_level.clone(),
            developer_mode: s.developer_mode,
            keep_in_tray_on_close: s.keep_in_tray_on_close,
            check_for_updates_at_start: s.check_for_updates_at_start,
            animations: animation_label(s.effective_animations()).to_string(),
            start_with_windows: s.start_with_windows,
            boost_at_start: s.boost_at_start,
            network_reference_host: s.network_reference_host.clone(),
            enable_watch_mode: s.enable_watch_mode,
            auto_relaunch_on_crash: s.auto_relaunch_on_crash,
            use_mock_metrics_provider: s.use_mock_metrics_provider,
            vdd_settings_path: s.vdd_settings_path.clone().unwrap_or_default(),
            manual_install_path: rules.manual_install_path.clone().unwrap_or_default(),
            custom_launch_command: rules.custom_launch_command.clone().unwrap_or_default(),
        }
    }

    /// NormalizedValues: what two forms are compared by.
    pub fn normalized(&self) -> Self {
        Self {
            accent_color: self.accent_color.trim().into(),
            discord_application_id: self.discord_application_id.trim().into(),
            discord_bot_url: self.discord_bot_url.trim().into(),
            discord_bot_webhook_url: self.discord_bot_webhook_url.trim().into(),
            network_reference_host: blank_or(&self.network_reference_host, "1.1.1.1"),
            vdd_settings_path: self.vdd_settings_path.trim().into(),
            manual_install_path: self.manual_install_path.trim().into(),
            custom_launch_command: self.custom_launch_command.trim().into(),
            ..self.clone()
        }
    }

    /// How many values differ from the saved ones.
    pub fn changes_from(&self, saved: &Form) -> usize {
        let (a, b) = (self.normalized(), saved.normalized());
        [
            a.theme == b.theme,
            a.auto_relaunch_on_crash == b.auto_relaunch_on_crash,
            a.accent_color == b.accent_color,
            a.discord_presence_enabled == b.discord_presence_enabled,
            a.discord_presence_in_launcher == b.discord_presence_in_launcher,
            a.discord_options == b.discord_options,
            a.discord_application_id == b.discord_application_id,
            a.discord_bot_url == b.discord_bot_url,
            a.discord_bot_webhook_url == b.discord_bot_webhook_url,
            a.provider == b.provider,
            a.enable_frametime_capture == b.enable_frametime_capture,
            a.log_level == b.log_level,
            a.developer_mode == b.developer_mode,
            a.keep_in_tray_on_close == b.keep_in_tray_on_close,
            a.check_for_updates_at_start == b.check_for_updates_at_start,
            a.animations == b.animations,
            a.start_with_windows == b.start_with_windows,
            a.boost_at_start == b.boost_at_start,
            a.network_reference_host == b.network_reference_host,
            a.enable_watch_mode == b.enable_watch_mode,
            a.use_mock_metrics_provider == b.use_mock_metrics_provider,
            a.vdd_settings_path == b.vdd_settings_path,
            a.manual_install_path == b.manual_install_path,
            a.custom_launch_command == b.custom_launch_command,
        ]
        .iter()
        .filter(|same| !**same)
        .count()
    }

    pub fn accent_valid(&self) -> bool {
        accent::try_parse(Some(&self.accent_color)).is_some()
    }

    /// SaveAsync's settings write. An accent that is not a colour keeps the stored one.
    pub fn apply(&self, s: AppSettings) -> AppSettings {
        AppSettings {
            theme: self.theme.clone(),
            accent_color: if self.accent_valid() { self.accent_color.trim().into() } else { s.accent_color.clone() },
            discord_presence_enabled: self.discord_presence_enabled,
            discord_presence_in_launcher: self.discord_presence_in_launcher,
            discord_presence_options: Some(self.discord_options.clone()),
            discord_application_id: self.discord_application_id.trim().into(),
            discord_bot_url: blank_or(&self.discord_bot_url, linking::DEFAULT_BASE_URL),
            discord_bot_webhook_url: self.discord_bot_webhook_url.trim().into(),
            virtual_display_provider: self.provider.clone(),
            enable_frametime_capture: self.enable_frametime_capture,
            minimum_log_level: self.log_level.clone(),
            developer_mode: self.developer_mode,
            keep_in_tray_on_close: self.keep_in_tray_on_close,
            check_for_updates_at_start: self.check_for_updates_at_start,
            animations: Some(animation_mode(&self.animations).into()),
            start_with_windows: self.start_with_windows,
            boost_at_start: self.boost_at_start,
            network_reference_host: blank_or(&self.network_reference_host, "1.1.1.1"),
            enable_watch_mode: self.enable_watch_mode,
            auto_relaunch_on_crash: self.auto_relaunch_on_crash,
            use_mock_metrics_provider: self.use_mock_metrics_provider,
            vdd_settings_path: (!self.vdd_settings_path.trim().is_empty()).then(|| self.vdd_settings_path.trim().into()),
            ..s
        }
    }

    /// SaveAsync's detection.json write.
    pub fn apply_rules(&self, rules: DetectionRules) -> DetectionRules {
        let opt = |v: &str| (!v.trim().is_empty()).then(|| v.trim().to_string());
        DetectionRules { manual_install_path: opt(&self.manual_install_path), custom_launch_command: opt(&self.custom_launch_command), ..rules }
    }
}

pub fn unsaved_text(changes: usize) -> String {
    if changes == 1 {
        "1 unsaved change · settings apply when saved".into()
    } else {
        format!("{changes} unsaved changes · settings apply when saved")
    }
}

pub fn saved_text(accent_valid: bool, autostart_error: Option<&str>) -> String {
    match (accent_valid, autostart_error) {
        (false, _) => "Settings saved. Accent color was not a valid hex value, so the previous accent was kept.".into(),
        (true, None) => "Settings saved.".into(),
        (true, Some(e)) => format!("Settings saved, but the start-with-Windows entry could not be updated: {e}"),
    }
}

// ---------------------------------------------------------------- Discord

/// The Card fields row's hint.
pub fn options_summary(o: &DiscordPresenceOptions) -> String {
    let parts: Vec<&str> = [
        (o.show_player_name, "name"),
        (o.show_rank, "rank"),
        (o.show_rank_emblem, "emblem"),
        (o.show_ranked_record, "record"),
        (o.show_ranked_rating, "rating"),
        (o.show_elapsed_time, "timer"),
    ]
    .iter()
    .filter(|(on, _)| *on)
    .map(|(_, word)| *word)
    .collect();
    if parts.is_empty() { "game name only".into() } else { parts.join(" · ") }
}

/// The Bot link row's hint.
pub fn link_summary(player: &str, tag: &str) -> String {
    match (player.is_empty(), tag.is_empty()) {
        (true, _) => "not linked".into(),
        (false, false) => format!("linked to {player} as {tag}"),
        (false, true) => format!("linked to {player}"),
    }
}

pub const WEBHOOK_TYPO_LINK: &str = "That tracker webhook does not look like a Discord webhook URL. Copy it from the channel's Integrations settings in Discord, or clear the field to link without tracking.";
pub const WEBHOOK_TYPO_TEST: &str = "That tracker webhook does not look like a Discord webhook URL. Copy it from the channel's Integrations settings in Discord.";
pub const WEBHOOK_MISSING: &str = "Paste the channel's webhook URL first, then press the test button.";

pub fn linked_text(player: &str, webhook: bool) -> String {
    if webhook {
        format!("Linked to {player}. New matches and rank changes will be posted to your tracker webhook.")
    } else {
        format!("Linked to {player}. Run /searchplayer in Discord to see your own card.")
    }
}

/// DiscordLinkWindow's lines: the tracker line and who will be linked.
pub fn link_tracker_text(webhook: bool) -> &'static str {
    if webhook { "new matches and rank changes will be posted to your tracker webhook" } else { "no tracker webhook: linking without match posts" }
}

pub fn link_identity_text(account_id: Option<i64>, ign: &str) -> String {
    match account_id {
        Some(id) if ign.is_empty() => format!("Optima will link account {id} to whoever owns the code."),
        Some(id) => format!("Optima will link account {id} ({ign}) to whoever owns the code."),
        None if !ign.is_empty() => format!("Optima has no account id saved, so it will link {ign} to whoever owns the code."),
        None => "Optima has no in-game name or account id saved yet, so there is nothing to link. Set your name on the Settings page first.".into(),
    }
}

pub fn already_linked_text(player: &str, tag: &str) -> String {
    format!("This account is already linked to {player} as {tag}. Linking again replaces that link; to remove it, run the bot's unlink command instead.")
}

/// The link button's check of the code box: the canonical code, or the sentence to show.
pub fn check_code(typed: &str) -> Result<String, &'static str> {
    link_code::normalize(typed).ok_or("That does not look like a link code. They look like OPT-7F3KQ; run /link in Discord if you have not yet.")
}

/// CharacterCasing="Upper" MaxLength="12".
pub fn code_box(typed: &str) -> String {
    typed.to_uppercase().chars().take(12).collect()
}

/// DiscordPresenceWindow: the status combo's index for a choice, and back.
pub fn status_index(display: PresenceStatusDisplay) -> i32 {
    match display {
        PresenceStatusDisplay::Name => 0,
        PresenceStatusDisplay::State => 2,
        _ => 1,
    }
}

pub fn status_display(index: i32) -> PresenceStatusDisplay {
    match index {
        0 => PresenceStatusDisplay::Name,
        2 => PresenceStatusDisplay::State,
        _ => PresenceStatusDisplay::Details,
    }
}

/// The chooser's live line.
pub fn presence_summary(o: &DiscordPresenceOptions) -> String {
    let parts: Vec<&str> = [
        (o.show_player_name, "your name"),
        (o.show_rank, "rank"),
        (o.show_rank_emblem, "rank emblem"),
        (o.show_ranked_record, "record"),
        (o.show_ranked_rating, "rating"),
        (o.show_elapsed_time, "session timer"),
    ]
    .iter()
    .filter(|(on, _)| *on)
    .map(|(_, word)| *word)
    .collect();
    let fields = if parts.is_empty() { "the game name only".to_string() } else { parts.join(", ") };
    let status = match o.status_display {
        PresenceStatusDisplay::Name => "the app name",
        PresenceStatusDisplay::State => "your live status",
        _ => "what you are doing",
    };
    format!("Card carries {fields} · status line shows {status}")
}

/// The chooser's presets: Minimal, Standard, Full.
pub fn preset(index: i32) -> DiscordPresenceOptions {
    match index {
        0 => DiscordPresenceOptions::minimal(),
        2 => DiscordPresenceOptions { show_ranked_rating: true, ..Default::default() },
        _ => DiscordPresenceOptions::default(),
    }
}

// ---------------------------------------------------------------- PLAYER

pub const FOLLOW_LINE: &str = "Tracking · HOME, sessions and Discord follow this player";
pub const TYPE_FIRST: &str = "Type an in-game name or an account ID first.";
pub const UNREACHABLE: &str = "The stats API could not be reached.";
const TRACKED_AS_TYPED: &str = "The stats API could not be reached, so this is tracked as typed. Stats fill in once it answers.";
const SUMMARY_UNREACHABLE: &str = "The stats API could not be reached; the stats show once it answers.";
const SUMMARY_UNKNOWN: &str = "The stats API does not know this player. Track them again by name or ID.";

pub fn not_found_text(typed: &str) -> String {
    if tracked_player_query::as_account_id(typed).is_none() {
        format!("No player called {typed} was found. Check the spelling, or use the account ID from the profile.")
    } else {
        format!("No player has the ID {typed}, and nobody is called that either.")
    }
}

pub fn id_text(account_id: Option<i64>) -> String {
    account_id.map_or_else(|| "no ID yet".into(), |id| format!("ID {id}"))
}

fn initial(name: &str) -> String {
    name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default()
}

pub type Identity = (String, Option<i64>);

/// What the tracked card shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CardView {
    pub has_player: bool,
    pub name: String,
    pub initial: String,
    pub id_text: String,
    pub summary: String,
    pub status: String,
    pub status_ok: bool,
    pub saved: bool,
}

/// One saved chip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chip {
    pub key: String,
    pub name: String,
    pub id: String,
    /// Saved by id alone: the name is already the id, so it is not said twice.
    pub show_id: bool,
    pub active: bool,
}

/// The PLAYER card's state (LoadPlayer, ShowTracked, FillTrackedSummaryAsync).
#[derive(Debug, Clone, Default)]
pub struct PlayerCard {
    pub tracked_ign: String,
    pub tracked_id: Option<i64>,
    /// Who the card is showing, so a save that leaves the player alone does not look them up again.
    pub card_for: Option<Identity>,
    /// The card's player as the stats API answered: what Save stores.
    pub found: Option<Identity>,
    pub saved: Vec<PlayerAccount>,
    pub view: CardView,
}

impl PlayerCard {
    /// The card and the chips as the settings have them; the identity to look up for the stats
    /// line, when the card changed player.
    pub fn load(&mut self, s: &AppSettings) -> Option<Identity> {
        self.tracked_ign = s.player_ign.trim().to_string();
        self.tracked_id = s.player_account_id;
        self.saved = s.saved_accounts.clone();
        let identity = (self.tracked_ign.clone(), self.tracked_id);
        let mut lookup = None;
        if self.card_for.as_ref() != Some(&identity) {
            self.show(&identity.0, identity.1, None, FOLLOW_LINE, true);
            if self.view.has_player {
                lookup = Some(identity.clone());
            }
        }
        self.view.saved = self.holds(&identity.0, identity.1);
        lookup
    }

    pub fn chips(&self) -> Vec<Chip> {
        self.saved
            .iter()
            .map(|a| Chip {
                key: a.key.clone(),
                name: a.display_name(),
                id: a.account_id.map(|id| id.to_string()).unwrap_or_default(),
                show_id: !(a.ign.is_empty() && a.label.is_none()),
                active: a.matches(&self.tracked_ign, self.tracked_id),
            })
            .collect()
    }

    /// Whether a saved entry already holds everything Save would store for this player.
    fn holds(&self, ign: &str, account_id: Option<i64>) -> bool {
        let (ign, id) = self.found.clone().unwrap_or((ign.to_string(), account_id));
        let exact = self.found.is_some();
        self.saved.iter().any(|a| a.holds(&ign, id, exact))
    }

    /// ShowTracked.
    pub fn show(&mut self, ign: &str, account_id: Option<i64>, profile: Option<&CopsPlayerProfile>, status: &str, ok: bool) {
        self.card_for = Some((ign.to_string(), account_id));
        self.found = profile.map(|p| (p.name.clone(), account_id));
        let shown = PlayerAccount { ign: profile.map_or(ign.to_string(), |p| p.name.clone()), account_id, ..Default::default() };
        let name = shown.display_name();
        self.view = CardView {
            has_player: !ign.is_empty() || account_id.is_some_and(|id| id > 0),
            initial: initial(&name),
            name,
            id_text: id_text(account_id),
            summary: profile.map(tracked_player_query::summary).unwrap_or_default(),
            status: status.into(),
            status_ok: ok,
            saved: false,
        };
        self.view.saved = self.holds(ign, account_id);
    }

    /// Track's card once the lookup decided to track.
    pub fn show_decision(&mut self, decision: &tracked_player_query::TrackDecision, lookup: &CopsLookupResult) {
        match (&decision.outcome, &lookup.profile) {
            (tracked_player_query::TrackOutcome::Found, Some(profile)) => {
                let placeholder = looks_like_placeholder_profile(profile);
                let status = if placeholder { lookup.detail.clone() } else { FOLLOW_LINE.to_string() };
                self.show(&decision.ign, decision.account_id, Some(profile), &status, !placeholder);
            }
            _ => self.show(&decision.ign, decision.account_id, None, TRACKED_AS_TYPED, false),
        }
    }

    /// FillTrackedSummaryAsync's answer, for the card it was asked for.
    pub fn summary_arrived(&mut self, identity: &Identity, lookup: &CopsLookupResult) {
        if self.card_for.as_ref() != Some(identity) {
            return;
        }
        if lookup.is_found() {
            let profile = lookup.profile.as_ref().expect("a found lookup has a profile");
            self.view.name = profile.name.clone();
            self.view.initial = initial(&profile.name);
            self.view.summary = tracked_player_query::summary(profile);
            let id = if profile.user_id > 0 { Some(profile.user_id) } else { identity.1 };
            if looks_like_placeholder_profile(profile) {
                self.view.status = lookup.detail.clone();
                self.view.status_ok = false;
            } else if (PlayerAccount { ign: identity.0.clone(), account_id: identity.1, ..Default::default() }).matches(&profile.name, id) {
                self.found = Some((profile.name.clone(), id));
                self.view.id_text = id_text(id);
                self.view.saved = self.holds(&identity.0, identity.1);
            }
        } else if lookup.status == CopsLookupStatus::Error {
            self.view.status = SUMMARY_UNREACHABLE.into();
            self.view.status_ok = false;
        } else {
            self.view.status = SUMMARY_UNKNOWN.into();
            self.view.status_ok = false;
        }
    }

    /// Save to Optima's identity: the API's answer, else the tracked player as stored.
    pub fn save_identity(&self) -> Identity {
        self.found.clone().unwrap_or((self.tracked_ign.clone(), self.tracked_id))
    }
}

/// Saved chips in lines that fit `width` (WPF's WrapPanel). Text is not measured here, so a chip's
/// width is estimated from its characters, generously, so a line never overflows.
pub fn wrap_chips(chips: &[Chip], width: f32) -> Vec<Vec<Chip>> {
    let estimate = |c: &Chip| {
        let name = c.name.chars().count() as f32 * 7.4;
        let id = if c.show_id { 8.0 + c.id.chars().count() as f32 * 6.6 } else { 0.0 };
        12.0 + name + id + 12.0 + 1.0 + 34.0 + 2.0 + 8.0
    };
    let mut lines: Vec<Vec<Chip>> = Vec::new();
    let mut used = f32::MAX;
    for chip in chips {
        let w = estimate(chip);
        if used + w > width.max(1.0) {
            lines.push(Vec::new());
            used = 0.0;
        }
        used += w;
        lines.last_mut().expect("a line was pushed").push(chip.clone());
    }
    lines
}

// ---------------------------------------------------------------- setup wizard

pub const WIZARD_HEADLINE_START: &str = "Setting things up…";

pub fn wizard_headline(all_good: bool) -> &'static str {
    if all_good { "Everything found. You're ready to play." } else { "Setup found things it can fix for you." }
}

pub const WIZARD_HEADLINE_FAILED: &str = "Setup could not check this PC. You can finish and run the checks later from the Debug page.";

pub fn fix_summary(hypervisor_missing: bool, gpg_missing: bool) -> String {
    let parts: Vec<&str> = [
        (hypervisor_missing, "enable the Windows hypervisor features (one administrator prompt, restart afterwards)"),
        (gpg_missing, "open the official Google Play Games download page"),
    ]
    .iter()
    .filter(|(on, _)| *on)
    .map(|(_, part)| *part)
    .collect();
    if parts.is_empty() { String::new() } else { format!("One click runs everything that CAN be automated: {}.", parts.join(" and ")) }
}

pub fn restart_text(error: Option<&str>) -> String {
    match error {
        None => "Restarting in 10 seconds. Optima reopens this setup after the restart.".into(),
        Some(e) => format!("Restart could not be scheduled: {e}"),
    }
}

/// DiagnosticStatusToTagConverter and the brush (0 muted, 1 ok, 2 warn, 3 fail).
pub fn check_tag(status: optima_core::models::DiagnosticStatus) -> (&'static str, i32) {
    use optima_core::models::DiagnosticStatus::*;
    match status {
        Pass => ("OK", 1),
        Warning => ("WARN", 2),
        Fail => ("FAIL", 3),
        Skipped => ("SKIP", 0),
    }
}

/// SaveChoicesAsync: the wizard's settings write. A name left as it was filled in leaves the
/// player alone; a changed one drops an id that belonged to the old name.
pub fn wizard_choices(s: AppSettings, start_with_windows: bool, typed_ign: &str, shown_ign: &str, app_id: &str) -> AppSettings {
    let typed = typed_ign.trim();
    let changes_player = typed != shown_ign;
    AppSettings {
        first_run_completed: true,
        start_with_windows,
        player_account_id: if changes_player { tracked_player_query::id_for_name(&s.player_ign, s.player_account_id, typed) } else { s.player_account_id },
        player_ign: if changes_player { typed.to_string() } else { s.player_ign.clone() },
        discord_application_id: if app_id.trim().is_empty() { s.discord_application_id.clone() } else { app_id.trim().to_string() },
        ..s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hints() -> Vec<String> {
        ROWS.iter().map(|r| r.hint.to_string()).collect()
    }

    #[test]
    fn without_a_search_only_the_open_section_shows_and_counts_are_its_rows() {
        let v = visibility("", Some(2), &hints());
        assert_eq!(v.sections, [false, false, true, false, false, false]);
        assert_eq!(v.counts, [2, 3, 6, 2, 7, 6]);
        assert!(v.rows.iter().all(|r| *r));
        assert!(!v.no_matches);
    }

    #[test]
    fn a_search_shows_every_section_with_a_match_and_hides_the_rest() {
        let v = visibility("tray", None, &hints());
        assert_eq!(v.counts, [0, 0, 0, 0, 2, 0]);
        assert_eq!(v.sections, [false, false, false, false, true, false]);
        assert!(v.rows[13] && v.rows[14] && !v.rows[15]);
        assert_eq!(v.cards, [false, false, false, false, false, true, false, false, false]);
    }

    #[test]
    fn a_card_or_section_name_finds_all_its_rows() {
        let v = visibility("watchdog", None, &hints());
        assert_eq!(v.counts[3], 2);
        let v = visibility("optimabot", None, &hints());
        assert_eq!(v.counts[2], 2);
    }

    #[test]
    fn a_dynamic_hint_is_searched_as_shown() {
        let mut h = hints();
        h[ROW_BOT_LINK] = "linked to frosty".into();
        assert!(visibility("frosty", None, &h).rows[ROW_BOT_LINK]);
    }

    #[test]
    fn nothing_matching_says_so() {
        let v = visibility("zebra crossing", None, &hints());
        assert!(v.no_matches);
        assert!(v.counts.iter().all(|c| *c == 0));
    }

    #[test]
    fn the_find_box_closes_the_section_and_clearing_it_opens_the_last_one() {
        let mut nav = Nav::default();
        nav.select(Some(3));
        nav.set_search("log");
        assert_eq!(nav.selected, None);
        nav.set_search("  ");
        assert_eq!(nav.selected, Some(3));
        nav.set_search("log");
        nav.select(Some(1));
        assert_eq!((nav.selected, nav.search.as_str(), nav.last), (Some(1), "", Some(1)));
        // Picking nothing without a search keeps the open section.
        nav.select(None);
        assert_eq!(nav.selected, Some(1));
    }

    #[test]
    fn animations_go_by_the_modes_order() {
        assert_eq!(animation_label("system"), "As Windows");
        assert_eq!(animation_label("On"), "Always");
        assert_eq!(animation_label("Off"), "Off");
        assert_eq!(animation_label("whatever"), "As Windows");
        assert_eq!(animation_mode("Always"), "On");
        assert_eq!(animation_mode("Off"), "Off");
    }

    #[test]
    fn an_unknown_option_selects_nothing() {
        assert_eq!(index_of(&PROVIDER_OPTIONS, "Mock"), 2);
        assert_eq!(index_of(&THEME_OPTIONS, "dark"), -1);
    }

    #[test]
    fn the_accent_ring_and_preview_follow_the_box() {
        assert!(preset_selected("#E8B45A", " #e8b45a "));
        assert!(!preset_selected("#E8B45A", "#E8B45B"));
        assert_eq!(hex_argb("#6FB7E8"), 0xFF6F_B7E8);
        assert_eq!(hex_argb("nope"), 0xFF80_8080);
    }

    fn form() -> Form {
        Form::load(&AppSettings::default(), &DetectionRules::default())
    }

    #[test]
    fn whitespace_and_a_blank_host_are_not_changes() {
        let saved = form();
        let edited = Form { accent_color: format!(" {} ", saved.accent_color), network_reference_host: "  ".into(), ..saved.clone() };
        assert_eq!(edited.changes_from(&saved), 0);
        let edited = Form { developer_mode: true, theme: "Light".into(), ..saved.clone() };
        assert_eq!(edited.changes_from(&saved), 2);
        assert_eq!(unsaved_text(1), "1 unsaved change · settings apply when saved");
        assert_eq!(unsaved_text(2), "2 unsaved changes · settings apply when saved");
    }

    #[test]
    fn save_writes_the_form_and_keeps_a_bad_accent_out() {
        let f = Form { accent_color: "purple".into(), animations: "Off".into(), vdd_settings_path: " ".into(), network_reference_host: "".into(), ..form() };
        let s = f.apply(AppSettings { accent_color: "#112233".into(), ..Default::default() });
        assert_eq!(s.accent_color, "#112233");
        assert_eq!(s.animations.as_deref(), Some("Off"));
        assert_eq!(s.vdd_settings_path, None);
        assert_eq!(s.network_reference_host, "1.1.1.1");
        assert!(s.discord_presence_options.is_some());
        assert_eq!(saved_text(false, None), "Settings saved. Accent color was not a valid hex value, so the previous accent was kept.");
        assert_eq!(saved_text(true, Some("denied")), "Settings saved, but the start-with-Windows entry could not be updated: denied");
        let rules = Form { manual_install_path: r" D:\GPG ".into(), ..form() }.apply_rules(DetectionRules::default());
        assert_eq!(rules.manual_install_path.as_deref(), Some(r"D:\GPG"));
        assert_eq!(rules.custom_launch_command, None);
    }

    #[test]
    fn a_saved_form_loads_back_unchanged() {
        let f = Form { theme: "Light".into(), log_level: "Debug".into(), animations: "Always".into(), ..form() };
        let s = f.apply(AppSettings::default());
        let rules = f.apply_rules(DetectionRules::default());
        assert_eq!(Form::load(&s, &rules).changes_from(&f), 0);
    }

    #[test]
    fn the_summaries_name_what_is_on() {
        assert_eq!(options_summary(&DiscordPresenceOptions::default()), "name · rank · emblem · record · timer");
        let none = DiscordPresenceOptions { show_elapsed_time: false, ..DiscordPresenceOptions::minimal() };
        assert_eq!(options_summary(&none), "game name only");
        assert_eq!(presence_summary(&none), "Card carries the game name only · status line shows what you are doing");
        assert_eq!(
            presence_summary(&preset(2)),
            "Card carries your name, rank, rank emblem, record, rating, session timer · status line shows what you are doing"
        );
        let name = DiscordPresenceOptions { status_display: status_display(0), ..preset(0) };
        assert_eq!(presence_summary(&name), "Card carries session timer · status line shows the app name");
        assert_eq!(status_index(PresenceStatusDisplay::State), 2);
        assert_eq!(link_summary("", "woozy"), "not linked");
        assert_eq!(link_summary("frosty", "woozy"), "linked to frosty as woozy");
        assert_eq!(link_summary("frosty", ""), "linked to frosty");
    }

    #[test]
    fn the_link_dialog_says_who_it_links() {
        assert_eq!(link_identity_text(Some(42), "frosty"), "Optima will link account 42 (frosty) to whoever owns the code.");
        assert_eq!(link_identity_text(Some(42), ""), "Optima will link account 42 to whoever owns the code.");
        assert_eq!(link_identity_text(None, "frosty"), "Optima has no account id saved, so it will link frosty to whoever owns the code.");
        assert!(link_identity_text(None, "").starts_with("Optima has no in-game name"));
        assert_eq!(check_code("opt 7f3kq"), Ok("OPT-7F3KQ".into()));
        assert!(check_code("hello").is_err());
        assert_eq!(code_box("opt-7f3kq2abcdef"), "OPT-7F3KQ2AB");
    }

    fn profile(name: &str, id: i64) -> CopsPlayerProfile {
        CopsPlayerProfile { user_id: id, name: name.into(), level: 12, ..Default::default() }
    }

    fn found(name: &str, id: i64) -> CopsLookupResult {
        CopsLookupResult::new(CopsLookupStatus::Found, Some(profile(name, id)), "")
    }

    #[test]
    fn the_card_follows_the_settings_and_asks_once_per_player() {
        let mut card = PlayerCard::default();
        let s = AppSettings { player_ign: " frosty ".into(), ..Default::default() };
        assert_eq!(card.load(&s), Some(("frosty".into(), None)));
        assert_eq!((card.view.name.as_str(), card.view.initial.as_str(), card.view.id_text.as_str()), ("frosty", "F", "no ID yet"));
        assert_eq!(card.view.status, FOLLOW_LINE);
        assert_eq!(card.load(&s), None);
        assert_eq!(card.load(&AppSettings::default()), None);
        assert!(!card.view.has_player);
    }

    #[test]
    fn a_summary_for_the_same_player_fills_the_id_and_the_stats() {
        let mut card = PlayerCard::default();
        let s = AppSettings { player_ign: "frosty".into(), ..Default::default() };
        let who = card.load(&s).unwrap();
        card.summary_arrived(&who, &found("frosty", 7));
        assert_eq!(card.view.id_text, "ID 7");
        assert_eq!(card.view.summary, "lv 12");
        assert_eq!(card.save_identity(), ("frosty".into(), Some(7)));
        // A summary for a player the card no longer shows is dropped.
        card.load(&AppSettings { player_ign: "other".into(), ..Default::default() });
        card.summary_arrived(&who, &found("frosty", 7));
        assert_eq!(card.view.name, "other");
        card.summary_arrived(&("other".into(), None), &CopsLookupResult::new(CopsLookupStatus::Error, None, ""));
        assert!(!card.view.status_ok);
        assert_eq!(card.view.status, SUMMARY_UNREACHABLE);
    }

    #[test]
    fn save_is_off_once_an_entry_holds_the_whole_player() {
        let mut card = PlayerCard::default();
        let saved = vec![PlayerAccount { key: "k".into(), ign: "frosty".into(), account_id: Some(7), label: None }];
        let s = AppSettings { player_ign: "frosty".into(), player_account_id: Some(7), saved_accounts: saved, ..Default::default() };
        card.load(&s);
        assert!(card.view.saved);
        let chips = card.chips();
        assert!(chips[0].active && chips[0].show_id);
        let by_id = PlayerAccount { key: "j".into(), ign: String::new(), account_id: Some(9), label: None };
        let card = PlayerCard { saved: vec![by_id], ..Default::default() };
        assert!(!card.chips()[0].show_id);
    }

    #[test]
    fn track_says_why_nothing_changed() {
        assert_eq!(not_found_text("Kestrel"), "No player called Kestrel was found. Check the spelling, or use the account ID from the profile.");
        assert_eq!(not_found_text("42"), "No player has the ID 42, and nobody is called that either.");
    }

    #[test]
    fn chips_wrap_into_lines_that_fit() {
        let chip = |n: &str| Chip { key: n.into(), name: n.into(), id: "12345678".into(), show_id: true, active: false };
        let chips: Vec<Chip> = ["alpha", "bravo", "charlie", "delta"].iter().map(|n| chip(n)).collect();
        assert_eq!(wrap_chips(&chips, 10_000.0).len(), 1);
        let lines = wrap_chips(&chips, 400.0);
        assert!(lines.len() >= 2);
        assert_eq!(lines.iter().map(Vec::len).sum::<usize>(), 4);
        assert!(wrap_chips(&[], 400.0).is_empty());
    }

    #[test]
    fn the_wizard_says_what_it_can_fix() {
        assert_eq!(fix_summary(false, false), "");
        assert_eq!(
            fix_summary(true, true),
            "One click runs everything that CAN be automated: enable the Windows hypervisor features (one administrator prompt, restart afterwards) and open the official Google Play Games download page."
        );
        assert_eq!(wizard_headline(true), "Everything found. You're ready to play.");
        assert_eq!(restart_text(Some("no")), "Restart could not be scheduled: no");
    }

    #[test]
    fn the_wizard_leaves_an_untouched_name_alone_and_drops_a_stale_id() {
        let s = AppSettings { player_ign: "Kestrel".into(), player_account_id: Some(48), discord_application_id: "1".into(), ..Default::default() };
        let kept = wizard_choices(s.clone(), true, "Kestrel", "Kestrel", "");
        assert!(kept.first_run_completed && kept.start_with_windows);
        assert_eq!((kept.player_ign.as_str(), kept.player_account_id, kept.discord_application_id.as_str()), ("Kestrel", Some(48), "1"));
        let changed = wizard_choices(s, false, " Falcon ", "Kestrel", " 99 ");
        assert_eq!((changed.player_ign.as_str(), changed.player_account_id, changed.discord_application_id.as_str()), ("Falcon", None, "99"));
    }
}
