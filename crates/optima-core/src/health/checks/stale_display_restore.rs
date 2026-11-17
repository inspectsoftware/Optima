//! A restore of the virtual display's settings file that was promised and never ran
//! (StaleDisplayRestoreCheck.cs). A session that edits vdd_settings.xml leaves a marker naming the
//! backup to put back; the marker is cleared when the backup is restored. One that is days old
//! means a session ended without restoring, and the next virtual display session will copy that
//! old backup over whatever the file holds by then, without saying so. Finding it here turns a
//! silent overwrite into a decision.

use std::fs;
use std::path::PathBuf;
use std::time::UNIX_EPOCH;

use crate::abstractions::{DiagnosticCheck, check_scope};
use crate::configuration::AppPaths;
use crate::error::{Cancel, Result};
use crate::health::clock::{Clock, TICKS_PER_HOUR, at_offset, offset_minutes, ticks, wall};
use crate::models::{DiagnosticResult, DiagnosticStatus};

/// A marker younger than this belongs to a session that is running or has just ended.
pub const STALE_AFTER_TICKS: i64 = 24 * TICKS_PER_HOUR;

pub struct StaleDisplayRestoreCheck {
    marker: PathBuf,
    session_active: Box<dyn Fn() -> bool + Send + Sync>,
    clock: Clock,
}

const CODE: &str = "VDD_RESTORE_PENDING";

impl StaleDisplayRestoreCheck {
    pub fn new(paths: &AppPaths, session_active: impl Fn() -> bool + Send + Sync + 'static, clock: Clock) -> Self {
        Self { marker: paths.vdd_restore_marker_file.clone(), session_active: Box::new(session_active), clock }
    }

    fn pass(&self, reason: &str) -> DiagnosticResult {
        DiagnosticResult { reason: reason.into(), issue_code: Some(CODE.into()), ..DiagnosticResult::new(self.name(), DiagnosticStatus::Pass) }
    }
}

impl DiagnosticCheck for StaleDisplayRestoreCheck {
    fn name(&self) -> &str {
        "Pending Display Restore"
    }
    fn order(&self) -> i32 {
        55
    }
    fn scope(&self) -> u8 {
        check_scope::STARTUP | check_scope::PREFLIGHT
    }

    fn run(&self, _cancel: &Cancel) -> Result<DiagnosticResult> {
        let Ok(written) = fs::metadata(&self.marker).and_then(|m| m.modified()) else {
            return Ok(self.pass("No restore of the virtual display settings is waiting."));
        };
        let written = written.duration_since(UNIX_EPOCH).map_or(0, |d| (d.as_nanos() / 100) as i64);
        let now = (self.clock)();
        if (self.session_active)() || ticks(&now) - written < STALE_AFTER_TICKS {
            return Ok(self.pass("A session's restore marker is in place, as it should be while one runs."));
        }

        let lines: Vec<String> = fs::read_to_string(&self.marker).map(|t| t.lines().map(String::from).collect()).unwrap_or_default();
        let backup = lines.first().map_or("(unreadable)", String::as_str);
        let target = lines.get(1).map_or("(unreadable)", String::as_str);
        let day = wall(&at_offset(written, offset_minutes(&now))).date;

        Ok(DiagnosticResult {
            reason: format!("A restore of the virtual display settings from {day} never ran."),
            recommended_fix: "The next virtual display session will copy that backup over the settings file. If the file has been changed since and should stay as it is, delete the marker first.".into(),
            details: format!("marker: {}\nbackup: {backup}\nwould overwrite: {target}", self.marker.display()),
            issue_code: Some(CODE.into()),
            ..DiagnosticResult::new(self.name(), DiagnosticStatus::Warning)
        })
    }
}
