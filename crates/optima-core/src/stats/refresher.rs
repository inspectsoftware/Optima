//! Re-reads the player's public profile for finished sessions and recomputes their stat deltas
//! against the snapshot taken when each started (SessionStatsRefresher.cs).
//!
//! The automatic enrichment reads the API a few seconds after the game exits, and the public stats
//! API does not always have the match by then: a session can end up with an empty or short delta, or
//! no match row at all. Pressing refresh asks again, up to `DEFAULT_ATTEMPTS` times, spaced out,
//! until the numbers move.

use std::time::Duration;

use super::{CopsModeStats, CopsPlayerProfile, CopsProfileDelta, CopsSeasonStats};
use crate::abstractions::SessionStore;
use crate::configuration::SettingsService;
use crate::error::{Cancel, Error, Result};
use crate::json::Stamp;
use crate::models::{MatchRecord, SessionRecord};
use crate::text;

/// How many times one press asks the API before reporting that nothing moved.
pub const DEFAULT_ATTEMPTS: u32 = 3;
/// Gap between those asks: a match usually shows up within a handful of seconds.
pub const DEFAULT_RETRY_DELAY: Duration = Duration::from_secs(5);
/// How many recent sessions the matches refresh re-derives in one pass.
pub const DEFAULT_MATCH_SESSIONS: usize = 16;

/// How one on-demand stats refresh ended, so the page can say something honest about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionStatsRefreshStatus {
    /// The API had caught up and the session's delta was rewritten.
    Updated,
    /// The session is not in the store any more.
    SessionMissing,
    /// The session carries no start-of-run snapshot, so there is nothing to measure against.
    NoBaseline,
    /// No in-game name or account id is configured, so there is nobody to ask about.
    NoPlayerIdentity,
    /// The API could not be reached at all.
    ApiUnreachable,
    /// The API answered, but it still shows no movement since the session started.
    NoMovement,
    /// A newer session exists but carries no start snapshot (or a game is running), so this run has
    /// no known end and cannot be measured.
    NoEndSnapshot,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SessionStatsRefreshResult {
    pub status: SessionStatsRefreshStatus,
    pub message: String,
    pub delta: Option<CopsProfileDelta>,
}

impl SessionStatsRefreshResult {
    fn new(status: SessionStatsRefreshStatus, message: impl Into<String>, delta: Option<CopsProfileDelta>) -> Self {
        Self { status, message: message.into(), delta }
    }

    pub fn updated(&self) -> bool {
        self.status == SessionStatsRefreshStatus::Updated
    }
}

/// Outcome of re-deriving the newest sessions' stats and their automatic match rows.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionMatchesRefreshResult {
    pub status: SessionStatsRefreshStatus,
    pub message: String,
    pub sessions_updated: u32,
    pub matches_added: u32,
    pub matches_corrected: u32,
}

impl SessionMatchesRefreshResult {
    fn nothing(status: SessionStatsRefreshStatus, message: impl Into<String>) -> Self {
        Self { status, message: message.into(), sessions_updated: 0, matches_added: 0, matches_corrected: 0 }
    }

    pub fn updated(&self) -> bool {
        self.sessions_updated > 0 || self.matches_added > 0 || self.matches_corrected > 0
    }
}

/// Reads the public profile for an in-game name and account id; none when the API did not answer.
pub type FetchProfile<'a> = Box<dyn Fn(&str, Option<i64>, &Cancel) -> Option<CopsPlayerProfile> + Send + Sync + 'a>;

// A session is measured only against the player it was recorded for: the difference between two
// players is not anything anyone played.
const OTHER_PLAYER_MESSAGE: &str = "This session belongs to a different player than the reading it would be measured against: the tracked player changed since. Nothing is recorded for it.";
const RUN_IN_PROGRESS_MESSAGE: &str = "A game is running, so where the newest session ended cannot be read from the live profile yet. Refresh again once the game is closed.";
const NO_PLAYER_MESSAGE: &str = "Set your in-game name in Settings first: the stats API is queried by player.";
const UNREACHABLE_MESSAGE: &str = "The stats API could not be reached just now. Check the connection and try again.";

pub struct SessionStatsRefresher<'a> {
    store: &'a dyn SessionStore,
    settings: &'a SettingsService<'a>,
    fetch_profile: FetchProfile<'a>,
    run_in_progress: Box<dyn Fn() -> bool + Send + Sync + 'a>,
}

impl<'a> SessionStatsRefresher<'a> {
    /// `run_in_progress` is true while a game is running. A session is only written to the history
    /// when its run ends, so during a run the newest row is the one before it, and the live profile
    /// already holds matches of the run in progress: measured against it, they were credited to the
    /// wrong session, and listed a second time when the run ended.
    pub fn new(
        store: &'a dyn SessionStore,
        settings: &'a SettingsService<'a>,
        fetch_profile: FetchProfile<'a>,
        run_in_progress: Box<dyn Fn() -> bool + Send + Sync + 'a>,
    ) -> Self {
        Self { store, settings, fetch_profile, run_in_progress }
    }

    /// Recomputes one session's stats from a fresh API reading. One attempt asks once; a zero delay
    /// makes the retries immediate.
    pub fn refresh(&self, session_id: i64, attempts: u32, retry_delay: Duration, cancel: &Cancel) -> Result<SessionStatsRefreshResult> {
        use SessionStatsRefreshStatus::*;
        let Some(session) = self.store.sessions_by_ids(&[session_id])?.into_iter().next() else {
            return Ok(SessionStatsRefreshResult::new(SessionMissing, "That session is no longer in the history.", None));
        };
        let Some(baseline) = session.stats_baseline else {
            return Ok(SessionStatsRefreshResult::new(
                NoBaseline,
                "This session has no start-of-run snapshot on file (it predates snapshot history), so there is nothing to compare a fresh reading against. Sessions recorded from here on can be re-queried.",
                None,
            ));
        };

        let boundary = self.store.session_end_boundary(session.id)?;
        if boundary.has_next_session && boundary.baseline.is_none() {
            return Ok(SessionStatsRefreshResult::new(
                NoEndSnapshot,
                "The session that followed this one carries no start snapshot, so where this run ended is unknown, and measuring it against the profile now would credit it with everything played since.",
                None,
            ));
        }

        // A finished run ends where the next one begins, and that answer is already on file, so a
        // session that is no longer the newest is settled without asking the API at all. Measuring it
        // against the live profile would also be wrong: it would include later runs.
        if let Some(end) = boundary.baseline {
            let Some(settled) = delta_between(baseline, Some(end)) else {
                return Ok(SessionStatsRefreshResult::new(NoMovement, OTHER_PLAYER_MESSAGE, None));
            };
            let (changed, added, corrected) = self.record(&session, settled)?;
            tracing::info!("Session #{} re-measured from the next session's snapshot", session.id);
            let message = format!(
                "{} from the next session's snapshot: {}.{}",
                if changed { "Re-measured" } else { "Already correct" },
                describe(&settled),
                match_note(added, corrected)
            );
            return Ok(SessionStatsRefreshResult::new(Updated, message, Some(settled)));
        }

        if (self.run_in_progress)() {
            return Ok(SessionStatsRefreshResult::new(NoEndSnapshot, RUN_IN_PROGRESS_MESSAGE, None));
        }

        let settings = self.settings.get()?;
        if !has_identity(&settings.player_ign, settings.player_account_id) {
            return Ok(SessionStatsRefreshResult::new(NoPlayerIdentity, NO_PLAYER_MESSAGE, None));
        }

        // This is the newest session, so the live profile is its only end and the API may still be behind.
        let tries = attempts.max(1);
        let mut reached = true;
        for attempt in 1..=tries {
            cancel.check()?;
            let profile = (self.fetch_profile)(&settings.player_ign, settings.player_account_id, cancel);
            reached = profile.is_some();
            if let Some(p) = &profile
                && baseline.user_id > 0
                && p.user_id > 0
                && p.user_id != baseline.user_id
            {
                return Ok(SessionStatsRefreshResult::new(NoMovement, OTHER_PLAYER_MESSAGE, None));
            }
            if let Some(delta) = delta_between(baseline, profile.and_then(|p| p.snapshot())).filter(|d| !d.is_zero()) {
                let (_, added, corrected) = self.record(&session, delta)?;
                tracing::info!("Session #{} stats refreshed from the API (attempt {attempt})", session.id);
                let message = format!("The API caught up: {}.{}", describe(&delta), match_note(added, corrected));
                return Ok(SessionStatsRefreshResult::new(Updated, message, Some(delta)));
            }
            if attempt < tries {
                tracing::debug!("Session #{} stats refresh attempt {attempt} found nothing yet", session.id);
                wait(retry_delay, cancel)?;
            }
        }

        Ok(if reached {
            SessionStatsRefreshResult::new(
                NoMovement,
                format!("The API still shows no movement since this session started, after {tries} tries. It may not have published the match yet - press refresh again in a minute."),
                None,
            )
        } else {
            SessionStatsRefreshResult::new(ApiUnreachable, UNREACHABLE_MESSAGE, None)
        })
    }

    /// Re-derives the recent sessions' stats and their automatic match rows from one API reading.
    /// The matches list is built from those deltas, so a match that is missing or wrong is an empty
    /// or wrong delta on its session. The row the user looks at usually belongs to a session that is
    /// no longer the newest, and those are settled by the stored snapshot chain, not by the API.
    pub fn refresh_recent_matches(&self, sessions: usize, attempts: u32, retry_delay: Duration, cancel: &Cancel) -> Result<SessionMatchesRefreshResult> {
        use SessionStatsRefreshStatus::*;
        let summaries = self.store.session_summaries(sessions.max(1))?;
        if summaries.is_empty() {
            return Ok(SessionMatchesRefreshResult::nothing(SessionMissing, "No sessions recorded yet, so there are no matches to re-derive."));
        }
        let settings = self.settings.get()?;
        if !has_identity(&settings.player_ign, settings.player_account_id) {
            return Ok(SessionMatchesRefreshResult::nothing(NoPlayerIdentity, NO_PLAYER_MESSAGE));
        }

        // Only the newest session depends on the API, and only it can still be behind. With a game
        // running it is not measured at all (see `new`), so there is nothing to wait for.
        let running = (self.run_in_progress)();
        let tries = if running { 1 } else { attempts.max(1) };
        let mut profile = None;
        for attempt in 1..=tries {
            cancel.check()?;
            profile = (self.fetch_profile)(&settings.player_ign, settings.player_account_id, cancel);
            // A newest session with no start snapshot, or another player's reading, never moves,
            // however long the API is given.
            let pending = profile.as_ref().is_none_or(|p| newest_awaits_the_api(&summaries, p.snapshot()));
            if !pending || attempt == tries {
                break;
            }
            tracing::debug!("The newest session still reads as empty; asking the stats API again ({attempt}/{tries})");
            wait(retry_delay, cancel)?;
        }
        let Some(profile) = profile else {
            return Ok(SessionMatchesRefreshResult::nothing(ApiUnreachable, UNREACHABLE_MESSAGE));
        };

        let live = if running { None } else { profile.snapshot() };
        let (mut updated, mut added, mut corrected, mut unmeasurable, mut other_player) = (0, 0, 0, 0, 0);
        let mut newest_running = false;
        for (index, session) in summaries.iter().enumerate() {
            if index == 0 && running && session.stats_baseline.is_some() {
                // The game still running is where this session ends, so it has no end yet. That passes
                // once the game closes; counted with the sessions that have no snapshot, it read as if
                // it never would.
                newest_running = true;
                continue;
            }
            let delta = delta_for(&summaries, index, live);
            let Some(delta) = delta else {
                if is_other_player(session.stats_baseline, end_of(&summaries, index, live)) {
                    // The reading after its snapshot is of another player: the tracked player changed
                    // in between, and the difference is nothing anyone played.
                    other_player += 1;
                } else {
                    // No start snapshot, or the run after it has none, which leaves this one's end
                    // unknown. Measuring it against the profile now would credit it with everything
                    // played in between.
                    unmeasurable += 1;
                }
                continue;
            };
            if delta.is_zero() {
                // Nothing moved during that run: nothing to record, no match to derive.
                continue;
            }
            let (changed, a, c) = self.record(session, delta)?;
            updated += u32::from(changed);
            added += a;
            corrected += c;
        }

        let notes = format!("{}{}{}", unmeasurable_note(unmeasurable), other_player_note(other_player), running_note(newest_running));
        if updated == 0 && added == 0 && corrected == 0 {
            let n = summaries.len();
            return Ok(SessionMatchesRefreshResult::nothing(
                NoMovement,
                format!("Checked the last {n} session{}: the API reports nothing the history does not already have.{notes}", plural(n as u32)),
            ));
        }

        let rows = if added + corrected > 0 { format!(": {added} match row{} added, {corrected} corrected", plural(added)) } else { String::new() };
        let mut message = format!("Re-derived {updated} session{} from the API{rows}.{notes}", plural(updated));
        if !running && newest_awaits_the_api(&summaries, live) {
            message.push_str(" The newest session still shows no movement; the API may not have published it yet - press again in a minute.");
        }
        Ok(SessionMatchesRefreshResult { status: Updated, message, sessions_updated: updated, matches_added: added, matches_corrected: corrected })
    }

    /// Writes a measured delta onto its session when it says something new, and lines up its match
    /// rows either way. Returns (delta changed, rows added, rows corrected).
    fn record(&self, session: &SessionRecord, delta: CopsProfileDelta) -> Result<(bool, u32, u32)> {
        let stored = session.stats_delta.filter(|d| !d.is_zero());
        let changed = stored != Some(delta);
        if changed {
            self.store.update_stats_delta(session.id, &delta)?;
        }
        // Reconciled even when the delta was already right: a delta the automatic pass recorded can
        // still be missing its match row, which is exactly the case this button exists for.
        let (added, corrected) = self.reconcile_auto_matches(session, &delta);
        Ok((changed, added, corrected))
    }

    /// Brings the automatic match rows in line with the delta: a mode that holds exactly one decided
    /// match has its row corrected, or gets the row the automatic pass could not create. Hand-entered
    /// and edited rows are never touched. A store failure is logged, not passed on.
    fn reconcile_auto_matches(&self, session: &SessionRecord, delta: &CopsProfileDelta) -> (u32, u32) {
        let (mut added, mut corrected) = (0, 0);
        let mut pass = || -> Result<()> {
            let extracted = extract_auto_matches(delta, session.started_at.clone(), Some(session.id));
            if extracted.is_empty() {
                return Ok(());
            }
            let existing = self.store.matches(200)?;
            for found in extracted {
                let for_mode: Vec<&MatchRecord> =
                    existing.iter().filter(|m| m.session_id == Some(session.id) && text::eq_ignore_case(&m.mode, &found.mode)).collect();
                let Some(current) = for_mode.iter().find(|m| text::eq_ignore_case(&m.source, "auto")) else {
                    // A row the user typed for this mode is the record of that match; an automatic one
                    // on top of it would show the same round twice.
                    if for_mode.is_empty() {
                        self.store.save_match(&found)?;
                        added += 1;
                    }
                    continue;
                };
                let same = current.kills == found.kills && current.deaths == found.deaths && current.assists == found.assists && current.result == found.result;
                if !same {
                    self.store.update_match(&MatchRecord {
                        result: found.result,
                        kills: found.kills,
                        deaths: found.deaths,
                        assists: found.assists,
                        ..(*current).clone()
                    })?;
                    corrected += 1;
                }
            }
            Ok(())
        };
        if let Err(e) = pass() {
            tracing::warn!("Reconciling the automatic matches for session #{} failed: {e}", session.id);
        }
        (added, corrected)
    }
}

/// SessionStatsEnricher.ExtractAutoMatches: a mode in which exactly one match was decided during the
/// run becomes one attributable match row.
pub fn extract_auto_matches(delta: &CopsProfileDelta, started_at: Option<Stamp>, session_id: Option<i64>) -> Vec<MatchRecord> {
    [("ranked", delta.ranked), ("casual", delta.casual), ("custom", delta.custom)]
        .into_iter()
        .filter(|(_, stats)| stats.matches_counted() == 1)
        .map(|(mode, stats)| MatchRecord {
            id: 0,
            session_id,
            started_at: started_at.clone(),
            mode: mode.into(),
            result: if stats.wins == 1 { "win" } else { "loss" }.into(),
            kills: Some(stats.kills),
            deaths: Some(stats.deaths),
            assists: Some(stats.assists),
            map: None,
            source: "auto".into(),
            note: None,
        })
        .collect()
}

fn has_identity(ign: &str, account_id: Option<i64>) -> bool {
    !ign.trim().is_empty() || account_id.is_some_and(|id| id > 0)
}

fn wait(delay: Duration, cancel: &Cancel) -> Result<()> {
    if cancel.sleep(delay) { Ok(()) } else { Err(Error::Cancelled) }
}

/// One session's delta: bounded by the next session's snapshot, or by the live reading for the newest.
fn delta_for(newest_first: &[SessionRecord], index: usize, live: Option<CopsSeasonStats>) -> Option<CopsProfileDelta> {
    delta_between(newest_first[index].stats_baseline?, end_of(newest_first, index, live))
}

/// Whether the newest session reads as empty for a reason time can mend: the API has not published
/// its match yet. One with no start snapshot, or read against another player, stays empty however
/// long the API is given.
fn newest_awaits_the_api(newest_first: &[SessionRecord], live: Option<CopsSeasonStats>) -> bool {
    newest_first[0].stats_baseline.is_some_and(|start| !is_other_player(Some(start), live))
        && delta_for(newest_first, 0, live).is_none_or(|d| d.is_zero())
}

/// Where one session's run ended: the next session's snapshot, or the live reading for the newest.
fn end_of(newest_first: &[SessionRecord], index: usize, live: Option<CopsSeasonStats>) -> Option<CopsSeasonStats> {
    if index == 0 { live } else { newest_first[index - 1].stats_baseline }
}

/// Whether two readings are of two different players, which no delta is measured across.
fn is_other_player(start: Option<CopsSeasonStats>, end: Option<CopsSeasonStats>) -> bool {
    matches!((start, end), (Some(s), Some(e)) if s.user_id > 0 && e.user_id > 0 && s.user_id != e.user_id)
}

/// The delta between two snapshots, or none when the end of the run is unknown.
fn delta_between(start: CopsSeasonStats, end: Option<CopsSeasonStats>) -> Option<CopsProfileDelta> {
    CopsProfileDelta::between(Some(&as_baseline(start)), Some(&as_baseline(end?)))
}

/// The stored snapshot dressed as a profile, the shape the delta maths takes.
fn as_baseline(snapshot: CopsSeasonStats) -> CopsPlayerProfile {
    CopsPlayerProfile { user_id: snapshot.user_id, seasons: vec![snapshot], ..Default::default() }
}

fn plural(n: u32) -> &'static str {
    if n == 1 { "" } else { "s" }
}

fn match_note(added: u32, corrected: u32) -> String {
    if added + corrected == 0 { String::new() } else { format!(" ({added} match row{} added, {corrected} corrected)", plural(added)) }
}

fn unmeasurable_note(n: u32) -> String {
    if n == 0 { String::new() } else { format!(" {n} session{} had no snapshot to measure against.", plural(n)) }
}

fn other_player_note(n: u32) -> String {
    if n == 0 {
        return String::new();
    }
    let (were, them) = if n == 1 { (" was", "it") } else { ("s were", "them") };
    format!(" {n} session{were} followed by a reading of a different player (the tracked player changed), so nothing is recorded for {them}.")
}

fn running_note(newest_running: bool) -> &'static str {
    if newest_running { " A game is running, so the newest session is measured once it is closed: refresh again then." } else { "" }
}

/// Compact one-line summary of a delta: "ranked 18/11/3 · 1W-0L".
fn describe(delta: &CopsProfileDelta) -> String {
    let part = |mode: &str, s: CopsModeStats| (!s.is_zero()).then(|| format!("{mode} {}/{}/{} · {}W-{}L", s.kills, s.deaths, s.assists, s.wins, s.losses));
    [part("ranked", delta.ranked), part("casual", delta.casual), part("custom", delta.custom)].into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use super::*;
    use crate::abstractions::SessionEndBoundary;
    use crate::configuration::store::tests::TempDir;
    use crate::configuration::{AppPaths, JsonStore};
    use crate::json::unix_ticks_now;
    use crate::models::{AppSettings, SessionStats};

    const SEASON: i32 = 12;
    const MINUTE: i64 = 60 * 10_000_000;
    const NOW: Duration = Duration::ZERO;

    /// The parts of the session store the refresher uses, in memory (Launch/Fakes.cs FakeSessionStore).
    #[derive(Default)]
    struct FakeStore(Mutex<FakeState>);

    #[derive(Default)]
    struct FakeState {
        saved: Vec<SessionRecord>,
        matches: Vec<MatchRecord>,
        updated_deltas: Vec<(i64, CopsProfileDelta)>,
        updated_matches: Vec<MatchRecord>,
        end_boundary: Option<SessionEndBoundary>,
    }

    impl FakeStore {
        fn state(&self) -> std::sync::MutexGuard<'_, FakeState> {
            self.0.lock().unwrap()
        }
    }

    impl SessionStore for FakeStore {
        fn initialize(&self) -> Result<()> {
            Ok(())
        }
        fn save_session(&self, record: &SessionRecord) -> Result<i64> {
            let mut s = self.state();
            s.saved.push(record.clone());
            Ok(s.saved.len() as i64)
        }
        fn sessions(&self, _limit: usize) -> Result<Vec<SessionRecord>> {
            Ok(self.state().saved.clone())
        }
        fn sessions_by_profile(&self, profile_name: &str) -> Result<Vec<SessionRecord>> {
            Ok(self.state().saved.iter().filter(|s| s.profile_name == profile_name).cloned().collect())
        }
        fn sessions_by_ids(&self, ids: &[i64]) -> Result<Vec<SessionRecord>> {
            Ok(self.state().saved.iter().filter(|s| ids.contains(&s.id)).cloned().collect())
        }
        fn attach_stats(&self, _: Option<&CopsProfileDelta>, _: Option<&CopsSeasonStats>, _: &Stamp) -> Result<Option<i64>> {
            Ok(Some(1))
        }
        fn update_stats_delta(&self, session_id: i64, delta: &CopsProfileDelta) -> Result<bool> {
            self.state().updated_deltas.push((session_id, *delta));
            Ok(true)
        }
        fn session_end_boundary(&self, _session_id: i64) -> Result<SessionEndBoundary> {
            Ok(self.state().end_boundary.clone().unwrap_or(SessionEndBoundary { has_next_session: false, baseline: None }))
        }
        fn save_match(&self, record: &MatchRecord) -> Result<i64> {
            let mut s = self.state();
            s.matches.push(record.clone());
            Ok(s.matches.len() as i64)
        }
        fn update_match(&self, record: &MatchRecord) -> Result<()> {
            self.state().updated_matches.push(record.clone());
            Ok(())
        }
        fn delete_match(&self, _match_id: i64) -> Result<()> {
            Ok(())
        }
        fn matches(&self, _limit: usize) -> Result<Vec<MatchRecord>> {
            Ok(self.state().matches.clone())
        }
    }

    struct Fixture {
        _dir: TempDir,
        paths: AppPaths,
        json: JsonStore,
        store: FakeStore,
        profile: Mutex<Option<CopsPlayerProfile>>,
        queries: Mutex<Vec<String>>,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = TempDir::new("refresh");
            let paths = AppPaths::new(&dir.0);
            paths.ensure_created().unwrap();
            Self { _dir: dir, paths, json: JsonStore::new(), store: FakeStore::default(), profile: Mutex::default(), queries: Mutex::default() }
        }

        fn identify_player(&self, ign: &str) {
            let settings = SettingsService::new(&self.paths, &self.json);
            settings.save(AppSettings { player_ign: ign.into(), ..Default::default() }).unwrap();
        }

        fn seed(&self, baseline: Option<CopsSeasonStats>, minutes_ago: i64, delta: Option<CopsProfileDelta>) -> i64 {
            let mut s = self.store.state();
            let id = s.saved.len() as i64 + 1;
            s.saved.push(SessionRecord {
                id,
                started_at: Some(Stamp::from_unix_ticks(unix_ticks_now() - minutes_ago * MINUTE)),
                duration: Duration::from_secs(20 * 60),
                stats: SessionStats { average_fps: 240.0, sample_count: 500, ..Default::default() },
                stats_baseline: baseline,
                stats_delta: delta,
                ..SessionRecord::new("Competitive", "com.criticalforceentertainment.criticalops")
            });
            id
        }

        fn set_profile(&self, profile: Option<CopsPlayerProfile>) {
            *self.profile.lock().unwrap() = profile;
        }

        /// Answers with the fixture's profile and counts the queries.
        fn refresher<'a>(&'a self, settings: &'a SettingsService<'a>, running: bool) -> SessionStatsRefresher<'a> {
            let fetch: FetchProfile = Box::new(move |ign, _, _| {
                self.queries.lock().unwrap().push(ign.to_string());
                self.profile.lock().unwrap().clone()
            });
            SessionStatsRefresher::new(&self.store, settings, fetch, Box::new(move || running))
        }

        /// Answers with each reading in turn.
        fn refresher_reading<'a>(&'a self, settings: &'a SettingsService<'a>, readings: Vec<Option<CopsPlayerProfile>>) -> SessionStatsRefresher<'a> {
            let readings = Mutex::new(VecDeque::from(readings));
            let fetch: FetchProfile = Box::new(move |ign, _, _| {
                self.queries.lock().unwrap().push(ign.to_string());
                readings.lock().unwrap().pop_front().flatten()
            });
            SessionStatsRefresher::new(&self.store, settings, fetch, Box::new(|| false))
        }

        fn settings(&self) -> SettingsService<'_> {
            SettingsService::new(&self.paths, &self.json)
        }

        fn queries(&self) -> usize {
            self.queries.lock().unwrap().len()
        }
    }

    fn mode(k: i64, d: i64, a: i64, w: i64, l: i64) -> CopsModeStats {
        CopsModeStats { kills: k, deaths: d, assists: a, wins: w, losses: l }
    }

    fn baseline(kills: i64, deaths: i64, wins: i64, losses: i64) -> CopsSeasonStats {
        CopsSeasonStats { season: SEASON, ranked: mode(kills, deaths, 20, wins, losses), ..Default::default() }
    }

    fn base() -> CopsSeasonStats {
        baseline(100, 80, 10, 5)
    }

    fn profile_after(ranked: CopsModeStats) -> CopsPlayerProfile {
        CopsPlayerProfile {
            user_id: 4242,
            name: "Player".into(),
            level: 40,
            seasons: vec![CopsSeasonStats { season: SEASON, ranked, ..Default::default() }],
            ..Default::default()
        }
    }

    fn auto_row(id: i64, session_id: i64, result: &str, k: i64, d: i64, a: i64, source: &str) -> MatchRecord {
        MatchRecord {
            id,
            session_id: Some(session_id),
            started_at: None,
            mode: "ranked".into(),
            result: result.into(),
            kills: Some(k),
            deaths: Some(d),
            assists: Some(a),
            map: None,
            source: source.into(),
            note: None,
        }
    }

    #[test]
    fn moves_only_once_the_api_publishes_the_match() {
        let f = Fixture::new();
        f.identify_player("Player");
        let id = f.seed(Some(base()), 30, None);
        // The first reading is still the baseline (the API is behind), the second has the match.
        let settings = f.settings();
        let readings = vec![Some(profile_after(mode(100, 80, 20, 10, 5))), Some(profile_after(mode(118, 91, 23, 11, 5)))];
        let result = f.refresher_reading(&settings, readings).refresh(id, 3, NOW, &Cancel::new()).unwrap();

        assert_eq!(result.status, SessionStatsRefreshStatus::Updated);
        assert!(result.updated());
        assert_eq!(result.delta.unwrap().ranked.kills, 18);
        let s = f.store.state();
        assert_eq!(s.updated_deltas.len(), 1);
        assert_eq!((s.updated_deltas[0].0, s.updated_deltas[0].1.ranked.kills), (id, 18));
        assert!(result.message.contains("ranked 18/11/3"), "{}", result.message);
    }

    #[test]
    fn a_session_is_not_measured_against_another_players_profile() {
        // The session was recorded for player 1; Settings now tracks player 4242.
        let f = Fixture::new();
        f.identify_player("friend");
        let id = f.seed(Some(CopsSeasonStats { user_id: 1, ..base() }), 30, None);
        f.set_profile(Some(profile_after(mode(4000, 3100, 900, 210, 150))));
        let settings = f.settings();
        let result = f.refresher(&settings, false).refresh(id, 3, NOW, &Cancel::new()).unwrap();

        assert!(!result.updated());
        assert!(result.message.contains("different player"));
        assert!(f.store.state().updated_deltas.is_empty());
        assert!(f.store.state().matches.is_empty());
    }

    #[test]
    fn gives_up_after_the_configured_attempts_and_says_so() {
        let f = Fixture::new();
        f.identify_player("Player");
        let id = f.seed(Some(base()), 30, None);
        f.set_profile(Some(profile_after(mode(100, 80, 20, 10, 5))));
        let settings = f.settings();
        let result = f.refresher(&settings, false).refresh(id, 2, NOW, &Cancel::new()).unwrap();

        assert_eq!(result.status, SessionStatsRefreshStatus::NoMovement);
        assert!(f.store.state().updated_deltas.is_empty());
        assert_eq!(f.queries(), 2);
        assert!(result.message.contains("press refresh again"));
    }

    #[test]
    fn reports_an_unreachable_api_separately() {
        let f = Fixture::new();
        f.identify_player("Player");
        let id = f.seed(Some(base()), 30, None);
        let settings = f.settings();
        let result = f.refresher(&settings, false).refresh(id, 2, NOW, &Cancel::new()).unwrap();

        assert_eq!(result.status, SessionStatsRefreshStatus::ApiUnreachable);
        assert!(f.store.state().updated_deltas.is_empty());
    }

    #[test]
    fn an_older_session_is_measured_against_the_next_run_not_the_profile() {
        let f = Fixture::new();
        f.identify_player("Player");
        // Newest first: session 2 followed session 1, so session 1's run ended at 120 kills.
        f.seed(Some(baseline(120, 80, 10, 5)), 10, None);
        let first = f.seed(Some(base()), 40, None);
        f.store.state().end_boundary = Some(SessionEndBoundary { has_next_session: true, baseline: Some(baseline(120, 80, 10, 5)) });
        // The profile has since moved to 140: everything after session 1 would be credited to it.
        f.set_profile(Some(profile_after(mode(140, 80, 20, 10, 5))));
        let settings = f.settings();
        let result = f.refresher(&settings, false).refresh(first, 1, NOW, &Cancel::new()).unwrap();

        assert_eq!(result.status, SessionStatsRefreshStatus::Updated);
        assert_eq!(result.delta.unwrap().ranked.kills, 20);
        assert!(result.message.contains("next session's snapshot"));
        // Settled from the stored chain: the API is not asked at all.
        assert_eq!(f.queries(), 0);
        let s = f.store.state();
        assert_eq!(s.updated_deltas.len(), 1);
        assert_eq!(s.updated_deltas[0].1.ranked.kills, 20);
    }

    #[test]
    fn a_session_with_no_end_snapshot_is_left_alone() {
        let f = Fixture::new();
        f.identify_player("Player");
        let older = f.seed(Some(base()), 40, None);
        f.seed(None, 10, None);
        f.store.state().end_boundary = Some(SessionEndBoundary { has_next_session: true, baseline: None });
        f.set_profile(Some(profile_after(mode(140, 80, 20, 10, 5))));
        let settings = f.settings();
        let result = f.refresher(&settings, false).refresh(older, 1, NOW, &Cancel::new()).unwrap();

        assert_eq!(result.status, SessionStatsRefreshStatus::NoEndSnapshot);
        assert_eq!(f.queries(), 0);
        assert!(f.store.state().updated_deltas.is_empty());
    }

    #[test]
    fn the_matches_refresh_redraws_every_recent_sessions_rows_from_one_reading() {
        let f = Fixture::new();
        f.identify_player("Player");
        let newest = f.seed(Some(baseline(120, 80, 11, 5)), 10, None);
        let older = f.seed(Some(base()), 40, None);
        f.set_profile(Some(profile_after(mode(138, 91, 23, 12, 5))));
        let settings = f.settings();
        let result = f.refresher(&settings, false).refresh_recent_matches(DEFAULT_MATCH_SESSIONS, 1, NOW, &Cancel::new()).unwrap();

        assert_eq!(result.status, SessionStatsRefreshStatus::Updated);
        assert_eq!((result.sessions_updated, result.matches_added, result.matches_corrected), (2, 2, 0));
        // One API reading for the whole pass: the older session is closed by the newer session's snapshot.
        assert_eq!(f.queries(), 1);
        let s = f.store.state();
        let written = |id| s.updated_deltas.iter().find(|(sid, _)| *sid == id).unwrap().1.ranked.kills;
        assert_eq!((written(newest), written(older)), (18, 20));
        assert_eq!(s.matches.len(), 2);
        assert!(s.matches.iter().all(|m| m.mode == "ranked"));
    }

    #[test]
    fn the_matches_refresh_during_a_game_says_the_newest_session_waits_for_it_to_close() {
        let f = Fixture::new();
        f.identify_player("Player");
        let newest = f.seed(Some(baseline(120, 80, 11, 5)), 10, None);
        let older = f.seed(Some(base()), 40, None);
        f.set_profile(Some(profile_after(mode(138, 91, 23, 12, 5))));
        let settings = f.settings();
        let refresher = f.refresher(&settings, true);
        let result = refresher.refresh_recent_matches(DEFAULT_MATCH_SESSIONS, 1, NOW, &Cancel::new()).unwrap();
        let again = refresher.refresh_recent_matches(DEFAULT_MATCH_SESSIONS, 1, NOW, &Cancel::new()).unwrap();

        // The older one is settled by the newest one's snapshot; the newest is left for later.
        let s = f.store.state();
        assert!(s.updated_deltas.iter().any(|(id, _)| *id == older));
        assert!(!s.updated_deltas.iter().any(|(id, _)| *id == newest));
        for message in [&result.message, &again.message] {
            assert!(!message.contains("no snapshot"), "{message}");
            assert!(message.contains("A game is running"), "{message}");
        }
    }

    #[test]
    fn the_matches_refresh_asks_again_while_the_newest_session_is_still_empty() {
        let f = Fixture::new();
        f.identify_player("Player");
        f.seed(Some(baseline(120, 80, 10, 5)), 10, None);
        let settings = f.settings();
        let readings = vec![
            Some(profile_after(mode(120, 80, 20, 10, 5))),
            Some(profile_after(mode(120, 80, 20, 10, 5))),
            Some(profile_after(mode(138, 91, 23, 11, 5))),
        ];
        let result = f.refresher_reading(&settings, readings).refresh_recent_matches(DEFAULT_MATCH_SESSIONS, 3, NOW, &Cancel::new()).unwrap();

        assert_eq!(result.status, SessionStatsRefreshStatus::Updated);
        assert_eq!(f.queries(), 3);
        let s = f.store.state();
        assert_eq!(s.updated_deltas.len(), 1);
        assert_eq!(s.updated_deltas[0].1.ranked.kills, 18);
        assert_eq!(s.matches.len(), 1);
    }

    #[test]
    fn the_matches_refresh_does_not_wait_when_the_newest_session_already_moved() {
        let f = Fixture::new();
        f.identify_player("Player");
        let delta = CopsProfileDelta { season: SEASON, ranked: mode(18, 11, 3, 1, 0), ..Default::default() };
        let newest = f.seed(Some(baseline(120, 80, 10, 5)), 10, Some(delta));
        // The row that delta describes is already there too, so there is genuinely nothing to do.
        f.store.state().matches.push(auto_row(1, newest, "win", 18, 11, 3, "auto"));
        f.set_profile(Some(profile_after(mode(138, 91, 23, 11, 5))));
        let settings = f.settings();
        let result = f.refresher(&settings, false).refresh_recent_matches(DEFAULT_MATCH_SESSIONS, 3, NOW, &Cancel::new()).unwrap();

        // The delta and its row were already right, so it asks once and says so.
        assert_eq!(result.status, SessionStatsRefreshStatus::NoMovement);
        assert_eq!(f.queries(), 1);
        assert!(f.store.state().updated_deltas.is_empty());
    }

    #[test]
    fn the_matches_refresh_does_not_wait_for_another_players_reading_to_move() {
        // The newest session was recorded for player 1; Settings now tracks player 4242.
        let f = Fixture::new();
        f.identify_player("friend");
        f.seed(Some(CopsSeasonStats { user_id: 1, ..base() }), 10, None);
        f.set_profile(Some(profile_after(mode(4000, 3100, 900, 210, 150))));
        let settings = f.settings();
        let result =
            f.refresher(&settings, false).refresh_recent_matches(DEFAULT_MATCH_SESSIONS, 3, Duration::from_secs(5), &Cancel::new()).unwrap();

        assert_eq!(f.queries(), 1);
        assert_eq!(result.status, SessionStatsRefreshStatus::NoMovement);
        assert!(result.message.contains("different player"));
        assert!(!result.message.contains("no snapshot"));
        assert!(f.store.state().updated_deltas.is_empty());
    }

    #[test]
    fn the_matches_refresh_does_not_wait_for_a_newest_session_without_a_snapshot() {
        let f = Fixture::new();
        f.identify_player("Player");
        f.seed(None, 10, None);
        f.seed(Some(base()), 60, None);
        f.set_profile(Some(profile_after(mode(140, 80, 20, 10, 5))));
        let settings = f.settings();
        let result =
            f.refresher(&settings, false).refresh_recent_matches(DEFAULT_MATCH_SESSIONS, 3, Duration::from_secs(5), &Cancel::new()).unwrap();

        assert_eq!(f.queries(), 1);
        assert!(result.message.contains("no snapshot"));
    }

    #[test]
    fn the_matches_refresh_does_not_say_press_again_for_a_newest_session_of_another_player() {
        // Both sessions were recorded for player 1, and the older one moved by a ranked win;
        // Settings now tracks player 4242.
        let f = Fixture::new();
        f.identify_player("friend");
        f.seed(Some(CopsSeasonStats { user_id: 1, ..baseline(118, 91, 11, 5) }), 10, None);
        f.seed(Some(CopsSeasonStats { user_id: 1, ..baseline(100, 80, 10, 5) }), 60, None);
        f.set_profile(Some(profile_after(mode(4000, 3100, 900, 210, 150))));
        let settings = f.settings();
        let result = f.refresher(&settings, false).refresh_recent_matches(DEFAULT_MATCH_SESSIONS, 3, NOW, &Cancel::new()).unwrap();

        assert_eq!(result.status, SessionStatsRefreshStatus::Updated);
        assert!(result.message.contains("different player"));
        assert!(!result.message.contains("press again"));
    }

    #[test]
    fn the_matches_refresh_does_not_say_press_again_for_a_newest_session_without_a_snapshot() {
        let f = Fixture::new();
        f.identify_player("Player");
        f.seed(None, 10, None);
        f.seed(Some(baseline(118, 91, 11, 5)), 40, None);
        f.seed(Some(baseline(100, 80, 10, 5)), 70, None);
        f.set_profile(Some(profile_after(mode(140, 95, 25, 12, 5))));
        let settings = f.settings();
        let result = f.refresher(&settings, false).refresh_recent_matches(DEFAULT_MATCH_SESSIONS, 1, NOW, &Cancel::new()).unwrap();

        assert_eq!(result.status, SessionStatsRefreshStatus::Updated);
        assert!(result.message.contains("no snapshot"));
        assert!(!result.message.contains("press again"));
    }

    #[test]
    fn the_matches_refresh_never_credits_a_session_with_later_runs() {
        let f = Fixture::new();
        f.identify_player("Player");
        // The session after the older one has no snapshot, so the older run has no known end.
        f.seed(None, 10, None);
        let older = f.seed(Some(base()), 40, None);
        f.set_profile(Some(profile_after(mode(140, 80, 20, 10, 5))));
        let settings = f.settings();
        let result = f.refresher(&settings, false).refresh_recent_matches(DEFAULT_MATCH_SESSIONS, 1, NOW, &Cancel::new()).unwrap();

        assert_eq!(result.status, SessionStatsRefreshStatus::NoMovement);
        assert!(result.message.contains("no snapshot to measure against"));
        assert!(!f.store.state().updated_deltas.iter().any(|(id, _)| *id == older));
    }

    #[test]
    fn sessions_without_a_baseline_cannot_be_refreshed() {
        let f = Fixture::new();
        f.identify_player("Player");
        let id = f.seed(None, 30, None);
        f.set_profile(Some(profile_after(mode(118, 91, 23, 11, 5))));
        let settings = f.settings();
        let result = f.refresher(&settings, false).refresh(id, 1, NOW, &Cancel::new()).unwrap();

        assert_eq!(result.status, SessionStatsRefreshStatus::NoBaseline);
        assert_eq!(f.queries(), 0);
        assert!(f.store.state().updated_deltas.is_empty());
    }

    #[test]
    fn without_a_player_identity_there_is_nobody_to_ask() {
        let f = Fixture::new();
        let id = f.seed(Some(base()), 30, None);
        let settings = f.settings();
        let result = f.refresher(&settings, false).refresh(id, 1, NOW, &Cancel::new()).unwrap();

        assert_eq!(result.status, SessionStatsRefreshStatus::NoPlayerIdentity);
        assert_eq!(f.queries(), 0);
    }

    #[test]
    fn a_missing_session_is_reported_not_guessed() {
        let f = Fixture::new();
        f.identify_player("Player");
        let settings = f.settings();
        let result = f.refresher(&settings, false).refresh(77, 1, NOW, &Cancel::new()).unwrap();

        assert_eq!(result.status, SessionStatsRefreshStatus::SessionMissing);
        assert!(f.store.state().updated_deltas.is_empty());
    }

    #[test]
    fn a_single_match_the_automatic_pass_missed_becomes_a_row() {
        let f = Fixture::new();
        f.identify_player("Player");
        let id = f.seed(Some(base()), 30, None);
        f.set_profile(Some(profile_after(mode(118, 91, 23, 11, 5))));
        let settings = f.settings();
        let result = f.refresher(&settings, false).refresh(id, 1, NOW, &Cancel::new()).unwrap();

        assert_eq!(result.status, SessionStatsRefreshStatus::Updated);
        let s = f.store.state();
        assert_eq!(s.matches.len(), 1);
        let row = &s.matches[0];
        assert_eq!((row.session_id, row.mode.as_str(), row.result.as_str(), row.kills, row.source.as_str()), (Some(id), "ranked", "win", Some(18), "auto"));
    }

    #[test]
    fn an_existing_automatic_row_is_corrected_in_place() {
        let f = Fixture::new();
        f.identify_player("Player");
        let id = f.seed(Some(base()), 30, None);
        f.set_profile(Some(profile_after(mode(118, 91, 23, 11, 5))));
        // The automatic pass had already recorded a row for this session, with the wrong numbers.
        f.store.state().matches.push(auto_row(5, id, "loss", 1, 2, 3, "auto"));
        let settings = f.settings();
        let result = f.refresher(&settings, false).refresh(id, 1, NOW, &Cancel::new()).unwrap();

        assert_eq!(result.status, SessionStatsRefreshStatus::Updated);
        let s = f.store.state();
        assert_eq!(s.updated_matches.len(), 1);
        let c = &s.updated_matches[0];
        assert_eq!((c.id, c.result.as_str(), c.kills, c.deaths, c.assists), (5, "win", Some(18), Some(11), Some(3)));
        assert_eq!(s.matches.len(), 1);
    }

    #[test]
    fn hand_entered_rows_are_never_touched() {
        let f = Fixture::new();
        f.identify_player("Player");
        let id = f.seed(Some(base()), 30, None);
        f.set_profile(Some(profile_after(mode(118, 91, 23, 11, 5))));
        f.store.state().matches.push(auto_row(9, id, "win", 18, 11, 3, "manual"));
        let settings = f.settings();
        f.refresher(&settings, false).refresh(id, 1, NOW, &Cancel::new()).unwrap();

        let s = f.store.state();
        assert!(s.updated_matches.is_empty());
        assert_eq!(s.matches.len(), 1);
    }
}
