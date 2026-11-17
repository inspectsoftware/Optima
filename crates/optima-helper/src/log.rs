//! The helper's log (HelperLog.cs): `%LOCALAPPDATA%\Optima\logs\optima-watchdog-yyyyMMdd.log`, one
//! line per `tracing` event, local time and the process id first (several helpers, one per running
//! copy of Optima, can share the day's file). Logging never takes the helper down: without the
//! folder there is no log.

use std::fs::{self, File, OpenOptions};
use std::path::PathBuf;
use std::sync::Mutex;

use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::time::FormatTime;
use windows::Win32::System::SystemInformation::GetLocalTime;

/// Starts logging to today's file. Called once, first thing in `main`.
pub fn init() {
    let Some(file) = open() else { return };
    let _ = tracing_subscriber::fmt().with_writer(Mutex::new(file)).with_ansi(false).with_target(false).with_timer(LocalTimeAndPid).try_init();
}

/// The file 0.8.8 wrote, by the date the helper started. Not under `OPTIMA_DATA_DIR`, as 0.8.8.
pub fn path() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Optima").join("logs");
    // SAFETY: no arguments; returns a struct.
    let now = unsafe { GetLocalTime() };
    Some(dir.join(format!("optima-watchdog-{:04}{:02}{:02}.log", now.wYear, now.wMonth, now.wDay)))
}

fn open() -> Option<File> {
    let path = path()?;
    fs::create_dir_all(path.parent()?).ok()?;
    OpenOptions::new().create(true).append(true).open(path).ok()
}

/// "2026-11-17 12:34:56.789 [pid 4242]", as 0.8.8's lines began.
struct LocalTimeAndPid;

impl FormatTime for LocalTimeAndPid {
    fn format_time(&self, w: &mut Writer<'_>) -> std::fmt::Result {
        // SAFETY: no arguments; returns a struct.
        let t = unsafe { GetLocalTime() };
        write!(
            w,
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03} [pid {}]",
            t.wYear,
            t.wMonth,
            t.wDay,
            t.wHour,
            t.wMinute,
            t.wSecond,
            t.wMilliseconds,
            std::process::id()
        )
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_log_lives_where_0_8_8_kept_it() {
        let path = super::path().unwrap();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("optima-watchdog-") && name.ends_with(".log") && name.len() == "optima-watchdog-20261117.log".len(), "{name}");
        assert!(path.parent().unwrap().ends_with(r"Optima\logs"));
    }
}
