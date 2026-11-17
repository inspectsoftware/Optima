//! Colour math for deriving the accent family (hover, pressed, glow, on-accent) from the one
//! colour the user picks (AccentMath.cs). Colours are 0xAARRGGBB.

pub const DEFAULT_ACCENT_HEX: &str = "#E8B45A";

/// The derived accent family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccentFamily {
    pub base: u32,
    pub hover: u32,
    pub pressed: u32,
    pub glow: u32,
    pub on_accent: u32,
}

/// "#RGB", "#RRGGBB" or "#AARRGGBB", the '#' optional.
pub fn try_parse(hex: Option<&str>) -> Option<u32> {
    let hex = hex?.trim();
    if hex.is_empty() {
        return None;
    }
    let mut s = hex.trim_start_matches('#').to_string();
    if s.chars().count() == 3 {
        s = s.chars().flat_map(|c| [c, c]).collect();
    }
    if s.chars().count() == 6 {
        s.insert_str(0, "FF");
    }
    // NumberStyles.HexNumber lets white space round the digits (it can only be leading or
    // trailing in an 8-character string) and takes no sign.
    let digits = s.trim_matches(['\t', '\n', '\u{b}', '\u{c}', '\r', ' ']);
    if s.chars().count() != 8 || digits.is_empty() || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(digits, 16).ok()
}

pub fn luminance(argb: u32) -> f64 {
    fn lin(c: f64) -> f64 {
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    }
    let r = lin(((argb >> 16) & 0xFF) as f64 / 255.0);
    let g = lin(((argb >> 8) & 0xFF) as f64 / 255.0);
    let b = lin((argb & 0xFF) as f64 / 255.0);
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

pub fn contrast(a: u32, b: u32) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

pub fn lighten(argb: u32, amount: f64) -> u32 {
    blend(argb, 0xFFFFFFFF, amount)
}

pub fn darken(argb: u32, amount: f64) -> u32 {
    blend(argb, 0xFF000000, amount)
}

pub fn with_alpha(argb: u32, alpha: u8) -> u32 {
    (argb & 0x00FFFFFF) | ((alpha as u32) << 24)
}

/// Black or white ink, whichever reads better on the accent.
pub fn on_accent(accent: u32) -> u32 {
    if contrast(accent, 0xFF000000) >= contrast(accent, 0xFFFFFFFF) { 0xFF000000 } else { 0xFFFFFFFF }
}

pub fn derive(accent: u32) -> AccentFamily {
    AccentFamily {
        base: accent,
        hover: lighten(accent, 0.12),
        pressed: darken(accent, 0.10),
        glow: with_alpha(accent, 0x59),
        on_accent: on_accent(accent),
    }
}

fn blend(argb: u32, target: u32, amount: f64) -> u32 {
    let amount = amount.clamp(0.0, 1.0);
    let mix = |shift: u32| {
        let (from, to) = (((argb >> shift) & 0xFF) as f64, ((target >> shift) & 0xFF) as f64);
        super::round(from + (to - from) * amount) as u32
    };
    (argb & 0xFF000000) | (mix(16) << 16) | (mix(8) << 8) | mix(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_hex() {
        for (input, expected) in [
            ("#E8B45A", 0xFFE8B45A),
            ("E8B45A", 0xFFE8B45A),
            ("#59E8B45A", 0x59E8B45A),
            ("#FA5", 0xFFFFAA55),
            ("  #e8b45a ", 0xFFE8B45A),
        ] {
            assert_eq!(try_parse(Some(input)), Some(expected), "{input}");
        }
    }

    #[test]
    fn rejects_invalid_hex() {
        for input in [None, Some(""), Some("#12345"), Some("notacolor"), Some("#GGGGGG"), Some("+FFFFFFF")] {
            assert_eq!(try_parse(input), None, "{input:?}");
        }
    }

    #[test]
    fn default_accent_always_parses() {
        assert!(try_parse(Some(DEFAULT_ACCENT_HEX)).is_some());
    }

    #[test]
    fn luminance_endpoints_are_correct() {
        assert!(luminance(0xFF000000).abs() < 5e-4);
        assert!((luminance(0xFFFFFFFF) - 1.0).abs() < 5e-4);
    }

    #[test]
    fn black_on_white_contrast_is_maximal() {
        assert!((contrast(0xFF000000, 0xFFFFFFFF) - 21.0).abs() < 0.05);
    }

    #[test]
    fn contrast_is_symmetric() {
        assert!((contrast(0xFFE8B45A, 0xFF0B0D12) - contrast(0xFF0B0D12, 0xFFE8B45A)).abs() < 5e-7);
    }

    #[test]
    fn dark_palette_text_tokens_clear_wcag_aa() {
        for token in [0xFF8089A0, 0xFFA6AEC2, 0xFFE2E6F0] {
            assert!(contrast(token, 0xFF0B0D12) >= 4.5, "{token:08X}");
        }
    }

    #[test]
    fn light_palette_text_tokens_clear_wcag_aa() {
        for token in [0xFF6B675E, 0xFF55514A, 0xFF26241F] {
            assert!(contrast(token, 0xFFF2F1EE) >= 4.5, "{token:08X}");
        }
    }

    #[test]
    fn status_hues_clear_wcag_aa_in_both_palettes() {
        // Status colours render as small chip text, so they get the full 4.5:1 floor too.
        for hue in [0xFF82C097, 0xFFD9B36A, 0xFFE08A8A, 0xFF8FA8CC] {
            assert!(contrast(hue, 0xFF0B0D12) >= 4.5, "dark status {hue:08X}");
        }
        for hue in [0xFF39734C, 0xFF8A661C, 0xFFA84848, 0xFF44618F] {
            assert!(contrast(hue, 0xFFF2F1EE) >= 4.5, "light status {hue:08X}");
        }
    }

    #[test]
    fn on_accent_flips_with_accent_luminance() {
        assert!(luminance(on_accent(0xFFE8B45A)) < 0.2, "light accent gets dark ink");
        assert!(luminance(on_accent(0xFF203050)) > 0.8, "dark accent gets light ink");
    }

    #[test]
    fn on_accent_always_readable() {
        // Whatever accent the user picks, the ink on top of it must clear AA.
        for accent in [0xFFE8B45A, 0xFF203050, 0xFFFF0000, 0xFF00FF00, 0xFF808080, 0xFF111111, 0xFFEEEEEE] {
            let ink = on_accent(accent);
            assert!(contrast(accent, ink) >= 4.5, "ink on {accent:08X} is {:.2}:1", contrast(accent, ink));
        }
    }

    #[test]
    fn derive_produces_lighter_hover_and_darker_pressed() {
        let family = derive(0xFFE8B45A);
        assert!(luminance(family.hover) > luminance(family.base));
        assert!(luminance(family.pressed) < luminance(family.base));
    }

    #[test]
    fn derive_glow_keeps_color_with_soft_alpha() {
        let family = derive(0xFFE8B45A);
        assert_eq!(family.glow >> 24, 0x59);
        assert_eq!(family.glow & 0x00FFFFFF, 0x00E8B45A);
    }

    #[test]
    fn with_alpha_replaces_only_alpha() {
        assert_eq!(with_alpha(0xFFE8B45A, 0x80), 0x80E8B45A);
    }

    #[test]
    fn lighten_and_darken_are_clamped_at_extremes() {
        assert_eq!(lighten(0xFFE8B45A, 1.0), 0xFFFFFFFF);
        assert_eq!(darken(0xFFE8B45A, 1.0), 0xFF000000);
        assert_eq!(lighten(0xFFE8B45A, 0.0), 0xFFE8B45A);
    }
}
