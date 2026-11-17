//! Optima.Core.Crashes: crash markers in GPG's logcat tail, and the crash bundle written from them.

pub mod evidence;
pub mod gpg_logs;
pub mod sentinel;

use std::time::{SystemTime, UNIX_EPOCH};

pub use evidence::CrashEvidence;
pub use gpg_logs::GpgLogReader;
pub use sentinel::CrashSentinel;

use crate::json::Stamp;

/// Minutes east of UTC at an instant (unix ticks): the PC's time zone, which the platform crate
/// knows. 0.8.8 wrote crash folder names and report times in local time.
pub type LocalOffset = fn(unix_ticks: i64) -> i32;

/// "yyyy-MM-dd HH:mm:ss" of an instant at this offset.
fn local_text(unix_ticks: i64, offset_minutes: i32) -> String {
    let s = Stamp::from_unix_ticks(unix_ticks + i64::from(offset_minutes) * 60 * 10_000_000).0;
    format!("{} {}", &s[..10], &s[11..19])
}

fn unix_ticks(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| (d.as_nanos() / 100) as i64)
}
