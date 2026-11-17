//! Session history in SQLite (SqliteSessionStore.cs): sessions.db in the data folder, read and
//! written exactly as 0.8.8 does it (tests/golden/sessions-088.db, written by 0.8.8's own store).
//! Tables `sessions` and `matches` at `PRAGMA user_version = 4`, write-ahead log, dates as .NET's
//! "O" text, and the JSON columns as System.Text.Json's default options write them (PascalCase,
//! compact, computed properties included).

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};
use serde::{Deserialize, Serialize};

use crate::abstractions::{SessionEndBoundary, SessionStore};
use crate::configuration::AppPaths;
use crate::error::{Error, Result};
use crate::json::{self, Stamp};
use crate::models::{LaunchKind, MatchRecord, NetworkQualityStats, SessionRecord, SessionStats};
use crate::stats::{CopsModeStats, CopsProfileDelta, CopsSeasonStats};

const SCHEMA_VERSION: i32 = 4;

/// Every column of a session row, spelled out so a query never pulls a series it does not need.
const SESSION_COLUMNS: &str = "id, profile_name, game_package_id, started_at, duration_seconds, sample_count, average_fps, \
    one_percent_low_fps, point_one_percent_low_fps, average_frametime_ms, p95_frametime_ms, \
    p99_frametime_ms, tweak_ids, profile_hash, launch_kind, avg_ping_ms, jitter_ms, packet_loss_pct, \
    stats_delta, game_version, stats_baseline, boost";

const MATCH_COLUMNS: &str = "id, session_id, started_at, mode, result, kills, deaths, assists, map, source, note";

// The schema text as 0.8.8 sent it (CRLF, from its C# source), so sqlite_master reads the same.
// The base table is created at its original (v0) shape and brought up by the same migrations an
// existing database runs, so there is one code path and the migrations are always exercised.
const CREATE_V0: &str = "CREATE TABLE IF NOT EXISTS sessions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    profile_name TEXT NOT NULL,
    game_package_id TEXT NOT NULL,
    started_at TEXT NOT NULL,
    duration_seconds REAL NOT NULL,
    sample_count INTEGER NOT NULL,
    average_fps REAL NOT NULL,
    one_percent_low_fps REAL NOT NULL,
    point_one_percent_low_fps REAL NOT NULL,
    average_frametime_ms REAL NOT NULL,
    p95_frametime_ms REAL NOT NULL,
    p99_frametime_ms REAL NOT NULL,
    fps_samples TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_sessions_profile ON sessions(profile_name);";

const MIGRATE_V1: &str = "ALTER TABLE sessions ADD COLUMN tweak_ids TEXT NOT NULL DEFAULT '';
ALTER TABLE sessions ADD COLUMN profile_hash TEXT NOT NULL DEFAULT '';
ALTER TABLE sessions ADD COLUMN launch_kind TEXT NOT NULL DEFAULT 'play';
ALTER TABLE sessions ADD COLUMN avg_ping_ms REAL NULL;
ALTER TABLE sessions ADD COLUMN jitter_ms REAL NULL;
ALTER TABLE sessions ADD COLUMN packet_loss_pct REAL NULL;
PRAGMA user_version = 1;";

const MIGRATE_V2: &str = "ALTER TABLE sessions ADD COLUMN stats_delta TEXT NULL;
ALTER TABLE sessions ADD COLUMN game_version TEXT NULL;
CREATE TABLE IF NOT EXISTS matches (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id INTEGER NULL,
    started_at TEXT NOT NULL,
    mode TEXT NOT NULL,
    result TEXT NOT NULL,
    kills INTEGER NULL,
    deaths INTEGER NULL,
    assists INTEGER NULL,
    map TEXT NULL,
    source TEXT NOT NULL DEFAULT 'manual',
    note TEXT NULL
);
CREATE INDEX IF NOT EXISTS idx_matches_session ON matches(session_id);
PRAGMA user_version = 2;";

const MIGRATE_V3: &str = "ALTER TABLE sessions ADD COLUMN stats_baseline TEXT NULL;
PRAGMA user_version = 3;";

// Null on every older row: what Boost did in those sessions is unknown, and the comparison leaves
// them out rather than reading them as Boost off.
const MIGRATE_V4: &str = "ALTER TABLE sessions ADD COLUMN boost TEXT NULL;
PRAGMA user_version = 4;";

pub struct SqliteSessionStore {
    path: PathBuf,
    // One gate for "create the schema once": two callers racing would run a migration twice,
    // and the losing ALTER TABLE fails.
    initialized: Mutex<bool>,
}

fn db(e: rusqlite::Error) -> Error {
    Error::other(format!("sessions.db: {e}"))
}

fn crlf(sql: &str) -> String {
    sql.replace('\n', "\r\n")
}

/// Write-ahead logging plus relaxed syncing: written once per session and read from the UI, so
/// readers never block behind a writer; and a writer waits for another rather than failing.
fn apply_journal_pragmas(c: &Connection) -> rusqlite::Result<()> {
    c.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
    c.execute_batch("PRAGMA synchronous = NORMAL;")?;
    c.busy_timeout(Duration::from_millis(5000))
}

impl SqliteSessionStore {
    pub fn new(paths: &AppPaths) -> Self {
        Self { path: paths.sessions_database.clone(), initialized: Mutex::new(false) }
    }

    fn open(&self) -> rusqlite::Result<Connection> {
        let c = Connection::open(&self.path)?;
        apply_journal_pragmas(&c)?;
        Ok(c)
    }

    /// Every read and write: the schema first, then a connection of its own.
    fn with<T>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T> {
        self.initialize()?;
        let c = self.open().map_err(db)?;
        f(&c).map_err(db)
    }

    fn initialize_core(&self) -> rusqlite::Result<()> {
        // Opened without the journal pragmas: a database opened before is already in WAL mode and
        // recent commits may live only in the -wal file; fold them in before anything copies it.
        let mut c = Connection::open(&self.path)?;
        c.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        c.execute_batch(&crlf(CREATE_V0))?;
        self.migrate(&mut c)?;
        // After the migrations, so the pre-migration backup is a plain single-file copy.
        apply_journal_pragmas(&c)?;
        tracing::debug!("Session store initialized (schema v{SCHEMA_VERSION})");
        Ok(())
    }

    fn migrate(&self, c: &mut Connection) -> rusqlite::Result<()> {
        let version: i32 = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version >= SCHEMA_VERSION {
            return Ok(());
        }
        self.backup();
        for (to, sql) in [(1, MIGRATE_V1), (2, MIGRATE_V2), (3, MIGRATE_V3), (4, MIGRATE_V4)] {
            if version < to {
                tracing::info!("Migrating session store schema v{} -> v{to}", version.max(to - 1));
                let tx = c.transaction()?;
                tx.execute_batch(&crlf(sql))?;
                tx.commit()?;
            }
        }
        Ok(())
    }

    fn backup(&self) {
        let mut bak = self.path.clone().into_os_string();
        bak.push(".bak");
        if self.path.exists()
            && let Err(e) = std::fs::copy(&self.path, &bak)
        {
            tracing::warn!("Could not back up the session database before migration: {e}");
        }
    }

    fn query(&self, sql: &str, params: impl rusqlite::Params, with_samples: bool) -> Result<Vec<SessionRecord>> {
        self.with(|c| {
            let mut statement = c.prepare(sql)?;
            let rows = statement.query_map(params, |r| read_session(r, with_samples))?;
            rows.collect()
        })
    }
}

/// `DateTimeOffset.ToString("O")`: seven fraction digits and the offset, as every row holds it.
/// The text matters beyond reading: `attach_stats` compares these as text. No date (or one that
/// is not a date) is .NET's default, as a record without one wrote.
pub fn round_trip_text(stamp: Option<&Stamp>) -> String {
    let Some(text) = stamp.filter(|s| s.unix_ticks().is_some()).map(|s| s.0.trim()) else {
        return "0001-01-01T00:00:00.0000000+00:00".into();
    };
    let (date_time, rest) = text.split_at(19);
    let (fraction, offset) = match rest.strip_prefix('.') {
        Some(r) => r.split_at(r.bytes().take_while(u8::is_ascii_digit).count()),
        None => ("", rest),
    };
    let offset = if offset.is_empty() || offset == "Z" { "+00:00" } else { offset };
    format!("{}T{}.{:0<7}{offset}", &date_time[..10], &date_time[11..], &fraction[..fraction.len().min(7)])
}

/// `Enum.TryParse(ignoreCase: true)`, by name or number; anything else is Play.
fn parse_launch_kind(text: &str) -> LaunchKind {
    LaunchKind::from_name(text)
        .or_else(|| text.trim().parse::<usize>().ok().and_then(|i| LaunchKind::ALL.get(i).copied()))
        .unwrap_or(LaunchKind::Play)
}

fn read_session(r: &Row, with_samples: bool) -> rusqlite::Result<SessionRecord> {
    let fps_samples = if with_samples {
        let text: String = r.get("fps_samples")?;
        if text.is_empty() { Vec::new() } else { text.split(',').map(|s| s.trim().parse().unwrap_or(0.0)).collect() }
    } else {
        Vec::new()
    };
    let tweak_ids: String = r.get("tweak_ids")?;
    let network = match r.get::<_, Option<f64>>("avg_ping_ms")? {
        Some(ping) => Some(NetworkQualityStats {
            average_ping_ms: ping,
            jitter_ms: r.get("jitter_ms")?,
            packet_loss_pct: r.get("packet_loss_pct")?,
            sample_count: 1,
        }),
        None => None,
    };
    Ok(SessionRecord {
        id: r.get("id")?,
        profile_name: r.get("profile_name")?,
        game_package_id: r.get("game_package_id")?,
        started_at: Some(Stamp(r.get("started_at")?)),
        duration: Duration::try_from_secs_f64(r.get("duration_seconds")?).unwrap_or_default(),
        stats: SessionStats {
            sample_count: r.get("sample_count")?,
            average_fps: r.get("average_fps")?,
            one_percent_low_fps: r.get("one_percent_low_fps")?,
            point_one_percent_low_fps: r.get("point_one_percent_low_fps")?,
            average_frametime_ms: r.get("average_frametime_ms")?,
            p95_frametime_ms: r.get("p95_frametime_ms")?,
            p99_frametime_ms: r.get("p99_frametime_ms")?,
        },
        fps_samples,
        tweak_ids: tweak_ids.split(',').map(str::trim).filter(|t| !t.is_empty()).map(String::from).collect(),
        profile_hash: r.get("profile_hash")?,
        launch_kind: parse_launch_kind(&r.get::<_, String>("launch_kind")?),
        network,
        game_version: r.get("game_version")?,
        stats_delta: from_json::<DeltaJson>(r.get("stats_delta")?).map(Into::into),
        stats_baseline: from_json::<BaselineJson>(r.get("stats_baseline")?).map(Into::into),
        boost: from_json(r.get("boost")?),
    })
}

/// A JSON column; text that does not read as the type is no value, as 0.8.8 treats it.
fn from_json<T: serde::de::DeserializeOwned>(text: Option<String>) -> Option<T> {
    serde_json::from_str(&text?).ok()
}

fn to_json<T: Serialize>(value: &T) -> String {
    // to_compact escapes every non-ASCII character, so the bytes are ASCII.
    String::from_utf8_lossy(&json::to_compact(value)).into_owned()
}

/// "F1" in the invariant culture, comma-separated.
fn fps_text(samples: &[f64]) -> String {
    samples.iter().map(|v| format!("{v:.1}")).collect::<Vec<_>>().join(",")
}

impl SessionStore for SqliteSessionStore {
    fn initialize(&self) -> Result<()> {
        let mut initialized = self.initialized.lock().unwrap_or_else(|e| e.into_inner());
        if !*initialized {
            self.initialize_core().map_err(db)?;
            *initialized = true;
        }
        Ok(())
    }

    fn save_session(&self, record: &SessionRecord) -> Result<i64> {
        let id = self.with(|c| {
            c.execute(
                "INSERT INTO sessions (profile_name, game_package_id, started_at, duration_seconds,
                    sample_count, average_fps, one_percent_low_fps, point_one_percent_low_fps,
                    average_frametime_ms, p95_frametime_ms, p99_frametime_ms, fps_samples,
                    tweak_ids, profile_hash, launch_kind, avg_ping_ms, jitter_ms, packet_loss_pct,
                    stats_delta, game_version, stats_baseline, boost)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22)",
                params![
                    record.profile_name,
                    record.game_package_id,
                    round_trip_text(record.started_at.as_ref()),
                    // One rounding (TimeSpan.TotalSeconds is ticks / 1e7, also one).
                    record.duration.as_nanos() as f64 / 1e9,
                    record.stats.sample_count,
                    record.stats.average_fps,
                    record.stats.one_percent_low_fps,
                    record.stats.point_one_percent_low_fps,
                    record.stats.average_frametime_ms,
                    record.stats.p95_frametime_ms,
                    record.stats.p99_frametime_ms,
                    fps_text(&record.fps_samples),
                    record.tweak_ids.join(","),
                    record.profile_hash,
                    record.launch_kind.name().to_lowercase(),
                    record.network.map(|n| n.average_ping_ms),
                    record.network.map(|n| n.jitter_ms),
                    record.network.map(|n| n.packet_loss_pct),
                    record.stats_delta.as_ref().map(|d| to_json(&DeltaJson::from(d))),
                    record.game_version,
                    record.stats_baseline.as_ref().map(|b| to_json(&BaselineJson::from(b))),
                    record.boost.as_ref().map(to_json),
                ],
            )?;
            Ok(c.last_insert_rowid())
        })?;
        tracing::info!("Session #{id} saved ({}, {:?})", record.profile_name, record.duration);
        Ok(id)
    }

    fn sessions(&self, limit: usize) -> Result<Vec<SessionRecord>> {
        let sql = format!("SELECT {SESSION_COLUMNS}, fps_samples FROM sessions ORDER BY id DESC LIMIT ?1");
        self.query(&sql, [i64::try_from(limit).unwrap_or(i64::MAX)], true)
    }

    /// The list without the per-second fps series: the history list shows numbers, not graphs.
    fn session_summaries(&self, limit: usize) -> Result<Vec<SessionRecord>> {
        let sql = format!("SELECT {SESSION_COLUMNS} FROM sessions ORDER BY id DESC LIMIT ?1");
        self.query(&sql, [i64::try_from(limit).unwrap_or(i64::MAX)], false)
    }

    fn sessions_by_profile(&self, profile_name: &str) -> Result<Vec<SessionRecord>> {
        let sql = format!("SELECT {SESSION_COLUMNS}, fps_samples FROM sessions WHERE profile_name = ?1 ORDER BY id DESC");
        self.query(&sql, [profile_name], true)
    }

    fn sessions_by_ids(&self, ids: &[i64]) -> Result<Vec<SessionRecord>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = (1..=ids.len()).map(|i| format!("?{i}")).collect::<Vec<_>>().join(",");
        let sql = format!("SELECT {SESSION_COLUMNS}, fps_samples FROM sessions WHERE id IN ({placeholders}) ORDER BY id");
        self.query(&sql, params_from_iter(ids), true)
    }

    fn attach_stats(&self, delta: Option<&CopsProfileDelta>, baseline: Option<&CopsSeasonStats>, window_start: &Stamp) -> Result<Option<i64>> {
        let id = self.with(|c| {
            let found: Option<i64> = c
                .query_row(
                    "SELECT id FROM sessions WHERE started_at >= ?1 ORDER BY id DESC LIMIT 1",
                    [round_trip_text(Some(window_start))],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(id) = found else { return Ok(None) };
            // COALESCE both ways: an empty delta (the API had not published the match yet) never
            // erases one the row has, and a baseline never replaces one already on file, which
            // keeps the window's fallback row (the previous session) refreshable itself.
            c.execute(
                "UPDATE sessions SET stats_delta = COALESCE(?1, stats_delta), stats_baseline = COALESCE(stats_baseline, ?2) WHERE id = ?3",
                params![
                    delta.map(|d| to_json(&DeltaJson::from(d))),
                    baseline.map(|b| to_json(&BaselineJson::from(b))),
                    id
                ],
            )?;
            Ok(Some(id))
        })?;
        if let Some(id) = id {
            let season = baseline.map(|b| b.season).or(delta.map(|d| d.season)).unwrap_or(0);
            tracing::info!(
                "Stats attached to session #{id} (season {season}, delta: {})",
                if delta.is_some() { "recorded" } else { "none yet" }
            );
        }
        Ok(id)
    }

    fn update_stats_delta(&self, session_id: i64, delta: &CopsProfileDelta) -> Result<bool> {
        let updated = self.with(|c| {
            c.execute("UPDATE sessions SET stats_delta = ?1 WHERE id = ?2", params![to_json(&DeltaJson::from(delta)), session_id])
        })?;
        tracing::info!("Stats delta for session #{session_id} refreshed from the API (rows: {updated})");
        Ok(updated > 0)
    }

    fn session_end_boundary(&self, session_id: i64) -> Result<SessionEndBoundary> {
        // Ids are AUTOINCREMENT, so the next id is the next run in time.
        let next: Option<Option<String>> = self.with(|c| {
            c.query_row("SELECT stats_baseline FROM sessions WHERE id > ?1 ORDER BY id ASC LIMIT 1", [session_id], |r| r.get(0))
                .optional()
        })?;
        Ok(SessionEndBoundary {
            has_next_session: next.is_some(),
            baseline: next.flatten().and_then(|t| from_json::<BaselineJson>(Some(t))).map(Into::into),
        })
    }

    fn save_match(&self, record: &MatchRecord) -> Result<i64> {
        let started = round_trip_text(record.started_at.as_ref());
        self.with(|c| {
            c.execute(
                "INSERT INTO matches (session_id, started_at, mode, result, kills, deaths, assists, map, source, note)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                match_params(record, &started),
            )?;
            Ok(c.last_insert_rowid())
        })
    }

    fn update_match(&self, record: &MatchRecord) -> Result<()> {
        let started = round_trip_text(record.started_at.as_ref());
        self.with(|c| {
            let mut values = match_params(record, &started).to_vec();
            values.push(&record.id);
            c.execute(
                "UPDATE matches SET session_id = ?1, started_at = ?2, mode = ?3, result = ?4,
                    kills = ?5, deaths = ?6, assists = ?7, map = ?8, source = ?9, note = ?10
                WHERE id = ?11",
                values.as_slice(),
            )?;
            Ok(())
        })
    }

    fn delete_match(&self, match_id: i64) -> Result<()> {
        self.with(|c| c.execute("DELETE FROM matches WHERE id = ?1", [match_id]).map(|_| ()))
    }

    fn matches(&self, limit: usize) -> Result<Vec<MatchRecord>> {
        self.with(|c| {
            let mut statement = c.prepare(&format!("SELECT {MATCH_COLUMNS} FROM matches ORDER BY started_at DESC, id DESC LIMIT ?1"))?;
            let rows = statement.query_map([i64::try_from(limit).unwrap_or(i64::MAX)], |r| {
                Ok(MatchRecord {
                    id: r.get("id")?,
                    session_id: r.get("session_id")?,
                    started_at: Some(Stamp(r.get("started_at")?)),
                    mode: r.get("mode")?,
                    result: r.get("result")?,
                    kills: r.get("kills")?,
                    deaths: r.get("deaths")?,
                    assists: r.get("assists")?,
                    map: r.get("map")?,
                    source: r.get("source")?,
                    note: r.get("note")?,
                })
            })?;
            rows.collect()
        })
    }
}

fn match_params<'a>(m: &'a MatchRecord, started: &'a dyn rusqlite::ToSql) -> [&'a dyn rusqlite::ToSql; 10] {
    [&m.session_id, started, &m.mode, &m.result, &m.kills, &m.deaths, &m.assists, &m.map, &m.source, &m.note]
}

// The JSON columns as System.Text.Json writes the C# records: positional properties, then the
// computed ones (MatchesCounted, IsZero), which are ignored on reading. Reading is case-sensitive
// and a missing property is zero, as STJ's defaults do it.

#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct ModeJson {
    kills: i64,
    deaths: i64,
    assists: i64,
    wins: i64,
    losses: i64,
    #[serde(skip_deserializing)]
    matches_counted: i64,
    #[serde(skip_deserializing)]
    is_zero: bool,
}

impl From<&CopsModeStats> for ModeJson {
    fn from(m: &CopsModeStats) -> Self {
        Self {
            kills: m.kills,
            deaths: m.deaths,
            assists: m.assists,
            wins: m.wins,
            losses: m.losses,
            matches_counted: m.matches_counted(),
            is_zero: m.is_zero(),
        }
    }
}

impl From<ModeJson> for CopsModeStats {
    fn from(m: ModeJson) -> Self {
        Self { kills: m.kills, deaths: m.deaths, assists: m.assists, wins: m.wins, losses: m.losses }
    }
}

/// The `stats_delta` column.
#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct DeltaJson {
    season: i32,
    ranked: ModeJson,
    casual: ModeJson,
    custom: ModeJson,
    #[serde(skip_deserializing)]
    is_zero: bool,
}

impl From<&CopsProfileDelta> for DeltaJson {
    fn from(d: &CopsProfileDelta) -> Self {
        Self { season: d.season, ranked: (&d.ranked).into(), casual: (&d.casual).into(), custom: (&d.custom).into(), is_zero: d.is_zero() }
    }
}

impl From<DeltaJson> for CopsProfileDelta {
    fn from(d: DeltaJson) -> Self {
        Self { season: d.season, ranked: d.ranked.into(), casual: d.casual.into(), custom: d.custom.into() }
    }
}

/// The `stats_baseline` column.
#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct BaselineJson {
    season: i32,
    ranked: ModeJson,
    casual: ModeJson,
    custom: ModeJson,
    user_id: i64,
}

impl From<&CopsSeasonStats> for BaselineJson {
    fn from(s: &CopsSeasonStats) -> Self {
        Self { season: s.season, ranked: (&s.ranked).into(), casual: (&s.casual).into(), custom: (&s.custom).into(), user_id: s.user_id }
    }
}

impl From<BaselineJson> for CopsSeasonStats {
    fn from(s: BaselineJson) -> Self {
        Self { season: s.season, ranked: s.ranked.into(), casual: s.casual.into(), custom: s.custom.into(), user_id: s.user_id }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::boost::BoostSessionRecord;
    use crate::configuration::store::tests::TempDir;
    use std::path::Path;

    const MINUTE: i64 = 60 * 10_000_000;

    struct Fixture {
        _dir: TempDir,
        paths: AppPaths,
        store: SqliteSessionStore,
    }

    fn fixture() -> Fixture {
        let dir = TempDir::new("store");
        let paths = AppPaths::new(&dir.0);
        let store = SqliteSessionStore::new(&paths);
        Fixture { _dir: dir, paths, store }
    }

    fn raw(f: &Fixture) -> Connection {
        Connection::open(&f.paths.sessions_database).unwrap()
    }

    fn minutes_from_now(minutes: i64) -> Stamp {
        Stamp::from_unix_ticks(json::unix_ticks_now() + minutes * MINUTE)
    }

    fn make_record(profile: &str) -> SessionRecord {
        SessionRecord {
            started_at: Some(Stamp::now()),
            duration: Duration::from_secs(5 * 60),
            ..SessionRecord::new(profile, "com.example")
        }
    }

    fn mode(k: i64, d: i64, a: i64, w: i64, l: i64) -> CopsModeStats {
        CopsModeStats { kills: k, deaths: d, assists: a, wins: w, losses: l }
    }

    fn delta(ranked: CopsModeStats) -> CopsProfileDelta {
        CopsProfileDelta { season: 12, ranked, casual: CopsModeStats::ZERO, custom: CopsModeStats::ZERO }
    }

    fn snapshot(kills: i64) -> CopsSeasonStats {
        CopsSeasonStats { season: 12, ranked: mode(kills, 0, 0, 0, 0), ..Default::default() }
    }

    /// The exact pre-migration shape, with one legacy row.
    fn create_v0_database(f: &Fixture) {
        raw(f)
            .execute_batch(
                "CREATE TABLE sessions (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    profile_name TEXT NOT NULL,
                    game_package_id TEXT NOT NULL,
                    started_at TEXT NOT NULL,
                    duration_seconds REAL NOT NULL,
                    sample_count INTEGER NOT NULL,
                    average_fps REAL NOT NULL,
                    one_percent_low_fps REAL NOT NULL,
                    point_one_percent_low_fps REAL NOT NULL,
                    average_frametime_ms REAL NOT NULL,
                    p95_frametime_ms REAL NOT NULL,
                    p99_frametime_ms REAL NOT NULL,
                    fps_samples TEXT NOT NULL DEFAULT ''
                );
                INSERT INTO sessions (profile_name, game_package_id, started_at, duration_seconds,
                    sample_count, average_fps, one_percent_low_fps, point_one_percent_low_fps,
                    average_frametime_ms, p95_frametime_ms, p99_frametime_ms, fps_samples)
                VALUES ('Legacy', 'com.example', '2026-01-01T00:00:00.0000000+00:00', 600,
                    1000, 200, 150, 120, 5, 8, 10, '200.0,201.0');",
            )
            .unwrap();
    }

    fn user_version(path: &Path) -> i32 {
        Connection::open(path).unwrap().query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap()
    }

    // SqliteSessionStoreMigrationTests
    #[test]
    fn migrates_v0_database_and_keeps_old_rows() {
        let f = fixture();
        create_v0_database(&f);
        f.store.initialize().unwrap();

        let sessions = f.store.sessions(50).unwrap();
        assert_eq!(sessions.len(), 1);
        let legacy = &sessions[0];
        assert_eq!(legacy.profile_name, "Legacy");
        assert_eq!(legacy.stats.average_fps, 200.0);
        assert_eq!(legacy.fps_samples.len(), 2);
        assert!(legacy.tweak_ids.is_empty());
        assert_eq!(legacy.profile_hash, "");
        assert_eq!(legacy.launch_kind, LaunchKind::Play);
        assert_eq!(legacy.network, None);

        let mut bak = f.paths.sessions_database.clone().into_os_string();
        bak.push(".bak");
        assert!(Path::new(&bak).exists());
    }

    #[test]
    fn fresh_database_reaches_current_schema() {
        let f = fixture();
        f.store.initialize().unwrap();
        assert_eq!(user_version(&f.paths.sessions_database), 4);
        let name: String =
            raw(&f).query_row("SELECT name FROM sqlite_master WHERE type='table' AND name='matches'", [], |r| r.get(0)).unwrap();
        assert_eq!(name, "matches");
    }

    #[test]
    fn v1_database_gains_v2_columns_and_keeps_rows() {
        // A database left by v0.2.x: base table + v1 columns, user_version 1.
        let f = fixture();
        create_v0_database(&f);
        raw(&f).execute_batch(MIGRATE_V1).unwrap();
        f.store.initialize().unwrap();

        let sessions = f.store.sessions(50).unwrap();
        assert_eq!(sessions.len(), 1);
        let legacy = &sessions[0];
        assert_eq!(legacy.profile_name, "Legacy");
        assert_eq!((&legacy.stats_delta, &legacy.game_version, &legacy.stats_baseline), (&None, &None, &None));
        assert!(f.store.matches(100).unwrap().is_empty());
    }

    #[test]
    fn v2_database_gains_the_baseline_column_and_keeps_rows() {
        // A database left by the stats-delta release: everything up to v2, user_version 2.
        let f = fixture();
        create_v0_database(&f);
        raw(&f).execute_batch(MIGRATE_V1).unwrap();
        raw(&f).execute_batch(MIGRATE_V2).unwrap();
        f.store.initialize().unwrap();

        // The old row survives, without a baseline: sessions from before this schema cannot be
        // re-queried against the API, which is what the refresh says instead of inventing numbers.
        let sessions = f.store.sessions(50).unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].profile_name, "Legacy");
        assert_eq!(sessions[0].stats_baseline, None);
        assert!(f.store.matches(100).unwrap().is_empty());
    }

    #[test]
    fn stats_delta_and_matches_round_trip() {
        let f = fixture();
        let started = Stamp::now();
        let id = f
            .store
            .save_session(&SessionRecord {
                started_at: Some(started.clone()),
                stats_delta: Some(delta(mode(18, 11, 3, 1, 0))),
                game_version: Some("1.52.0".into()),
                ..make_record("Ranked night")
            })
            .unwrap();

        let loaded = f.store.sessions_by_ids(&[id]).unwrap();
        assert_eq!(loaded.len(), 1);
        let d = loaded[0].stats_delta.unwrap();
        assert_eq!((d.season, d.ranked.kills), (12, 18));
        assert_eq!(loaded[0].game_version.as_deref(), Some("1.52.0"));

        let match_id = f
            .store
            .save_match(&MatchRecord {
                id: 0,
                session_id: Some(id),
                started_at: Some(started),
                mode: "ranked".into(),
                result: "win".into(),
                kills: Some(18),
                deaths: Some(11),
                assists: Some(3),
                map: None,
                source: "auto".into(),
                note: None,
            })
            .unwrap();
        let matches = f.store.matches(100).unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!((matches[0].id, matches[0].result.as_str(), matches[0].kills), (match_id, "win", Some(18)));

        f.store.update_match(&MatchRecord { result: "loss".into(), source: "edited".into(), ..matches[0].clone() }).unwrap();
        let matches = f.store.matches(100).unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!((matches[0].result.as_str(), matches[0].source.as_str()), ("loss", "edited"));

        f.store.delete_match(matches[0].id).unwrap();
        assert!(f.store.matches(100).unwrap().is_empty());
    }

    #[test]
    fn attach_stats_delta_targets_the_newest_session_in_window() {
        let f = fixture();
        f.store.save_session(&SessionRecord { started_at: Some(minutes_from_now(-180)), ..make_record("Old") }).unwrap();
        let recent = minutes_from_now(-10);
        let target = f.store.save_session(&SessionRecord { started_at: Some(recent), ..make_record("Fresh") }).unwrap();
        let d = delta(mode(5, 4, 1, 1, 0));
        let baseline = CopsSeasonStats { season: 12, ranked: mode(40, 30, 5, 4, 4), ..Default::default() };

        assert_eq!(f.store.attach_stats(Some(&d), Some(&baseline), &minutes_from_now(-12)).unwrap(), Some(target));
        let loaded = &f.store.sessions_by_ids(&[target]).unwrap()[0];
        assert_eq!(loaded.stats_delta.unwrap().ranked.kills, 5);
        assert_eq!(loaded.stats_baseline.unwrap().ranked.kills, 40);

        // An empty delta (the API had not published the match yet) still stores the baseline, and
        // leaves the delta it already had alone.
        let fresher = f.store.save_session(&SessionRecord { started_at: Some(minutes_from_now(-1)), ..make_record("Fresher") }).unwrap();
        assert_eq!(f.store.attach_stats(None, Some(&baseline), &minutes_from_now(-2)).unwrap(), Some(fresher));
        let blank = &f.store.sessions_by_ids(&[fresher]).unwrap()[0];
        assert_eq!(blank.stats_delta, None);
        assert_eq!(blank.stats_baseline.unwrap().ranked.kills, 40);

        assert!(f.store.update_stats_delta(fresher, &d).unwrap());
        assert_eq!(f.store.sessions_by_ids(&[fresher]).unwrap()[0].stats_delta.unwrap().ranked.kills, 5);
        assert!(!f.store.update_stats_delta(9999, &d).unwrap());

        // No session in the window: nothing is touched.
        assert_eq!(f.store.attach_stats(Some(&d), Some(&baseline), &minutes_from_now(5)).unwrap(), None);
    }

    #[test]
    fn new_fields_round_trip() {
        let f = fixture();
        let record = SessionRecord {
            started_at: Some(Stamp::now()),
            duration: Duration::from_secs(20 * 60),
            stats: SessionStats { average_fps: 240.0, sample_count: 500, ..Default::default() },
            fps_samples: vec![240.0, 241.0],
            tweak_ids: vec!["game-dvr-off".into(), "hags-on".into()],
            profile_hash: "abc123def456".into(),
            launch_kind: LaunchKind::Watch,
            network: Some(NetworkQualityStats { average_ping_ms: 24.5, jitter_ms: 1.2, packet_loss_pct: 0.5, sample_count: 100 }),
            ..SessionRecord::new("Competitive", "com.example")
        };
        let id = f.store.save_session(&record).unwrap();
        let loaded = &f.store.sessions_by_ids(&[id]).unwrap()[0];
        assert_eq!(loaded.tweak_ids, ["game-dvr-off", "hags-on"]);
        assert_eq!(loaded.profile_hash, "abc123def456");
        assert_eq!(loaded.launch_kind, LaunchKind::Watch);
        let n = loaded.network.unwrap();
        assert_eq!((n.average_ping_ms, n.jitter_ms, n.packet_loss_pct), (24.5, 1.2, 0.5));
    }

    #[test]
    fn the_boost_record_round_trips_in_full_records_and_summaries_and_older_rows_have_none() {
        let f = fixture();
        create_v0_database(&f);
        let boost = BoostSessionRecord { player: "123".into(), on: vec!["timer".into(), "gpu".into()], applied: vec!["timer".into()] };
        let id = f.store.save_session(&SessionRecord { boost: Some(boost.clone()), ..make_record("Boosted") }).unwrap();

        assert_eq!(f.store.sessions_by_ids(&[id]).unwrap()[0].boost.as_ref(), Some(&boost));
        let summaries = f.store.session_summaries(50).unwrap();
        assert_eq!(summaries.iter().find(|s| s.id == id).unwrap().boost.as_ref(), Some(&boost));
        assert_eq!(summaries.iter().find(|s| s.profile_name == "Legacy").unwrap().boost, None);
    }

    #[test]
    fn get_sessions_by_ids_returns_only_requested_rows() {
        let f = fixture();
        let first = f.store.save_session(&make_record("A")).unwrap();
        f.store.save_session(&make_record("B")).unwrap();
        let third = f.store.save_session(&make_record("C")).unwrap();

        let loaded = f.store.sessions_by_ids(&[first, third]).unwrap();
        assert_eq!(loaded.iter().map(|s| s.profile_name.as_str()).collect::<Vec<_>>(), ["A", "C"]);
        assert!(f.store.sessions_by_ids(&[]).unwrap().is_empty());
    }

    #[test]
    fn a_session_ends_where_the_next_one_begins() {
        let f = fixture();
        let save = |name: &str, kills: i64| {
            f.store.save_session(&SessionRecord { stats_baseline: Some(snapshot(kills)), ..make_record(name) }).unwrap()
        };
        let first = save("First", 100);
        let second = save("Second", 120);
        let third = save("Third", 140);

        let bounded = f.store.session_end_boundary(first).unwrap();
        assert!(bounded.has_next_session);
        assert_eq!(bounded.baseline.unwrap().ranked.kills, 120);
        assert_eq!(f.store.session_end_boundary(second).unwrap().baseline.unwrap().ranked.kills, 140);

        // The newest session has no next run, so only a live reading can close it.
        assert_eq!(f.store.session_end_boundary(third).unwrap(), SessionEndBoundary { has_next_session: false, baseline: None });

        // A next session with no snapshot leaves the run open: "has a next" and "can be measured"
        // are different answers, which is why the store reports both.
        f.store.save_session(&make_record("Blank")).unwrap();
        assert_eq!(f.store.session_end_boundary(third).unwrap(), SessionEndBoundary { has_next_session: true, baseline: None });
    }

    // C#'s ACallReturnsToItsCallerBeforeTheDatabaseAnswers is about async; the synchronous store's
    // part of it is that a write waits for another writer rather than failing.
    #[test]
    fn a_write_waits_for_another_writer_instead_of_failing() {
        let f = fixture();
        f.store.initialize().unwrap();
        let writer = raw(&f);
        writer.execute_batch("BEGIN IMMEDIATE;").unwrap();
        let m = MatchRecord {
            id: 0,
            session_id: None,
            started_at: Some(Stamp::now()),
            mode: "ranked".into(),
            result: "win".into(),
            kills: None,
            deaths: None,
            assists: None,
            map: None,
            source: "manual".into(),
            note: None,
        };
        std::thread::scope(|s| {
            let save = s.spawn(|| f.store.save_match(&m));
            std::thread::sleep(Duration::from_millis(200));
            assert!(!save.is_finished());
            writer.execute_batch("COMMIT;").unwrap();
            save.join().unwrap().unwrap();
        });
        assert_eq!(f.store.matches(100).unwrap().len(), 1);
    }

    #[test]
    fn dates_are_written_in_dotnets_round_trip_form() {
        let t = |s: &str| round_trip_text(Some(&Stamp(s.into())));
        assert_eq!(t("2026-11-13T13:55:42.0668597+00:00"), "2026-11-13T13:55:42.0668597+00:00");
        assert_eq!(t("2026-11-13T00:00:00+00:00"), "2026-11-13T00:00:00.0000000+00:00");
        assert_eq!(t("2026-11-13T10:00:00.5-05:00"), "2026-11-13T10:00:00.5000000-05:00");
        assert_eq!(t("2026-11-13 10:00:00.123456789Z"), "2026-11-13T10:00:00.1234567+00:00");
        assert_eq!(t("13/11/2026"), "0001-01-01T00:00:00.0000000+00:00");
        assert_eq!(round_trip_text(None), "0001-01-01T00:00:00.0000000+00:00");
    }

    // Golden: tests/golden/sessions-088.db, written by 0.8.8's own SqliteSessionStore (a fresh
    // database, this session, then the two matches below).

    fn golden_session() -> SessionRecord {
        SessionRecord {
            id: 0,
            profile_name: "Compétitif \u{2713} 日本 <&'+>".into(),
            game_package_id: "com.criticalforceentertainment.criticalops".into(),
            started_at: Some(Stamp("2026-11-13T15:59:02.1234567+02:00".into())),
            duration: Duration::from_millis(1_234_500),
            stats: SessionStats {
                average_fps: 143.25,
                one_percent_low_fps: 88.125,
                point_one_percent_low_fps: 61.5,
                average_frametime_ms: 6.98,
                p95_frametime_ms: 9.1,
                p99_frametime_ms: 12.3456789,
                sample_count: 7,
            },
            fps_samples: vec![143.25, 0.75, 141.04, 99.95, 200.0, 0.05, 1e-7],
            tweak_ids: vec!["game-dvr-off".into(), "hags-on".into()],
            profile_hash: "abc123def456".into(),
            launch_kind: LaunchKind::Benchmark,
            network: Some(NetworkQualityStats { average_ping_ms: 24.5, jitter_ms: 1.2, packet_loss_pct: 0.5, sample_count: 100 }),
            game_version: Some("1.52.0".into()),
            stats_delta: Some(CopsProfileDelta { season: 12, ranked: mode(18, 11, 3, 1, 0), casual: CopsModeStats::ZERO, custom: mode(1, 2, 3, 4, 5) }),
            stats_baseline: Some(CopsSeasonStats {
                season: 12,
                ranked: mode(400, 300, 50, 40, 41),
                casual: mode(7, 6, 5, 4, 3),
                custom: CopsModeStats::ZERO,
                user_id: 259425939,
            }),
            boost: Some(BoostSessionRecord {
                player: "123".into(),
                on: vec!["timer".into(), "cores".into(), "gpu".into()],
                applied: vec!["timer".into()],
            }),
        }
    }

    fn golden_matches(session_id: i64) -> [MatchRecord; 2] {
        [
            MatchRecord {
                id: 0,
                session_id: Some(session_id),
                started_at: Some(Stamp("2026-11-13T16:02:02.1234567+02:00".into())),
                mode: "ranked".into(),
                result: "win".into(),
                kills: Some(18),
                deaths: Some(11),
                assists: Some(3),
                map: Some("Bureau é".into()),
                source: "auto".into(),
                note: Some("a \"quoted\" note".into()),
            },
            MatchRecord {
                id: 0,
                session_id: None,
                started_at: Some(Stamp("2026-11-13T14:00:00+00:00".into())),
                mode: "casual".into(),
                result: "loss".into(),
                kills: None,
                deaths: None,
                assists: None,
                map: None,
                source: "manual".into(),
                note: None,
            },
        ]
    }

    /// A copy of the golden database in a fresh folder: opening it writes beside it.
    fn golden_copy() -> Fixture {
        let f = fixture();
        let golden = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/sessions-088.db");
        std::fs::copy(golden, &f.paths.sessions_database).unwrap();
        f
    }

    /// Every row of a table as typed values, without the id column.
    fn rows(path: &Path, table: &str) -> Vec<Vec<String>> {
        let c = Connection::open(path).unwrap();
        let mut statement = c.prepare(&format!("SELECT * FROM {table} ORDER BY id")).unwrap();
        let columns = statement.column_count();
        statement
            .query_map([], |r| (1..columns).map(|i| r.get::<_, rusqlite::types::Value>(i).map(|v| format!("{v:?}"))).collect())
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn schema(path: &Path) -> Vec<(String, Option<String>)> {
        let c = Connection::open(path).unwrap();
        let mut statement = c.prepare("SELECT name, sql FROM sqlite_master ORDER BY name").unwrap();
        statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<rusqlite::Result<_>>().unwrap()
    }

    #[test]
    fn the_0_8_8_golden_reads_with_every_field_equal() {
        let f = golden_copy();
        let sessions = f.store.sessions(50).unwrap();
        let expected = SessionRecord {
            id: 1,
            // "F1" text, and the network's sample count, which is not stored.
            fps_samples: vec![143.2, 0.8, 141.0, 100.0, 200.0, 0.1, 0.0],
            network: golden_session().network.map(|n| NetworkQualityStats { sample_count: 1, ..n }),
            ..golden_session()
        };
        assert_eq!(sessions, std::slice::from_ref(&expected));
        assert_eq!(f.store.session_summaries(50).unwrap(), [SessionRecord { fps_samples: vec![], ..expected }]);

        let [mut m1, mut m2] = golden_matches(1);
        (m1.id, m2.id) = (1, 2);
        m2.started_at = Some(Stamp("2026-11-13T14:00:00.0000000+00:00".into()));
        assert_eq!(f.store.matches(100).unwrap(), [m1, m2]);
        assert_eq!(user_version(&f.paths.sessions_database), 4);
    }

    #[test]
    fn a_session_and_matches_are_written_as_0_8_8_writes_them() {
        let golden = golden_copy();
        golden.store.initialize().unwrap();
        let f = fixture();
        let id = f.store.save_session(&golden_session()).unwrap();
        for m in golden_matches(id) {
            f.store.save_match(&m).unwrap();
        }
        let (ours, theirs) = (&f.paths.sessions_database, &golden.paths.sessions_database);
        assert_eq!((rows(theirs, "sessions").len(), rows(theirs, "matches").len()), (1, 2));
        assert_eq!(rows(ours, "sessions"), rows(theirs, "sessions"));
        assert_eq!(rows(ours, "matches"), rows(theirs, "matches"));
        assert_eq!(schema(ours), schema(theirs));
        assert_eq!(user_version(ours), 4);
        let mode: String = Connection::open(ours).unwrap().query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        assert_eq!(mode, "wal");
    }

    #[test]
    fn the_real_0_8_8_data_folder_opens_lists_and_takes_one_more() {
        let source = Path::new(r"C:\Users\iso\Desktop\Optima Rustrew\artifacts\baseline-088\data");
        if !source.join("sessions.db").exists() {
            eprintln!("skipped: no 0.8.8 data folder at {}", source.display());
            return;
        }
        let f = fixture();
        for name in ["sessions.db", "sessions.db-wal", "sessions.db-shm"] {
            if source.join(name).exists() {
                std::fs::copy(source.join(name), f._dir.0.join(name)).unwrap();
            }
        }
        let before = f.store.sessions(1000).unwrap();
        assert!(!before.is_empty());
        assert_eq!(f.store.session_summaries(1000).unwrap().len(), before.len());
        f.store.save_session(&golden_session()).unwrap();
        assert_eq!(f.store.sessions(1000).unwrap().len(), before.len() + 1);
        assert_eq!(user_version(&f.paths.sessions_database), 4);
    }
}
