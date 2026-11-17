//! Instants as the health module keeps them: a `Stamp` that carries the offset it was taken at, so
//! a time shown on a card or in a report is the wall time of the PC that saw it (C# kept a
//! `DateTimeOffset` and formatted it with its own offset).

use std::sync::Arc;

use crate::crashes::LocalOffset;
use crate::json::{Stamp, unix_ticks_now};

pub const TICKS_PER_SECOND: i64 = 10_000_000;
pub const TICKS_PER_MINUTE: i64 = 60 * TICKS_PER_SECOND;
pub const TICKS_PER_HOUR: i64 = 60 * TICKS_PER_MINUTE;

/// `Func<DateTimeOffset>`: what time it is, at the offset the times are to be shown in.
pub type Clock = Arc<dyn Fn() -> Stamp + Send + Sync>;

/// Now in UTC. The app passes `local_clock` so cards and reports show the PC's own time.
pub fn utc_clock() -> Clock {
    Arc::new(Stamp::now)
}

/// Now at the PC's offset (`DateTimeOffset.Now`).
pub fn local_clock(offset: LocalOffset) -> Clock {
    Arc::new(move || {
        let now = unix_ticks_now();
        at_offset(now, offset(now))
    })
}

/// The instant as unix ticks; a stamp that does not parse counts as the epoch.
pub fn ticks(s: &Stamp) -> i64 {
    s.unix_ticks().unwrap_or(0)
}

/// Minutes east of UTC the stamp was written at ("Z" and no offset are 0).
pub fn offset_minutes(s: &Stamp) -> i32 {
    let t = s.0.trim().as_bytes();
    if t.len() < 6 || t[t.len() - 3] != b':' {
        return 0;
    }
    let tail = &t[t.len() - 6..];
    let digits = |a: u8, b: u8| -> Option<i32> {
        (a.is_ascii_digit() && b.is_ascii_digit()).then(|| i32::from(a - b'0') * 10 + i32::from(b - b'0'))
    };
    match (tail[0], digits(tail[1], tail[2]), digits(tail[4], tail[5])) {
        (b'+', Some(h), Some(m)) => h * 60 + m,
        (b'-', Some(h), Some(m)) => -(h * 60 + m),
        _ => 0,
    }
}

/// An instant written as .NET writes a `DateTimeOffset` at that offset.
pub fn at_offset(unix_ticks: i64, offset_minutes: i32) -> Stamp {
    let mut text = Stamp::from_unix_ticks(unix_ticks + i64::from(offset_minutes) * TICKS_PER_MINUTE).0;
    text.truncate(text.len() - "+00:00".len());
    text.push_str(&zone(offset_minutes));
    Stamp(text)
}

/// The same offset, `by` ticks later (`DateTimeOffset.Add`).
pub fn shifted(s: &Stamp, by: i64) -> Stamp {
    at_offset(ticks(s) + by, offset_minutes(s))
}

fn zone(offset_minutes: i32) -> String {
    let sign = if offset_minutes < 0 { '-' } else { '+' };
    format!("{sign}{:02}:{:02}", offset_minutes.abs() / 60, offset_minutes.abs() % 60)
}

/// A stamp's wall time at its own offset, in the parts .NET's format strings are made of.
pub struct Wall {
    /// yyyy-MM-dd
    pub date: String,
    /// HH:mm:ss
    pub time: String,
    /// fff (truncated, as .NET does)
    pub millis: u32,
    /// zzz
    pub zone: String,
}

pub fn wall(s: &Stamp) -> Wall {
    let offset = offset_minutes(s);
    let text = Stamp::from_unix_ticks(ticks(s) + i64::from(offset) * TICKS_PER_MINUTE).0;
    let fraction: String = text[19..].chars().skip(1).take_while(char::is_ascii_digit).collect();
    let millis = format!("{fraction:0<3}")[..3].parse().unwrap_or(0);
    Wall { date: text[..10].into(), time: text[11..19].into(), millis, zone: zone(offset) }
}

impl Wall {
    /// "yyyy-MM-dd HH:mm:ss.fff zzz"
    pub fn full(&self) -> String {
        format!("{} {}.{:03} {}", self.date, self.time, self.millis, self.zone)
    }

    /// "HH:mm:ss.fff"
    pub fn time_millis(&self) -> String {
        format!("{}.{:03}", self.time, self.millis)
    }

    /// "HH:mm"
    pub fn hours_minutes(&self) -> &str {
        &self.time[..5]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps_keep_their_offset_through_arithmetic_and_formatting() {
        let at = Stamp("2026-10-05T22:09:08.968-04:00".into());
        assert_eq!(offset_minutes(&at), -240);
        assert_eq!(wall(&at).full(), "2026-10-05 22:09:08.968 -04:00");
        assert_eq!(shifted(&at, -2 * TICKS_PER_SECOND).0, "2026-10-05T22:09:06.968-04:00");
        assert_eq!(at_offset(ticks(&at), 180).0, "2026-10-06T05:09:08.968+03:00");
        assert_eq!(wall(&Stamp("2026-11-13T13:55:42.066859Z".into())).full(), "2026-11-13 13:55:42.066 +00:00");
        assert_eq!(wall(&Stamp("2026-10-06T21:00:00+03:00".into())).hours_minutes(), "21:00");
    }
}
