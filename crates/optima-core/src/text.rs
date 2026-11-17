//! `StringComparison.OrdinalIgnoreCase`: UTF-16 code units compared after a simple uppercase
//! mapping. A letter whose uppercase is several characters (ß) is left as it is, and so is a
//! non-ASCII letter whose uppercase is ASCII (dotless ı, long ſ): .NET does not map those.

use std::cmp::Ordering;

fn upper(unit: u16) -> u16 {
    if unit < 0x80 {
        return (unit as u8).to_ascii_uppercase() as u16;
    }
    let Some(c) = char::from_u32(unit as u32) else { return unit }; // a lone surrogate
    let mut up = c.to_uppercase();
    match (up.next(), up.next()) {
        (Some(u), None) if u.is_ascii() => unit,
        (Some(u), None) if (u as u32) <= 0xFFFF => u as u16,
        _ => unit,
    }
}

fn folded(s: &str) -> impl Iterator<Item = u16> + '_ {
    s.encode_utf16().map(upper)
}

pub fn cmp_ignore_case(a: &str, b: &str) -> Ordering {
    folded(a).cmp(folded(b))
}

pub fn eq_ignore_case(a: &str, b: &str) -> bool {
    cmp_ignore_case(a, b) == Ordering::Equal
}

pub fn contains_ignore_case(haystack: &str, needle: &str) -> bool {
    let h: Vec<u16> = folded(haystack).collect();
    let n: Vec<u16> = folded(needle).collect();
    n.is_empty() || h.windows(n.len()).any(|w| w == n.as_slice())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_like_ordinal_ignore_case() {
        assert!(eq_ignore_case("Steam.EXE", "steam.exe"));
        assert!(eq_ignore_case("é", "É"));
        assert!(!eq_ignore_case("ı", "I"));
        assert!(!eq_ignore_case("straße", "STRASSE"));
        assert!(contains_ignore_case("Start with Windows", "WINDOWS"));
        assert!(contains_ignore_case("x", ""));
    }
}
