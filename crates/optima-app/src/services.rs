//! The small services of Optima.App/Services: autostart, the player switcher, the Checks tab's
//! by-hand tools (RepairService), the first-run fixes and the repair built on them, what the
//! Shield loader asks of Windows, and the redacted archives (CrashExporter).
#![allow(dead_code, reason = "the pages' half of these services (Settings, DEBUG, the setup wizard): their agents call it")]

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use optima_core::abstractions::{ElevationBroker, GameDetector, PlatformControl, SystemInfoService};
use optima_core::configuration::AppPaths;
use optima_core::crashes::GpgLogReader;
use optima_core::error::{Cancel, Result};
use optima_core::health::{Issue, RedactionIdentity, RepairAction, RepairOutcome, RepairResult, RepairTier, redact};
use optima_core::ipc::{IpcCommand, IpcRequest};
use optima_core::models::{AppSettings, DiagnosticResult, DiagnosticStatus, PlayerAccount};
use optima_core::stats::tracked_player_query;
use optima_win::native::registry::{CURRENT_USER, Key};

use crate::context::Settings;

// ---------------------------------------------------------------------------------------------
// AutostartService.cs: one HKCU Run value, written on enable and deleted on disable.

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "Optima";

/// What the Run value says: the exe in quotes, started into the tray.
pub fn run_command(exe: &Path) -> String {
    format!("\"{}\" --tray", exe.display())
}

/// The exe a Run value starts.
fn run_target(value: &str) -> String {
    let trimmed = value.trim_start();
    match trimmed.strip_prefix('"') {
        Some(rest) => rest.split('"').next().unwrap_or_default().to_string(),
        None => value.split(" --").next().unwrap_or_default().trim().to_string(),
    }
}

/// An entry naming an Optima.exe that is no longer there, and not this one, belongs to an install
/// that moved: it is pointed here. One whose file exists belongs to another install.
pub fn is_stale(value: &str, exe: &Path, exists: impl Fn(&str) -> bool) -> bool {
    let target = run_target(value);
    let name = Path::new(&target).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    optima_core::text::eq_ignore_case(&name, "Optima.exe")
        && !optima_core::text::eq_ignore_case(&target, &exe.to_string_lossy())
        && !exists(&target)
}

pub fn repoint_autostart_if_stale() {
    // A build under test runs against a copy of the data, and never touches the user's autostart.
    if std::env::var_os("OPTIMA_DATA_DIR").is_some() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let Some(value) = Key::open(CURRENT_USER, RUN_KEY).and_then(|k| k.value(RUN_VALUE)).and_then(|v| v.as_text().map(str::to_string)) else {
        return;
    };
    if is_stale(&value, &exe, |p| Path::new(p).is_file()) {
        // Autostart is a convenience; a registry that says no is not a reason to fail a start.
        let _ = Key::create(CURRENT_USER, RUN_KEY).and_then(|k| k.set_string(RUN_VALUE, &run_command(&exe)));
    }
}

/// Settings' "start with Windows". The error's text when the registry said no.
pub fn apply_autostart(enabled: bool) -> Option<String> {
    // As repoint_autostart_if_stale: a run on a copy of the data leaves the user's Run value alone.
    if std::env::var_os("OPTIMA_DATA_DIR").is_some() {
        return None;
    }
    let result = Key::create(CURRENT_USER, RUN_KEY).and_then(|key| match std::env::current_exe() {
        Ok(exe) if enabled => key.set_string(RUN_VALUE, &run_command(&exe)),
        _ => key.delete_value(RUN_VALUE),
    });
    result.err().map(|e| e.to_string())
}

// ---------------------------------------------------------------------------------------------
// PlayerSwitcherService.cs: players saved in Optima, tracked again with one click.

pub struct PlayerSwitcher {
    settings: Arc<Settings>,
    switching: Mutex<Vec<Box<dyn Fn() + Send + Sync>>>,
}

impl PlayerSwitcher {
    pub fn new(settings: Arc<Settings>) -> Self {
        Self { settings, switching: Mutex::default() }
    }

    /// Saves a player, or updates the saved entry that is the same player. Decided on the settings
    /// as they are when the save runs, so two saves close together do not drop one another.
    pub fn save_account(&self, ign: &str, account_id: Option<i64>) -> io::Result<()> {
        if ign.trim().is_empty() && !account_id.is_some_and(|id| id > 0) {
            return Err(io::Error::other("Track a player first."));
        }
        self.settings
            .update(|s| AppSettings { saved_accounts: tracked_player_query::with_saved(&s.saved_accounts, ign, account_id), ..s })
            .map(|_| ())
    }

    /// Heard the moment a switch is asked for, before it is written: a Track lookup still running
    /// on the PLAYER card leaves a later choice alone.
    pub fn add_switching_handler(&self, handler: impl Fn() + Send + Sync + 'static) {
        self.switching.lock().unwrap().push(Box::new(handler));
    }

    /// For a change of the tracked player written elsewhere (the setup wizard's name).
    pub fn note_switching(&self) {
        for handler in self.switching.lock().unwrap().iter() {
            handler();
        }
    }

    /// Makes a saved account the tracked player; its display name.
    pub fn switch_to(&self, account: &PlayerAccount) -> io::Result<String> {
        self.note_switching();
        let (ign, id) = (account.ign.clone(), account.account_id);
        self.settings.update(|s| AppSettings { player_ign: ign, player_account_id: id, ..s })?;
        Ok(account.display_name())
    }

    pub fn remove_account(&self, key: &str) -> io::Result<()> {
        self.settings
            .update(|s| AppSettings { saved_accounts: s.saved_accounts.iter().filter(|a| a.key != key).cloned().collect(), ..s })
            .map(|_| ())
    }
}

// ---------------------------------------------------------------------------------------------
// RepairService.cs: the by-hand tools on DEBUG's Checks tab.

pub struct RepairService {
    detector: Arc<dyn GameDetector>,
    platform: Arc<dyn PlatformControl>,
    settings: Arc<Settings>,
    gpg_logs: GpgLogReader,
    paths: AppPaths,
}

impl RepairService {
    pub fn new(detector: Arc<dyn GameDetector>, platform: Arc<dyn PlatformControl>, settings: Arc<Settings>, paths: AppPaths) -> Self {
        Self { detector, platform, settings, gpg_logs: GpgLogReader::for_current_user(), paths }
    }

    pub fn heartbeat(&self) -> Result<String> {
        let alive = self.platform.count_running()?;
        let log = match self.gpg_logs.service_log_age_minutes() {
            Some(age) if age < 10.0 => format!("service log written {age:.0} min ago"),
            Some(age) => format!("service log stale ({age:.0} min)"),
            None => "no service log found".into(),
        };
        Ok(if alive == 0 { format!("Google Play Games is not running · {log}") } else { format!("{alive} platform process(es) running · {log}") })
    }

    pub fn restart_platform(&self, cancel: &Cancel) -> Result<String> {
        let killed = self.platform.stop()?;
        if !cancel.sleep(std::time::Duration::from_millis(1500)) {
            return Err(optima_core::Error::Cancelled);
        }
        Ok(match self.platform.start() {
            Ok(true) => format!("stopped {killed} process(es) and relaunched Google Play Games"),
            Ok(false) => format!("stopped {killed} process(es); Google Play Games was not found to relaunch"),
            Err(e) => format!("stopped {killed} process(es); relaunch failed: {e}"),
        })
    }

    pub fn redetect(&self) -> Result<String> {
        self.settings.update(|s| AppSettings { cached_gpg_install_directory: None, cached_game_launch_uri: None, ..s })?;
        let platform = self.detector.detect_platform()?;
        let game = self.detector.detect_target_game()?;
        Ok(match platform {
            None => "Google Play Games was not found; if it moved, set the folder under Settings > path overrides".into(),
            Some(p) => format!("found Google Play Games {} · Critical Ops {}", p.version, if game.is_none() { "not installed" } else { "installed" }),
        })
    }

    pub fn open_settings_page(uri: &str) -> String {
        match optima_win::launchers::shell_execute(uri, None) {
            Ok(()) => "opened".into(),
            Err(e) => format!("could not open: {e}"),
        }
    }

    pub fn restore_settings_backups(&self) -> String {
        let mut restored = 0;
        for file in [&self.paths.config_file, &self.paths.detection_file, &self.paths.profiles_file] {
            let backup = PathBuf::from(format!("{}.bak", file.display()));
            if backup.is_file() {
                match fs::copy(&backup, file) {
                    Ok(_) => restored += 1,
                    Err(e) => tracing::warn!(file = %file.display(), error = %e, "Restoring {} failed", file.display()),
                }
            }
        }
        if restored == 0 {
            "no backups exist yet (they appear after the next settings save)".into()
        } else {
            format!("restored {restored} file(s) from backup; restart Optima to load them")
        }
    }

    /// The redacted support archive: the checks, the build, the latest logs, the newest crash
    /// bundle and the settings, in support\optima-support-yyyyMMdd-HHmmss.zip.
    pub fn create_support_archive(&self, diagnostics: &[DiagnosticResult]) -> String {
        match self.write_support_archive(diagnostics) {
            Ok(zip) => {
                let folder = zip.parent().map(Path::to_path_buf).unwrap_or_default();
                if let Err(e) = optima_win::launchers::shell_execute("explorer.exe", Some(&format!("\"{}\"", folder.display()))) {
                    tracing::debug!(error = %e, "Opening the support folder failed; the path is in the status line");
                }
                format!("archive ready: {}", zip.display())
            }
            Err(e) => {
                tracing::error!(error = %e, "Support archive failed");
                format!("support archive failed: {e}")
            }
        }
    }

    fn write_support_archive(&self, diagnostics: &[DiagnosticResult]) -> io::Result<PathBuf> {
        let folder = self.paths.root.join("support");
        fs::create_dir_all(&folder)?;
        let zip_path = folder.join(format!("optima-support-{}.zip", local_stamp("%Y%m%d-%H%M%S")));
        let identity = RedactionIdentity::current();
        let mut zip = Zip::default();
        let mut text = |name: &str, content: &str| zip.add(name, redact(content, &identity).as_bytes());

        let status = |s: DiagnosticStatus| format!("{s:?}");
        text(
            "diagnostics.txt",
            &diagnostics
                .iter()
                .map(|d| {
                    let fix = if d.recommended_fix.is_empty() { String::new() } else { format!(" | fix: {}", d.recommended_fix) };
                    format!("[{}] {}: {}{fix}", status(d.status), d.check_name, d.reason)
                })
                .collect::<Vec<_>>()
                .join("\r\n"),
        );
        text(
            "system.txt",
            &format!(
                "optima {}\r\nwindows {} 64bit={}\r\ncreated {}",
                env!("CARGO_PKG_VERSION"),
                optima_win::native::version_string(),
                if cfg!(target_pointer_width = "64") { "True" } else { "False" },
                local_stamp("o")
            ),
        );

        let newest = |prefix: &str, filter: &dyn Fn(&str) -> bool, take: usize| -> Vec<PathBuf> {
            let mut files: Vec<(std::time::SystemTime, PathBuf)> = fs::read_dir(&self.paths.logs_directory)
                .into_iter()
                .flatten()
                .flatten()
                .filter(|e| e.file_name().to_str().is_some_and(|n| n.starts_with(prefix) && filter(n)))
                .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
                .collect();
            files.sort_by_key(|f| std::cmp::Reverse(f.0));
            files.into_iter().take(take).map(|(_, p)| p).collect()
        };
        let dated = |n: &str| n.len() == 19 && n.ends_with(".log") && n[7..15].bytes().all(|b| b.is_ascii_digit());
        for log in newest("optima-", &dated, 2).into_iter().chain(newest("optima-watchdog-", &|_| true, 1)) {
            let name = log.file_name().unwrap_or_default().to_string_lossy().to_string();
            text(&format!("logs/{name}"), &String::from_utf8_lossy(&fs::read(&log)?));
        }

        let mut crashes: Vec<PathBuf> = fs::read_dir(&self.paths.crashes_directory).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
        crashes.sort();
        if let Some(newest_crash) = crashes.last() {
            for file in fs::read_dir(newest_crash)?.flatten().map(|e| e.path()).filter(|p| p.is_file()) {
                let name = file.file_name().unwrap_or_default().to_string_lossy().to_string();
                text(&format!("crash/{name}"), &String::from_utf8_lossy(&fs::read(&file)?));
            }
        }
        for file in [&self.paths.config_file, &self.paths.detection_file] {
            if file.is_file() {
                let name = file.file_name().unwrap_or_default().to_string_lossy().to_string();
                text(&format!("settings/{name}"), &String::from_utf8_lossy(&fs::read(file)?));
            }
        }
        fs::write(&zip_path, zip.finish())?;
        Ok(zip_path)
    }
}

/// The local time, "%Y%m%d-%H%M%S" or "o" (.NET's round-trip form with the offset).
fn local_stamp(format: &str) -> String {
    let now = optima_core::json::unix_ticks_now();
    let stamp = optima_core::health::clock::at_offset(now, crate::win::local_offset(now)).0;
    match format {
        "o" => stamp,
        _ => format!("{}{}{}-{}{}{}", &stamp[..4], &stamp[5..7], &stamp[8..10], &stamp[11..13], &stamp[14..16], &stamp[17..19]),
    }
}

/// CrashExporter.ExportRedactedZip: a crash bundle as a zip safe to hand to developers, every text
/// file through the redactor. Written beside the bundle as `<bundle>-redacted.zip`.
pub fn export_redacted_zip(bundle: &Path) -> io::Result<PathBuf> {
    let name = bundle.file_name().unwrap_or_default().to_string_lossy().to_string();
    let zip_path = bundle.parent().unwrap_or(Path::new("")).join(format!("{name}-redacted.zip"));
    let identity = RedactionIdentity::current();
    let mut zip = Zip::default();
    for file in fs::read_dir(bundle)?.flatten().map(|e| e.path()).filter(|p| p.is_file()) {
        let entry = file.file_name().unwrap_or_default().to_string_lossy().to_string();
        let extension = file.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        let bytes = fs::read(&file)?;
        if matches!(extension.as_str(), "txt" | "log" | "json" | "md") {
            zip.add(&entry, redact(&String::from_utf8_lossy(&bytes), &identity).as_bytes());
        } else {
            zip.add(&entry, &bytes);
        }
    }
    fs::write(&zip_path, zip.finish())?;
    Ok(zip_path)
}

/// A zip of stored (uncompressed) entries: what an archive of a few text files needs, without a
/// compression crate. Any unzip tool, Explorer's included, reads it.
#[derive(Default)]
pub struct Zip {
    data: Vec<u8>,
    central: Vec<u8>,
    count: u16,
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

impl Zip {
    pub fn add(&mut self, name: &str, bytes: &[u8]) {
        let (crc, size, offset) = (crc32(bytes), bytes.len() as u32, self.data.len() as u32);
        let head = |out: &mut Vec<u8>, signature: u32, central: bool| {
            out.extend_from_slice(&signature.to_le_bytes());
            if central {
                out.extend_from_slice(&20u16.to_le_bytes()); // made by
            }
            // version needed, flags (bit 11: the name is UTF-8), method stored, time, date (1980-01-01)
            for v in [20u16, 0x0800, 0, 0, 0x21] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            for v in [crc, size, size] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // extra
            if central {
                for v in [0u16, 0, 0] {
                    out.extend_from_slice(&v.to_le_bytes()); // comment, disk, internal attributes
                }
                out.extend_from_slice(&0u32.to_le_bytes()); // external attributes
                out.extend_from_slice(&offset.to_le_bytes());
            }
            out.extend_from_slice(name.as_bytes());
        };
        head(&mut self.data, 0x0403_4b50, false);
        self.data.extend_from_slice(bytes);
        head(&mut self.central, 0x0201_4b50, true);
        self.count += 1;
    }

    pub fn finish(mut self) -> Vec<u8> {
        let (start, length) = (self.data.len() as u32, self.central.len() as u32);
        self.data.append(&mut self.central);
        self.data.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        for v in [0u16, 0, self.count, self.count] {
            self.data.extend_from_slice(&v.to_le_bytes());
        }
        for v in [length, start] {
            self.data.extend_from_slice(&v.to_le_bytes());
        }
        self.data.extend_from_slice(&0u16.to_le_bytes());
        self.data
    }
}

// ---------------------------------------------------------------------------------------------
// FirstRunFixService.cs: the "fix everything" engine behind the first-run wizard.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadinessReport {
    pub firmware_virtualization_off: bool,
    pub hypervisor_features_missing: bool,
    pub gpg_missing: bool,
}

impl ReadinessReport {
    pub fn anything_automatable(&self) -> bool {
        self.hypervisor_features_missing || self.gpg_missing
    }

    pub fn all_good(&self) -> bool {
        !self.firmware_virtualization_off && !self.hypervisor_features_missing && !self.gpg_missing
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixRunResult {
    pub log: Vec<String>,
    pub restart_required: bool,
}

const GPG_DOWNLOAD_PAGE: &str = "https://play.google.com/googleplaygames";
const RUN_ONCE_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\RunOnce";

/// The bar's percent (none while it has no scale) and the feature it is about.
type ProgressHandler = Box<dyn Fn(Option<f64>, &str) + Send + Sync>;

pub struct FirstRunFix {
    broker: Arc<dyn ElevationBroker>,
    system_info: Arc<dyn SystemInfoService>,
    detector: Arc<dyn GameDetector>,
    /// The bar's last value (0..100), never moving backwards; none while it has no scale.
    last_percent: Arc<Mutex<Option<f64>>>,
    progress: Arc<Mutex<Vec<ProgressHandler>>>,
}

impl FirstRunFix {
    pub fn new(broker: Arc<dyn ElevationBroker>, system_info: Arc<dyn SystemInfoService>, detector: Arc<dyn GameDetector>) -> Self {
        let fix = Self { broker, system_info, detector, last_percent: Arc::default(), progress: Arc::default() };
        let (last, progress) = (fix.last_percent.clone(), fix.progress.clone());
        fix.broker.add_event_handler(Box::new(move |event| {
            if event.kind != "feature-progress" {
                return;
            }
            let (Some(feature), Some(percent)) = (event.data.get("feature"), event.data.get("percent").and_then(|p| p.parse::<f64>().ok())) else {
                return;
            };
            // Two features run back to back: each one's 0-100 is half the bar.
            let overall = if feature.eq_ignore_ascii_case("HypervisorPlatform") { percent / 2.0 } else { 50.0 + percent / 2.0 };
            let scaled = overall.clamp(0.0, 100.0);
            let mut last = last.lock().unwrap();
            if last.is_some_and(|l| scaled >= l) {
                *last = Some(scaled);
                for handler in progress.lock().unwrap().iter() {
                    handler(Some(scaled), feature);
                }
            }
        }));
        fix
    }

    /// Live progress while `run_fixes` runs (the setup guide's bar), on the helper's event thread.
    pub fn add_progress_handler(&self, handler: impl Fn(Option<f64>, &str) + Send + Sync + 'static) {
        self.progress.lock().unwrap().push(Box::new(handler));
    }

    pub fn analyze(&self) -> Result<ReadinessReport> {
        let v = self.system_info.virtualization_state()?;
        let platform = self.detector.detect_platform()?;
        let usable = [v.hypervisor_present, v.hyper_v_feature_enabled, v.virtual_machine_platform_enabled, v.windows_hypervisor_platform_enabled].contains(&Some(true));
        Ok(ReadinessReport {
            firmware_virtualization_off: v.firmware_virtualization_enabled == Some(false),
            hypervisor_features_missing: !usable && v.firmware_virtualization_enabled != Some(false),
            gpg_missing: platform.is_none(),
        })
    }

    pub fn run_fixes(&self, report: ReadinessReport, cancel: &Cancel) -> Result<FixRunResult> {
        let mut log = Vec::new();
        let mut restart_required = false;
        *self.last_percent.lock().unwrap() = Some(0.0);

        if report.hypervisor_features_missing {
            if !self.broker.ensure_started(cancel)? {
                log.push("Hypervisor features: skipped, the administrator prompt was declined.".to_string());
                *self.last_percent.lock().unwrap() = None;
            } else {
                for feature in ["HypervisorPlatform", "VirtualMachinePlatform"] {
                    let response = self.broker.send(IpcRequest::new(IpcCommand::EnableWindowsFeature).arg("feature", feature), cancel)?;
                    if response.success {
                        let needs_restart = response.data.get("restartRequired").map(String::as_str) == Some("1");
                        restart_required |= needs_restart;
                        log.push(format!("{feature}: enabled{}.", if needs_restart { " (restart required)" } else { "" }));
                    } else {
                        log.push(format!("{feature}: failed - {}", response.error));
                    }
                    tracing::info!(feature, ok = response.success, error = %response.error, "EnableWindowsFeature {feature}: {} {}", response.success, response.error);
                }
                self.system_info.invalidate_cache();
            }
        }

        if report.gpg_missing {
            match optima_win::launchers::shell_execute(GPG_DOWNLOAD_PAGE, None) {
                Ok(()) => log.push("Google Play Games: the official download page was opened in your browser; run the installer from there.".into()),
                Err(e) => log.push(format!("Google Play Games: the download page could not be opened - {e}")),
            }
        }
        Ok(FixRunResult { log, restart_required })
    }

    /// Restarts the PC in ten seconds and resumes the setup after it. The error's text, if any.
    pub fn schedule_restart() -> Option<String> {
        let exe = std::env::current_exe().ok()?;
        let run_once = Key::create(CURRENT_USER, RUN_ONCE_KEY).and_then(|k| k.set_string("OptimaSetupResume", &format!("\"{}\"", exe.display())));
        if let Err(e) = run_once {
            return Some(e.to_string());
        }
        let started = std::process::Command::new("shutdown.exe")
            .args(["/r", "/t", "10", "/c", "Optima setup: restarting to finish enabling virtualization features"])
            .spawn();
        started.err().map(|e| e.to_string())
    }

    pub fn clear_resume() {
        if std::env::var_os("OPTIMA_DATA_DIR").is_some() {
            return;
        }
        if let Some(key) = Key::open(CURRENT_USER, RUN_ONCE_KEY).filter(|k| k.value("OptimaSetupResume").is_some()) {
            drop(key);
            let _ = Key::create(CURRENT_USER, RUN_ONCE_KEY).and_then(|k| k.delete_value("OptimaSetupResume"));
        }
    }
}

/// EnableHypervisorRepair.cs: the hypervisor part of the wizard's fix, by click only (it prompts
/// for administrator rights and needs a restart).
pub struct EnableHypervisorRepair {
    pub fix: Arc<FirstRunFix>,
}

impl RepairAction for EnableHypervisorRepair {
    fn id(&self) -> &str {
        "enable-hypervisor"
    }
    fn title(&self) -> &str {
        "enable the Windows hypervisor features"
    }
    fn changes(&self) -> &str {
        "Turns on Windows Hypervisor Platform and Virtual Machine Platform. Asks for administrator rights, takes a few minutes, and needs a restart of the PC to take effect."
    }
    fn tier(&self) -> RepairTier {
        RepairTier::Elevated
    }
    fn run(&self, _issue: &Issue, cancel: &Cancel) -> Result<RepairResult> {
        // Only the hypervisor part: nothing here should open a download page.
        let report = ReadinessReport { firmware_virtualization_off: false, hypervisor_features_missing: true, gpg_missing: false };
        let result = self.fix.run_fixes(report, cancel)?;
        let summary = result.log.join(" ");
        let says = |word: &str| result.log.iter().any(|line| line.to_lowercase().contains(word));
        Ok(if says("declined") {
            RepairResult::new(RepairOutcome::NeedsUser, "The administrator prompt was declined, so nothing was changed.")
        } else if says("failed") {
            RepairResult::new(RepairOutcome::Failed, summary)
        } else if result.restart_required {
            RepairResult::new(RepairOutcome::NeedsUser, format!("{summary} Restart the PC to finish."))
        } else {
            RepairResult::new(RepairOutcome::Fixed, summary)
        })
    }
}

// ---------------------------------------------------------------------------------------------
// ShieldProcess.cs: running the protected play module without a window.

/// Runs Optima Shield with the arguments, without a window. With `wait` it returns what the
/// module wrote once it exited (given six seconds); without, at once. None when it would not start.
pub fn run_shield(exe: &Path, arguments: &str, wait: bool) -> Option<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut command = std::process::Command::new(exe);
    command.raw_arg(arguments).creation_flags(CREATE_NO_WINDOW);
    if let Some(dir) = exe.parent() {
        command.current_dir(dir);
    }
    if !wait {
        return command.spawn().ok().map(|_| String::new());
    }
    let mut child = command.stdout(std::process::Stdio::piped()).spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = io::Read::read_to_string(&mut stdout, &mut text);
        text
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return Some(reader.join().unwrap_or_default()),
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(std::time::Duration::from_millis(50)),
            _ => return Some(String::new()),
        }
    }
}

/// Whether this build was made with the module beside it (publish sets OPTIMA_SHIELD_BUNDLED).
pub fn shield_bundled() -> bool {
    option_env!("OPTIMA_SHIELD_BUNDLED") == Some("true")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_for_an_optima_that_moved_is_stale_and_one_that_exists_is_not() {
        let exe = Path::new(r"C:\Program Files\Optima\Optima.exe");
        let gone = |_: &str| false;
        assert!(is_stale(r#""C:\Users\a\AppData\Local\Optima\Optima.exe" --tray"#, exe, gone));
        assert!(is_stale(r"C:\Old\Optima.exe --tray", exe, gone));
        assert!(!is_stale(r#""C:\Program Files\Optima\Optima.exe" --tray"#, exe, gone));
        assert!(!is_stale(r#""C:\Other\Optima.exe" --tray"#, exe, |_| true));
        assert!(!is_stale(r#""C:\Tools\NotOptima.exe""#, exe, gone));
        assert_eq!(run_command(exe), r#""C:\Program Files\Optima\Optima.exe" --tray"#);
    }

    #[test]
    fn a_stored_zip_has_its_entries_and_the_end_record() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        let mut zip = Zip::default();
        zip.add("a.txt", b"hello");
        zip.add("logs/b.log", b"world!");
        let bytes = zip.finish();
        assert_eq!(&bytes[..4], &[0x50, 0x4b, 0x03, 0x04]);
        let end = bytes.len() - 22;
        assert_eq!(&bytes[end..end + 4], &[0x50, 0x4b, 0x05, 0x06]);
        assert_eq!(u16::from_le_bytes([bytes[end + 10], bytes[end + 11]]), 2);
        let central = u32::from_le_bytes(bytes[end + 16..end + 20].try_into().unwrap()) as usize;
        assert_eq!(&bytes[central..central + 4], &[0x50, 0x4b, 0x01, 0x02]);
    }

    #[test]
    fn readiness_says_what_can_be_fixed() {
        let r = ReadinessReport { firmware_virtualization_off: false, hypervisor_features_missing: true, gpg_missing: false };
        assert!(r.anything_automatable() && !r.all_good());
        let none = ReadinessReport { firmware_virtualization_off: false, hypervisor_features_missing: false, gpg_missing: false };
        assert!(none.all_good() && !none.anything_automatable());
    }
}
