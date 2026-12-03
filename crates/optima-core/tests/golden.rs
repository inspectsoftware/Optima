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

/// SessionStats as the golden writer put it (JsonStore's camelCase).
#[derive(Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Stats {
    average_fps: f64,
    one_percent_low_fps: f64,
    point_one_percent_low_fps: f64,
    average_frametime_ms: f64,
    p95_frametime_ms: f64,
    p99_frametime_ms: f64,
    sample_count: i32,
    has_data: bool,
}

impl Stats {
    fn of(s: &optima_core::models::SessionStats) -> Self {
        Self {
            average_fps: s.average_fps,
            one_percent_low_fps: s.one_percent_low_fps,
            point_one_percent_low_fps: s.point_one_percent_low_fps,
            average_frametime_ms: s.average_frametime_ms,
            p95_frametime_ms: s.p95_frametime_ms,
            p99_frametime_ms: s.p99_frametime_ms,
            sample_count: s.sample_count,
            has_data: s.has_data(),
        }
    }

    fn back(&self) -> optima_core::models::SessionStats {
        optima_core::models::SessionStats {
            average_fps: self.average_fps,
            one_percent_low_fps: self.one_percent_low_fps,
            point_one_percent_low_fps: self.point_one_percent_low_fps,
            average_frametime_ms: self.average_frametime_ms,
            p95_frametime_ms: self.p95_frametime_ms,
            p99_frametime_ms: self.p99_frametime_ms,
            sample_count: self.sample_count,
        }
    }
}

#[test]
fn frametime_statistics_match_0_8_8_exactly() {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Case {
        case: String,
        frametimes_ms: Vec<f64>,
        stats: Stats,
    }
    let cases: Vec<Case> = json::from_slice(&golden("frametime-stats.json")).unwrap().unwrap();
    assert!(cases.len() >= 7);
    for c in cases {
        assert_eq!(Stats::of(&optima_core::statistics::frametime_stats(&c.frametimes_ms)), c.stats, "{}", c.case);
    }
}

#[test]
fn benchmark_verdicts_match_0_8_8_exactly() {
    use optima_core::models::SessionRecord;
    use optima_core::statistics::{compare, compare_per_run};

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Session {
        profile_name: String,
        fps_samples: Vec<f64>,
        stats: Stats,
    }
    #[derive(Deserialize, Debug, PartialEq)]
    #[serde(rename_all = "camelCase")]
    struct Compare {
        profile_a: String,
        profile_b: String,
        stats_a: Stats,
        stats_b: Stats,
        average_fps_delta: f64,
        is_statistically_meaningful: bool,
        verdict: String,
    }
    #[derive(Deserialize, Debug, PartialEq)]
    #[serde(rename_all = "camelCase")]
    struct PerRun {
        profile_a: String,
        profile_b: String,
        runs_a: i32,
        runs_b: i32,
        mean_fps_a: f64,
        mean_fps_b: f64,
        average_fps_delta: f64,
        t_statistic: f64,
        degrees_of_freedom: f64,
        is_statistically_meaningful: bool,
        is_underpowered: bool,
        verdict: String,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Case {
        case: String,
        sessions_a: Vec<Session>,
        sessions_b: Vec<Session>,
        compare: Compare,
        per_run: PerRun,
    }
    let records = |s: &[Session]| -> Vec<SessionRecord> {
        s.iter()
            .map(|s| SessionRecord {
                fps_samples: s.fps_samples.clone(),
                stats: s.stats.back(),
                ..SessionRecord::new(&s.profile_name, "com.criticalforce.criticalops")
            })
            .collect()
    };
    let cases: Vec<Case> = json::from_slice(&golden("benchmark.json")).unwrap().unwrap();
    assert!(cases.len() >= 5);
    for c in cases {
        let (a, b) = (records(&c.sessions_a), records(&c.sessions_b));
        let (name_a, name_b) = (&c.compare.profile_a, &c.compare.profile_b);
        let got = compare(name_a, &a, name_b, &b);
        let got = Compare {
            profile_a: got.profile_a,
            profile_b: got.profile_b,
            stats_a: Stats::of(&got.stats_a),
            stats_b: Stats::of(&got.stats_b),
            average_fps_delta: got.average_fps_delta,
            is_statistically_meaningful: got.is_statistically_meaningful,
            verdict: got.verdict,
        };
        assert_eq!(got, c.compare, "{} (compare)", c.case);
        let p = compare_per_run(name_a, &a, name_b, &b);
        let got = PerRun {
            profile_a: p.profile_a,
            profile_b: p.profile_b,
            runs_a: p.runs_a,
            runs_b: p.runs_b,
            mean_fps_a: p.mean_fps_a,
            mean_fps_b: p.mean_fps_b,
            average_fps_delta: p.average_fps_delta,
            t_statistic: p.t_statistic,
            degrees_of_freedom: p.degrees_of_freedom,
            is_statistically_meaningful: p.is_statistically_meaningful,
            is_underpowered: p.is_underpowered,
            verdict: p.verdict,
        };
        assert_eq!(got, c.per_run, "{} (per run)", c.case);
    }
}

#[test]
fn update_signatures_verify_as_0_8_8_verifies_them() {
    use optima_core::updates::{PUBLIC_KEY, Version, payload, verify};

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Golden {
        public_key: String,
        version: String,
        setup_sha256_hex: String,
        payload: String,
        signature: String,
        release_public_key: String,
    }
    let g: Golden = json::from_slice(&golden("update-signature.json")).unwrap().unwrap();
    let hash: Vec<u8> = (0..g.setup_sha256_hex.len()).step_by(2).map(|i| u8::from_str_radix(&g.setup_sha256_hex[i..i + 2], 16).unwrap()).collect();
    let version = Version::parse(&g.version).unwrap();

    assert_eq!(String::from_utf8(payload(&hash, version)).unwrap(), g.payload);
    assert!(verify(&hash, version, &g.signature, &g.public_key));
    assert!(verify(&hash, version, &format!("  {}\n", g.signature), &g.public_key), "a signature file's whitespace is trimmed");
    assert!(!verify(&hash, Version::new(0, 9, 1), &g.signature, &g.public_key), "another version");
    let mut other = hash.clone();
    other[0] ^= 1;
    assert!(!verify(&other, version, &g.signature, &g.public_key), "another setup");
    assert!(!verify(&hash, version, &g.signature, PUBLIC_KEY), "another key");
    assert!(!verify(&hash, version, "not base64!", &g.public_key));
    assert_eq!(PUBLIC_KEY, g.release_public_key);
}

/// The 0.8.8 data folder kept from stage 0 (gitignored; skipped where it is absent).
#[test]
fn the_0_8_8_data_folder_config_loads_and_saves_unchanged() {
    let path: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../artifacts/baseline-088/data/config.json");
    let Ok(bytes) = std::fs::read(&path) else { return };
    let read: AppSettings = json::from_slice(&bytes).unwrap().unwrap();
    same(&json::to_indented(&read), &bytes, "baseline-088 config.json");
}

#[test]
fn the_sessions_pdf_is_written_as_0_8_8_writes_it() {
    use optima_core::exports::simple_pdf;

    // Latin-1, a middle dot, escapes, a best-fit character (the em dash) and one outside the BMP.
    let digest = [
        "Optima weekly digest",
        "3 sessions \u{b7} 2W-1L",
        "win rate 60% (ranked only) back\\slash",
        "em \u{2014} dash and \u{1F3AF} target, caf\u{e9}",
        "",
    ];
    same(&simple_pdf(&digest, "Optima sessions (week)"), &golden("simple-pdf-digest.pdf"), "simple-pdf-digest.pdf");
    let rows: Vec<String> = (0..120).map(|i| format!("session row {i}")).collect();
    same(&simple_pdf(&rows, "Optima sessions"), &golden("simple-pdf-pages.pdf"), "simple-pdf-pages.pdf");
    same(&simple_pdf::<&str>(&[], "Optima sessions"), &golden("simple-pdf-empty.pdf"), "simple-pdf-empty.pdf");
}
/// The Boost recovery journals, as 0.8.8's JsonStore wrote them (written by 0.8.8's own types): a
/// 0.8.8 crash is read and put back by 1.0.0, and what 1.0.0 writes 0.8.8 reads back the same.
#[test]
fn the_boost_journals_round_trip_as_0_8_8_writes_them() {
    use optima_core::abstractions::{CoreParkingSnapshot, PowerFloorSnapshot};
    use optima_core::launch::{GpuPreferenceLedger, GpuPriorityLedger, PlacementLedger};
    use optima_core::models::{ProcessPriorityLevel, ProcessStateSnapshot};

    fn round_trip<T: serde::de::DeserializeOwned + serde::Serialize>(name: &str) -> T {
        let bytes = golden(name);
        let read: T = json::from_slice(&bytes).unwrap().unwrap();
        same(&json::to_indented(&read), &bytes, name);
        read
    }

    let parking: CoreParkingSnapshot = round_trip("boost-coreparking.json");
    assert_eq!((parking.scheme.to_string().as_str(), parking.ac_min_cores_percent, parking.dc_min_cores_percent), ("8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c", 10, 5));

    let floor: PowerFloorSnapshot = round_trip("boost-power-floor.json");
    assert_eq!((floor.ac_min_processor_percent, floor.ac_usb_suspend, floor.dc_usb_suspend), (Some(5), Some(2), None));

    let gpu: GpuPreferenceLedger = round_trip("boost-gpu.json");
    assert_eq!((gpu.executable_path.as_str(), gpu.previous.as_deref()), (r"C:\Program Files\Google\Play Games\current\emulator\crosvm.exe", Some("1")));

    let placement: PlacementLedger = round_trip("boost-placement.json");
    let (first, second) = (&placement.processes[0], &placement.processes[1]);
    assert_eq!((first.process_id, first.previous.as_deref(), first.placed.as_deref()), (4242, Some(&[1, 2][..]), Some(&[4, 5, 6][..])));
    assert_eq!(first.started_at.as_ref().and_then(|s| s.unix_ticks()), Some(1_794_574_542 * 10_000_000 + 668_597));
    assert_eq!(first.threads.as_ref().unwrap()[0].created_at, 133_000_000_000_000_000);
    assert_eq!((second.process_id, &second.started_at, &second.threads), (5000, &None, &None));

    let raised: GpuPriorityLedger = round_trip("boost-gpu-priority.json");
    assert_eq!(raised.processes.iter().map(|p| (p.process_id, p.previous)).collect::<Vec<_>>(), [(4242, 2), (4243, 0)]);

    let demoted: Vec<ProcessStateSnapshot> = round_trip("boost-demoted.json");
    assert_eq!((demoted[0].original_priority, demoted[0].original_affinity_mask, demoted[0].power_throttling_was_enabled), (ProcessPriorityLevel::AboveNormal, 255, true));
    assert_eq!((demoted[1].process_name.as_str(), demoted[1].start_time.is_none()), ("msedge", true));
}
