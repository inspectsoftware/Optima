//! The Critical Ops public API's player profile, as Optima reads it (CopsApiModels.cs).

use serde_json::Value;

use crate::json::Stamp;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CopsModeStats {
    pub kills: i64,
    pub deaths: i64,
    pub assists: i64,
    pub wins: i64,
    pub losses: i64,
}

impl CopsModeStats {
    pub const ZERO: Self = Self { kills: 0, deaths: 0, assists: 0, wins: 0, losses: 0 };

    pub fn matches_counted(&self) -> i64 {
        self.wins + self.losses
    }

    /// What was played between two readings; a counter that went down (a reset) counts as nothing.
    pub fn delta_of(before: &Self, after: &Self) -> Self {
        Self {
            kills: (after.kills - before.kills).max(0),
            deaths: (after.deaths - before.deaths).max(0),
            assists: (after.assists - before.assists).max(0),
            wins: (after.wins - before.wins).max(0),
            losses: (after.losses - before.losses).max(0),
        }
    }

    pub fn is_zero(&self) -> bool {
        *self == Self::ZERO
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CopsSeasonStats {
    pub season: i32,
    pub ranked: CopsModeStats,
    pub casual: CopsModeStats,
    pub custom: CopsModeStats,
    pub user_id: i64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CopsPlayerProfile {
    pub user_id: i64,
    pub name: String,
    pub level: i32,
    pub seasons: Vec<CopsSeasonStats>,
    pub clan_name: Option<String>,
    pub clan_tag: Option<String>,
    pub rank: Option<i32>,
    pub mmr: Option<i64>,
    pub highest_rank: Option<i32>,
    pub leaderboard_position: Option<i64>,
    pub current_xp: Option<i64>,
    pub next_level_xp: Option<i64>,
    pub clan_member_rank: Option<i32>,
    pub clan_joined_at: Option<Stamp>,
    pub banned: bool,
    pub ban_detail: Option<String>,
}

impl CopsPlayerProfile {
    /// The highest season number (the first of equals, as MaxBy).
    pub fn current_season(&self) -> Option<&CopsSeasonStats> {
        self.seasons.iter().fold(None, |best: Option<&CopsSeasonStats>, s| match best {
            Some(b) if b.season >= s.season => Some(b),
            _ => Some(s),
        })
    }

    /// The current season stamped with the player's id: what a session's baseline keeps.
    pub fn snapshot(&self) -> Option<CopsSeasonStats> {
        self.current_season().map(|s| CopsSeasonStats { user_id: self.user_id, ..*s })
    }

    pub fn level_progress(&self) -> Option<f64> {
        match (self.current_xp, self.next_level_xp) {
            (Some(xp), Some(next)) if next > 0 => Some((xp as f64 / next as f64).clamp(0.0, 1.0)),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CopsProfileDelta {
    pub season: i32,
    pub ranked: CopsModeStats,
    pub casual: CopsModeStats,
    pub custom: CopsModeStats,
}

impl CopsProfileDelta {
    pub fn is_zero(&self) -> bool {
        self.ranked.is_zero() && self.casual.is_zero() && self.custom.is_zero()
    }

    /// What was played between two readings of the current season. None without a current season
    /// after, or when the readings are of two different players.
    pub fn between(before: Option<&CopsPlayerProfile>, after: Option<&CopsPlayerProfile>) -> Option<Self> {
        let after_profile = after?;
        let current = after_profile.current_season()?;
        if let Some(b) = before
            && b.user_id > 0
            && after_profile.user_id > 0
            && b.user_id != after_profile.user_id
        {
            return None;
        }
        let base = before.and_then(|b| b.seasons.iter().find(|s| s.season == current.season));
        let zero = CopsModeStats::ZERO;
        Some(Self {
            season: current.season,
            ranked: CopsModeStats::delta_of(base.map_or(&zero, |b| &b.ranked), &current.ranked),
            casual: CopsModeStats::delta_of(base.map_or(&zero, |b| &b.casual), &current.casual),
            custom: CopsModeStats::delta_of(base.map_or(&zero, |b| &b.custom), &current.custom),
        })
    }
}

fn int64(v: Option<&Value>) -> Option<i64> {
    v?.as_i64()
}

fn int32(v: Option<&Value>) -> Option<i32> {
    v?.as_i64().and_then(|n| i32::try_from(n).ok())
}

fn first_long(obj: &Value, names: &[&str]) -> Option<i64> {
    names.iter().find_map(|n| obj.get(n)?.as_i64())
}

fn first_bool(obj: &Value, names: &[&str]) -> Option<bool> {
    names.iter().find_map(|n| obj.get(n)?.as_bool())
}

fn first_text(obj: &Value, names: &[&str]) -> Option<String> {
    names.iter().find_map(|n| obj.get(n)?.as_str().filter(|s| !s.is_empty()).map(String::from))
}

fn mode(row: &Value, name: &str) -> CopsModeStats {
    let Some(m) = row.get(name).filter(|m| m.is_object()) else { return CopsModeStats::ZERO };
    let n = |k: &str| int64(m.get(k)).unwrap_or(0);
    CopsModeStats { kills: n("k"), deaths: n("d"), assists: n("a"), wins: n("w"), losses: n("l") }
}

fn format_remaining(seconds: i64) -> String {
    if seconds >= 86_400 {
        format!("{}d", seconds / 86_400)
    } else if seconds >= 3600 {
        format!("{}h", seconds / 3600)
    } else {
        format!("{}m", seconds / 60)
    }
}

/// The profile endpoint's answer (an object, or an array whose first item is the profile).
pub fn parse_profile(json: &str) -> Option<CopsPlayerProfile> {
    let doc: Value = serde_json::from_str(json).ok()?;
    let root = match &doc {
        Value::Array(items) => items.first()?,
        other => other,
    };
    root.as_object()?;

    let basic = root.get("basicInfo");
    let level_info = basic.and_then(|b| b.get("playerLevel"));
    let user_id = basic.and_then(|b| int64(b.get("userID"))).unwrap_or(0);
    let name = basic.and_then(|b| b.get("name")?.as_str()).unwrap_or("").to_string();
    let level = level_info.and_then(|l| int32(l.get("level"))).unwrap_or(0);
    let level_object = level_info.filter(|l| l.is_object());
    let current_xp = level_object.and_then(|l| int64(l.get("current_xp")));
    let next_level_xp = level_object.and_then(|l| int64(l.get("next_level_xp")));

    let stats = root.get("stats");
    let seasons: Vec<CopsSeasonStats> = stats
        .and_then(|s| s.get("seasonal_stats")?.as_array())
        .map(|rows| {
            rows.iter()
                .map(|row| CopsSeasonStats {
                    season: int32(row.get("season")).unwrap_or(0),
                    ranked: mode(row, "ranked"),
                    casual: mode(row, "casual"),
                    custom: mode(row, "custom"),
                    user_id: 0,
                })
                .collect()
        })
        .unwrap_or_default();

    let ranked = stats.and_then(|s| s.get("ranked")).filter(|r| r.is_object());
    let rank = ranked.and_then(|r| int32(r.get("rank")));
    let mmr = ranked.and_then(|r| int64(r.get("mmr")));
    let highest_rank = ranked.and_then(|r| int32(r.get("highest_rank")));
    let leaderboard_position = stats.and_then(|s| s.get("leaderboard_data")).filter(|l| l.is_object()).and_then(|l| int64(l.get("position")));

    let clan = root.get("clan").filter(|c| c.is_object());
    let clan_basic = clan.and_then(|c| c.get("basicInfo")).filter(|b| b.is_object());
    let (mut clan_name, mut clan_tag, mut clan_member_rank, mut clan_joined_at) = (None, None, None, None);
    if let (Some(clan), Some(cb)) = (clan, clan_basic) {
        clan_name = cb.get("name").and_then(|v| v.as_str()).map(String::from);
        clan_tag = cb.get("tag").and_then(|v| v.as_str()).map(String::from);
        clan_member_rank = int32(clan.get("memberRank"));
        // Written without a timezone, in game-server terms; as UTC it is still the right day.
        clan_joined_at = clan
            .get("joined")
            .and_then(|v| v.as_str())
            .and_then(|s| Stamp(s.into()).unix_ticks())
            .map(Stamp::from_unix_ticks);
    }

    // A ban object also comes back for an account in clean standing, so a ban needs a running clock
    // or an explicit flag; a shape with none of the known keys is taken as a ban.
    let (mut banned, mut ban_detail) = (false, None);
    match root.get("ban") {
        Some(Value::String(s)) => {
            banned = true;
            ban_detail = Some(s.clone());
        }
        Some(ban @ Value::Object(_)) => {
            let seconds_left = first_long(ban, &["SecondsLeft", "seconds_left", "secondsLeft"]);
            let active = first_bool(ban, &["Active", "active", "IsBanned", "is_banned"]);
            let known = ["Type", "type", "Reason", "reason"].iter().any(|k| ban.get(k).is_some())
                || seconds_left.is_some()
                || active.is_some();
            banned = active == Some(true) || seconds_left.is_some_and(|s| s > 0) || !known;
            if banned {
                ban_detail = first_text(ban, &["ReasonName", "reason_name", "detail"])
                    .or_else(|| seconds_left.filter(|s| *s > 0).map(|s| format_remaining(s) + " left"));
            }
        }
        _ => {}
    }

    if name.is_empty() && user_id == 0 && seasons.is_empty() {
        return None;
    }
    Some(CopsPlayerProfile {
        user_id,
        name,
        level,
        seasons,
        clan_name,
        clan_tag,
        rank,
        mmr,
        highest_rank,
        leaderboard_position,
        current_xp,
        next_level_xp,
        clan_member_rank,
        clan_joined_at,
        banned,
        ban_detail,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Captured 2026-10-04 from the public profile endpoint, name and id replaced (CopsApiFixtures.cs).
    pub const RANKED_PROFILE_RESPONSE: &str = include_str!("../../tests/fixtures/cops-ranked-profile.json");
    const BANNED_PROFILE_RESPONSE: &str = include_str!("../../tests/fixtures/cops-banned-profile.json");
    const REAL_PROFILE_RESPONSE: &str = include_str!("../../tests/fixtures/cops-real-profile.json");

    fn profile(json: &str) -> CopsPlayerProfile {
        parse_profile(json).expect("a profile")
    }

    fn mode(k: i64, d: i64, a: i64, w: i64, l: i64) -> CopsModeStats {
        CopsModeStats { kills: k, deaths: d, assists: a, wins: w, losses: l }
    }

    // CopsApiParsingTests
    #[test]
    fn parses_the_real_captured_response() {
        let p = profile(REAL_PROFILE_RESPONSE);
        assert_eq!((p.name.as_str(), p.user_id, p.level), ("frosty", 259425939, 1));
        assert!(p.seasons.len() >= 9, "expected many seasons, got {}", p.seasons.len());
        assert_eq!(p.current_season().unwrap().season, p.seasons.iter().map(|s| s.season).max().unwrap());
    }

    #[test]
    fn the_real_endpoint_answers_with_an_array_root() {
        // usernames= takes a comma list, so even a single lookup comes back as [ {...} ].
        assert!(REAL_PROFILE_RESPONSE.trim_start().starts_with('['));
    }

    #[test]
    fn single_object_root_also_parses() {
        assert_eq!(profile(r#"{"basicInfo":{"userID":7,"name":"solo"}}"#).name, "solo");
    }

    #[test]
    fn garbage_and_empty_shapes_return_none() {
        for json in ["not json at all", "{}", "[]", "null"] {
            assert_eq!(parse_profile(json), None, "{json}");
        }
    }

    #[test]
    fn missing_stats_section_still_parses_basics() {
        let p = profile(r#"{"basicInfo":{"userID":42,"name":"tester"}}"#);
        assert_eq!((p.user_id, p.name.as_str()), (42, "tester"));
        assert!(p.seasons.is_empty());
        assert_eq!(p.current_season(), None);
    }

    #[test]
    fn missing_mode_fields_become_zeros() {
        let p = profile(r#"{"basicInfo":{"name":"x"},"stats":{"seasonal_stats":[{"season":3,"ranked":{"k":7}}]}}"#);
        assert_eq!(p.seasons.len(), 1);
        let season = p.seasons[0];
        assert_eq!(season.season, 3);
        assert_eq!((season.ranked.kills, season.ranked.deaths), (7, 0));
        assert_eq!((season.casual, season.custom), (CopsModeStats::ZERO, CopsModeStats::ZERO));
    }

    // CopsProfileDeltaTests
    fn profile_with(seasons: &[CopsSeasonStats]) -> CopsPlayerProfile {
        CopsPlayerProfile { user_id: 1, name: "p".into(), level: 10, seasons: seasons.to_vec(), ..Default::default() }
    }

    fn season(season: i32, ranked: CopsModeStats) -> CopsSeasonStats {
        CopsSeasonStats { season, ranked, ..Default::default() }
    }

    #[test]
    fn simple_session_delta_is_field_wise() {
        let before = profile_with(&[season(5, mode(100, 80, 30, 40, 35))]);
        let after = profile_with(&[season(5, mode(118, 91, 33, 41, 36))]);
        let delta = CopsProfileDelta::between(Some(&before), Some(&after)).unwrap();
        assert_eq!(delta.season, 5);
        assert_eq!(delta.ranked, mode(18, 11, 3, 1, 1));
        assert!(delta.casual.is_zero());
    }

    #[test]
    fn season_rollover_uses_the_new_season_raw_values() {
        let before = profile_with(&[season(5, mode(500, 400, 100, 200, 180))]);
        let after = profile_with(&[season(5, mode(500, 400, 100, 200, 180)), season(6, mode(12, 9, 2, 1, 0))]);
        let delta = CopsProfileDelta::between(Some(&before), Some(&after)).unwrap();
        assert_eq!((delta.season, delta.ranked), (6, mode(12, 9, 2, 1, 0)));
    }

    #[test]
    fn server_corrections_never_go_negative() {
        let before = profile_with(&[season(5, mode(100, 100, 100, 50, 50))]);
        let after = profile_with(&[season(5, mode(90, 105, 100, 49, 51))]);
        assert_eq!(CopsProfileDelta::between(Some(&before), Some(&after)).unwrap().ranked, mode(0, 5, 0, 0, 1));
    }

    #[test]
    fn missing_snapshots_handled_gracefully() {
        let after = profile_with(&[season(2, mode(5, 3, 1, 1, 0))]);
        assert_eq!(CopsProfileDelta::between(Some(&after), None), None);
        assert_eq!(CopsProfileDelta::between(None, Some(&after)).unwrap().ranked, mode(5, 3, 1, 1, 0));
    }

    #[test]
    fn matches_counted_is_wins_plus_losses() {
        assert_eq!(mode(10, 5, 2, 2, 1).matches_counted(), 3);
    }

    // CopsProfileParsingTests
    #[test]
    fn level_and_experience_are_read_from_the_profile() {
        let p = profile(RANKED_PROFILE_RESPONSE);
        assert_eq!((p.level, p.current_xp, p.next_level_xp), (164, Some(19_760), Some(20_000)));
        let progress = p.level_progress().unwrap();
        assert!((0.98..=0.99).contains(&progress), "{progress}");
    }

    #[test]
    fn clan_membership_is_read_whole() {
        let p = profile(RANKED_PROFILE_RESPONSE);
        assert_eq!((p.clan_name.as_deref(), p.clan_tag.as_deref(), p.clan_member_rank), (Some("PolarisGG"), Some("PLRS"), Some(10)));
        let expected = Stamp("2026-08-09T18:10:10+00:00".into()).unix_ticks();
        assert_eq!(p.clan_joined_at.and_then(|s| s.unix_ticks()), expected);
    }

    #[test]
    fn a_rated_profile_carries_its_rating_and_standing() {
        let p = profile(RANKED_PROFILE_RESPONSE);
        assert_eq!((p.rank, p.mmr, p.highest_rank, p.leaderboard_position), (Some(5), Some(1570), Some(6), Some(8_978)));
        assert_eq!(p.current_season().unwrap().season, 18);
    }

    #[test]
    fn a_profile_without_a_ban_field_is_not_banned() {
        let p = profile(RANKED_PROFILE_RESPONSE);
        assert!(!p.banned);
        assert_eq!(p.ban_detail, None);
    }

    #[test]
    fn a_clean_standing_ban_object_is_not_a_ban() {
        // An ordinary account in clean standing answers with a ban object whose clock is at zero and
        // whose type is not a ban. Presence of the field is not evidence.
        let p = profile(REAL_PROFILE_RESPONSE);
        assert!(!p.banned);
        assert_eq!(p.ban_detail, None);
    }

    #[test]
    fn a_running_ban_is_a_ban_and_says_how_long_is_left() {
        let p = profile(BANNED_PROFILE_RESPONSE);
        assert!(p.banned);
        assert_eq!(p.ban_detail.as_deref(), Some("3h left"));
    }
}
