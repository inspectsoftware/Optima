//! Rule-driven detection of Google Play Games and the game (GameDetectionEngine.cs).

use std::path::Path;
use std::sync::{Arc, LazyLock};

use regex::{Regex, RegexBuilder};
use tracing::{info, warn};

use super::RulesProvider;
use crate::abstractions::{FileSystemProbe, GameDetector, ProcessProbe, RegistryProbe, ShortcutResolver};
use crate::error::Result;
use crate::models::{DetectionRules, GooglePlayGamesInstallation, InstalledGame};
use crate::text;

static PACKAGE_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[?&]id=(?<id>[A-Za-z0-9._]+)").unwrap());
static MANIFEST_VERSION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)version="(?<v>[\d.]+)""#).unwrap());

pub struct GameDetectionEngine {
    pub registry: Arc<dyn RegistryProbe>,
    pub fs: Arc<dyn FileSystemProbe>,
    pub processes: Arc<dyn ProcessProbe>,
    pub shortcuts: Arc<dyn ShortcutResolver>,
    pub rules: RulesProvider,
    /// `Environment.ExpandEnvironmentVariables` (`%APPDATA%` and the like in the rules).
    pub expand_environment: Box<dyn Fn(&str) -> String + Send + Sync>,
}

impl GameDetector for GameDetectionEngine {
    fn detect_platform(&self) -> Result<Option<GooglePlayGamesInstallation>> {
        let rules = (self.rules)()?;
        let Some((install_dir, version)) = self.find_install_directory(&rules) else {
            warn!("Google Play Games installation not found by any strategy");
            return Ok(None);
        };

        let existing = |path: String| if self.fs.file_exists(&path) { path } else { String::new() };
        let platform_patterns = rule_patterns(&rules.platform_process_patterns, &DetectionRules::default().platform_process_patterns);
        let service_running = self.processes.processes().iter().any(|(_, name)| matches_any(name, &platform_patterns));

        let installation = GooglePlayGamesInstallation {
            version: version.or_else(|| self.version_from_manifest(&install_dir)).unwrap_or_default(),
            bootstrapper_path: existing(combine(&install_dir, &["Bootstrapper.exe"])),
            client_path: existing(combine(&install_dir, &["current", "client", "client.exe"])),
            emulator_path: existing(combine(&install_dir, &["current", "emulator", "crosvm.exe"])),
            protocol_handler_registered: self.resolve_protocol_handler(&rules).is_some(),
            service_running,
            install_directory: install_dir,
        };
        info!(dir = %installation.install_directory, version = %installation.version, service_running, "Google Play Games detected");
        Ok(Some(installation))
    }

    fn detect_installed_games(&self) -> Result<Vec<InstalledGame>> {
        let rules = (self.rules)()?;
        let prefix = format!("{}://", rules.protocol_scheme);
        let mut games: Vec<InstalledGame> = Vec::new();

        for template in &rules.shortcut_folders {
            let folder = (self.expand_environment)(template);
            if !self.fs.directory_exists(&folder) {
                continue;
            }
            for lnk in self.fs.enumerate_files(&folder, "*.lnk") {
                let Some(uri) = self.shortcuts.extract_uri(&lnk) else { continue };
                if !uri.get(..prefix.len()).is_some_and(|p| text::eq_ignore_case(p, &prefix)) {
                    continue;
                }
                let Some(package_id) = extract_package_id(&uri) else { continue };
                if games.iter().any(|g| text::eq_ignore_case(&g.package_id, &package_id)) {
                    continue;
                }
                let display_name = self.shortcuts.display_name(&lnk).unwrap_or_else(|| {
                    Path::new(&lnk).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
                });
                games.push(InstalledGame { package_id, display_name, launch_uri: uri, shortcut_path: lnk, icon_path: String::new() });
            }
        }

        info!(count = games.len(), "Installed Google Play Games titles found");
        Ok(games)
    }

    fn detect_target_game(&self) -> Result<Option<InstalledGame>> {
        let rules = (self.rules)()?;
        let game = self.detect_installed_games()?.into_iter().find(|g| text::eq_ignore_case(&g.package_id, &rules.game_package_id));
        match &game {
            None => warn!(package = %rules.game_package_id, "Target game not found among installed titles"),
            Some(g) => info!(uri = %g.launch_uri, "Critical Ops launcher resolved"),
        }
        Ok(game)
    }
}

impl GameDetectionEngine {
    /// The folder and, when the uninstall entry names it, the version. A manual path wins, then the
    /// uninstall entry, the protocol handler's folder and the known folders.
    fn find_install_directory(&self, rules: &DetectionRules) -> Option<(String, Option<String>)> {
        if let Some(manual) = rules.manual_install_path.as_deref().filter(|m| !m.trim().is_empty()) {
            let manual = (self.expand_environment)(manual);
            if self.fs.directory_exists(&manual) {
                return Some((manual, None));
            }
            warn!(path = %manual, "Configured manual install path does not exist");
        }

        let name_pattern = rule_pattern(&rules.uninstall_display_name_pattern, &DetectionRules::default().uninstall_display_name_pattern);
        for key_path in &rules.uninstall_key_paths {
            for sub in self.registry.sub_key_names(key_path) {
                let sub_key = format!(r"{key_path}\{sub}");
                if !self.registry.value(&sub_key, "DisplayName").is_some_and(|n| name_pattern.is_match(&n)) {
                    continue;
                }
                if let Some(location) = self.registry.value(&sub_key, "InstallLocation")
                    && !location.trim().is_empty()
                    && self.fs.directory_exists(&location)
                {
                    return Some((location, self.registry.value(&sub_key, "DisplayVersion")));
                }
            }
        }

        if let Some(handler) = self.resolve_protocol_handler(rules)
            && let Some(dir) = Path::new(&handler).parent().map(|d| d.to_string_lossy().into_owned())
            && !dir.is_empty()
            && self.fs.directory_exists(&dir)
        {
            return Some((dir, None));
        }

        rules
            .known_install_folders
            .iter()
            .map(|t| (self.expand_environment)(t))
            .find(|folder| self.fs.directory_exists(folder))
            .map(|folder| (folder, None))
    }

    fn resolve_protocol_handler(&self, rules: &DetectionRules) -> Option<String> {
        ["HKCU", "HKLM"].into_iter().find_map(|hive| {
            let command = self.registry.value(&format!(r"{hive}\Software\Classes\{}\shell\open\command", rules.protocol_scheme), "");
            extract_executable_from_command(command.as_deref()).filter(|exe| self.fs.file_exists(exe))
        })
    }

    fn version_from_manifest(&self, install_dir: &str) -> Option<String> {
        let text = self.fs.read_all_text(&combine(install_dir, &["current", "client", "manifest.xml"]))?;
        MANIFEST_VERSION.captures(&text).map(|c| c["v"].to_string())
    }
}

/// `Path.Combine` on Windows.
fn combine(dir: &str, parts: &[&str]) -> String {
    parts.iter().fold(Path::new(dir).to_path_buf(), |p, part| p.join(part)).to_string_lossy().into_owned()
}

/// The executable of a shell `open` command: the quoted part, or up to the first space.
pub fn extract_executable_from_command(command: Option<&str>) -> Option<String> {
    let trimmed = command.filter(|c| !c.trim().is_empty())?.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        return rest.find('"').filter(|end| *end > 0).map(|end| rest[..end].to_string());
    }
    Some(match trimmed.find(' ') {
        Some(space) if space > 0 => trimmed[..space].to_string(),
        _ => trimmed.to_string(),
    })
}

pub fn extract_package_id(uri: &str) -> Option<String> {
    PACKAGE_ID.captures(uri).map(|c| c["id"].to_string())
}

/// A detection.json pattern, case-insensitive as the rules always were. Rust `regex` has no
/// lookaround or backreferences, so a pattern it cannot compile is reported and the built-in one is
/// used instead.
pub fn rule_pattern(pattern: &str, built_in: &str) -> Regex {
    compile(pattern).unwrap_or_else(|e| {
        warn!(code = "detection-pattern", pattern, error = %e, "detection.json pattern not supported; using the built-in rule");
        compile(built_in).expect("built-in detection pattern")
    })
}

/// The same for a list: one pattern that cannot compile puts the whole built-in list in its place.
pub fn rule_patterns(patterns: &[String], built_in: &[String]) -> Vec<Regex> {
    patterns.iter().map(|p| compile(p)).collect::<std::result::Result<Vec<_>, _>>().unwrap_or_else(|e| {
        warn!(code = "detection-pattern", error = %e, "detection.json pattern not supported; using the built-in rule");
        built_in.iter().map(|p| compile(p).expect("built-in detection pattern")).collect()
    })
}

fn compile(pattern: &str) -> std::result::Result<Regex, regex::Error> {
    RegexBuilder::new(pattern).case_insensitive(true).build()
}

pub fn matches_any(process_name: &str, patterns: &[Regex]) -> bool {
    patterns.iter().any(|p| p.is_match(process_name))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    /// Keys and paths compared in any case, as Windows does.
    fn key(s: &str) -> String {
        s.to_ascii_lowercase()
    }

    #[derive(Default)]
    struct FakeRegistry(HashMap<String, HashMap<String, String>>);

    impl FakeRegistry {
        fn set(&mut self, key_path: &str, values: &[(&str, &str)]) {
            self.0.insert(key(key_path), values.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect());
        }
    }

    impl RegistryProbe for FakeRegistry {
        fn value(&self, key_path: &str, value_name: &str) -> Option<String> {
            self.0.get(&key(key_path))?.get(value_name).cloned()
        }

        fn sub_key_names(&self, key_path: &str) -> Vec<String> {
            let prefix = key(&format!(r"{key_path}\"));
            let mut names: Vec<String> =
                self.0.keys().filter_map(|k| k.strip_prefix(&prefix)).map(|rest| rest.split('\\').next().unwrap().to_string()).collect();
            names.sort();
            names.dedup();
            names
        }
    }

    #[derive(Default)]
    struct FakeFileSystem {
        files: Vec<String>,
        directories: Vec<String>,
        contents: HashMap<String, String>,
    }

    impl FileSystemProbe for FakeFileSystem {
        fn file_exists(&self, path: &str) -> bool {
            self.files.iter().any(|f| f.eq_ignore_ascii_case(path))
        }

        fn directory_exists(&self, path: &str) -> bool {
            self.directories.iter().any(|d| d.eq_ignore_ascii_case(path))
        }

        fn enumerate_files(&self, directory: &str, pattern: &str) -> Vec<String> {
            let prefix = key(&format!(r"{directory}\"));
            let suffix = key(pattern.trim_start_matches('*'));
            self.files.iter().filter(|f| key(f).starts_with(&prefix) && (pattern == "*.*" || key(f).ends_with(&suffix))).cloned().collect()
        }

        fn read_all_text(&self, path: &str) -> Option<String> {
            self.contents.get(path).cloned()
        }
    }

    #[derive(Default)]
    struct FakeProcesses(Vec<(i32, String)>);

    impl ProcessProbe for FakeProcesses {
        fn processes(&self) -> Vec<(i32, String)> {
            self.0.clone()
        }
    }

    #[derive(Default)]
    struct FakeShortcuts(HashMap<String, String>);

    impl ShortcutResolver for FakeShortcuts {
        fn extract_uri(&self, shortcut_path: &str) -> Option<String> {
            self.0.get(shortcut_path).cloned()
        }

        fn display_name(&self, shortcut_path: &str) -> Option<String> {
            Path::new(shortcut_path).file_stem().map(|s| s.to_string_lossy().into_owned())
        }
    }

    #[derive(Default)]
    struct Fixture {
        registry: FakeRegistry,
        fs: FakeFileSystem,
        processes: FakeProcesses,
        shortcuts: FakeShortcuts,
        manual_install_path: Option<String>,
    }

    impl Fixture {
        fn engine(self) -> GameDetectionEngine {
            let rules = DetectionRules {
                shortcut_folders: vec![r"C:\StartMenu".into()],
                known_install_folders: vec![r"C:\KnownFolder\Play Games".into()],
                manual_install_path: self.manual_install_path,
                ..Default::default()
            };
            GameDetectionEngine {
                registry: Arc::new(self.registry),
                fs: Arc::new(self.fs),
                processes: Arc::new(self.processes),
                shortcuts: Arc::new(self.shortcuts),
                rules: Arc::new(move || Ok(rules.clone())),
                expand_environment: Box::new(|s| s.to_string()), // no environment expansion in tests
            }
        }
    }

    #[test]
    fn detects_the_platform_through_its_uninstall_entry() {
        let mut f = Fixture::default();
        f.registry.set(
            r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\GPG",
            &[("DisplayName", "Google Play Games"), ("InstallLocation", r"C:\Games\Play Games"), ("DisplayVersion", "26.7.1101.2")],
        );
        f.fs.directories.push(r"C:\Games\Play Games".into());
        f.fs.files.push(r"C:\Games\Play Games\Bootstrapper.exe".into());
        f.processes.0.push((100, "GooglePlayGamesServices".into()));

        let platform = f.engine().detect_platform().unwrap().unwrap();

        assert_eq!(platform.install_directory, r"C:\Games\Play Games");
        assert_eq!(platform.version, "26.7.1101.2");
        assert_eq!(platform.bootstrapper_path, r"C:\Games\Play Games\Bootstrapper.exe");
        assert!(platform.service_running);
    }

    #[test]
    fn falls_back_to_the_protocol_handler() {
        let mut f = Fixture::default();
        f.registry.set(r"HKCU\Software\Classes\googleplaygames\shell\open\command", &[("", r#""C:\Handler\Bootstrapper.exe" "%1""#)]);
        f.fs.files.push(r"C:\Handler\Bootstrapper.exe".into());
        f.fs.directories.push(r"C:\Handler".into());

        let platform = f.engine().detect_platform().unwrap().unwrap();

        assert_eq!(platform.install_directory, r"C:\Handler");
        assert!(platform.protocol_handler_registered);
    }

    #[test]
    fn falls_back_to_a_known_folder() {
        let mut f = Fixture::default();
        f.fs.directories.push(r"C:\KnownFolder\Play Games".into());

        let platform = f.engine().detect_platform().unwrap().unwrap();

        assert_eq!(platform.install_directory, r"C:\KnownFolder\Play Games");
    }

    #[test]
    fn the_manual_path_wins_over_everything() {
        let mut f = Fixture { manual_install_path: Some(r"D:\Custom\GPG".into()), ..Default::default() };
        f.fs.directories.push(r"D:\Custom\GPG".into());
        f.fs.directories.push(r"C:\KnownFolder\Play Games".into());

        let platform = f.engine().detect_platform().unwrap().unwrap();

        assert_eq!(platform.install_directory, r"D:\Custom\GPG");
    }

    #[test]
    fn nothing_found_is_none() {
        assert_eq!(Fixture::default().engine().detect_platform().unwrap(), None);
    }

    #[test]
    fn the_version_comes_from_the_client_manifest_when_the_registry_has_none() {
        let mut f = Fixture::default();
        f.fs.directories.push(r"C:\KnownFolder\Play Games".into());
        f.fs.contents.insert(r"C:\KnownFolder\Play Games\current\client\manifest.xml".into(), r#"<manifest Version="26.8.1.3">"#.into());

        assert_eq!(f.engine().detect_platform().unwrap().unwrap().version, "26.8.1.3");
    }

    #[test]
    fn finds_critical_ops_from_its_shortcut() {
        let mut f = Fixture::default();
        f.fs.directories.push(r"C:\StartMenu".into());
        for lnk in ["Critical Ops Multiplayer FPS.lnk", "Some Other Game.lnk", "NotAGame.lnk"] {
            f.fs.files.push(format!(r"C:\StartMenu\{lnk}"));
        }
        f.shortcuts.0.insert(
            r"C:\StartMenu\Critical Ops Multiplayer FPS.lnk".into(),
            "googleplaygames://launch/?id=com.criticalforceentertainment.criticalops&lid=2&pid=1".into(),
        );
        f.shortcuts.0.insert(r"C:\StartMenu\Some Other Game.lnk".into(), "googleplaygames://launch/?id=com.other.game".into());

        let engine = f.engine();
        let games = engine.detect_installed_games().unwrap();
        let target = engine.detect_target_game().unwrap().unwrap();

        assert_eq!(games.len(), 2);
        assert_eq!(target.package_id, "com.criticalforceentertainment.criticalops");
        assert_eq!(target.display_name, "Critical Ops Multiplayer FPS");
        assert!(target.launch_uri.starts_with("googleplaygames://launch/"));
    }

    #[test]
    fn extracts_the_executable_from_quoting_variants() {
        for (command, expected) in [
            (Some(r#""C:\A B\x.exe" "%1""#), Some(r"C:\A B\x.exe")),
            (Some(r"C:\plain.exe %1"), Some(r"C:\plain.exe")),
            (Some(r"C:\noargs.exe"), Some(r"C:\noargs.exe")),
            (Some(""), None),
            (None, None),
        ] {
            assert_eq!(extract_executable_from_command(command).as_deref(), expected, "{command:?}");
        }
    }

    #[test]
    fn extracts_the_package_id_from_uri_variants() {
        assert_eq!(extract_package_id("googleplaygames://launch/?id=com.foo.bar&lid=2").as_deref(), Some("com.foo.bar"));
        assert_eq!(extract_package_id("googleplaygames://launch/?x=1&id=com.foo_2.bar").as_deref(), Some("com.foo_2.bar"));
        assert_eq!(extract_package_id("googleplaygames://launch/"), None);
    }

    #[test]
    fn matches_any_uses_regex_semantics() {
        let patterns = rule_patterns(&["^crosvm$".into()], &[]);
        assert!(matches_any("crosvm", &patterns));
        assert!(matches_any("CROSVM", &patterns));
        assert!(!matches_any("crosvm2", &patterns));
    }

    #[test]
    fn a_pattern_rust_regex_cannot_run_falls_back_to_the_built_in_rule() {
        // Lookahead and backreferences worked under .NET; here they are reported and replaced.
        let built_in = DetectionRules::default();
        let patterns = rule_patterns(&["^(?!x)crosvm$".into(), "^client$".into()], &built_in.emulator_process_patterns);
        assert!(matches_any("crosvm", &patterns));
        assert!(!matches_any("client", &patterns));
        assert!(rule_pattern(r"^(Google)\1", &built_in.uninstall_display_name_pattern).is_match("google play games"));
    }
}
