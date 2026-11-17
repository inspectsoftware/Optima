//! The BOOST memory cleaner's rule and limits (StandbyCleanerPolicy.cs): the app validates what it
//! sends with them and the elevated helper validates what it receives with the same ones.

use crate::json::Stamp;

pub const DEFAULT_FREE_BELOW_MB: i32 = 1024;
pub const DEFAULT_STANDBY_ABOVE_MB: i32 = 1024;
pub const DEFAULT_INTERVAL_MS: i32 = 5000;

pub const MIN_THRESHOLD_MB: i32 = 128;
pub const MAX_THRESHOLD_MB: i32 = 65536;
pub const MIN_INTERVAL_MS: i32 = 1000;
pub const MAX_INTERVAL_MS: i32 = 60000;

/// Purge only when memory is short AND the standby list is what holds it. Either test alone would
/// purge a healthy cache.
pub fn should_purge(free_mb: i64, standby_mb: i64, free_below_mb: i32, standby_above_mb: i32) -> bool {
    free_mb < free_below_mb as i64 && standby_mb > standby_above_mb as i64
}

pub fn is_valid(free_below_mb: i32, standby_above_mb: i32, interval_ms: i32) -> bool {
    (MIN_THRESHOLD_MB..=MAX_THRESHOLD_MB).contains(&free_below_mb)
        && (MIN_THRESHOLD_MB..=MAX_THRESHOLD_MB).contains(&standby_above_mb)
        && (MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(&interval_ms)
}

pub fn clamp_threshold(value: i32) -> i32 {
    value.clamp(MIN_THRESHOLD_MB, MAX_THRESHOLD_MB)
}

/// What the cleaner has released in this run of Optima and when its recent purges were. Built from
/// readouts that each carry only the latest purge, so a purge counts once, on the first readout
/// that shows a purge time later than the one before it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PurgeTally {
    pub total_freed_mb: i64,
    pub purges: i32,
    pub recent: Vec<Stamp>,
}

impl PurgeTally {
    /// The page draws the last half hour of purges; this is far more than that.
    pub const RECENT_LIMIT: usize = 64;

    /// "Purge now" stamps its own time, so the helper's next readout, which still names its own
    /// older purge, must not count that one again: hence later, not merely different.
    pub fn add(&self, previous_purge_at: Option<&Stamp>, purge_at: Option<&Stamp>, freed_mb: i64) -> PurgeTally {
        let Some(at) = purge_at else { return self.clone() };
        if previous_purge_at.is_some_and(|before| at.unix_ticks() <= before.unix_ticks()) {
            return self.clone();
        }
        let keep = self.recent.len().saturating_sub(Self::RECENT_LIMIT - 1);
        let mut recent = self.recent[keep..].to_vec();
        recent.push(at.clone());
        PurgeTally { total_freed_mb: self.total_freed_mb + freed_mb.max(0), purges: self.purges + 1, recent }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: i64 = 60 * 10_000_000;

    fn at(text: &str, plus_ticks: i64) -> Stamp {
        Stamp::from_unix_ticks(Stamp(text.into()).unix_ticks().unwrap() + plus_ticks)
    }

    #[test]
    fn purges_only_when_memory_is_short_and_standby_holds_it() {
        for (free, standby, expected) in [
            (500, 4000, true),   // short on memory and the standby list holds it
            (500, 800, false),   // short on memory, but nothing worth purging
            (6000, 9000, false), // a big cache with plenty free is a healthy cache
            (1024, 4000, false), // at the threshold is not below it
        ] {
            assert_eq!(should_purge(free, standby, 1024, 1024), expected, "{free} {standby}");
        }
    }

    #[test]
    fn thresholds_outside_the_limits_are_refused() {
        for (free_below, standby_above, interval, expected) in
            [(1024, 1024, 5000, true), (64, 1024, 5000, false), (1024, 100000, 5000, false), (1024, 1024, 100, false)]
        {
            assert_eq!(is_valid(free_below, standby_above, interval), expected);
        }
    }

    // BoostReadoutTests' PurgeTally cases
    #[test]
    fn purge_tally_counts_each_purge_once() {
        let first = at("2026-10-24T20:51:00Z", 0);
        let second = at("2026-10-24T20:51:00Z", 4 * MINUTE);
        let tally = PurgeTally::default()
            .add(None, Some(&first), 742)
            .add(Some(&first), Some(&first), 742) // the next readouts still name the same purge
            .add(Some(&first), Some(&second), 300);
        assert_eq!((tally.total_freed_mb, tally.purges), (1042, 2));
        assert_eq!(tally.recent, [first, second]);
    }

    #[test]
    fn purge_tally_an_older_purge_after_purge_now_is_not_counted_again() {
        let helper_purge = at("2026-10-24T20:51:00Z", 0);
        let purge_now = at("2026-10-24T20:51:00Z", 4 * MINUTE);
        let tally = PurgeTally::default()
            .add(None, Some(&helper_purge), 500)
            .add(Some(&helper_purge), Some(&purge_now), 200)
            // The helper's next readout still reports its own purge from before.
            .add(Some(&purge_now), Some(&helper_purge), 500);
        assert_eq!(tally.total_freed_mb, 700);
        assert_eq!(tally.recent.len(), 2);
    }

    #[test]
    fn purge_tally_keeps_only_the_recent_purges() {
        let second = 10_000_000;
        let mut tally = PurgeTally::default();
        for i in 0..PurgeTally::RECENT_LIMIT as i64 + 10 {
            let (before, now) = (at("2026-10-24T20:00:00Z", i * second), at("2026-10-24T20:00:00Z", (i + 1) * second));
            tally = tally.add(Some(&before), Some(&now), 1);
        }
        assert_eq!(tally.total_freed_mb, PurgeTally::RECENT_LIMIT as i64 + 10);
        assert_eq!(tally.purges, PurgeTally::RECENT_LIMIT as i32 + 10);
        assert_eq!(tally.recent.len(), PurgeTally::RECENT_LIMIT);
        assert_eq!(tally.recent.last(), Some(&at("2026-10-24T20:00:00Z", (PurgeTally::RECENT_LIMIT as i64 + 10) * second)));
    }
}
