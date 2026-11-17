//! The crash arm (CrashSentinel.cs): on every game exit it reads the platform's own logcat tail
//! and, only when a real failure marker is present, writes a crash bundle under the data folder's
//! `crashes\crash-yyyyMMdd-HHmmss\` (report.txt and androidserial-excerpt.log, as 0.8.8 named them).

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Once};

use tracing::{debug, info, warn};

use super::{CrashEvidence, GpgLogReader, LocalOffset, local_text};
use crate::abstractions::Handler;
use crate::detection::RulesProvider;
use crate::error::Result;
use crate::json::unix_ticks_now;
use crate::monitoring::{GameExit, GamePresenceService};

const EXCERPT_LINES: usize = 120;
const SERIAL_LINES: usize = 400;
const MINIDUMPS: usize = 10;

pub struct CrashSentinel {
    reader: GpgLogReader,
    crashes_directory: PathBuf,
    rules: RulesProvider,
    local_offset: LocalOffset,
    /// `Environment.OSVersion.VersionString` ("Microsoft Windows NT 10.0.19044.0"), from the platform.
    windows_version: String,
    bundle_handlers: Mutex<Vec<Handler<PathBuf>>>,
    started: Once,
}

impl CrashSentinel {
    pub fn new(
        reader: GpgLogReader,
        crashes_directory: PathBuf,
        rules: RulesProvider,
        local_offset: LocalOffset,
        windows_version: String,
    ) -> Self {
        Self {
            reader,
            crashes_directory,
            rules,
            local_offset,
            windows_version,
            bundle_handlers: Mutex::new(Vec::new()),
            started: Once::new(),
        }
    }

    /// Hears the folder of every bundle written.
    pub fn add_bundle_handler(&self, handler: Handler<PathBuf>) {
        self.bundle_handlers.lock().unwrap().push(handler);
    }

    /// Captures on every game exit from now on, off the presence loop's thread. Once is enough.
    pub fn start(self: &Arc<Self>, presence: &GamePresenceService) {
        self.started.call_once(|| {
            let sentinel = self.clone();
            presence.add_exit_handler(Box::new(move |exit| {
                let (sentinel, exit) = (sentinel.clone(), *exit);
                std::thread::spawn(move || sentinel.capture(Some(&exit), false));
            }));
        });
    }

    /// The Crashes page's button: a bundle whether or not a marker is present.
    pub fn capture_manual(&self) -> Option<PathBuf> {
        self.capture(None, true)
    }

    fn capture(&self, exit: Option<&GameExit>, manual: bool) -> Option<PathBuf> {
        match self.try_capture(exit, manual) {
            Ok(folder) => folder,
            Err(e) => {
                warn!(error = %e, "Crash capture failed");
                None
            }
        }
    }

    fn try_capture(&self, exit: Option<&GameExit>, manual: bool) -> Result<Option<PathBuf>> {
        let rules = (self.rules)()?;
        let lines = self.reader.read_recent_serial_lines(SERIAL_LINES);
        let evidence = CrashEvidence::extract(&lines, &rules.game_package_id, EXCERPT_LINES);
        if !manual && !evidence.should_capture() {
            debug!("Game exit had no crash markers; nothing captured");
            return Ok(None);
        }

        let now = unix_ticks_now();
        let local = local_text(now, (self.local_offset)(now));
        let folder = self.crashes_directory.join(format!("crash-{}-{}", local[..10].replace('-', ""), local[11..].replace(':', "")));
        fs::create_dir_all(&folder)?;

        let minidumps = self.reader.list_minidump_names(MINIDUMPS, self.local_offset);
        fs::write(folder.join("report.txt"), self.report(now, exit, manual, &evidence, &minidumps))?;
        let excerpt: String = evidence.excerpt_lines.iter().map(|l| format!("{l}\r\n")).collect();
        fs::write(folder.join("androidserial-excerpt.log"), excerpt)?;

        info!(folder = %folder.display(), fatal = evidence.fatal_seen, "Crash bundle written");
        for h in self.bundle_handlers.lock().unwrap().iter() {
            h(&folder);
        }
        Ok(Some(folder))
    }

    /// The text 0.8.8 wrote, CRLF line ends, local times as .NET formats them.
    fn report(&self, now: i64, exit: Option<&GameExit>, manual: bool, evidence: &CrashEvidence, minidumps: &[String]) -> String {
        let offset = (self.local_offset)(now);
        let zone = format!("{}{:02}:{:02}", if offset < 0 { '-' } else { '+' }, offset.abs() / 60, offset.abs() % 60);
        let mut w = String::new();
        let mut line = |text: String| {
            w.push_str(&text);
            w.push_str("\r\n");
        };
        line("Optima crash report".into());
        line("===================".into());
        line(format!("captured: {} {zone}", local_text(now, offset)));
        line(format!("trigger: {}", if manual { "manual capture" } else { "game exit with crash markers" }));
        line(format!("optima version: {}", env!("CARGO_PKG_VERSION")));
        // A 64-bit build only runs on a 64-bit Windows.
        line(format!("windows: {} (64-bit: {})", self.windows_version, dotnet_bool(cfg!(target_pointer_width = "64"))));
        line(String::new());
        if let Some(exit) = exit {
            line(format!("game run ended: {}", &local_text(exit.at, (self.local_offset)(exit.at))[11..]));
            let s = exit.run_duration.as_secs();
            // TimeSpan's "hh" is the hours part, days left out.
            line(format!("run duration: {:02}:{:02}:{:02}", s / 3600 % 24, s / 60 % 60, s % 60));
            line(format!("emulator still alive at exit: {}", dotnet_bool(exit.emulator_still_alive)));
        }
        line(format!("fatal markers in logcat: {}", dotnet_bool(evidence.fatal_seen)));
        line(format!("force-stop seen: {}", dotnet_bool(evidence.force_stop_seen)));
        line(format!("excerpt lines: {} (androidserial-excerpt.log)", evidence.excerpt_lines.len()));
        line(String::new());
        line("platform minidumps (referenced only; the files stay in Google's CrashReporting folder):".into());
        if minidumps.is_empty() {
            line("  none found".into());
        }
        for dump in minidumps {
            line(format!("  {dump}"));
        }
        line(String::new());
        line("Share the redacted export of this bundle with the developers; the raw bundle can".into());
        line("contain your Windows user name inside file paths.".into());
        w
    }
}

/// `bool.ToString()`.
fn dotnet_bool(b: bool) -> &'static str {
    if b { "True" } else { "False" }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::configuration::store::tests::TempDir;
    use crate::json::Stamp;
    use crate::models::DetectionRules;

    const PACKAGE: &str = "com.criticalforceentertainment.criticalops";

    fn sentinel(root: &TempDir, log: &str) -> CrashSentinel {
        let logs = root.0.join("Logs");
        fs::create_dir_all(&logs).unwrap();
        fs::write(logs.join("AndroidSerial.log"), log).unwrap();
        CrashSentinel::new(
            GpgLogReader::new(&logs),
            root.0.join("crashes"),
            Arc::new(|| Ok(DetectionRules::default())),
            |_| 120,
            "Microsoft Windows NT 10.0.19044.0".into(),
        )
    }

    #[test]
    fn a_manual_capture_writes_the_0_8_8_bundle() {
        let root = TempDir::new("crash");
        let s = sentinel(&root, &format!("noise\nE AndroidRuntime: FATAL EXCEPTION: main\nI {PACKAGE}: hello\n"));
        let heard = Arc::new(Mutex::new(Vec::new()));
        let h = heard.clone();
        s.add_bundle_handler(Box::new(move |f| h.lock().unwrap().push(f.clone())));

        let folder = s.capture_manual().unwrap();

        let name = folder.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("crash-") && name.len() == "crash-yyyyMMdd-HHmmss".len(), "{name}");
        assert_eq!(folder.parent().unwrap(), root.0.join("crashes"));
        let report = fs::read_to_string(folder.join("report.txt")).unwrap();
        assert!(report.starts_with("Optima crash report\r\n===================\r\ncaptured: "), "{report}");
        assert!(report.contains(" +02:00\r\ntrigger: manual capture\r\n"), "{report}");
        assert!(report.contains("windows: Microsoft Windows NT 10.0.19044.0 (64-bit: True)\r\n"));
        assert!(report.contains("fatal markers in logcat: True\r\nforce-stop seen: False\r\nexcerpt lines: 2 (androidserial-excerpt.log)\r\n"));
        assert!(report.contains("  none found\r\n"));
        assert!(report.ends_with("contain your Windows user name inside file paths.\r\n"));
        assert_eq!(
            fs::read_to_string(folder.join("androidserial-excerpt.log")).unwrap(),
            format!("E AndroidRuntime: FATAL EXCEPTION: main\r\nI {PACKAGE}: hello\r\n")
        );
        assert_eq!(*heard.lock().unwrap(), [folder]);
    }

    #[test]
    fn a_quiet_exit_writes_nothing() {
        let root = TempDir::new("crash");
        let s = sentinel(&root, &format!("I ActivityManager: Force stopping {PACKAGE}\n"));
        let exit = GameExit { at: 0, run_duration: Duration::from_secs(60), emulator_still_alive: false };

        assert_eq!(s.capture(Some(&exit), false), None);
        assert!(!root.0.join("crashes").exists());
    }

    #[test]
    fn the_report_names_the_run() {
        let root = TempDir::new("crash");
        let s = sentinel(&root, "");
        // 2026-11-13 10:15:30 UTC, shown at +02:00; a run of 1 day, 2 h, 3 min, 4 s.
        let at = Stamp("2026-11-13T10:15:30+00:00".into()).unix_ticks().unwrap();
        let exit = GameExit { at, run_duration: Duration::from_secs(86_400 + 2 * 3600 + 3 * 60 + 4), emulator_still_alive: true };

        let report = s.report(at, Some(&exit), false, &CrashEvidence::default(), &["d.dmp (1 KB, x)".into()]);

        assert!(report.contains("captured: 2026-11-13 12:15:30 +02:00\r\ntrigger: game exit with crash markers\r\n"), "{report}");
        assert!(report.contains("game run ended: 12:15:30\r\nrun duration: 02:03:04\r\nemulator still alive at exit: True\r\n"));
        assert!(report.contains("Google's CrashReporting folder):\r\n  d.dmp (1 KB, x)\r\n\r\n"));
    }
}
