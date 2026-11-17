//! The accent family the `Theme` global wears (ThemeService.ApplyAccent).
use optima_core::theming::accent::{self, AccentFamily};

/// The family for the user's accent (`AppSettings.accent_color`) in a theme. An unreadable accent
/// is the default one; on the light ground a very light accent is darkened a quarter so it reads.
pub fn accent_family(hex: Option<&str>, dark: bool) -> AccentFamily {
    let mut base = accent::try_parse(hex)
        .or_else(|| accent::try_parse(Some(accent::DEFAULT_ACCENT_HEX)))
        .expect("the default accent parses");
    if !dark && accent::luminance(base) > 0.55 {
        base = accent::darken(base, 0.25);
    }
    accent::derive(base)
}

pub fn color(argb: u32) -> slint::Color {
    slint::Color::from_argb_encoded(argb)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_light_accent_is_darkened_on_the_light_ground_only() {
        let pale = Some("#F0F0A0");
        assert_eq!(accent_family(pale, true).base, 0xFFF0F0A0);
        assert!(accent::luminance(accent_family(pale, false).base) < accent::luminance(0xFFF0F0A0));
        // The default gold is dark enough to stay as it is on both grounds.
        assert_eq!(accent_family(None, false).base, 0xFFE8B45A);
    }

    #[test]
    fn nonsense_is_the_default_accent() {
        assert_eq!(accent_family(Some("chartreuse"), true), accent::derive(0xFFE8B45A));
    }
}
