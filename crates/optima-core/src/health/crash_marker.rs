//! Two small files that let a run say how the one before it ended (CrashMarker.cs). A run marker
//! (health\run.json) is written at start and removed at a normal exit, so finding one means the
//! last run did not end normally. A fatal record (health\fatal.json) is written synchronously from
//! the panic hook: the log is the first thing to be lost when a process dies, and this is what
//! survives it. Both are PascalCase, as 0.8.8 wrote them, and either version reads the other's.
//!
//! Nothing here fails. It runs first at startup and last in a crash, where a second failure would
//! hide the first.

use std::fs;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::ExceptionDetail;
use crate::json::{self, Stamp};

/// A fatal error Optima wrote down on its way out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct FatalRecord {
    pub at: Stamp,
    pub origin: String,
    pub summary: String,
    pub full_text: String,
}

/// What the previous run of Optima left behind for this one to find.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreviousRun {
    /// The last run never reached its normal exit: it crashed hard, was killed, or the PC lost
    /// power. Whatever it had changed on the system may still be changed.
    pub ended_uncleanly: bool,
    pub started_at: Option<Stamp>,
    pub version: String,
    /// The fatal error that run recorded, when it got the chance to.
    pub fatal: Option<FatalRecord>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RunRecord {
    started_at: Stamp,
    version: String,
}

pub struct CrashMarker {
    run_file: PathBuf,
    fatal_file: PathBuf,
}

impl CrashMarker {
    /// Over the data folder's health directory.
    pub fn new(directory: &Path) -> Self {
        Self { run_file: directory.join("run.json"), fatal_file: directory.join("fatal.json") }
    }

    /// Reads what the previous run left, clears it, and marks this run as started.
    pub fn begin(&self, version: &str, now: Stamp) -> PreviousRun {
        let run: Option<RunRecord> = read(&self.run_file);
        let fatal: Option<FatalRecord> = read(&self.fatal_file);
        let _ = fs::remove_file(&self.fatal_file);
        write(&self.run_file, &RunRecord { started_at: now, version: version.into() });

        match (run, fatal) {
            (None, None) => PreviousRun::default(),
            (run, fatal) => PreviousRun {
                ended_uncleanly: run.is_some(),
                started_at: run.as_ref().map(|r| r.started_at.clone()),
                version: run.map(|r| r.version).unwrap_or_default(),
                fatal,
            },
        }
    }

    /// Writes the fatal error down before the process goes. The first one of a run is the one that is kept.
    pub fn record_fatal(&self, origin: &str, error: &ExceptionDetail, now: Stamp) {
        if self.fatal_file.exists() {
            return;
        }
        write(&self.fatal_file, &FatalRecord { at: now, origin: origin.into(), summary: error.summary(), full_text: error.full_text.clone() });
    }

    /// A normal exit: the next run finds no run marker.
    pub fn end(&self) {
        let _ = fs::remove_file(&self.run_file);
    }
}

fn read<T: DeserializeOwned>(path: &Path) -> Option<T> {
    json::from_slice(&fs::read(path).ok()?).ok().flatten()
}

/// `JsonSerializer.Serialize` with `WriteIndented` only: the same escaping and layout JsonStore
/// writes, without the camelCase.
fn write<T: Serialize>(path: &Path, value: &T) {
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let _ = fs::write(path, json::to_indented(value));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::configuration::store::tests::TempDir;
    use crate::error::Error;
    use crate::health::clock::{TICKS_PER_MINUTE, TICKS_PER_HOUR, shifted};
    use crate::health::exception::tests::win32;

    fn monday() -> Stamp {
        Stamp("2026-10-05T22:09:08-04:00".into())
    }

    fn tuesday() -> Stamp {
        shifted(&monday(), 24 * TICKS_PER_HOUR)
    }

    struct Fixture {
        dir: TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            Self { dir: TempDir::new("marker") }
        }

        fn health(&self) -> PathBuf {
            self.dir.0.join("health")
        }

        /// Every run is a new process, so every run gets a new marker over the same folder.
        fn new_run(&self) -> CrashMarker {
            CrashMarker::new(&self.health())
        }
    }

    fn fatal(message: &str) -> ExceptionDetail {
        ExceptionDetail::capture(&Error::other(message))
    }

    #[test]
    fn a_first_run_finds_nothing_behind_it() {
        let f = Fixture::new();
        let previous = f.new_run().begin("0.7.5", monday());

        assert!(!previous.ended_uncleanly);
        assert_eq!(previous.fatal, None);
    }

    #[test]
    fn a_run_that_ended_normally_leaves_nothing_for_the_next() {
        let f = Fixture::new();
        let first = f.new_run();
        first.begin("0.7.5", monday());
        first.end();

        let previous = f.new_run().begin("0.7.5", tuesday());

        assert!(!previous.ended_uncleanly);
        assert_eq!(previous.fatal, None);
    }

    #[test]
    fn a_run_that_never_reached_its_exit_is_found_by_the_next() {
        let f = Fixture::new();
        f.new_run().begin("0.7.4", monday());

        let previous = f.new_run().begin("0.7.5", tuesday());

        assert!(previous.ended_uncleanly);
        assert_eq!(previous.started_at, Some(monday()));
        assert_eq!(previous.version, "0.7.4");
        assert_eq!(previous.fatal, None);
    }

    #[test]
    fn a_fatal_error_is_there_for_the_next_run_to_read() {
        let f = Fixture::new();
        let crashed = f.new_run();
        crashed.begin("0.7.5", monday());
        crashed.record_fatal("the UI thread", &ExceptionDetail::capture(&win32(5, "PowerSetActiveScheme failed")), shifted(&monday(), 3 * TICKS_PER_MINUTE));
        // The UI-thread handler still walks the normal exit path afterwards.
        crashed.end();

        let previous = f.new_run().begin("0.7.5", tuesday());

        assert!(!previous.ended_uncleanly);
        let fatal = previous.fatal.unwrap();
        assert_eq!(fatal.origin, "the UI thread");
        assert_eq!(fatal.at, shifted(&monday(), 3 * TICKS_PER_MINUTE));
        assert!(fatal.summary.contains("PowerSetActiveScheme failed (Win32 5"), "{}", fatal.summary);
        assert!(fatal.full_text.starts_with("Win32 5: "));
    }

    #[test]
    fn a_hard_crash_leaves_both_the_error_and_the_unfinished_run() {
        let f = Fixture::new();
        let crashed = f.new_run();
        crashed.begin("0.7.5", monday());
        crashed.record_fatal("a background thread", &ExceptionDetail::from_panic("boom", "src/stats.rs:12:5"), shifted(&monday(), TICKS_PER_MINUTE));

        let previous = f.new_run().begin("0.7.5", tuesday());

        assert!(previous.ended_uncleanly);
        let fatal = previous.fatal.unwrap();
        assert_eq!(fatal.summary, "panic: boom");
        assert_eq!(fatal.full_text, "panicked at src/stats.rs:12:5:\nboom");
    }

    #[test]
    fn only_the_first_fatal_error_of_a_run_is_kept() {
        let f = Fixture::new();
        let crashed = f.new_run();
        crashed.begin("0.7.5", monday());
        crashed.record_fatal("the UI thread", &fatal("the cause"), monday());
        crashed.record_fatal("a background thread", &fatal("the fallout"), monday());

        assert_eq!(f.new_run().begin("0.7.5", tuesday()).fatal.unwrap().summary, "Error: the cause");
    }

    #[test]
    fn a_fatal_error_is_reported_once() {
        let f = Fixture::new();
        let crashed = f.new_run();
        crashed.begin("0.7.5", monday());
        crashed.record_fatal("the UI thread", &fatal("boom"), monday());
        crashed.end();

        let second = f.new_run();
        assert!(second.begin("0.7.5", tuesday()).fatal.is_some());
        second.end();

        assert_eq!(f.new_run().begin("0.7.5", shifted(&tuesday(), 24 * TICKS_PER_HOUR)).fatal, None);
    }

    #[test]
    fn a_damaged_marker_is_not_a_reason_to_fail_at_startup() {
        let f = Fixture::new();
        fs::create_dir_all(f.health()).unwrap();
        fs::write(f.health().join("run.json"), "{ not json").unwrap();
        fs::write(f.health().join("fatal.json"), "also not json").unwrap();

        let previous = f.new_run().begin("0.7.5", monday());

        assert!(!previous.ended_uncleanly);
        assert_eq!(previous.fatal, None);
    }

    fn golden(name: &str) -> Vec<u8> {
        fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden").join(name)).unwrap()
    }

    /// run.json and fatal.json as 0.8.8's CrashMarker wrote them (a throwaway console over
    /// Optima.Core): this version reads them, and writes the same bytes, so 0.8.8 reads ours.
    #[test]
    fn the_markers_are_written_byte_for_byte_as_0_8_8_writes_them() {
        let f = Fixture::new();
        fs::create_dir_all(f.health()).unwrap();
        fs::write(f.health().join("run.json"), golden("health-run.json")).unwrap();
        fs::write(f.health().join("fatal.json"), golden("health-fatal.json")).unwrap();

        let previous = f.new_run().begin("0.8.8", Stamp("2026-10-06T21:00:00+03:00".into()));

        assert!(previous.ended_uncleanly);
        assert_eq!((previous.version.as_str(), previous.started_at.as_ref().map(|s| s.0.as_str())), ("0.8.8", Some("2026-10-06T21:00:00+03:00")));
        assert_eq!(fs::read(f.health().join("run.json")).unwrap(), golden("health-run.json"));

        let fatal = previous.fatal.unwrap();
        assert_eq!(fatal.origin, "the UI thread");
        assert_eq!(fatal.at.0, "2026-10-06T21:01:00.000001+03:00");
        f.new_run().record_fatal("the UI thread", &ExceptionDetail { full_text: fatal.full_text.clone(), ..Default::default() }, fatal.at.clone());
        let written: FatalRecord = read(&f.health().join("fatal.json")).unwrap();
        assert_eq!(written.full_text, fatal.full_text);
        assert_eq!(json::to_indented(&fatal), golden("health-fatal.json"));
    }

    /// The run marker 0.8.8 left in the baseline data folder. Skipped when the folder is not on
    /// this machine (it is not in the repository).
    #[test]
    fn the_0_8_8_run_marker_round_trips() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../artifacts/baseline-088/data/health/run.json");
        let Ok(bytes) = fs::read(&path) else {
            eprintln!("skipped: {} is not here", path.display());
            return;
        };
        let f = Fixture::new();
        fs::create_dir_all(f.health()).unwrap();
        fs::write(f.health().join("run.json"), &bytes).unwrap();

        let previous = f.new_run().begin("0.8.8", Stamp("2026-11-13T15:53:10.679687+02:00".into()));

        assert!(previous.ended_uncleanly);
        assert_eq!(previous.version, "0.8.8");
        assert_eq!(fs::read(f.health().join("run.json")).unwrap(), bytes);
    }
}
