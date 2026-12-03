//! Which rank artwork the presence card's small image shows, per ladder tier (DiscordRankArt.cs).
//! Two routes: an asset uploaded to the Discord application (`uploaded_key`) and the public
//! artwork in the repository (`public_url_for_tier`), which works with no portal setup. The
//! service prefers an uploaded asset when the application has one, because a missing asset key
//! renders as a question mark rather than as an error.

/// Where the rank art is served from, as the published repository holds it. Discord accepts a
/// plain https URL in an image field, so nobody has to upload ten icons to the developer portal.
const PUBLIC_BASE_URL: &str = "https://raw.githubusercontent.com/inspectsoftware/Optima/fced0a195c518e355089c55e70de3c1b33363bf5/src/Optima.App/Assets/Ranks/";

/// Ladder tier index to the file name in ui/assets/ranks. Tier 0 is calibrating, which the artwork
/// calls "unranked": honest about a provisional rank.
const SLUGS: [&str; 10] = [
    "unranked", // 0 calibrating
    "iron",
    "bronze",
    "silver",
    "gold",
    "platinum",
    "diamond",
    "master",
    "specops",
    "elite", // 9 elite ops
];

/// The artwork file name for a tier; none for an unknown tier rather than a wrong one.
pub fn slug_for_tier(tier: Option<i32>) -> Option<&'static str> {
    SLUGS.get(usize::try_from(tier?).ok()?).copied()
}

/// The asset key to look for in the application's uploaded assets. Names are normalized before
/// matching (the portal lowercases and re-punctuates them), so the prefix is only a convention.
pub fn uploaded_key(slug: &str) -> String {
    format!("rank-{slug}")
}

/// The public artwork URL for a tier, or empty when the tier has no art.
pub fn public_url_for_tier(tier: Option<i32>) -> String {
    slug_for_tier(tier).map_or_else(String::new, |slug| format!("{PUBLIC_BASE_URL}{slug}.png"))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Getting the tier wrong is not a crash: the card wears someone else's rank, which is worse.
    #[test]
    fn every_ladder_tier_has_its_own_artwork() {
        for (tier, slug) in [(0, "unranked"), (1, "iron"), (4, "gold"), (8, "specops"), (9, "elite")] {
            assert_eq!(slug_for_tier(Some(tier)), Some(slug));
        }
    }

    #[test]
    fn an_unknown_tier_gets_no_art_rather_than_the_wrong_one() {
        assert_eq!(slug_for_tier(None), None);
        assert_eq!(slug_for_tier(Some(-1)), None);
        assert_eq!(slug_for_tier(Some(10)), None);
    }

    #[test]
    fn the_public_artwork_is_a_https_url_named_after_the_file() {
        let url = public_url_for_tier(Some(4));
        assert!(url.starts_with("https://"));
        assert!(url.ends_with("/gold.png"));
    }

    #[test]
    fn a_tier_without_art_has_no_url() {
        assert_eq!(public_url_for_tier(None), "");
        assert_eq!(public_url_for_tier(Some(99)), "");
    }

    #[test]
    fn the_uploaded_key_is_namespaced_so_it_cannot_collide_with_the_app_mark() {
        assert_eq!(uploaded_key("gold"), "rank-gold");
    }
}
