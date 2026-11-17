//! The PLAYER card in Settings (TrackedPlayerQuery.cs): one box that takes an in-game name or an
//! account id, and the choice of what gets stored once it has been looked up.

use super::{CopsApiClient, CopsLookupResult, CopsLookupStatus, CopsPlayerProfile, rank_ladder};
use crate::models::PlayerAccount;
use crate::text;

/// What one press of Track decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackOutcome {
    /// The box was empty; nothing was looked up and nothing changes.
    Empty,
    /// The API answered with a profile; its own name and id become the tracked player.
    Found,
    /// The API answered that there is no such player; the tracked player stays as it was.
    NotFound,
    /// The API could not be reached; what was typed becomes the tracked player as typed.
    Unreachable,
}

/// The outcome of a Track press and the identity it stores, when it stores one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackDecision {
    pub outcome: TrackOutcome,
    pub ign: String,
    pub account_id: Option<i64>,
}

impl TrackDecision {
    /// Whether this press changes Optima's tracked player.
    pub fn tracks(&self) -> bool {
        matches!(self.outcome, TrackOutcome::Found | TrackOutcome::Unreachable)
    }
}

/// The typed text as an account id when it is digits only, else none.
pub fn as_account_id(typed: &str) -> Option<i64> {
    let text = typed.trim();
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse::<i64>().ok().filter(|id| *id > 0)
}

/// Looks the box up. Digits are tried as an account id first and, when no account has that id, as a
/// name too: nothing stops a player from calling themselves 1337.
pub fn lookup(api: &CopsApiClient, typed: &str) -> CopsLookupResult {
    api.lookup_player(typed.trim(), as_account_id(typed))
}

/// What a lookup means for the tracked player. A profile that answered is stored by its own name and
/// id, so a name in the wrong case or an id of a renamed player stores what the game has. With the
/// API unreachable the typed text is kept as it is (digits as the id, anything else as the name), so
/// the player is still set and the stats fill in once the API answers.
pub fn decide(typed: &str, lookup: &CopsLookupResult) -> TrackDecision {
    let text = typed.trim();
    let decision = |outcome, ign: &str, account_id| TrackDecision { outcome, ign: ign.into(), account_id };
    if text.is_empty() {
        return decision(TrackOutcome::Empty, "", None);
    }
    if lookup.is_found() {
        let profile = lookup.profile.as_ref().expect("a found lookup has a profile");
        let id = if profile.user_id > 0 { Some(profile.user_id) } else { as_account_id(text) };
        return decision(TrackOutcome::Found, &profile.name, id);
    }
    if lookup.status == CopsLookupStatus::Error {
        let id = as_account_id(text);
        return decision(TrackOutcome::Unreachable, if id.is_none() { text } else { "" }, id);
    }
    decision(TrackOutcome::NotFound, "", None)
}

/// The account id to keep when only a name is typed, as the setup wizard asks for it. The stored id
/// belongs to the stored name and every lookup tries the id first, so a different name drops it:
/// otherwise the old player went on being tracked by id under the new name.
pub fn id_for_name(stored_ign: &str, stored_id: Option<i64>, typed_ign: &str) -> Option<i64> {
    if text::eq_ignore_case(stored_ign.trim(), typed_ign.trim()) { stored_id } else { None }
}

/// The saved list with this identity in it: an entry for the same player is updated, not doubled.
pub fn with_saved(saved: &[PlayerAccount], ign: &str, account_id: Option<i64>) -> Vec<PlayerAccount> {
    let ign = ign.trim();
    let Some(existing) = saved.iter().position(|a| a.matches(ign, account_id)) else {
        let mut list = saved.to_vec();
        list.push(PlayerAccount { ign: ign.into(), account_id, ..Default::default() });
        return list;
    };
    // The key stays, so the title-bar switcher's row is the same row; the label is kept too. So is a
    // name or id the save does not carry: one made while the stats API was down has only one of
    // them, and must not cost the entry the other.
    let merged = PlayerAccount {
        ign: if ign.is_empty() { saved[existing].ign.clone() } else { ign.into() },
        account_id: account_id.or(saved[existing].account_id),
        ..saved[existing].clone()
    };
    // Saved twice while the API was down, once by name and once by id, the same player is two
    // partial entries; completed, both are this one, and only the first is kept.
    saved
        .iter()
        .enumerate()
        .filter_map(|(i, a)| match i == existing {
            true => Some(merged.clone()),
            false if a.matches(&merged.ign, merged.account_id) => None,
            false => Some(a.clone()),
        })
        .collect()
}

/// The line under the name on the result card, such as "lv 61 · Gold 2 · ranked 214W-188L · K/D 1.18".
pub fn summary(profile: &CopsPlayerProfile) -> String {
    let mut parts = Vec::new();
    if profile.level > 0 {
        parts.push(format!("lv {}", profile.level));
    }
    let rank = rank_ladder::label(profile.rank, profile.mmr);
    if !rank.is_empty() {
        parts.push(rank);
    }
    if let Some(ranked) = profile.current_season().map(|s| s.ranked).filter(|r| !r.is_zero()) {
        parts.push(format!("ranked {}W-{}L", ranked.wins, ranked.losses));
        let kd = if ranked.deaths == 0 {
            ranked.kills.to_string()
        } else {
            format!("{:.2}", ranked.kills as f64 / ranked.deaths as f64)
        };
        parts.push(format!("K/D {kd}"));
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::tests::Fake;
    use crate::stats::client::tests::{PROFILE_JSON, ids_fail_names_answer};
    use crate::stats::{CopsModeStats, CopsSeasonStats};

    fn frosty() -> CopsPlayerProfile {
        CopsPlayerProfile { user_id: 259425939, name: "frosty".into(), level: 12, ..Default::default() }
    }

    fn result(status: CopsLookupStatus, profile: Option<CopsPlayerProfile>) -> CopsLookupResult {
        CopsLookupResult::new(status, profile, "")
    }

    fn account(key: &str, ign: &str, account_id: Option<i64>) -> PlayerAccount {
        PlayerAccount { key: key.into(), ign: ign.into(), account_id, label: None }
    }

    #[test]
    fn digits_only_read_as_an_account_id() {
        for (typed, expected) in [
            ("48211907", Some(48211907)),
            ("  42 ", Some(42)),
            ("Kestrel", None),
            ("12ab", None),
            ("-5", None),
            ("+5", None),
            ("0", None),
            ("", None),
            ("99999999999999999999", None),
        ] {
            assert_eq!(as_account_id(typed), expected, "{typed:?}");
        }
    }

    #[test]
    fn a_found_player_is_stored_by_the_profiles_own_name_and_id() {
        let d = decide("FROSTY", &result(CopsLookupStatus::Found, Some(frosty())));
        assert_eq!(d.outcome, TrackOutcome::Found);
        assert!(d.tracks());
        assert_eq!((d.ign.as_str(), d.account_id), ("frosty", Some(259425939)));
    }

    #[test]
    fn an_unreachable_api_stores_digits_as_the_id() {
        let d = decide("48211907", &result(CopsLookupStatus::Error, None));
        assert_eq!(d.outcome, TrackOutcome::Unreachable);
        assert!(d.tracks());
        assert_eq!((d.ign.as_str(), d.account_id), ("", Some(48211907)));
    }

    #[test]
    fn an_unreachable_api_stores_a_name_as_typed() {
        let d = decide(" Kestrel ", &result(CopsLookupStatus::Error, None));
        assert!(d.tracks());
        assert_eq!((d.ign.as_str(), d.account_id), ("Kestrel", None));
    }

    #[test]
    fn a_not_found_player_changes_nothing() {
        let d = decide("nobody", &CopsLookupResult::not_found_player());
        assert_eq!(d.outcome, TrackOutcome::NotFound);
        assert!(!d.tracks());
    }

    #[test]
    fn an_empty_box_changes_nothing() {
        assert!(!decide("  ", &CopsLookupResult::not_found_player()).tracks());
    }

    #[test]
    fn digits_are_tried_as_an_id_first() {
        let fake = Fake::answering(200, PROFILE_JSON);
        assert!(lookup(&CopsApiClient::new(&fake), "259425939").is_found());
        assert!(fake.last_url().unwrap().ends_with("profile?ids=259425939"));
    }

    #[test]
    fn digits_no_account_has_are_tried_as_a_name() {
        // The API answers an unknown id with HTTP 500, like an unknown name.
        let fake = ids_fail_names_answer();
        assert!(lookup(&CopsApiClient::new(&fake), "1337").is_found());
        assert!(fake.last_url().unwrap().ends_with("profile?usernames=1337"));
    }

    #[test]
    fn a_name_is_only_looked_up_as_a_name() {
        let fake = Fake::answering(200, PROFILE_JSON);
        assert!(lookup(&CopsApiClient::new(&fake), "frosty").is_found());
        assert_eq!(fake.urls().len(), 1);
        assert!(fake.last_url().unwrap().ends_with("profile?usernames=frosty"));
    }

    #[test]
    fn a_name_typed_for_someone_else_drops_the_stored_id() {
        for (stored_ign, stored_id, typed, expected) in [
            ("Kestrel", Some(48211907), "Kestrel", Some(48211907)),
            ("Kestrel", Some(48211907), " kestrel ", Some(48211907)),
            ("Kestrel", Some(48211907), "Falcon", None),
            ("Kestrel", Some(48211907), "", None),
            ("", Some(48211907), "", Some(48211907)),
        ] {
            assert_eq!(id_for_name(stored_ign, stored_id, typed), expected, "{stored_ign:?} {typed:?}");
        }
    }

    #[test]
    fn saving_the_same_player_again_replaces_the_entry() {
        let saved = [PlayerAccount { label: Some("Main".into()), ..account("k1", "OldName", Some(7)) }];
        let updated = with_saved(&saved, "NewName", Some(7));
        assert_eq!(updated.len(), 1);
        assert_eq!((updated[0].key.as_str(), updated[0].ign.as_str(), updated[0].label.as_deref()), ("k1", "NewName", Some("Main")));
    }

    #[test]
    fn saving_another_player_adds_an_entry() {
        let updated = with_saved(&[account("k", "frosty", Some(1))], "Kestrel", Some(2));
        assert_eq!(updated.iter().map(|a| a.ign.as_str()).collect::<Vec<_>>(), ["frosty", "Kestrel"]);
    }

    #[test]
    fn a_saved_entry_holds_the_player_only_with_the_whole_identity() {
        for (ign, id, tracked_ign, tracked_id, expected) in [
            ("Kestrel", Some(48211907), "Kestrel", Some(48211907), true),
            ("", Some(48211907), "Kestrel", Some(48211907), false),
            ("osprey", None, "Osprey", Some(777), false),
            ("OldName", Some(7), "NewName", Some(7), false),
            ("", Some(48211907), "", Some(48211907), true),
            ("osprey", None, "osprey", None, true),
            ("frosty", Some(7), "frosty", Some(8), false),
        ] {
            assert_eq!(account("k", ign, id).holds(tracked_ign, tracked_id, true), expected, "{ign:?} {tracked_ign:?}");
        }
    }

    #[test]
    fn a_name_in_another_case_is_held_unless_it_is_the_games_spelling() {
        let a = account("k", "Kestrel", Some(48211907));
        assert!(a.holds("kestrel", None, false));
        assert!(!a.holds("kestrel", None, true));
    }

    #[test]
    fn saving_with_only_the_name_keeps_the_saved_id() {
        // Saved with the API up; saved again with it down, by a name typed in another case.
        let updated = with_saved(&[account("k", "Kestrel", Some(48211907))], "kestrel", None);
        assert_eq!(updated.len(), 1);
        assert_eq!((updated[0].key.as_str(), updated[0].account_id), ("k", Some(48211907)));
    }

    #[test]
    fn saving_with_only_the_id_keeps_the_saved_name() {
        let updated = with_saved(&[account("k", "Kestrel", Some(48211907))], "", Some(48211907));
        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0].ign, "Kestrel");
    }

    #[test]
    fn saving_the_found_player_completes_an_entry_saved_while_the_api_was_down() {
        let updated = with_saved(&[account("k", "", Some(48211907))], "Kestrel", Some(48211907));
        assert_eq!(updated.len(), 1);
        assert_eq!((updated[0].key.as_str(), updated[0].ign.as_str(), updated[0].account_id), ("k", "Kestrel", Some(48211907)));
    }

    #[test]
    fn completing_the_player_folds_the_entry_saved_by_name_and_the_one_saved_by_id() {
        // Saved twice while the API was down: by the name, then by the id.
        let saved = [
            PlayerAccount { label: Some("main".into()), ..account("by-name", "Kestrel", None) },
            account("by-id", "", Some(482)),
            account("other", "Bravo", Some(777)),
        ];
        let updated = with_saved(&saved, "Kestrel", Some(482));
        assert_eq!(updated.len(), 2);
        let first = &updated[0];
        assert_eq!((first.key.as_str(), first.label.as_deref(), first.ign.as_str(), first.account_id), ("by-name", Some("main"), "Kestrel", Some(482)));
        assert_eq!(updated[1].key, "other");
    }

    #[test]
    fn two_ids_decide_on_their_own_otherwise_the_names() {
        for (ign, id, other_ign, other_id, expected) in [
            ("frosty", Some(7), "FROSTY", Some(7), true),
            ("OldName", Some(7), "NewName", Some(7), true),
            ("frosty", Some(7), "frosty", Some(8), false),
            ("frosty", None, "frosty", Some(8), true),
            ("", Some(7), "frosty", None, false),
            ("", None, "", None, false),
        ] {
            assert_eq!(account("k", ign, id).matches(other_ign, other_id), expected, "{ign:?} {other_ign:?}");
        }
    }

    #[test]
    fn an_account_saved_by_id_alone_is_named_by_its_id() {
        assert_eq!(account("k", "", Some(48211907)).display_name(), "48211907");
    }

    #[test]
    fn the_summary_carries_level_rank_and_ranked_record() {
        let season = CopsSeasonStats {
            season: 19,
            ranked: CopsModeStats { kills: 118, deaths: 100, assists: 0, wins: 214, losses: 188 },
            ..Default::default()
        };
        let profile = CopsPlayerProfile {
            user_id: 1,
            name: "Kestrel".into(),
            level: 61,
            seasons: vec![season],
            rank: Some(4),
            mmr: Some(1430),
            ..Default::default()
        };
        assert_eq!(summary(&profile), "lv 61 · Gold 2 · ranked 214W-188L · K/D 1.18");
    }

    #[test]
    fn the_summary_leaves_out_what_the_profile_does_not_have() {
        let rookie = CopsPlayerProfile { user_id: 1, name: "rookie".into(), level: 3, ..Default::default() };
        assert_eq!(summary(&rookie), "lv 3");
    }

    #[test]
    fn an_older_config_with_tracked_players_still_loads() {
        // Written by a build that had the tracked-players list and the HOME strip for it.
        let json = r#"{
              "playerIgn": "frosty",
              "playerAccountId": 259425939,
              "savedAccounts": [ { "key": "k1", "ign": "frosty", "accountId": 259425939 } ],
              "trackedPlayers": [ { "key": "k2", "ign": "Kestrel", "accountId": 48211907 } ],
              "homeWidgets": [ "status", "friends", "player" ]
            }"#;
        let settings: crate::models::AppSettings = crate::json::from_slice(json.as_bytes()).unwrap().unwrap();
        assert_eq!((settings.player_ign.as_str(), settings.player_account_id), ("frosty", Some(259425939)));
        assert_eq!(settings.saved_accounts.len(), 1);
        // The layout keeps the id as written; HOME drops ids its catalog no longer has when it reads it.
        assert_eq!(settings.home_widgets.as_deref(), Some(&["status".to_string(), "friends".into(), "player".into()][..]));
        assert!(!String::from_utf8(crate::json::to_indented(&settings)).unwrap().contains("trackedPlayers"));
    }
}
