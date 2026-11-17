//! JSON exactly as 0.8.8 (System.Text.Json) writes and reads it.
//!
//! Writing: indented with two spaces and CRLF (`Environment.NewLine` on Windows), `": "` after a
//! key, `[]`/`{}` when empty, and the default `JavaScriptEncoder` escaping: `"` as `"`, the
//! HTML-sensitive `<>&'+`, the backtick, DEL and every non-ASCII character as uppercase `\uXXXX`
//! (astral characters as a surrogate pair), `\b \t \n \f \r \\` short. `/` stays as it is.
//! Reading: comments and trailing commas are allowed, as `JsonStore` allows them.

use std::io::{self, Write};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::ser::{CharEscape, Formatter};

/// System.Text.Json's layout and escaping on top of serde_json's serializer.
pub struct StjFormatter {
    indented: bool,
    depth: usize,
    has_value: bool,
}

impl StjFormatter {
    pub fn indented() -> Self {
        Self { indented: true, depth: 0, has_value: false }
    }

    pub fn compact() -> Self {
        Self { indented: false, depth: 0, has_value: false }
    }

    fn newline<W: ?Sized + Write>(&self, w: &mut W) -> io::Result<()> {
        w.write_all(b"\r\n")?;
        for _ in 0..self.depth {
            w.write_all(b"  ")?;
        }
        Ok(())
    }

    fn open<W: ?Sized + Write>(&mut self, w: &mut W, c: &[u8]) -> io::Result<()> {
        self.depth += 1;
        self.has_value = false;
        w.write_all(c)
    }

    fn close<W: ?Sized + Write>(&mut self, w: &mut W, c: &[u8]) -> io::Result<()> {
        self.depth -= 1;
        if self.indented && self.has_value {
            self.newline(w)?;
        }
        w.write_all(c)
    }

    fn item<W: ?Sized + Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        if !first {
            w.write_all(b",")?;
        }
        if self.indented {
            self.newline(w)?;
        }
        Ok(())
    }
}

/// True for the characters the default `JavaScriptEncoder` escapes that serde_json leaves alone.
fn stj_escapes(c: char) -> bool {
    !c.is_ascii() || matches!(c, '<' | '>' | '&' | '\'' | '+' | '`' | '\u{7f}')
}

fn write_u16_escapes<W: ?Sized + Write>(w: &mut W, c: char) -> io::Result<()> {
    let mut units = [0u16; 2];
    for unit in c.encode_utf16(&mut units) {
        write!(w, "\\u{:04X}", unit)?;
    }
    Ok(())
}

impl Formatter for StjFormatter {
    fn write_string_fragment<W: ?Sized + Write>(&mut self, w: &mut W, fragment: &str) -> io::Result<()> {
        let mut start = 0;
        for (i, c) in fragment.char_indices() {
            if stj_escapes(c) {
                w.write_all(&fragment.as_bytes()[start..i])?;
                write_u16_escapes(w, c)?;
                start = i + c.len_utf8();
            }
        }
        w.write_all(&fragment.as_bytes()[start..])
    }

    fn write_char_escape<W: ?Sized + Write>(&mut self, w: &mut W, escape: CharEscape) -> io::Result<()> {
        match escape {
            CharEscape::Quote => w.write_all(b"\\u0022"),
            CharEscape::ReverseSolidus => w.write_all(b"\\\\"),
            CharEscape::Solidus => w.write_all(b"/"),
            CharEscape::Backspace => w.write_all(b"\\b"),
            CharEscape::FormFeed => w.write_all(b"\\f"),
            CharEscape::LineFeed => w.write_all(b"\\n"),
            CharEscape::CarriageReturn => w.write_all(b"\\r"),
            CharEscape::Tab => w.write_all(b"\\t"),
            CharEscape::AsciiControl(b) => write!(w, "\\u{:04X}", b),
        }
    }

    fn begin_array<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.open(w, b"[")
    }

    fn end_array<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.close(w, b"]")
    }

    fn begin_array_value<W: ?Sized + Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        self.item(w, first)
    }

    fn end_array_value<W: ?Sized + Write>(&mut self, _w: &mut W) -> io::Result<()> {
        self.has_value = true;
        Ok(())
    }

    fn begin_object<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.open(w, b"{")
    }

    fn end_object<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.close(w, b"}")
    }

    fn begin_object_key<W: ?Sized + Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        self.item(w, first)
    }

    fn begin_object_value<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(if self.indented { b": " } else { b":" })
    }

    fn end_object_value<W: ?Sized + Write>(&mut self, _w: &mut W) -> io::Result<()> {
        self.has_value = true;
        Ok(())
    }
}

fn write_with<T: Serialize + ?Sized>(value: &T, formatter: StjFormatter) -> Vec<u8> {
    let mut out = Vec::with_capacity(1024);
    let mut ser = serde_json::Serializer::with_formatter(&mut out, formatter);
    // Serializing these models into memory cannot fail: no maps with non-string keys, no I/O.
    value.serialize(&mut ser).expect("JSON serialization into memory");
    out
}

/// What `JsonStore.SaveAsync` writes.
pub fn to_indented<T: Serialize + ?Sized>(value: &T) -> Vec<u8> {
    write_with(value, StjFormatter::indented())
}

/// `JsonSerializer.Serialize` with default options (compact).
pub fn to_compact<T: Serialize + ?Sized>(value: &T) -> Vec<u8> {
    write_with(value, StjFormatter::compact())
}

/// `JsonSerializer.Deserialize<T?>` with `JsonStore.Options`: comments and trailing commas allowed,
/// and a document that is only `null` reads as none.
pub fn from_slice<T: DeserializeOwned>(bytes: &[u8]) -> serde_json::Result<Option<T>> {
    // .NET skips a UTF-8 byte order mark.
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let text = String::from_utf8_lossy(bytes);
    serde_json::from_str(&strip_comments_and_trailing_commas(&text))
}

/// Removes `//` and `/* */` comments and the commas right before a `]` or `}`, outside strings.
fn strip_comments_and_trailing_commas(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            match c {
                '\\' => {
                    if let Some(n) = chars.next() {
                        out.push(n);
                    }
                }
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_string = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut prev = ' ';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    prev = n;
                }
                out.push(' ');
            }
            (']' | '}', _) => {
                // A comma with only whitespace between it and this bracket is a trailing comma.
                let kept = out.trim_end().len();
                if out[..kept].ends_with(',') {
                    out.remove(kept - 1);
                }
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// An enum written by name (`JsonStringEnumConverter`) and read by name in any case or by its
/// number, as that converter reads it. Variants are numbered in declaration order, as in C#.
macro_rules! stj_enum {
    ($(#[$meta:meta])* pub enum $name:ident { $($(#[$vmeta:meta])* $variant:ident),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name { $($(#[$vmeta])* $variant),+ }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            pub fn name(self) -> &'static str {
                match self { $($name::$variant => stringify!($variant)),+ }
            }

            pub fn from_name(text: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|v| v.name().eq_ignore_ascii_case(text.trim()))
            }
        }

        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(self.name())
            }
        }

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                struct V;
                impl serde::de::Visitor<'_> for V {
                    type Value = $name;
                    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                        f.write_str(concat!("a ", stringify!($name), " name or number"))
                    }
                    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<$name, E> {
                        $name::from_name(v).ok_or_else(|| E::unknown_variant(v, &[$(stringify!($variant)),+]))
                    }
                    fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<$name, E> {
                        $name::ALL.get(v as usize).copied()
                            .ok_or_else(|| E::invalid_value(serde::de::Unexpected::Unsigned(v), &self))
                    }
                    fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<$name, E> {
                        usize::try_from(v).ok().and_then(|i| $name::ALL.get(i).copied())
                            .ok_or_else(|| E::invalid_value(serde::de::Unexpected::Signed(v), &self))
                    }
                }
                d.deserialize_any(V)
            }
        }
    };
}
pub(crate) use stj_enum;

/// A `DateTimeOffset` as .NET wrote it ("2026-11-13T15:59:02.1234567+02:00"). Kept as that text so
/// a load and save gives back the same bytes.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(transparent)]
pub struct Stamp(pub String);

impl Serialize for Stamp {
    /// .NET's date converter writes the text unescaped: "+02:00", not the encoder's `+`.
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let plain = self.0.bytes().all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\\');
        match serde_json::value::RawValue::from_string(format!("\"{}\"", self.0)) {
            Ok(raw) if plain => raw.serialize(s),
            _ => s.serialize_str(&self.0),
        }
    }
}

impl Stamp {
    /// The instant as 100 ns ticks since 1970-01-01 UTC, or none when the text is not
    /// `yyyy-MM-ddTHH:mm:ss[.fffffff](Z|±HH:mm)`.
    pub fn unix_ticks(&self) -> Option<i64> {
        let s = self.0.trim().as_bytes();
        let num = |r: std::ops::Range<usize>| -> Option<i64> {
            let part = s.get(r)?;
            part.iter().all(u8::is_ascii_digit).then(|| part.iter().fold(0, |n, d| n * 10 + (d - b'0') as i64))
        };
        if s.get(4) != Some(&b'-') || s.get(7) != Some(&b'-') || !matches!(s.get(10), Some(b'T' | b' '))
            || s.get(13) != Some(&b':') || s.get(16) != Some(&b':')
        {
            return None;
        }
        let (y, mo, d, h, mi, sec) = (num(0..4)?, num(5..7)?, num(8..10)?, num(11..13)?, num(14..16)?, num(17..19)?);
        let mut i = 19;
        let mut fraction = 0i64;
        if s.get(i) == Some(&b'.') {
            let start = i + 1;
            i = start;
            while s.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
            let digits = &s[start..i.min(start + 7)];
            fraction = digits.iter().fold(0, |n, d| n * 10 + (d - b'0') as i64) * 10i64.pow(7 - digits.len() as u32);
        }
        let offset_minutes = match s.get(i..) {
            Some(b"Z") | Some(b"") => 0,
            Some([sign @ (b'+' | b'-'), ..]) if s.len() == i + 6 && s[i + 3] == b':' => {
                let m = num(i + 1..i + 3)? * 60 + num(i + 4..i + 6)?;
                if *sign == b'-' { -m } else { m }
            }
            _ => return None,
        };
        // Days from civil (Howard Hinnant's algorithm).
        let (y, m) = if mo <= 2 { (y - 1, mo + 9) } else { (y, mo - 3) };
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let doy = (153 * m + 2) / 5 + d - 1;
        let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
        let seconds = days * 86_400 + h * 3600 + mi * 60 + sec - offset_minutes * 60;
        Some(seconds * 10_000_000 + fraction)
    }
}

impl Stamp {
    /// `DateTimeOffset.UtcNow` as .NET writes it.
    pub fn now() -> Self {
        Self::from_unix_ticks(unix_ticks_now())
    }

    /// A UTC instant as .NET writes it: "2026-11-13T13:55:42.0668597+00:00", the fraction without
    /// trailing zeros and left out when zero.
    pub fn from_unix_ticks(ticks: i64) -> Self {
        let (seconds, fraction) = (ticks.div_euclid(10_000_000), ticks.rem_euclid(10_000_000));
        let (days, secs) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
        // Civil from days (Howard Hinnant's algorithm).
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = yoe + era * 400 + i64::from(month <= 2);
        let mut text = format!(
            "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}",
            secs / 3600,
            secs % 3600 / 60,
            secs % 60
        );
        if fraction > 0 {
            text.push_str(format!(".{fraction:07}").trim_end_matches('0'));
        }
        text.push_str("+00:00");
        Self(text)
    }
}

/// Now as 100 ns ticks since 1970-01-01 UTC.
pub fn unix_ticks_now() -> i64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    (since.as_nanos() / 100) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_like_system_text_json() {
        let s = "<a>&'+\"\\/`\u{7f}é😀\t\n\r\u{8}\u{c}\u{1}\u{1f}";
        let out = String::from_utf8(to_compact(s)).unwrap();
        // U(XXXX) stands for a backslash-u escape, so the expectation stays readable as ASCII.
        let expected = r#""U(003C)aU(003E)U(0026)U(0027)U(002B)U(0022)\\/U(0060)U(007F)U(00E9)U(D83D)U(DE00)\t\n\r\b\fU(0001)U(001F)""#
            .replace("U(", "\\u")
            .replace(')', "");
        assert_eq!(out, expected);
    }

    #[test]
    fn indents_with_crlf_and_writes_empty_containers_inline() {
        let v = serde_json::json!({ "a": [], "b": {}, "c": [1, 2] });
        let out = String::from_utf8(to_indented(&v)).unwrap();
        assert_eq!(out, "{\r\n  \"a\": [],\r\n  \"b\": {},\r\n  \"c\": [\r\n    1,\r\n    2\r\n  ]\r\n}");
    }

    #[test]
    fn reads_comments_and_trailing_commas() {
        let text = "\u{feff}{ // note\r\n \"a\": \"x // not a comment, ]\", /* block */ \"b\": [1, 2, ], }";
        let v: serde_json::Value = from_slice(text.as_bytes()).unwrap().unwrap();
        assert_eq!(v, serde_json::json!({ "a": "x // not a comment, ]", "b": [1, 2] }));
        assert_eq!(from_slice::<serde_json::Value>(b"null").unwrap(), None);
    }

    #[test]
    fn stamps_read_as_utc_instants() {
        let t = |s: &str| Stamp(s.into()).unix_ticks();
        assert_eq!(t("1970-01-01T00:00:00+00:00"), Some(0));
        assert_eq!(t("1970-01-01T02:00:00.5+02:00"), Some(5_000_000));
        assert_eq!(t("2026-11-13T00:00:00.0000001+00:00"), Some(1_794_528_000 * 10_000_000 + 1));
        assert_eq!(t("2026-11-13T10:00:00.5-05:00"), Some((1_794_528_000 + 15 * 3600) * 10_000_000 + 5_000_000));
        assert_eq!(t("2026-11-13T00:00:00Z"), Some(1_794_528_000 * 10_000_000));
        assert_eq!(t("13/11/2026"), None);
    }

    #[test]
    fn stamps_are_written_as_dotnet_writes_utc_dates() {
        for s in ["2026-11-13T13:55:42.0668597+00:00", "2026-11-13T00:00:00+00:00", "1999-02-28T23:59:59.5+00:00", "2000-02-29T12:00:00.0000001+00:00"] {
            assert_eq!(Stamp::from_unix_ticks(Stamp(s.into()).unix_ticks().unwrap()).0, s);
        }
        assert!(Stamp::now().unix_ticks().is_some());
    }
}
