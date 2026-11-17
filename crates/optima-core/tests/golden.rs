//! Byte-for-byte against what 0.8.8 wrote (tests/golden, written by 0.8.8's own Optima.Core).

use std::path::{Path, PathBuf};

use optima_core::configuration::profiles::canonical_json;
use optima_core::configuration::{built_in_profiles, profile_hash};
use optima_core::json;
use optima_core::models::{AppSettings, LaunchProfile};
use serde::Deserialize;

fn golden(name: &str) -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden").join(name)).unwrap()
}

fn same(written: &[u8], expected: &[u8], what: &str) {
    if written != expected {
        let (w, e) = (String::from_utf8_lossy(written), String::from_utf8_lossy(expected));
        let at = w.chars().zip(e.chars()).position(|(a, b)| a != b).unwrap_or(w.len().min(e.len()));
        panic!("{what} differs at char {at}:\nwritten:  {:?}\nexpected: {:?}", w.chars().skip(at.saturating_sub(40)).take(80).collect::<String>(), e.chars().skip(at.saturating_sub(40)).take(80).collect::<String>());
    }
}

#[test]
fn default_config_is_written_as_0_8_8_writes_it() {
    same(&json::to_indented(&AppSettings::default()), &golden("default-config.json"), "default-config.json");
}

#[test]
fn built_in_profiles_are_written_as_0_8_8_writes_them() {
    same(&json::to_indented(&built_in_profiles()), &golden("builtin-profiles.json"), "builtin-profiles.json");
}

#[test]
fn profile_hashes_match_0_8_8() {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Case {
        case: String,
        profile: LaunchProfile,
        canonical_json: String,
        hash: String,
    }
    let cases: Vec<Case> = json::from_slice(&golden("profile-hash.json")).unwrap().unwrap();
    assert!(cases.len() >= 7);
    for c in cases {
        assert_eq!(String::from_utf8(canonical_json(&c.profile)).unwrap(), c.canonical_json, "{}", c.case);
        assert_eq!(profile_hash(&c.profile), c.hash, "{}", c.case);
    }
}

#[test]
fn a_populated_config_and_profiles_load_and_save_unchanged() {
    let config = golden("populated-config.json");
    let read: AppSettings = json::from_slice(&config).unwrap().unwrap();
    assert!(read.older_release_closed_with_boost_on && !read.boost_enabled);
    assert_eq!(read.display_overrides.keys().next().map(String::as_str), Some(r"\\?\DISPLAY#Default_Monitor#zz"));
    same(&json::to_indented(&read), &config, "populated-config.json");

    let profiles = golden("populated-profiles.json");
    let read: Vec<LaunchProfile> = json::from_slice(&profiles).unwrap().unwrap();
    same(&json::to_indented(&read), &profiles, "populated-profiles.json");
}

/// The 0.8.8 data folder kept from stage 0 (gitignored; skipped where it is absent).
#[test]
fn the_0_8_8_data_folder_config_loads_and_saves_unchanged() {
    let path: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../artifacts/baseline-088/data/config.json");
    let Ok(bytes) = std::fs::read(&path) else { return };
    let read: AppSettings = json::from_slice(&bytes).unwrap().unwrap();
    same(&json::to_indented(&read), &bytes, "baseline-088 config.json");
}
