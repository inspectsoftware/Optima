//! The Discord Rich Presence card, built from the facts Optima actually has (PresenceComposer.cs).
//! Pure, so the card's shape stays testable and a change to its wording is a test change rather
//! than a manual Discord check.

use super::match_log::{MatchMode, MatchPhase, MatchState};
use super::presence::GamePresence;
use crate::models::{DiscordPresenceOptions, PresenceStatusDisplay};

// Discord caps details/state around 128 bytes; stay comfortably inside.
const MAX_LENGTH: usize = 120;
const GAME_URL: &str = "https://criticalopsgame.com/";
const PROJECT_URL: &str = "https://github.com/inspectsoftware/Optima";
/// The application name Discord shows on line 1, used as the large image's hover text.
const APP_NAME: &str = "Optima";

/// Per-player context for the card, from the public profile. The rank fields are optional so a card
/// can still be composed for a player whose ranked data has not loaded yet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlayerSeasonBadge {
    pub name: String,
    pub ranked_wins: i64,
    pub ranked_losses: i64,
    pub rank_label: String,
    pub rank_tier: Option<i32>,
    pub mmr: Option<i64>,
}

impl PlayerSeasonBadge {
    /// "41W-23L", or empty before the season has recorded a match (a "0W-0L" is noise).
    pub fn record(&self) -> String {
        if self.ranked_wins == 0 && self.ranked_losses == 0 {
            String::new()
        } else {
            format!("{}W-{}L", self.ranked_wins, self.ranked_losses)
        }
    }
}

/// One activity card, fully described: both text lines, the hover captions, the click targets,
/// which rank art the small image uses, and how the status line renders. Deliberately not
/// Discord-shaped: the service maps it onto the RPC types, so the content is testable without a
/// Discord client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresenceCard {
    pub details: String,
    pub state: String,
    /// Click target for the details line, or empty for a plain line.
    pub details_url: String,
    pub large_image_text: String,
    /// Click target for the large image, or empty for an unlinked image.
    pub large_image_url: String,
    pub small_image_text: String,
    pub status_display: PresenceStatusDisplay,
    /// Ranked tier index, which selects the small-image art; none when there is no rank.
    pub rank_tier: Option<i32>,
}

impl PresenceCard {
    /// Everything that reaches Discord, so a change to any field re-pushes the card. Built from
    /// every field: a hand-kept list is how a new field ends up silently dropped.
    pub fn signature(&self) -> String {
        [
            self.details.as_str(),
            &self.state,
            &self.details_url,
            &self.large_image_text,
            &self.large_image_url,
            &self.small_image_text,
            &(self.status_display as i32).to_string(),
            &self.rank_tier.map(|t| t.to_string()).unwrap_or_default(),
        ]
        .join("\u{1f}")
    }
}

/// Which facts are allowed out is decided field by field here, so the privacy rule lives with the
/// wording instead of being re-derived by every caller.
pub fn compose(
    presence: GamePresence,
    player: Option<&PlayerSeasonBadge>,
    options: &DiscordPresenceOptions,
    match_state: Option<&MatchState>,
) -> PresenceCard {
    let name = player.filter(|_| options.show_player_name).map(|p| p.name.clone());
    let rank = player.filter(|_| options.show_rank).map(|p| p.rank_label.clone());
    let record = player.filter(|_| options.show_ranked_record).map(PlayerSeasonBadge::record);

    // Discord puts "Playing" in front of the status line itself. When that line is the details, the
    // card says "Critical Ops" so the member list reads "Playing Critical Ops", and the idle and
    // launching cards fall back to the app name rather than "Playing Idling...".
    let status_is_details = options.status_display == PresenceStatusDisplay::Details;
    let game = if status_is_details { "Critical Ops" } else { "Playing Critical Ops" };
    let not_playing = if status_is_details { PresenceStatusDisplay::Name } else { options.status_display };
    let phase = match_state.map(|m| m.phase);

    let (details, state, details_url, status_display) = match presence {
        GamePresence::InGame => (
            // In a match the map and the playlist follow the game.
            match match_state.filter(|m| m.phase == MatchPhase::InMatch) {
                Some(m) => join(&[Some(game.into()), mode_label(m.mode).map(Into::into), Some(m.map.clone())]),
                None => game.into(),
            },
            if phase == Some(MatchPhase::InMenu) {
                join(&[Some("In menu".into()), name, rank, record])
            } else {
                join(&[name, rank, record])
            },
            GAME_URL,
            options.status_display,
        ),
        GamePresence::Starting => ("Launching".into(), join(&[name, rank]), GAME_URL, not_playing),
        GamePresence::NotRunning => ("Idling...".into(), join(&[name, rank]), "", not_playing),
    };

    PresenceCard {
        details,
        state,
        details_url: details_url.into(),
        large_image_text: APP_NAME.into(),
        large_image_url: PROJECT_URL.into(),
        // The caption belongs to the emblem, so it follows the same switch.
        small_image_text: if options.show_rank_emblem { rank_caption(player, options) } else { String::new() },
        status_display,
        rank_tier: player.filter(|_| options.show_rank_emblem).and_then(|p| p.rank_tier),
    }
}

/// The playlist shown before the map, once the match mode is known. Casual covers TDM, casual
/// defuse and custom: the game's log does not tell them apart.
fn mode_label(mode: MatchMode) -> Option<&'static str> {
    match mode {
        MatchMode::Ranked => Some("Ranked"),
        MatchMode::Casual => Some("Casual"),
        MatchMode::Unknown => None,
    }
}

/// The small image's hover caption: the rank, and (when chosen) the rating.
fn rank_caption(player: Option<&PlayerSeasonBadge>, options: &DiscordPresenceOptions) -> String {
    let Some(player) = player else { return String::new() };
    let mut label = player.rank_label.clone();
    if let Some(mmr) = player.mmr.filter(|m| options.show_ranked_rating && *m > 0) {
        label = if label.is_empty() { format!("{mmr} MMR") } else { format!("{label} · {mmr} MMR") };
    }
    truncate(label)
}

/// Joins the non-blank parts with the separator the rest of the card uses.
fn join(parts: &[Option<String>]) -> String {
    let kept: Vec<&str> = parts.iter().flatten().map(String::as_str).filter(|p| !p.trim().is_empty()).collect();
    truncate(kept.join(" · "))
}

/// At most MAX_LENGTH UTF-16 units (.NET string length), the last one an ellipsis when cut.
fn truncate(text: String) -> String {
    if text.encode_utf16().count() <= MAX_LENGTH {
        return text;
    }
    let mut units = 0;
    let mut cut: String = text
        .chars()
        .take_while(|c| {
            units += c.len_utf16();
            units < MAX_LENGTH
        })
        .collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::AppSettings;

    fn badge() -> PlayerSeasonBadge {
        PlayerSeasonBadge {
            name: "frosty".into(),
            ranked_wins: 41,
            ranked_losses: 23,
            rank_label: "Gold 2".into(),
            rank_tier: Some(4),
            mmr: Some(1440),
        }
    }

    fn plain(name: &str, wins: i64, losses: i64) -> PlayerSeasonBadge {
        PlayerSeasonBadge { name: name.into(), ranked_wins: wins, ranked_losses: losses, ..Default::default() }
    }

    fn standard() -> DiscordPresenceOptions {
        DiscordPresenceOptions::default()
    }

    fn full() -> DiscordPresenceOptions {
        DiscordPresenceOptions { show_ranked_rating: true, ..Default::default() }
    }

    fn card(presence: GamePresence, player: Option<&PlayerSeasonBadge>) -> PresenceCard {
        compose(presence, player, &standard(), None)
    }

    #[test]
    fn in_game_says_playing_with_who_and_the_rank_below() {
        let c = card(GamePresence::InGame, Some(&badge()));
        assert_eq!(c.details, "Critical Ops");
        assert_eq!(c.state, "frosty · Gold 2 · 41W-23L");
        assert_eq!(c.rank_tier, Some(4));
    }

    #[test]
    fn the_in_game_status_line_shows_the_details() {
        assert_eq!(card(GamePresence::InGame, Some(&badge())).status_display, PresenceStatusDisplay::Details);
    }

    #[test]
    fn in_game_without_a_badge_keeps_it_clean() {
        let c = card(GamePresence::InGame, None);
        assert_eq!(c.details, "Critical Ops");
        assert_eq!(c.state, "");
        assert_eq!(c.rank_tier, None);
        assert_eq!(c.small_image_text, "");
    }

    #[test]
    fn a_zero_wins_player_shows_the_record() {
        let c = card(GamePresence::InGame, Some(&plain("rookie", 0, 4)));
        assert_eq!(c.details, "Critical Ops");
        assert_eq!(c.state, "rookie · 0W-4L");
    }

    #[test]
    fn a_season_without_a_match_omits_the_record() {
        assert_eq!(card(GamePresence::InGame, Some(&plain("rookie", 0, 0))).state, "rookie");
    }

    #[test]
    fn the_emblem_caption_carries_the_rating_only_when_chosen() {
        assert_eq!(compose(GamePresence::InGame, Some(&badge()), &standard(), None).small_image_text, "Gold 2");
        assert_eq!(compose(GamePresence::InGame, Some(&badge()), &full(), None).small_image_text, "Gold 2 · 1440 MMR");
    }

    #[test]
    fn minimal_keeps_the_player_out_of_the_card_entirely() {
        let c = compose(GamePresence::InGame, Some(&badge()), &DiscordPresenceOptions::minimal(), None);
        assert_eq!(c.details, "Critical Ops");
        assert_eq!(c.state, "");
        assert_eq!(c.rank_tier, None);
        assert_eq!(c.small_image_text, "");
        assert!(!c.details.contains("frosty") && !c.state.contains("frosty") && !c.state.contains("Gold"));
    }

    /// Each switch removes exactly the fact it names and leaves the rest of the card alone.
    #[test]
    fn rank_and_name_are_each_removed_on_their_own() {
        use GamePresence::*;
        for (presence, show_rank, show_name, state) in [
            (InGame, false, true, "frosty · 41W-23L"),
            (InGame, true, false, "Gold 2 · 41W-23L"),
            (InGame, true, true, "frosty · Gold 2 · 41W-23L"),
            (InGame, false, false, "41W-23L"),
            (Starting, false, true, "frosty"),
            (Starting, true, false, "Gold 2"),
            (Starting, true, true, "frosty · Gold 2"),
            (Starting, false, false, ""),
            (NotRunning, false, true, "frosty"),
            (NotRunning, true, false, "Gold 2"),
            (NotRunning, true, true, "frosty · Gold 2"),
            (NotRunning, false, false, ""),
        ] {
            let options = DiscordPresenceOptions { show_rank, show_player_name: show_name, ..standard() };
            assert_eq!(compose(presence, Some(&badge()), &options, None).state, state, "{presence:?} {show_rank} {show_name}");
        }
    }

    #[test]
    fn turning_off_the_record_leaves_the_name_alone() {
        let options = DiscordPresenceOptions { show_ranked_record: false, ..standard() };
        assert_eq!(compose(GamePresence::InGame, Some(&badge()), &options, None).state, "frosty · Gold 2");
    }

    #[test]
    fn turning_off_the_emblem_drops_the_small_image_and_its_caption() {
        let options = DiscordPresenceOptions { show_rank_emblem: false, ..standard() };
        let c = compose(GamePresence::InGame, Some(&badge()), &options, None);
        assert_eq!(c.rank_tier, None);
        assert_eq!(c.small_image_text, "");
        // The rank itself is a separate switch, so it stays on the live line.
        assert_eq!(c.state, "frosty · Gold 2 · 41W-23L");
    }

    #[test]
    fn the_status_line_follows_the_chooser() {
        let options = DiscordPresenceOptions { status_display: PresenceStatusDisplay::State, ..standard() };
        assert_eq!(compose(GamePresence::InGame, Some(&badge()), &options, None).status_display, PresenceStatusDisplay::State);
    }

    #[test]
    fn the_launcher_card_follows_the_same_switches() {
        let hidden = DiscordPresenceOptions { show_player_name: false, show_rank: false, ..standard() };
        let shown = card(GamePresence::NotRunning, Some(&badge()));
        let c = compose(GamePresence::NotRunning, Some(&badge()), &hidden, None);
        assert_eq!(shown.state, "frosty · Gold 2");
        assert_eq!(c.state, "");
        // The emblem is a switch of its own, so hiding the name and the rank keeps it.
        assert_eq!(c.rank_tier, Some(4));
    }

    #[test]
    fn the_game_and_the_project_are_both_clickable() {
        let c = card(GamePresence::InGame, Some(&badge()));
        assert_eq!(c.details_url, "https://criticalopsgame.com/");
        assert_eq!(c.large_image_url, "https://github.com/inspectsoftware/Optima");
    }

    #[test]
    fn launching_shows_who_is_launching() {
        let c = card(GamePresence::Starting, Some(&badge()));
        assert_eq!(c.details, "Launching");
        assert_eq!(c.state, "frosty · Gold 2");
        assert_eq!(c.rank_tier, Some(4));
        assert_eq!(c.large_image_text, "Optima");
    }

    #[test]
    fn launching_before_the_badge_loads_has_no_state() {
        let c = card(GamePresence::Starting, None);
        assert_eq!(c.details, "Launching");
        assert_eq!(c.state, "");
    }

    #[test]
    fn idle_is_the_launcher_card() {
        let c = card(GamePresence::NotRunning, None);
        assert_eq!(c.details, "Idling...");
        assert_eq!(c.state, "");
    }

    #[test]
    fn the_launcher_card_shows_the_player_once_their_rank_is_known() {
        let c = card(GamePresence::NotRunning, Some(&badge()));
        assert_eq!(c.details, "Idling...");
        assert_eq!(c.state, "frosty · Gold 2");
        assert_eq!(c.rank_tier, Some(4));
    }

    #[test]
    fn overlong_strings_are_truncated_with_an_ellipsis() {
        let c = card(GamePresence::InGame, Some(&plain(&"x".repeat(200), 1, 1)));
        assert!(c.state.encode_utf16().count() <= 120);
        assert!(c.state.ends_with('…'));
    }

    /// The signature decides whether a new card is pushed at all.
    #[test]
    fn every_visible_change_moves_the_signature() {
        let baseline = card(GamePresence::InGame, Some(&badge())).signature();
        assert_ne!(baseline, card(GamePresence::InGame, None).signature());
        assert_ne!(baseline, compose(GamePresence::InGame, Some(&badge()), &full(), None).signature());
        assert_ne!(baseline, compose(GamePresence::InGame, Some(&badge()), &DiscordPresenceOptions::minimal(), None).signature());
        assert_ne!(baseline, card(GamePresence::NotRunning, Some(&badge())).signature());
    }

    #[test]
    fn an_identical_card_keeps_its_signature() {
        assert_eq!(card(GamePresence::InGame, Some(&badge())).signature(), card(GamePresence::InGame, Some(&badge())).signature());
    }

    /// A configuration written before the chooser existed only has the old three-step text, so the
    /// step keeps meaning what it meant: anything unrecognized falls back to Standard.
    #[test]
    fn the_legacy_detail_text_still_decides_the_card() {
        for (detail, expect_name, expect_record) in
            [("Minimal", false, false), ("Standard", true, true), ("Full", true, true), ("nonsense", true, true), ("", true, true)]
        {
            let settings = AppSettings { discord_presence_detail: detail.into(), ..Default::default() };
            let c = compose(GamePresence::InGame, Some(&badge()), &settings.effective_presence_options(), None);
            assert_eq!(c.state.contains("frosty"), expect_name, "{detail}");
            assert_eq!(c.state.contains("41W-23L"), expect_record, "{detail}");
        }
    }

    #[test]
    fn an_explicit_chooser_result_wins_over_the_legacy_text() {
        let settings =
            AppSettings { discord_presence_detail: "Minimal".into(), discord_presence_options: Some(full()), ..Default::default() };
        let c = compose(GamePresence::InGame, Some(&badge()), &settings.effective_presence_options(), None);
        assert_eq!(c.state, "frosty · Gold 2 · 41W-23L");
        assert_eq!(c.small_image_text, "Gold 2 · 1440 MMR");
    }

    const MATCH_START: i64 = 1_793_131_200 * 10_000_000; // 2026-10-27 20:00 UTC

    fn in_match(map: &str, mode: MatchMode) -> MatchState {
        MatchState { phase: MatchPhase::InMatch, map: map.into(), mode, since: Some(MATCH_START) }
    }

    fn in_menu() -> MatchState {
        MatchState { phase: MatchPhase::InMenu, since: Some(MATCH_START), ..MatchState::NONE }
    }

    #[test]
    fn in_a_match_the_map_follows_the_game() {
        let c = compose(GamePresence::InGame, Some(&badge()), &standard(), Some(&in_match("Raid", MatchMode::Unknown)));
        assert_eq!(c.details, "Critical Ops · Raid");
        assert_eq!(c.state, "frosty · Gold 2 · 41W-23L");
    }

    #[test]
    fn a_known_mode_is_named_before_the_map() {
        for (mode, details) in [
            (MatchMode::Ranked, "Critical Ops · Ranked · Heat"),
            (MatchMode::Casual, "Critical Ops · Casual · Heat"),
            (MatchMode::Unknown, "Critical Ops · Heat"),
        ] {
            assert_eq!(compose(GamePresence::InGame, Some(&badge()), &standard(), Some(&in_match("Heat", mode))).details, details);
        }
    }

    #[test]
    fn in_the_games_menu_the_state_says_so() {
        let c = compose(GamePresence::InGame, Some(&badge()), &standard(), Some(&in_menu()));
        assert_eq!(c.details, "Critical Ops");
        assert_eq!(c.state, "In menu · frosty · Gold 2 · 41W-23L");
    }

    #[test]
    fn minimal_in_a_match_still_hides_the_player() {
        let minimal = DiscordPresenceOptions::minimal();
        let m = compose(GamePresence::InGame, Some(&badge()), &minimal, Some(&in_match("Raid", MatchMode::Ranked)));
        let menu = MatchState { phase: MatchPhase::InMenu, ..MatchState::NONE };
        let in_menu = compose(GamePresence::InGame, Some(&badge()), &minimal, Some(&menu));
        assert_eq!(m.details, "Critical Ops · Ranked · Raid");
        assert_eq!(m.state, "");
        assert_eq!(in_menu.state, "In menu");
        assert_eq!(m.rank_tier, None);
    }

    #[test]
    fn a_match_state_is_ignored_outside_the_game() {
        let m = in_match("Raid", MatchMode::Ranked);
        assert_eq!(compose(GamePresence::NotRunning, Some(&badge()), &standard(), Some(&m)).details, "Idling...");
        assert_eq!(compose(GamePresence::Starting, Some(&badge()), &standard(), Some(&m)).details, "Launching");
    }
}
