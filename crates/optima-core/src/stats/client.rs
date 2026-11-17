//! Read-only client for Critical Force's public profile API (CopsApiClient.cs). Everything under
//! `PUBLIC_ROOT` is the part of the game's API third parties may read; everything else on that host
//! is the game's own, and asking it can cost a player their account. So every request goes through
//! `get_public`, which refuses any address outside the public root.

use std::time::Duration;

use ureq::http::Uri;

use super::{CopsPlayerProfile, parse_profile};
use crate::net::{self, Transport};
use crate::text;

pub const PUBLIC_ROOT: &str = "https://default.prod.copsapi.criticalforce.fi/api/public/";
const TIMEOUT: Duration = Duration::from_secs(10);

/// Outcome of one profile lookup, so the UI can say why nothing showed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopsLookupStatus {
    Found,
    /// The API answered but there is no such player (the public API reports unknown players as HTTP 500).
    NotFound,
    /// The lookup could not be completed (offline, timeout, DNS).
    Error,
}

/// One profile lookup with its outcome and any caveat worth showing the user.
#[derive(Debug, Clone, PartialEq)]
pub struct CopsLookupResult {
    pub status: CopsLookupStatus,
    pub profile: Option<CopsPlayerProfile>,
    pub detail: String,
}

impl CopsLookupResult {
    pub fn new(status: CopsLookupStatus, profile: Option<CopsPlayerProfile>, detail: &str) -> Self {
        Self { status, profile, detail: detail.into() }
    }

    pub fn not_found_player() -> Self {
        Self::new(CopsLookupStatus::NotFound, None, "No player was found for that name or id.")
    }

    pub fn is_found(&self) -> bool {
        self.status == CopsLookupStatus::Found && self.profile.is_some()
    }
}

pub struct CopsApiClient<'a> {
    http: &'a dyn Transport,
}

impl<'a> CopsApiClient<'a> {
    /// Production passes `net::shared()`.
    pub fn new(http: &'a dyn Transport) -> Self {
        Self { http }
    }

    /// Named lookup that reports why it failed instead of returning a bare none.
    pub fn lookup_by_name(&self, in_game_name: &str) -> CopsLookupResult {
        let trimmed = in_game_name.trim();
        if trimmed.is_empty() {
            return CopsLookupResult::not_found_player();
        }
        match self.fetch(&format!("profile?usernames={}", escape_data_string(trimmed))) {
            Ok(profile) => {
                tracing::info!("Profile lookup by name answered for {} (id {})", profile.name, profile.user_id);
                CopsLookupResult::new(CopsLookupStatus::Found, Some(profile), "Found by in-game name.")
            }
            Err((CopsLookupStatus::Error, problem)) => {
                tracing::debug!("Profile lookup by name failed for {trimmed}: {problem}");
                CopsLookupResult::new(CopsLookupStatus::Error, None, &unreachable(&problem))
            }
            Err((_, problem)) => {
                // The public API answers unknown players with HTTP 500, so a mistyped name is
                // indistinguishable from an API hiccup; say both, never pretend it worked.
                tracing::info!("Profile lookup by name found nothing for {trimmed}");
                CopsLookupResult::new(
                    CopsLookupStatus::NotFound,
                    None,
                    &format!("The API rejected the name lookup ({problem}). That usually means the name does not match any player, but it can also happen while the API is having trouble."),
                )
            }
        }
    }

    /// Id lookup that reports why it failed instead of returning a bare none.
    pub fn lookup_by_id(&self, user_id: i64) -> CopsLookupResult {
        if user_id <= 0 {
            return CopsLookupResult::not_found_player();
        }
        match self.fetch(&format!("profile?ids={user_id}")) {
            Ok(profile) => {
                tracing::info!("Profile lookup by id answered for {} (id {})", profile.name, profile.user_id);
                let detail = if looks_like_placeholder_profile(&profile) {
                    "The id resolved to a default-named account with no stats. Either the id is wrong or the account is brand new; the in-game name is the safer identifier."
                } else {
                    "Found by account id."
                };
                CopsLookupResult::new(CopsLookupStatus::Found, Some(profile), detail)
            }
            Err((CopsLookupStatus::Error, problem)) => {
                tracing::debug!("Profile lookup by id failed for {user_id}: {problem}");
                CopsLookupResult::new(CopsLookupStatus::Error, None, &unreachable(&problem))
            }
            Err((_, problem)) => {
                tracing::info!("Profile lookup by id found nothing for {user_id}");
                CopsLookupResult::new(CopsLookupStatus::NotFound, None, &format!("The API rejected the id lookup ({problem})."))
            }
        }
    }

    /// Resolves the player from the Settings pair: the account id first (exact, survives renames),
    /// then the in-game name when the id is unset or missed.
    pub fn lookup_player(&self, in_game_name: &str, account_id: Option<i64>) -> CopsLookupResult {
        let ign = in_game_name.trim();
        if let Some(id) = account_id.filter(|id| *id > 0) {
            let by_id = self.lookup_by_id(id);
            if by_id.is_found() {
                let profile = by_id.profile.as_ref().expect("a found lookup has a profile");
                let other_name = !ign.is_empty() && !text::eq_ignore_case(&profile.name, ign);
                // A placeholder name with a different in-game name on file usually means a wrong id.
                if other_name && looks_like_placeholder_profile(profile) {
                    let by_name = self.lookup_by_name(ign);
                    if by_name.is_found() {
                        return CopsLookupResult::new(
                            CopsLookupStatus::Found,
                            by_name.profile,
                            "Found by in-game name. The account id did not match this player, so it is probably wrong; the id is kept only as a fallback.",
                        );
                    }
                    return by_id;
                }
                if other_name {
                    let detail = format!(
                        "Found by account id. The profile's current name is {}, which differs from the in-game name saved in Settings (the player may have renamed).",
                        profile.name
                    );
                    return CopsLookupResult { detail, ..by_id };
                }
                return by_id;
            }
            if by_id.status == CopsLookupStatus::Error || ign.is_empty() {
                // A real outage is reported as such; only a clean miss falls through to the name.
                return by_id;
            }
        }
        if !ign.is_empty() {
            return self.lookup_by_name(ign);
        }
        CopsLookupResult::not_found_player()
    }

    /// The only way a request leaves this client.
    fn get_public(&self, relative: &str) -> Result<ureq::http::Response<ureq::Body>, (CopsLookupStatus, String)> {
        let url = format!("{PUBLIC_ROOT}{relative}");
        if !is_public_endpoint(&url) {
            return Err((CopsLookupStatus::Error, format!("Refused: {url} is outside the public Critical Ops API.")));
        }
        let request = net::get(&url).ok_or((CopsLookupStatus::Error, "network error".to_string()))?;
        self.http.send(request, TIMEOUT).map_err(|e| {
            if net::is_timeout(&e) {
                tracing::debug!("Profile lookup timed out: {e}");
                (CopsLookupStatus::Error, "timed out".to_string())
            } else {
                tracing::debug!("Profile lookup failed: {e}");
                (CopsLookupStatus::Error, "network error".to_string())
            }
        })
    }

    fn fetch(&self, relative: &str) -> Result<CopsPlayerProfile, (CopsLookupStatus, String)> {
        let mut response = self.get_public(relative)?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            tracing::debug!("Profile lookup answered {status}");
            return Err((CopsLookupStatus::NotFound, format!("HTTP {status}")));
        }
        let json = response.body_mut().read_to_string().map_err(|e| {
            tracing::debug!("Profile lookup failed: {e}");
            let problem = if net::is_timeout(&e) { "timed out" } else { "network error" };
            (CopsLookupStatus::Error, problem.to_string())
        })?;
        parse_profile(&json).ok_or((CopsLookupStatus::NotFound, "the answer was not a profile".to_string()))
    }
}

fn unreachable(problem: &str) -> String {
    format!("The stats API could not be reached ({problem}). Check the connection and try again.")
}

/// The public API fabricates a scaffold profile (default name derived from the queried id, all stats
/// zero) for unknown ids. Detected so a typo'd id never masquerades as real stats.
pub fn looks_like_placeholder_profile(profile: &CopsPlayerProfile) -> bool {
    profile.name == format!("OPS-{:09}", profile.user_id)
        && profile.seasons.iter().all(|s| s.ranked.is_zero() && s.casual.is_zero() && s.custom.is_zero())
}

/// Whether an address is inside the public API. "../" segments are resolved before the test.
pub fn is_public_endpoint(url: &str) -> bool {
    let Ok(uri) = url.parse::<Uri>() else { return false };
    let (Some(scheme), Some(authority)) = (uri.scheme_str(), uri.authority()) else { return false };
    let resolved = format!(
        "{}://{}{}",
        scheme.to_ascii_lowercase(),
        authority.as_str().to_ascii_lowercase(),
        remove_dot_segments(uri.path())
    );
    resolved.starts_with(PUBLIC_ROOT)
}

/// RFC 3986 5.2.4 on an absolute path; an escaped dot (%2E) counts as a dot.
fn remove_dot_segments(path: &str) -> String {
    let segments: Vec<&str> = path.split('/').skip(1).collect();
    let mut out: Vec<&str> = Vec::new();
    for (i, segment) in segments.iter().enumerate() {
        let last = i + 1 == segments.len();
        match segment.to_ascii_lowercase().replace("%2e", ".").as_str() {
            "." => {}
            ".." => {
                out.pop();
            }
            _ => {
                out.push(segment);
                continue;
            }
        }
        if last {
            out.push("");
        }
    }
    format!("/{}", out.join("/"))
}

/// `Uri.EscapeDataString`: everything but the RFC 3986 unreserved characters, percent-encoded as UTF-8.
fn escape_data_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::net::tests::Fake;

    pub const PROFILE_JSON: &str = r#"[{"basicInfo":{"userID":259425939,"name":"frosty","playerLevel":{"level":12}},"stats":{"seasonal_stats":[{"season":19,"ranked":{"k":120,"d":90,"a":30,"w":8,"l":4},"casual":{"k":40,"d":30,"a":10,"w":3,"l":2},"custom":{"k":0,"d":0,"a":0,"w":0,"l":0}}]}}]"#;

    const SEASONLESS_PROFILE_JSON: &str = r#"[{"basicInfo":{"userID":7,"name":"rookie"}}]"#;

    /// HTTP 500 for an id lookup (how the API answers an unknown player), the profile for a name.
    pub fn ids_fail_names_answer() -> Fake {
        Fake::new(|r| Ok(if r.uri().query().unwrap_or("").contains("ids=") { (500, "Error".into()) } else { (200, PROFILE_JSON.into()) }))
    }

    #[test]
    fn lookup_by_id_finds_the_player() {
        let fake = Fake::answering(200, PROFILE_JSON);
        let result = CopsApiClient::new(&fake).lookup_by_id(259425939);
        assert!(result.is_found());
        assert_eq!(result.profile.unwrap().name, "frosty");
        assert!(fake.last_url().unwrap().ends_with("profile?ids=259425939"));
    }

    #[test]
    fn lookup_by_name_is_case_insensitive_on_the_server() {
        let fake = Fake::answering(200, PROFILE_JSON);
        let result = CopsApiClient::new(&fake).lookup_by_name("FROSTY");
        assert!(result.is_found());
        assert_eq!(result.profile.unwrap().name, "frosty");
    }

    #[test]
    fn lookup_player_prefers_the_account_id() {
        let fake = Fake::answering(200, PROFILE_JSON);
        assert!(CopsApiClient::new(&fake).lookup_player("frosty", Some(259425939)).is_found());
        assert!(fake.last_url().unwrap().contains("ids="));
    }

    #[test]
    fn lookup_player_falls_back_to_the_name_when_the_id_misses() {
        // The API answers unknown players with HTTP 500, which must not block the name fallback.
        let fake = ids_fail_names_answer();
        let result = CopsApiClient::new(&fake).lookup_player("frosty", Some(111));
        assert!(result.is_found());
        assert_eq!(result.profile.unwrap().name, "frosty");
        assert!(fake.last_url().unwrap().ends_with("profile?usernames=frosty"));
    }

    #[test]
    fn lookup_player_uses_the_name_when_no_id_is_set() {
        let fake = Fake::answering(200, PROFILE_JSON);
        assert!(CopsApiClient::new(&fake).lookup_player("frosty", None).is_found());
        assert!(fake.last_url().unwrap().contains("usernames="));
    }

    #[test]
    fn missed_lookups_are_not_found_not_errors() {
        let fake = Fake::answering(500, "Error");
        let client = CopsApiClient::new(&fake);
        let by_name = client.lookup_by_name("nobody");
        let by_id = client.lookup_by_id(12345);
        assert_eq!(by_name.status, CopsLookupStatus::NotFound);
        assert_eq!(by_id.status, CopsLookupStatus::NotFound);
        assert!(!by_name.is_found());
        assert!(by_name.detail.contains("HTTP 500"));
    }

    #[test]
    fn network_failures_are_errors_distinct_from_not_found() {
        let fake = Fake::always_throws();
        let result = CopsApiClient::new(&fake).lookup_player("frosty", Some(259425939));
        assert_eq!(result.status, CopsLookupStatus::Error);
        assert!(!result.is_found());
        assert!(result.detail.contains("network error"));
    }

    #[test]
    fn empty_inputs_report_not_found_without_touching_the_network() {
        let fake = Fake::new(|_| panic!("no request expected"));
        assert!(!CopsApiClient::new(&fake).lookup_player("", None).is_found());
        assert_eq!(fake.last_url(), None);
    }

    #[test]
    fn placeholder_id_with_a_different_name_resolves_by_name() {
        // A typo'd id comes back as a scaffold OPS-000000111 account; the name must win.
        let fake = Fake::new(|r| {
            Ok(if r.uri().query().unwrap_or("").contains("ids=") {
                (200, r#"[{"basicInfo":{"userID":111,"name":"OPS-000000111"},"stats":{"seasonal_stats":[]}}]"#.into())
            } else {
                (200, PROFILE_JSON.into())
            })
        });
        let profile = CopsApiClient::new(&fake).lookup_player("frosty", Some(111)).profile.unwrap();
        assert_eq!((profile.name.as_str(), profile.user_id), ("frosty", 259425939));
    }

    #[test]
    fn placeholder_detection_spots_the_scaffold_profile() {
        let placeholder = parse_profile(
            r#"{"basicInfo":{"userID":99999999,"name":"OPS-099999999"},"stats":{"seasonal_stats":[{"season":19,"ranked":{"k":0,"d":0,"a":0,"w":0,"l":0}}]}}"#,
        )
        .unwrap();
        assert!(looks_like_placeholder_profile(&placeholder));
        assert!(!looks_like_placeholder_profile(&parse_profile(PROFILE_JSON).unwrap()));
    }

    #[test]
    fn seasonless_profiles_are_found_with_empty_seasons() {
        let fake = Fake::answering(200, SEASONLESS_PROFILE_JSON);
        let result = CopsApiClient::new(&fake).lookup_by_name("rookie");
        assert!(result.is_found());
        assert_eq!(result.profile.unwrap().current_season(), None);
    }

    #[test]
    fn names_are_escaped_like_uri_escape_data_string() {
        assert_eq!(escape_data_string("a b&c/é~"), "a%20b%26c%2F%C3%A9~");
    }

    // CopsPublicApiOnlyTests: the rule that keeps accounts safe.
    #[test]
    fn only_addresses_under_the_public_root_are_allowed() {
        for (url, allowed) in [
            ("https://default.prod.copsapi.criticalforce.fi/api/public/profile?ids=1", true),
            ("https://default.prod.copsapi.criticalforce.fi/api/leaderboard/elite", false),
            ("https://default.prod.copsapi.criticalforce.fi/api/public/../leaderboard/elite", false),
            ("https://default.prod.copsapi.criticalforce.fi/api/public/%2E%2E/leaderboard/elite", false),
            ("https://default.prod.copsapi.criticalforce.fi/api/", false),
            ("https://default.prod.copsapi.criticalforce.fi/api/publicx/profile", false),
            ("https://example.com/api/public/profile", false),
            ("https://default.prod.copsapi.criticalforce.fi/api/public/x/../profile", true),
        ] {
            assert_eq!(is_public_endpoint(url), allowed, "{url}");
        }
    }

    #[test]
    fn every_lookup_stays_under_the_public_root() {
        let fake = Fake::answering(200, super::super::api_models::tests::RANKED_PROFILE_RESPONSE);
        let client = CopsApiClient::new(&fake);
        client.lookup_by_name("Someone");
        client.lookup_by_id(259425939);
        client.lookup_player("Someone", Some(259425939));
        let urls = fake.urls();
        assert!(!urls.is_empty());
        assert!(urls.iter().all(|u| u.starts_with(PUBLIC_ROOT)), "{urls:?}");
    }
}
