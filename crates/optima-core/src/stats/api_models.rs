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
