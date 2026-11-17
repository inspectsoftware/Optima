//! Turns public-profile readings around a game run into the session's stat delta and, when the delta
//! holds exactly one match of a mode, an attributable match row (SessionStatsEnricher.cs).

use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use tracing::{debug, info, warn};

use super::{CopsPlayerProfile, CopsProfileDelta, FetchProfile, extract_auto_matches};
use crate::abstractions::SessionStore;
use crate::configuration::SettingsService;
use crate::error::{Cancel, Result};
use crate::json::Stamp;
use crate::monitoring::presence::{GamePresence, GamePresenceService};

/// How long after the game exits the profile is read again: the API needs a moment for the match.
pub const SETTLE_DELAY: Duration = Duration::from_secs(4);

/// The match window opens this long before the run started.
const WINDOW_LEAD_TICKS: i64 = 2 * 60 * 10_000_000;

/// Who the start snapshot was taken for, so the end of the run reads the same player even when
/// Settings tracked someone else in the meantime. `at` is unix ticks.
struct StartSnapshot {
    profile: CopsPlayerProfile,
    at: i64,
    ign: String,
    account_id: Option<i64>,
}

struct Inner {
    settings: Arc<SettingsService<'static>>,
    store: Arc<dyn SessionStore>,
    fetch_profile: FetchProfile<'static>,
    start_snapshot: Mutex<Option<StartSnapshot>>,
    settle_delay: Duration,
}

/// Dropping it is the C# Dispose: the presence handlers it added do nothing any more.
pub struct SessionStatsEnricher {
    inner: Arc<Inner>,
    subscribed: Mutex<bool>,
}

impl SessionStatsEnricher {
    pub fn new(settings: Arc<SettingsService<'static>>, store: Arc<dyn SessionStore>, fetch_profile: FetchProfile<'static>) -> Self {
        Self::with_settle_delay(settings, store, fetch_profile, SETTLE_DELAY)
    }

    fn with_settle_delay(
        settings: Arc<SettingsService<'static>>,
        store: Arc<dyn SessionStore>,
        fetch_profile: FetchProfile<'static>,
        settle_delay: Duration,
    ) -> Self {
        let inner = Inner { settings, store, fetch_profile, start_snapshot: Mutex::new(None), settle_delay };
        Self { inner: Arc::new(inner), subscribed: Mutex::new(false) }
    }

    /// Listens to the presence edges (once). The work runs on threads of its own, off the poll loop.
    pub fn start(&self, presence: &GamePresenceService) {
        let mut subscribed = self.subscribed.lock().unwrap();
        if *subscribed {
            return;
        }
        let inner = Arc::downgrade(&self.inner);
        presence.add_presence_handler(Box::new(move |change| {
            if change.current == GamePresence::InGame && change.previous != GamePresence::InGame {
                let (inner, at) = (inner.clone(), change.at);
                std::thread::spawn(move || run(&inner, |i| i.snapshot_start(at)));
            }
        }));
        let inner = Arc::downgrade(&self.inner);
        presence.add_exit_handler(Box::new(move |_| {
            let inner = inner.clone();
            std::thread::spawn(move || run(&inner, Inner::enrich));
        }));
        *subscribed = true;
    }
}

fn run(inner: &Weak<Inner>, work: impl FnOnce(&Inner)) {
    if let Some(inner) = inner.upgrade() {
        work(&inner);
    }
}

impl Inner {
    fn snapshot_start(&self, at: i64) {
        let settings = match self.settings.get() {
            Ok(s) => s,
            Err(e) => return debug!(error = %e, "Start-of-run profile snapshot failed"),
        };
        if settings.player_ign.trim().is_empty() && !settings.player_account_id.is_some_and(|id| id > 0) {
            return;
        }
        if let Some(profile) = (self.fetch_profile)(&settings.player_ign, settings.player_account_id, &Cancel::new()) {
            debug!("Start-of-run profile snapshot taken for {}", profile.name);
            *self.start_snapshot.lock().unwrap() =
                Some(StartSnapshot { profile, at, ign: settings.player_ign, account_id: settings.player_account_id });
        }
    }

    fn enrich(&self) {
        if let Err(e) = self.try_enrich() {
            warn!(error = %e, "Session stat enrichment failed");
        }
    }

    fn try_enrich(&self) -> Result<()> {
        let Some(start) = self.start_snapshot.lock().unwrap().take() else { return Ok(()) };

        std::thread::sleep(self.settle_delay);
        let after = (self.fetch_profile)(&start.ign, start.account_id, &Cancel::new());
        let delta = CopsProfileDelta::between(Some(&start.profile), after.as_ref()).filter(|d| !d.is_zero());

        let window_start = Stamp::from_unix_ticks(start.at - WINDOW_LEAD_TICKS);
        // The start-of-run snapshot is stored even when nothing moved yet: the settle delay is short
        // and the public API often publishes a finished match a little later, so the Sessions page
        // needs the baseline to re-ask and fill the gap in.
        let session_id = self.store.attach_stats(delta.as_ref(), start.profile.snapshot().as_ref(), &window_start)?;
        let session = session_id.map_or("none".to_string(), |id| id.to_string());
        let Some(delta) = delta else {
            debug!("No stat movement during this run (session: {session})");
            return Ok(());
        };

        let r = delta.ranked;
        info!("Session stats delta recorded (session: {session}): ranked {}/{}/{} {}W-{}L", r.kills, r.deaths, r.assists, r.wins, r.losses);
        for m in extract_auto_matches(&delta, Some(Stamp::from_unix_ticks(start.at)), session_id) {
            self.store.save_match(&m)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;
    use crate::abstractions::{ProcessMonitor, SessionEndBoundary, TrackedProcess};
    use crate::configuration::store::tests::TempDir;
    use crate::configuration::{AppPaths, JsonStore};
    use crate::models::{AppSettings, GameRuntimeState, MatchRecord, SessionRecord};
    use crate::stats::{CopsModeStats, CopsSeasonStats};

    fn delta(ranked: CopsModeStats, casual: CopsModeStats) -> CopsProfileDelta {
        CopsProfileDelta { season: 12, ranked, casual, custom: CopsModeStats::ZERO }
    }

    fn mode(kills: i64, deaths: i64, assists: i64, wins: i64, losses: i64) -> CopsModeStats {
        CopsModeStats { kills, deaths, assists, wins, losses }
    }

    const MINUTE: i64 = 60 * 10_000_000;
    /// 2026-08-30 21:00 UTC.
    const STARTED: i64 = 1_788_123_600 * 10_000_000;

    fn started() -> Option<Stamp> {
        Some(Stamp::from_unix_ticks(STARTED))
    }

    #[test]
    fn single_ranked_win_becomes_one_auto_match() {
        let matches = extract_auto_matches(&delta(mode(18, 11, 3, 1, 0), CopsModeStats::ZERO), started(), Some(7));

        assert_eq!(matches.len(), 1);
        let m = &matches[0];
        assert_eq!((m.mode.as_str(), m.result.as_str()), ("ranked", "win"));
        assert_eq!((m.kills, m.deaths, m.assists), (Some(18), Some(11), Some(3)));
        assert_eq!(m.session_id, Some(7));
        assert_eq!(m.source, "auto");
    }

    #[test]
    fn single_loss_is_a_loss() {
        let matches = extract_auto_matches(&delta(mode(9, 14, 2, 0, 1), CopsModeStats::ZERO), started(), None);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].result, "loss");
    }

    #[test]
    fn multi_match_sessions_produce_no_auto_rows() {
        // Three ranked matches in one sitting: k/d cannot be attributed per match.
        assert!(extract_auto_matches(&delta(mode(50, 40, 9, 2, 1), CopsModeStats::ZERO), started(), Some(3)).is_empty());
    }

    #[test]
    fn ranked_and_casual_singles_both_extract() {
        let matches = extract_auto_matches(&delta(mode(18, 11, 3, 1, 0), mode(12, 8, 4, 0, 1)), started(), Some(5));

        assert_eq!(matches.len(), 2);
        assert!(matches.iter().any(|m| m.mode == "ranked" && m.result == "win"));
        assert!(matches.iter().any(|m| m.mode == "casual" && m.result == "loss"));
    }

    #[test]
    fn zero_delta_extracts_nothing() {
        assert!(extract_auto_matches(&delta(CopsModeStats::ZERO, CopsModeStats::ZERO), started(), None).is_empty());
    }

    fn profile(user_id: i64, kills: i64, wins: i64) -> CopsPlayerProfile {
        CopsPlayerProfile {
            user_id,
            name: format!("p{user_id}"),
            level: 40,
            seasons: vec![CopsSeasonStats {
                season: 12,
                ranked: mode(kills, 80, 20, wins, 5),
                casual: CopsModeStats::ZERO,
                custom: CopsModeStats::ZERO,
                user_id: 0,
            }],
            ..Default::default()
        }
    }

    #[test]
    fn two_different_players_have_no_delta() {
        assert_eq!(CopsProfileDelta::between(Some(&profile(1, 100, 5)), Some(&profile(2, 4000, 210))), None);
        // An id that is not known (a snapshot stored before ids were kept) still measures.
        let d = CopsProfileDelta::between(Some(&profile(0, 100, 5)), Some(&profile(2, 118, 6))).unwrap();
        assert_eq!(d.ranked.kills, 18);
    }

    struct NoProcesses;

    impl ProcessMonitor for NoProcesses {
        fn tracked_processes(&self) -> Result<Vec<TrackedProcess>> {
            Ok(Vec::new())
        }
        fn game_state(&self) -> Result<GameRuntimeState> {
            Ok(GameRuntimeState::NotRunning)
        }
        fn wait_for_game_start(&self, _: Duration, _: &Cancel) -> Result<Option<i32>> {
            Ok(None)
        }
        fn wait_for_game_exit(&self, _: &Cancel) -> Result<()> {
            Ok(())
        }
    }

    type Attached = (Option<CopsProfileDelta>, Option<CopsSeasonStats>, Stamp);

    /// Launch/Fakes.cs FakeSessionStore, the parts the enricher uses.
    #[derive(Default)]
    struct FakeStore {
        attached: Mutex<Vec<Attached>>,
        matches: Mutex<Vec<MatchRecord>>,
    }

    impl SessionStore for FakeStore {
        fn initialize(&self) -> Result<()> {
            Ok(())
        }
        fn save_session(&self, _: &SessionRecord) -> Result<i64> {
            Ok(1)
        }
        fn sessions(&self, _: usize) -> Result<Vec<SessionRecord>> {
            Ok(Vec::new())
        }
        fn sessions_by_profile(&self, _: &str) -> Result<Vec<SessionRecord>> {
            Ok(Vec::new())
        }
        fn sessions_by_ids(&self, _: &[i64]) -> Result<Vec<SessionRecord>> {
            Ok(Vec::new())
        }
        fn attach_stats(&self, delta: Option<&CopsProfileDelta>, baseline: Option<&CopsSeasonStats>, window_start: &Stamp) -> Result<Option<i64>> {
            self.attached.lock().unwrap().push((delta.copied(), baseline.copied(), window_start.clone()));
            Ok(Some(1))
        }
        fn update_stats_delta(&self, _: i64, _: &CopsProfileDelta) -> Result<bool> {
            Ok(true)
        }
        fn session_end_boundary(&self, _: i64) -> Result<SessionEndBoundary> {
            Ok(SessionEndBoundary { has_next_session: false, baseline: None })
        }
        fn save_match(&self, record: &MatchRecord) -> Result<i64> {
            let mut m = self.matches.lock().unwrap();
            m.push(record.clone());
            Ok(m.len() as i64)
        }
        fn update_match(&self, _: &MatchRecord) -> Result<()> {
            Ok(())
        }
        fn delete_match(&self, _: i64) -> Result<()> {
            Ok(())
        }
        fn matches(&self, _: usize) -> Result<Vec<MatchRecord>> {
            Ok(self.matches.lock().unwrap().clone())
        }
    }

    fn wait_for(condition: impl Fn() -> bool) {
        for _ in 0..300 {
            if condition() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("timed out");
    }

    #[test]
    fn tracking_someone_else_during_a_run_still_measures_the_player_who_started_it() {
        let dir = TempDir::new("enrich");
        let paths: &'static AppPaths = Box::leak(Box::new(AppPaths::new(&dir.0)));
        paths.ensure_created().unwrap();
        let settings = Arc::new(SettingsService::new(paths, Box::leak(Box::new(JsonStore::new()))));
        settings.save(AppSettings { player_ign: "me".into(), player_account_id: Some(1), ..Default::default() }).unwrap();
        let store = Arc::new(FakeStore::default());
        let fetched = Arc::new(Mutex::new(Vec::new()));
        let my_readings = Mutex::new(VecDeque::from([profile(1, 100, 5), profile(1, 118, 6)]));
        let seen = fetched.clone();
        let fetch: FetchProfile<'static> = Box::new(move |_, id, _| {
            seen.lock().unwrap().push(id);
            Some(if id == Some(1) { my_readings.lock().unwrap().pop_front().unwrap() } else { profile(2, 4000, 210) })
        });

        let presence = GamePresenceService::new(Arc::new(NoProcesses));
        let enricher = SessionStatsEnricher::with_settle_delay(settings.clone(), store.clone(), fetch, Duration::from_millis(10));
        enricher.start(&presence);

        presence.apply_state(GameRuntimeState::Running, STARTED);
        wait_for(|| fetched.lock().unwrap().len() == 1);
        // Mid-run, Settings tracks a friend, which is what Track writes.
        settings.update(|s| AppSettings { player_ign: "friend".into(), player_account_id: Some(2), ..s }).unwrap();
        presence.apply_state(GameRuntimeState::NotRunning, STARTED + 20 * MINUTE);
        wait_for(|| !store.matches.lock().unwrap().is_empty());

        assert_eq!(*fetched.lock().unwrap(), [Some(1), Some(1)]);
        let attached = store.attached.lock().unwrap();
        assert_eq!(attached.len(), 1);
        let (delta, baseline, window_start) = &attached[0];
        assert_eq!(delta.unwrap().ranked.kills, 18);
        assert_eq!(baseline.unwrap().user_id, 1);
        assert_eq!(window_start.unix_ticks(), Some(STARTED - 2 * MINUTE));
        let matches = store.matches.lock().unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].kills, Some(18));
        assert_eq!(matches[0].started_at, started());
    }

    #[test]
    fn a_dropped_enricher_does_nothing_more() {
        let presence = GamePresenceService::new(Arc::new(NoProcesses));
        let dir = TempDir::new("enrich-drop");
        let paths: &'static AppPaths = Box::leak(Box::new(AppPaths::new(&dir.0)));
        let settings = Arc::new(SettingsService::new(paths, Box::leak(Box::new(JsonStore::new()))));
        let fetched = Arc::new(Mutex::new(0));
        let seen = fetched.clone();
        let fetch: FetchProfile<'static> = Box::new(move |_, _, _| {
            *seen.lock().unwrap() += 1;
            None
        });
        settings.save(AppSettings { player_ign: "me".into(), ..Default::default() }).unwrap();
        let enricher = SessionStatsEnricher::new(settings, Arc::new(FakeStore::default()), fetch);
        enricher.start(&presence);
        drop(enricher);

        presence.apply_state(GameRuntimeState::Running, STARTED);
        std::thread::sleep(Duration::from_millis(100));

        assert_eq!(*fetched.lock().unwrap(), 0);
    }
}
