//! The decisions behind the custom resolution window, which sets a real monitor's mode without the
//! virtual display (CustomResolution.cs).

use crate::models::DisplayMode;

/// Reads what was typed as a size, within the limits `DisplayMode::is_valid` sets.
pub fn try_parse(width_text: Option<&str>, height_text: Option<&str>) -> Option<(i32, i32)> {
    let width = width_text?.trim().parse().ok()?;
    let height = height_text?.trim().parse().ok()?;
    DisplayMode::new(width, height, 60).is_valid().then_some((width, height))
}

/// Whether Windows offers this size on the monitor at any refresh rate.
pub fn is_listed(modes: &[DisplayMode], width: i32, height: i32) -> bool {
    modes.iter().any(|m| m.width == width && m.height == height)
}

/// The refresh rates to offer for a size, highest first. A size that is not listed has none of its
/// own, so it gets the rate the monitor runs at now. Windows reports 0 and 1 for "the hardware's
/// default", which is no rate to choose.
pub fn rates_for(modes: &[DisplayMode], width: i32, height: i32, current_rate: i32) -> Vec<i32> {
    let mut rates: Vec<i32> =
        modes.iter().filter(|m| m.width == width && m.height == height && m.refresh_rate >= 24).map(|m| m.refresh_rate).collect();
    rates.sort_unstable_by(|a, b| b.cmp(a));
    rates.dedup();
    if rates.is_empty() { vec![current_rate] } else { rates }
}

/// Whether the monitor has been moved off the mode Windows has saved for it.
pub fn can_restore(current: DisplayMode, saved: Option<DisplayMode>) -> bool {
    saved.is_some_and(|m| m.is_valid() && m != current)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn modes() -> [DisplayMode; 5] {
        [
            DisplayMode::new(1920, 1080, 60),
            DisplayMode::new(1920, 1080, 144),
            DisplayMode::new(1920, 1080, 144),
            DisplayMode::new(1280, 720, 1),
            DisplayMode::new(1280, 720, 60),
        ]
    }

    #[test]
    fn sizes_are_read_within_the_limits() {
        for (w, h, expected) in [
            (Some("1920"), Some("1440"), true),
            (Some(" 640 "), Some("480"), true),
            (Some("639"), Some("480"), false),
            (Some("640"), Some("479"), false),
            (Some("-1920"), Some("1440"), false),
            (Some("abc"), Some("1440"), false),
            (Some(""), Some(""), false),
            (None, Some("1440"), false),
            (Some("1920"), None, false),
        ] {
            assert_eq!(try_parse(w, h).is_some(), expected, "{w:?} {h:?}");
        }
    }

    #[test]
    fn a_good_size_comes_back_as_typed() {
        assert_eq!(try_parse(Some("1920"), Some("1440")), Some((1920, 1440)));
    }

    #[test]
    fn a_size_is_listed_only_with_both_sides_matching() {
        assert!(is_listed(&modes(), 1920, 1080));
        assert!(!is_listed(&modes(), 1920, 1440));
    }

    #[test]
    fn a_listed_size_offers_its_own_rates_highest_first() {
        assert_eq!(rates_for(&modes(), 1920, 1080, 240), [144, 60]);
    }

    #[test]
    fn the_hardware_default_rate_is_not_offered() {
        assert_eq!(rates_for(&modes(), 1280, 720, 240), [60]);
    }

    #[test]
    fn a_size_not_listed_offers_the_current_rate() {
        assert_eq!(rates_for(&modes(), 1920, 1440, 240), [240]);
    }

    #[test]
    fn restore_needs_a_saved_mode_that_differs() {
        let current = DisplayMode::new(1920, 1440, 144);
        assert!(can_restore(current, Some(DisplayMode::new(1920, 1080, 144))));
        assert!(!can_restore(current, Some(current)));
        assert!(!can_restore(current, None));
        assert!(!can_restore(current, Some(DisplayMode::new(0, 0, 0))));
    }
}
