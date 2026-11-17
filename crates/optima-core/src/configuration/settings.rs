//! config.json and detection.json with in-memory caching (SettingsService.cs). The C#
//! `SettingsChanged` event is the `changed` flag `update` returns: the app publishes it.

use std::io;
use std::sync::Mutex;

use tracing::info;

use super::{AppPaths, JsonStore};
use crate::linking::normalize_base_url;
use crate::models::{AppSettings, DEFAULT_BOT_URL, DetectionRules};

/// The address every configuration from before the community bot carries: a default, never a choice.
const LEGACY_LOCAL_BOT_ADDRESS: &str = "http://127.0.0.1:5099";

pub struct SettingsService {
    paths: AppPaths,
    store: JsonStore,
    state: Mutex<State>,
    rules: Mutex<Option<DetectionRules>>,
}

#[derive(Default)]
struct State {
    settings: Option<AppSettings>,
    /// The settings in memory hold something the file does not (the load-time migration, or a
    /// first start with no file): the next update is written even when it changes nothing itself.
    unsaved: bool,
}

/// The one-time move off the old built-in bot address. The flag it sets lets a self-hoster type the
/// local address back in and keep it.
fn migrate(settings: AppSettings) -> AppSettings {
    if settings.discord_bot_url_migrated {
        return settings;
    }
    let url = if normalize_base_url(&settings.discord_bot_url).as_deref() == Some(LEGACY_LOCAL_BOT_ADDRESS) {
        DEFAULT_BOT_URL.to_string()
    } else {
        settings.discord_bot_url.clone()
    };
    AppSettings { discord_bot_url: url, discord_bot_url_migrated: true, ..settings }
}

impl SettingsService {
    pub fn new(paths: &AppPaths, store: &JsonStore) -> Self {
        Self { paths: paths.clone(), store: store.clone(), state: Mutex::default(), rules: Mutex::default() }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The last loaded settings, or none before the first load.
    pub fn current(&self) -> Option<AppSettings> {
        self.lock().settings.clone()
    }

    pub fn get(&self) -> io::Result<AppSettings> {
        let mut state = self.lock();
        self.loaded(&mut state)
    }

    fn loaded(&self, state: &mut State) -> io::Result<AppSettings> {
        if let Some(s) = &state.settings {
            return Ok(s.clone());
        }
        let read: Option<AppSettings> = self.store.load(&self.paths.config_file)?;
        let migrated = migrate(read.clone().unwrap_or_default());
        state.unsaved = read.as_ref() != Some(&migrated);
        state.settings = Some(migrated.clone());
        Ok(migrated)
    }

    pub fn save(&self, settings: AppSettings) -> io::Result<()> {
        let mut state = self.lock();
        let settings = migrate(settings);
        state.settings = Some(settings.clone());
        self.store.save(&self.paths.config_file, &settings)?;
        state.unsaved = false;
        Ok(())
    }

    /// One update at a time. Returns the settings and whether they changed. An update that changes
    /// nothing is not a save; one that changes only the Boost switch is kept in memory alone (the
    /// switch is not in the file); a save that fails keeps nothing, so the same update is tried again.
    pub fn update(&self, mutate: impl FnOnce(AppSettings) -> AppSettings) -> io::Result<(AppSettings, bool)> {
        let mut state = self.lock();
        let current = self.loaded(&mut state)?;
        let updated = migrate(mutate(current.clone()));
        if !state.unsaved && updated == current {
            return Ok((current, false));
        }
        let only_the_switch = AppSettings { boost_enabled: current.boost_enabled, ..updated.clone() } == current;
        if state.unsaved || !only_the_switch {
            self.store.save(&self.paths.config_file, &updated)?;
            state.unsaved = false;
        }
        state.settings = Some(updated.clone());
        Ok((updated, true))
    }

    /// detection.json over the built-in rules (a field it leaves out keeps the built-in value), or
    /// the built-in rules without the file. Read once.
    pub fn detection_rules(&self) -> io::Result<DetectionRules> {
        let mut rules = self.rules.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(r) = &*rules {
            return Ok(r.clone());
        }
        let overridden: Option<DetectionRules> = self.store.load(&self.paths.detection_file)?;
        if overridden.is_some() {
            info!("Using detection rule overrides from {}", self.paths.detection_file.display());
        }
        Ok(rules.insert(overridden.unwrap_or_default()).clone())
    }

    pub fn save_detection_rules(&self, rules: DetectionRules) -> io::Result<()> {
        let mut cached = self.rules.lock().unwrap_or_else(|e| e.into_inner());
        *cached = Some(rules.clone());
        self.store.save(&self.paths.detection_file, &rules)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::configuration::store::tests::{TempDir, open_unshared};
    use std::fs;

    struct Fixture {
        _dir: TempDir,
        paths: AppPaths,
        store: JsonStore,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = TempDir::new("settings");
            let paths = AppPaths::new(&dir.0);
            paths.ensure_created().unwrap();
            Self { _dir: dir, paths, store: JsonStore::new() }
        }
        fn service(&self) -> SettingsService {
            SettingsService::new(&self.paths, &self.store)
        }
        fn modified(&self) -> std::time::SystemTime {
            fs::metadata(&self.paths.config_file).unwrap().modified().unwrap()
        }
    }

    fn with_bot(url: &str) -> AppSettings {
        AppSettings { discord_bot_url: url.into(), ..Default::default() }
    }

    /// A partial override, in the shape 0.8.8 reads: what it leaves out keeps the built-in rule.
    fn assert_partial_override_loads(detection_json: &[u8]) {
        let f = Fixture::new();
        fs::write(&f.paths.detection_file, detection_json).unwrap();

        let rules = f.service().detection_rules().unwrap();

        assert_eq!(rules.emulator_process_patterns, ["^notepad$"]);
        assert_eq!(rules.game_window_title_pattern, "Notepad");
        let built_in = DetectionRules::default();
        assert_eq!(DetectionRules { emulator_process_patterns: built_in.emulator_process_patterns.clone(), game_window_title_pattern: built_in.game_window_title_pattern.clone(), ..rules }, built_in);
    }

    #[test]
    fn a_partial_detection_override_keeps_the_built_in_rules_for_the_rest() {
        assert_partial_override_loads(b"{\n  \"emulatorProcessPatterns\": [\"^notepad$\"],\n  \"gameWindowTitlePattern\": \"Notepad\"\n}");
    }

    #[test]
    fn the_0_8_8_baseline_detection_file_loads() {
        let sample = concat!(env!("CARGO_MANIFEST_DIR"), "/../../artifacts/baseline-088/data/detection.json");
        match fs::read(sample) {
            Ok(bytes) => assert_partial_override_loads(&bytes),
            Err(_) => eprintln!("skipped: {sample} is not here"),
        }
    }

    #[test]
    fn detection_rules_without_a_file_are_the_built_in_ones_and_are_read_once() {
        let f = Fixture::new();
        let service = f.service();
        assert_eq!(service.detection_rules().unwrap(), DetectionRules::default());

        fs::write(&f.paths.detection_file, "{\"protocolScheme\": \"other\"}").unwrap();
        assert_eq!(service.detection_rules().unwrap(), DetectionRules::default());
        assert_eq!(f.service().detection_rules().unwrap().protocol_scheme, "other");
    }

    #[test]
    fn saved_detection_rules_are_used_and_written_whole() {
        let f = Fixture::new();
        let rules = DetectionRules { manual_install_path: Some(r"D:\Games\Play Games".into()), ..Default::default() };
        f.service().save_detection_rules(rules.clone()).unwrap();

        assert_eq!(f.service().detection_rules().unwrap(), rules);
        let written = fs::read_to_string(&f.paths.detection_file).unwrap();
        assert!(written.contains("\"customLaunchCommand\": null"));
    }

    #[test]
    fn a_configuration_from_before_the_community_bot_gets_the_community_address() {
        let f = Fixture::new();
        f.store.save(&f.paths.config_file, &with_bot("http://127.0.0.1:5099")).unwrap();

        let s = f.service().get().unwrap();
        assert_eq!(s.discord_bot_url, DEFAULT_BOT_URL);
        assert!(s.discord_bot_url_migrated);
    }

    #[test]
    fn a_local_address_typed_after_the_migration_is_kept() {
        let f = Fixture::new();
        f.service().update(|s| AppSettings { discord_bot_url: "http://127.0.0.1:5099".into(), ..s }).unwrap();

        assert_eq!(f.service().get().unwrap().discord_bot_url, "http://127.0.0.1:5099");
    }

    #[test]
    fn a_configuration_that_never_chose_an_address_lands_on_the_community_bot() {
        let f = Fixture::new();
        let s = f.service().get().unwrap();
        assert_eq!(s.discord_bot_url, DEFAULT_BOT_URL);
        assert!(s.discord_bot_url_migrated);
    }

    #[test]
    fn an_update_that_changes_nothing_is_not_a_save() {
        let f = Fixture::new();
        let service = f.service();
        let competitive = |s| AppSettings { selected_profile_name: "Competitive".into(), ..s };
        service.update(competitive).unwrap();
        let written = f.modified();

        let (_, changed) = service.update(competitive).unwrap();
        assert!(!changed);
        assert_eq!(f.modified(), written);

        let (_, changed) = service.update(|s| AppSettings { selected_profile_name: "Balanced".into(), ..s }).unwrap();
        assert!(changed);
        assert_eq!(f.service().get().unwrap().selected_profile_name, "Balanced");
    }

    #[test]
    fn a_first_start_writes_its_migration_even_when_nothing_else_changes() {
        let f = Fixture::new();
        f.store.save(&f.paths.config_file, &with_bot("http://127.0.0.1:5099")).unwrap();

        f.service().update(|s| s).unwrap();

        let on_disk: AppSettings = f.store.load(&f.paths.config_file).unwrap().unwrap();
        assert!(on_disk.discord_bot_url_migrated);
        assert_eq!(on_disk.discord_bot_url, DEFAULT_BOT_URL);
    }

    #[test]
    fn an_update_whose_save_failed_is_still_an_update_the_next_time() {
        let f = Fixture::new();
        let service = f.service();
        service.update(|s| AppSettings { selected_profile_name: "Competitive".into(), ..s }).unwrap();
        let watch = |s| AppSettings { enable_watch_mode: true, ..s };

        {
            let _held = open_unshared(&f.paths.config_file);
            assert!(service.update(watch).is_err());
        }
        let (_, changed) = service.update(watch).unwrap();

        assert!(changed);
        assert!(f.service().get().unwrap().enable_watch_mode);
    }

    #[test]
    fn boost_at_start_is_kept_while_boost_itself_is_not() {
        let f = Fixture::new();
        f.service().update(|s| AppSettings { boost_at_start: true, boost_enabled: true, ..s }).unwrap();

        let next = f.service().get().unwrap();
        assert!(next.boost_at_start);
        assert!(!next.boost_enabled);
    }

    #[test]
    fn boost_is_off_at_every_start_even_when_it_was_on_at_exit() {
        let f = Fixture::new();
        let service = f.service();
        service.update(|s| AppSettings { boost_enabled: true, boost_keep_cores_awake: true, ..s }).unwrap();
        assert!(service.get().unwrap().boost_enabled);
        let written = fs::read_to_string(&f.paths.config_file).unwrap();
        assert!(!written.to_lowercase().contains("boostenabled"));

        // A file from a build that still wrote the switch is read with it off as well.
        let open = written.find('{').unwrap();
        let older = format!("{}\"boostEnabled\":true,{}", &written[..=open], &written[open + 1..]);
        fs::write(&f.paths.config_file, older).unwrap();
        let next = f.service().get().unwrap();

        assert!(!next.boost_enabled);
        assert!(next.older_release_closed_with_boost_on);
        assert!(next.boost_keep_cores_awake);
    }

    #[test]
    fn the_boost_switch_lives_in_memory_so_a_file_that_cannot_be_written_does_not_hold_it_back() {
        let f = Fixture::new();
        let service = f.service();
        service.update(|s| AppSettings { boost_keep_cores_awake: true, ..s }).unwrap();
        let written = f.modified();

        {
            let _held = open_unshared(&f.paths.config_file);
            let (_, on) = service.update(|s| AppSettings { boost_enabled: true, ..s }).unwrap();
            assert!(on);
            assert!(service.current().unwrap().boost_effective().boost_keep_cores_awake);
            let (_, off) = service.update(|s| AppSettings { boost_enabled: false, ..s }).unwrap();
            assert!(off);
            assert!(!service.current().unwrap().boost_effective().boost_keep_cores_awake);
        }

        assert_eq!(f.modified(), written);
        assert!(f.service().get().unwrap().boost_keep_cores_awake);
    }
}
