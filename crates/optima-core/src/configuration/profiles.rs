//! Launch profiles (ProfileService.cs, LaunchProfileHasher.cs): the built-in presets plus the
//! user's own in profiles.json, import/export, and the content hash sessions are keyed by.

use std::io;
use std::path::Path;
use std::sync::Mutex;

use serde::Serialize;
use sha2::{Digest, Sha256};
use tracing::info;

use super::{AppPaths, JsonStore, display_choice};
use crate::json;
use crate::models::{DisplayProfile, LaunchProfile, PerformanceProfile, PowerPlanKind, ProcessPriorityLevel};
use crate::text;

pub fn built_in_profiles() -> Vec<LaunchProfile> {
    let built_in = |name: &str, description: &str, performance: PerformanceProfile| LaunchProfile {
        name: name.into(),
        description: description.into(),
        display: DisplayProfile::default(),
        performance,
        is_built_in: true,
    };
    vec![
        built_in(
            "Default",
            "No system changes. Launches the game exactly as Google Play Games would.",
            PerformanceProfile::default(),
        ),
        built_in(
            "Balanced",
            "Moderate optimization with minimal system changes: high-performance power plan and above-normal process priority.",
            PerformanceProfile {
                power_plan: PowerPlanKind::HighPerformance,
                priority: ProcessPriorityLevel::AboveNormal,
                ..Default::default()
            },
        ),
        built_in(
            display_choice::COMPETITIVE,
            "Latency-first: high process priority, power throttling off, high-performance power plan.",
            PerformanceProfile {
                power_plan: PowerPlanKind::HighPerformance,
                priority: ProcessPriorityLevel::High,
                disable_power_throttling: true,
                ..Default::default()
            },
        ),
    ]
}

fn is_built_in_name(name: &str) -> bool {
    built_in_profiles().iter().any(|b| text::eq_ignore_case(&b.name, name))
}

#[derive(Debug)]
pub enum ProfileError {
    Io(io::Error),
    /// Built-in profiles cannot be overwritten. Save under a new name.
    BuiltInName,
    /// The file does not contain a valid profile.
    NotAProfile,
}

impl From<io::Error> for ProfileError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl std::fmt::Display for ProfileError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Io(e) => e.fmt(f),
            Self::BuiltInName => f.write_str("Built-in profiles cannot be overwritten. Save under a new name."),
            Self::NotAProfile => f.write_str("The file does not contain a valid profile."),
        }
    }
}

impl std::error::Error for ProfileError {}

pub struct ProfileService {
    paths: AppPaths,
    store: JsonStore,
    profiles: Mutex<Option<Vec<LaunchProfile>>>,
}

impl ProfileService {
    pub fn new(paths: &AppPaths, store: &JsonStore) -> Self {
        Self { paths: paths.clone(), store: store.clone(), profiles: Mutex::default() }
    }

    fn cached(&self) -> io::Result<std::sync::MutexGuard<'_, Option<Vec<LaunchProfile>>>> {
        let mut cache = self.profiles.lock().unwrap_or_else(|e| e.into_inner());
        if cache.is_none() {
            let stored: Vec<LaunchProfile> = self.store.load(&self.paths.profiles_file)?.unwrap_or_default();
            let built_in = built_in_profiles();
            let own = stored
                .into_iter()
                .filter(|p| !p.is_built_in && built_in.iter().all(|b| b.name != p.name));
            *cache = Some(built_in.iter().cloned().chain(own).collect());
        }
        Ok(cache)
    }

    /// The built-ins first, then the player's own.
    pub fn profiles(&self) -> io::Result<Vec<LaunchProfile>> {
        Ok(self.cached()?.clone().unwrap_or_default())
    }

    /// The profile of that name in any case, else the first one.
    pub fn profile(&self, name: &str) -> io::Result<LaunchProfile> {
        let profiles = self.profiles()?;
        Ok(profiles.iter().find(|p| text::eq_ignore_case(&p.name, name)).unwrap_or(&profiles[0]).clone())
    }

    pub fn save_profile(&self, profile: LaunchProfile) -> Result<(), ProfileError> {
        if profile.is_built_in || is_built_in_name(&profile.name) {
            return Err(ProfileError::BuiltInName);
        }
        let name = profile.name.clone();
        let mut cache = self.cached()?;
        let profiles = cache.as_mut().expect("loaded");
        profiles.retain(|p| p.is_built_in || !text::eq_ignore_case(&p.name, &profile.name));
        profiles.push(profile);
        self.persist(profiles)?;
        info!(profile = %name, "profile saved");
        Ok(())
    }

    /// Built-ins are left alone without a word.
    pub fn delete_profile(&self, name: &str) -> io::Result<()> {
        let mut cache = self.cached()?;
        let profiles = cache.as_mut().expect("loaded");
        let before = profiles.len();
        profiles.retain(|p| p.is_built_in || !text::eq_ignore_case(&p.name, name));
        if profiles.len() != before {
            self.persist(profiles)?;
            info!(profile = %name, "profile deleted");
        }
        Ok(())
    }

    pub fn export_profile(&self, name: &str, target: &Path) -> io::Result<()> {
        let profile = LaunchProfile { is_built_in: false, ..self.profile(name)? };
        self.store.save(target, &profile)
    }

    /// An export of a built-in carries the built-in's name, which no saved profile may have: it
    /// comes in as "<name> (imported)".
    pub fn import_profile(&self, source: &Path) -> Result<LaunchProfile, ProfileError> {
        let profile: LaunchProfile = self.store.read_external(source)?.ok_or(ProfileError::NotAProfile)?;
        let mut imported = LaunchProfile { is_built_in: false, ..profile };
        if is_built_in_name(&imported.name) {
            imported.name.push_str(" (imported)");
        }
        self.save_profile(imported.clone())?;
        Ok(imported)
    }

    fn persist(&self, profiles: &[LaunchProfile]) -> io::Result<()> {
        let own: Vec<&LaunchProfile> = profiles.iter().filter(|p| !p.is_built_in).collect();
        self.store.save(&self.paths.profiles_file, &own)
    }
}

/// The 12-hex-digit content identity of a profile: SHA-256 of System.Text.Json's compact output of
/// the display and performance parts (enums as numbers, cleanup names sorted the .NET way). The
/// name is not part of it, so a rename keeps a profile's sessions.
pub fn profile_hash(profile: &LaunchProfile) -> String {
    sha256_hex12(&canonical_json(profile))
}

fn sha256_hex12(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().take(6).map(|b| format!("{b:02x}")).collect()
}

/// The bytes the hash is taken of.
pub fn canonical_json(profile: &LaunchProfile) -> Vec<u8> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Display {
        virtual_display: bool,
        width: i32,
        height: i32,
        refresh_rate: i32,
        make_primary: bool,
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Performance<'a> {
        power_plan: usize,
        priority: usize,
        disable_power_throttling: bool,
        cpu_affinity_mask: u64,
        cleanup: Vec<&'a str>,
    }
    #[derive(Serialize)]
    struct Canonical<'a> {
        display: Display,
        performance: Performance<'a>,
    }

    let d = &profile.display;
    let p = &profile.performance;
    // A stable sort, as LINQ's OrderBy: names equal ignoring case keep their order.
    let mut cleanup: Vec<&str> = p.cleanup_process_names.iter().map(String::as_str).collect();
    cleanup.sort_by(|a, b| text::cmp_ignore_case(a, b));
    json::to_compact(&Canonical {
        display: Display {
            virtual_display: d.virtual_display,
            width: d.width,
            height: d.height,
            refresh_rate: d.refresh_rate,
            make_primary: d.make_primary,
        },
        performance: Performance {
            // The C# enum values: declaration order, as here.
            power_plan: p.power_plan as usize,
            priority: p.priority as usize,
            disable_power_throttling: p.disable_power_throttling,
            cpu_affinity_mask: p.cpu_affinity_mask,
            cleanup,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::configuration::store::tests::TempDir;

    fn profile(name: &str) -> LaunchProfile {
        LaunchProfile {
            display: DisplayProfile { virtual_display: true, width: 1920, height: 1080, refresh_rate: 240, make_primary: false },
            performance: PerformanceProfile {
                power_plan: PowerPlanKind::HighPerformance,
                priority: ProcessPriorityLevel::High,
                cleanup_process_names: vec!["chrome".into(), "discord".into()],
                ..Default::default()
            },
            ..LaunchProfile::named(name)
        }
    }

    #[test]
    fn hash_is_12_lowercase_hex_and_ignores_the_name_and_the_cleanup_order() {
        let h = profile_hash(&profile("A"));
        assert_eq!(h.len(), 12);
        assert!(h.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')));
        assert_eq!(h, profile_hash(&profile("Renamed")));
        let mut reordered = profile("A");
        reordered.performance.cleanup_process_names.reverse();
        assert_eq!(h, profile_hash(&reordered));
        let mut edited = profile("A");
        edited.display.refresh_rate = 165;
        assert_ne!(h, profile_hash(&edited));
    }

    struct Fixture {
        dir: TempDir,
        paths: AppPaths,
        store: JsonStore,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = TempDir::new("profiles");
            let paths = AppPaths::new(&dir.0);
            paths.ensure_created().unwrap();
            Self { dir, paths, store: JsonStore::new() }
        }
        fn service(&self) -> ProfileService {
            ProfileService::new(&self.paths, &self.store)
        }
    }

    #[test]
    fn profiles_always_include_the_built_ins() {
        let f = Fixture::new();
        let profiles = f.service().profiles().unwrap();
        let names: Vec<&str> = profiles.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["Default", "Balanced", "Competitive"]);
        assert!(profiles.iter().all(|p| p.is_built_in));
    }

    #[test]
    fn a_saved_profile_persists_across_instances() {
        let f = Fixture::new();
        let custom = LaunchProfile {
            display: DisplayProfile { virtual_display: true, width: 2560, height: 1440, refresh_rate: 165, make_primary: false },
            performance: PerformanceProfile { power_plan: PowerPlanKind::HighPerformance, ..Default::default() },
            ..LaunchProfile::named("My 1440p")
        };
        f.service().save_profile(custom).unwrap();

        let found = f.service().profiles().unwrap().into_iter().find(|p| p.name == "My 1440p").unwrap();
        assert_eq!(found.display.refresh_rate, 165);
        assert!(!found.is_built_in);
    }

    #[test]
    fn built_in_names_are_refused_and_never_deleted() {
        let f = Fixture::new();
        let service = f.service();
        assert!(matches!(service.save_profile(LaunchProfile::named("default")), Err(ProfileError::BuiltInName)));

        service.save_profile(LaunchProfile::named("Deletable")).unwrap();
        service.delete_profile("Deletable").unwrap();
        service.delete_profile("Default").unwrap();
        let profiles = service.profiles().unwrap();
        assert!(!profiles.iter().any(|p| p.name == "Deletable"));
        assert!(profiles.iter().any(|p| p.name == "Default"));
    }

    #[test]
    fn an_exported_built_in_imports_under_a_new_name() {
        let f = Fixture::new();
        let service = f.service();
        let path = f.dir.0.join("balanced.json");
        service.export_profile("Balanced", &path).unwrap();

        let imported = service.import_profile(&path).unwrap();
        assert_eq!(imported.name, "Balanced (imported)");
        assert!(service.profiles().unwrap().iter().any(|p| p.name == "Balanced (imported)" && !p.is_built_in));
    }

    #[test]
    fn export_then_import_round_trips() {
        let f = Fixture::new();
        let service = f.service();
        service
            .save_profile(LaunchProfile {
                performance: PerformanceProfile { disable_power_throttling: true, ..Default::default() },
                ..LaunchProfile::named("Exported")
            })
            .unwrap();
        let path = f.dir.0.join("exported.json");
        service.export_profile("Exported", &path).unwrap();
        service.delete_profile("Exported").unwrap();

        let imported = service.import_profile(&path).unwrap();
        assert_eq!(imported.name, "Exported");
        assert!(imported.performance.disable_power_throttling);
    }
}
