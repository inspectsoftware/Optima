//! The ranked ladder (CopsRankLadder.cs), from Critical Force's own ranked page
//! (criticalopsgame.com/intel/ranked, updated 2026-07-27): Iron 0-1199, Bronze 1200-1299, Silver
//! 1300-1399, Gold 1400-1499, Platinum 1500-1599, Diamond 1600-1699, Master 1700-1799, Spec Ops 1800+,
//! Elite Ops 1950+ (top 250). The API's stats.ranked.rank indexes the placed tiers 1..9 in that order;
//! 0 means still calibrating. Divisions are not in the API, so they come from the rating (each tier
//! spans 100 rating, four 25-point divisions). The rating ranges are the authority; the index is the
//! cross-check.

/// One Critical Ops ranked tier as Optima renders it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopsRankInfo {
    pub tier: i32,
    pub name: &'static str,
    pub color_hex: &'static str,
}

impl CopsRankInfo {
    pub fn short_name(&self) -> &'static str {
        self.name.split(' ').next().unwrap_or(self.name)
    }
}

const fn tier(tier: i32, name: &'static str, color_hex: &'static str) -> CopsRankInfo {
    CopsRankInfo { tier, name, color_hex }
}

pub const TIERS: [CopsRankInfo; 10] = [
    tier(0, "Calibrating", "#757D88"),
    tier(1, "Iron", "#9A8B7E"),
    tier(2, "Bronze", "#B4784C"),
    tier(3, "Silver", "#C7CFDD"),
    tier(4, "Gold", "#E8B45A"),
    tier(5, "Platinum", "#6FB7E8"),
    tier(6, "Diamond", "#7FD6A4"),
    tier(7, "Master", "#E88A9E"),
    tier(8, "Spec Ops", "#A98BE8"),
    tier(9, "Elite Ops", "#FF6B6B"),
];

/// The rating band of each tier, indexed like `TIERS`: [min, max exclusive).
const RANGES: [(i64, i64); 10] = [
    (0, 1), // rank 0: placements not finished
    (1100, 1200),
    (1200, 1300),
    (1300, 1400),
    (1400, 1500),
    (1500, 1600),
    (1600, 1700),
    (1700, 1800),
    (1800, 1950),
    (1950, i64::MAX),
];

pub fn find(tier: Option<i32>) -> Option<CopsRankInfo> {
    usize::try_from(tier?).ok().and_then(|i| TIERS.get(i).copied())
}

/// The display rank from the API facts. A tier index of 0 means still calibrating, whatever the
/// provisional rating says. Otherwise the rating decides the tier; the index is a cross-check.
pub fn resolve(tier_index: Option<i32>, mmr: Option<i64>) -> Option<CopsRankInfo> {
    if tier_index == Some(0) {
        return Some(TIERS[0]);
    }
    let Some(rating) = mmr else { return find(tier_index) };
    match RANGES.iter().position(|(min, max)| rating >= *min && rating < *max) {
        Some(i) if i > 0 => Some(TIERS[i]),
        _ => find(tier_index),
    }
}

/// The division inside the tier (1-4), from the rating; none when not applicable.
pub fn division(tier_index: Option<i32>, mmr: Option<i64>) -> Option<i32> {
    let rating = mmr.filter(|r| (1100..1800).contains(r))?;
    // Calibrating has no divisions: a provisional rating is not inside a tier, and dividing it by the
    // 25-point steps produced a confident "Calibrating 4" for a player who has not placed at all.
    let tier = resolve(tier_index, Some(rating)).filter(|t| t.tier != 0)?;
    let offset = (rating - RANGES[tier.tier as usize].0) as i32;
    Some((offset / 25 + 1).min(4))
}

/// The rating band a tier spans, or none for the open-ended tier (Elite Ops).
pub fn rating_band(tier_index: Option<i32>, mmr: Option<i64>) -> Option<(i64, i64)> {
    let tier = resolve(tier_index, mmr).filter(|t| t.tier != 0)?;
    let band = RANGES[tier.tier as usize];
    (band.1 != i64::MAX).then_some(band)
}

/// The tier above the player's current one, or none at the top of the ladder.
pub fn next_tier(tier_index: Option<i32>, mmr: Option<i64>) -> Option<CopsRankInfo> {
    // A player who has not placed is not climbing towards Iron: they are being placed, and a
    // "1,000 rating to Iron" bar would invent a ladder position they do not hold.
    let tier = resolve(tier_index, mmr).filter(|t| t.tier != 0)?;
    find(Some(tier.tier + 1))
}

/// How much rating is left before the next tier, and where the player sits inside the current band
/// (0..1). None for an unranked player, for Elite Ops and without a rating: the card shows progress
/// only when there is a real band to fill.
pub fn progress_to_next_tier(tier_index: Option<i32>, mmr: Option<i64>) -> Option<(i64, f64)> {
    let (min, max) = rating_band(tier_index, mmr)?;
    next_tier(tier_index, mmr)?;
    let rating = mmr?;
    let span = max - min;
    let progress = if span <= 0 { 0.0 } else { ((rating - min) as f64 / span as f64).clamp(0.0, 1.0) };
    Some(((max - rating).max(0), progress))
}

/// The rank as the app writes it: "Gold 2" with the division when the rating places one, else the
/// bare tier name ("Master"). One definition, so the presence card, the stats panel and the profile
/// card cannot drift into three spellings of the same rank.
pub fn label(tier_index: Option<i32>, mmr: Option<i64>) -> String {
    let Some(rank) = resolve(tier_index, mmr) else { return String::new() };
    match division(tier_index, mmr) {
        Some(d) => format!("{} {d}", rank.short_name()),
        None => rank.name.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(tier: i32, mmr: i64) -> &'static str {
        resolve(Some(tier), Some(mmr)).unwrap().name
    }

    #[test]
    fn wendigo_is_platinum_per_mmr() {
        // Empirical pair from the live API: rank 5, mmr 1530 = Platinum.
        assert_eq!(name(5, 1530), "Platinum");
    }

    #[test]
    fn frosty_is_calibrating() {
        // Empirical pair: rank 0 with 5 placement matches left, mmr 1270 = still calibrating.
        assert_eq!(name(0, 1270), "Calibrating");
    }

    #[test]
    fn mmr_is_the_authority_when_the_index_disagrees() {
        assert_eq!(name(3, 1410), "Gold");
    }

    #[test]
    fn official_boundaries_hold() {
        // Rating decay can drop a placed player below their old index; the rating rules.
        assert_eq!(name(2, 1199), "Iron");
        assert_eq!(name(2, 1200), "Bronze");
        assert_eq!(name(3, 1300), "Silver");
        assert_eq!(name(7, 1750), "Master");
        assert_eq!(name(8, 1800), "Spec Ops");
        assert_eq!(name(9, 1950), "Elite Ops");
    }

    #[test]
    fn divisions_follow_the_25_point_steps() {
        assert_eq!(division(Some(5), Some(1500)), Some(1));
        assert_eq!(division(Some(5), Some(1525)), Some(2));
        assert_eq!(division(Some(5), Some(1575)), Some(4));
        assert_eq!(division(Some(8), Some(1800)), None); // Spec Ops has no divisions
    }

    #[test]
    fn mmr_only_lookups_still_work() {
        assert_eq!(resolve(None, Some(1450)).unwrap().name, "Gold");
        assert_eq!(resolve(None, None), None);
    }

    #[test]
    fn divisions_keep_counting_to_the_top_of_the_band() {
        // 1570: 70 past the band, not a multiple of 25; 1599 a step short of promotion; 1600 the next band.
        for (mmr, expected) in [(1570, 3), (1599, 4), (1600, 1)] {
            assert_eq!(division(Some(5), Some(mmr)), Some(expected), "{mmr}");
        }
    }

    #[test]
    fn a_player_still_calibrating_has_no_division() {
        assert_eq!(division(Some(0), Some(1180)), None);
        assert_eq!(division(Some(9), Some(2013)), None);
        assert_eq!(division(None, None), None);
    }

    #[test]
    fn the_next_tier_is_the_one_above() {
        assert_eq!(next_tier(Some(5), Some(1570)).unwrap().name, "Diamond");
        assert_eq!(next_tier(Some(6), Some(1650)).unwrap().name, "Master");
        // Nothing is above Elite Ops, and a player who has not placed is not climbing towards Iron.
        assert_eq!(next_tier(Some(9), Some(2013)), None);
        assert_eq!(next_tier(Some(0), Some(1180)), None);
    }

    #[test]
    fn progress_is_the_rating_left_in_the_band() {
        let (remaining, progress) = progress_to_next_tier(Some(5), Some(1570)).unwrap();
        assert_eq!(remaining, 30);
        assert!((progress - 0.7).abs() < 0.0005);

        // The bottom of the band is empty progress; the top is full.
        assert_eq!(progress_to_next_tier(Some(5), Some(1500)), Some((100, 0.0)));
        assert_eq!(progress_to_next_tier(Some(5), Some(1599)).unwrap().0, 1);

        // Open ended or unplaced: no band to fill, so no bar rather than a made-up one.
        assert_eq!(progress_to_next_tier(Some(9), Some(2013)), None);
        assert_eq!(progress_to_next_tier(Some(0), Some(1180)), None);
    }

    #[test]
    fn label_spells_the_rank_the_way_the_app_shows_it() {
        for (tier, mmr, expected) in [(5, 1570, "Platinum 3"), (6, 1650, "Diamond 3"), (0, 1180, "Calibrating"), (9, 2013, "Elite Ops")] {
            assert_eq!(label(Some(tier), Some(mmr)), expected);
        }
    }
}
