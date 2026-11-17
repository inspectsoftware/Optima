//! Which rich-presence art a Discord application actually has (DiscordArtCatalog.cs).
//!
//! Discord renders the card's large image from an asset uploaded to the application, and an asset key
//! that does not exist comes out as the "missing image" question mark, not as an error anything here
//! can see. Uploading is a manual step in the developer portal, so the presence asks Discord what is
//! really there, and falls back to a public artwork URL until the application has something.

use std::time::Duration;

use crate::net::{self, Transport};

const TIMEOUT: Duration = Duration::from_secs(10);

/// An uploaded asset: its name and its snowflake id (0 when unreadable).
pub type DiscordAsset = (String, u64);

pub struct DiscordArtCatalog<'a> {
    http: &'a dyn Transport,
}

impl<'a> DiscordArtCatalog<'a> {
    /// Production passes `net::shared()`.
    pub fn new(http: &'a dyn Transport) -> Self {
        Self { http }
    }

    /// Every asset the application has uploaded, in one answer: the card needs more than one key
    /// (the app mark and a rank emblem), and asking per key would let the answers disagree.
    pub fn find_assets(&self, application_id: &str) -> Vec<DiscordAsset> {
        if application_id.is_empty() {
            return Vec::new();
        }
        let Some(request) = net::get(&format!("https://discord.com/api/v10/oauth2/applications/{application_id}/assets")) else {
            return Vec::new();
        };
        let mut response = match self.http.send(request, TIMEOUT) {
            Ok(response) => response,
            Err(e) => {
                tracing::debug!("Discord art asset lookup failed: {e}");
                return Vec::new();
            }
        };
        if !response.status().is_success() {
            tracing::debug!("Discord art asset lookup answered {}", response.status().as_u16());
            return Vec::new();
        }
        match response.body_mut().read_to_string() {
            Ok(json) => parse_assets(&json),
            Err(e) => {
                tracing::debug!("Discord art asset lookup did not answer: {e}");
                Vec::new()
            }
        }
    }
}

/// The asset names and ids in one answer from Discord; anything unreadable is skipped.
pub fn parse_assets(json: &str) -> Vec<DiscordAsset> {
    let Ok(serde_json::Value::Array(items)) = serde_json::from_str(json) else { return Vec::new() };
    items
        .iter()
        .filter_map(|item| {
            let name = item.get("name")?.as_str().filter(|n| !n.trim().is_empty())?;
            let id = item.get("id").and_then(|v| v.as_str()).and_then(|s| s.parse().ok()).unwrap_or(0);
            Some((name.to_string(), id))
        })
        .collect()
}

/// Which uploaded asset to use: the one named after the artwork, else the most recently uploaded
/// (ids are snowflakes, so the largest is the newest). Separators and case are ignored when matching
/// names, because the portal rewrites both.
pub fn pick(assets: &[DiscordAsset], preferred_key: &str) -> Option<String> {
    let wanted = normalize(preferred_key);
    if let Some((named, _)) = assets.iter().find(|(name, _)| normalize(name) == wanted) {
        return Some(named.clone());
    }
    // The first of equal ids, as a stable sort would give it.
    let newest = assets.iter().fold(None, |best: Option<&DiscordAsset>, a| match best {
        Some(b) if b.1 >= a.1 => Some(b),
        _ => Some(a),
    });
    newest.map(|(name, _)| name.clone())
}

/// The asset uploaded under exactly this name (separators and case aside), or none. Strict, unlike
/// `pick`: a missing rank emblem must not fall back, or one player's rank art would be pinned onto
/// everybody's card.
pub fn matched(assets: &[DiscordAsset], wanted_key: &str) -> Option<String> {
    let wanted = normalize(wanted_key);
    if wanted.is_empty() {
        return None;
    }
    assets.iter().find(|(name, _)| normalize(name) == wanted).map(|(name, _)| name.clone())
}

fn normalize(value: &str) -> String {
    value.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assets(list: &[(&str, u64)]) -> Vec<DiscordAsset> {
        list.iter().map(|(n, id)| (n.to_string(), *id)).collect()
    }

    #[test]
    fn no_uploaded_assets_means_no_key() {
        assert_eq!(pick(&[], "optima-presence"), None);
    }

    #[test]
    fn the_asset_named_after_the_artwork_wins() {
        assert_eq!(pick(&assets(&[("something-else", 10), ("optima-presence", 1)]), "optima-presence").as_deref(), Some("optima-presence"));
    }

    #[test]
    fn name_matching_ignores_what_the_portal_rewrites() {
        // The portal lowercases names and turns spaces into separators.
        for uploaded in ["Optima Presence", "OptimaPresence", "optima_presence", "optima-presence-2"] {
            let expected = if uploaded == "optima-presence-2" { "unrelated" } else { uploaded };
            assert_eq!(pick(&assets(&[(uploaded, 5), ("unrelated", 99)]), "optima-presence").as_deref(), Some(expected), "{uploaded}");
        }
    }

    #[test]
    fn without_a_name_match_the_newest_upload_is_used() {
        assert_eq!(pick(&assets(&[("older", 100), ("newer", 200)]), "optima-presence").as_deref(), Some("newer"));
    }

    #[test]
    fn assets_are_read_from_the_discord_answer() {
        let read = parse_assets(r#"[{"id":"1067178061846462464","name":"optima-presence"},{"id":"1","name":"other"},{"id":"2"}]"#);
        assert_eq!(read, assets(&[("optima-presence", 1067178061846462464), ("other", 1)]));
    }

    #[test]
    fn an_answer_that_is_not_a_list_of_assets_is_nobodys_problem() {
        assert!(parse_assets(r#"{"message":"401: Unauthorized"}"#).is_empty());
        assert!(parse_assets("[]").is_empty());
        assert!(parse_assets("not json").is_empty());
    }

    #[test]
    fn an_unparseable_id_does_not_beat_a_real_one() {
        assert_eq!(pick(&assets(&[("no-id", 0), ("real", 42)]), "optima-presence").as_deref(), Some("real"));
    }

    #[test]
    fn a_rank_emblem_is_matched_strictly() {
        let list = assets(&[("rank-gold", 1), ("rank-silver", 2)]);
        assert_eq!(matched(&list, "Rank Gold").as_deref(), Some("rank-gold"));
        assert_eq!(matched(&list, "rank-diamond"), None);
        assert_eq!(matched(&list, "--"), None);
    }

    #[test]
    fn the_catalog_asks_discord_for_the_applications_assets() {
        let fake = crate::net::tests::Fake::answering(200, r#"[{"id":"7","name":"optima-presence"}]"#);
        assert_eq!(DiscordArtCatalog::new(&fake).find_assets("123"), assets(&[("optima-presence", 7)]));
        assert_eq!(fake.last_url().unwrap(), "https://discord.com/api/v10/oauth2/applications/123/assets");
        let refused = crate::net::tests::Fake::answering(401, r#"[{"id":"7","name":"x"}]"#);
        assert!(DiscordArtCatalog::new(&refused).find_assets("123").is_empty());
    }
}
