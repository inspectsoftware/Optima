//! Keeps the list of what is wrong (IssueEngine.cs). It reads two things: every log record as it is
//! written (`ingest`), and the result of every check that is run (`report`, `scan`). Nobody has to
//! open the log to find out that something failed; the failure is on the list, once, with its
//! evidence, however many lines it wrote.
//!
//! It detects and lists. It changes nothing on the system.
//!
//! Driving it: `start` once (loads what the user decided in earlier runs), then `scan(STARTUP)` on
//! a worker `STARTUP_DELAY` later; `ingest` every log line (from the tracing layer, on whatever
//! thread logged it); `add_changed_handler` hears the list change, at most twice a second.
//!
//! Nothing here logs while the list's lock is held: the line would come straight back in through
//! `ingest` and wait on that same lock.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use indexmap::IndexMap;
use tracing::{info, warn};

use super::clock::{Clock, ticks};
use super::log_rules::{self, IssueMatch, UNCLASSIFIED};
use super::{IgnoredIssue, Issue, IssueSeverity, IssueState, IssueStateData, IssueStateFile, LogRecord, RepairAttempt};
use crate::abstractions::{DiagnosticCheck, Handler, check_scope};
use crate::error::{Cancel, Error, Result};
use crate::models::{DiagnosticResult, DiagnosticStatus, error_catalog};
use crate::text;

/// How many unrecognised errors are listed one by one. A storm of distinct failures past that is
/// counted under a single overflow issue instead of burying the list and the memory.
pub const MAX_UNCLASSIFIED: usize = 50;
pub const OVERFLOW_CODE: &str = "ISSUES_OVERFLOW";
/// How long after the app starts the startup checks should run: the app gets to finish starting first.
pub const STARTUP_DELAY: Duration = Duration::from_secs(6);
/// Changes are announced at most once per this long.
pub const NOTIFY_DELAY: Duration = Duration::from_millis(500);

/// How many log lines before an issue's first occurrence are kept with it.
const LEAD_UP_LINES: usize = 20;
/// The first occurrence is always kept; of the rest, the most recent this many.
const LATEST_OCCURRENCES: usize = 5;
/// How many repair attempts are remembered. The policy looks a day back; the page shows the latest.
const MAX_ATTEMPTS: usize = 200;

#[derive(Default)]
struct List {
    issues: IndexMap<String, Issue>,
    ignored: IndexMap<String, IgnoredIssue>,
    attempts: Vec<RepairAttempt>,
    recent: VecDeque<LogRecord>,
}

impl List {
    fn snapshot(&self) -> IssueStateData {
        IssueStateData { ignored: self.ignored.values().cloned().collect(), attempts: self.attempts.clone() }
    }
}

/// The `Changed` event, coalesced: whoever changes the list first in a burst arms one short-lived
/// timer thread, and the rest ride along.
struct Notifier {
    delay: Duration,
    shared: Arc<NotifyShared>,
}

#[derive(Default)]
struct NotifyShared {
    handlers: Mutex<Vec<Handler<()>>>,
    scheduled: AtomicBool,
}

impl NotifyShared {
    fn raise(&self) {
        self.scheduled.store(false, Ordering::SeqCst);
        for handler in self.handlers.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            handler(&());
        }
    }
}

impl Notifier {
    fn notify(&self) {
        if self.delay.is_zero() {
            self.shared.raise();
            return;
        }
        if !self.shared.scheduled.swap(true, Ordering::SeqCst) {
            let (shared, delay) = (self.shared.clone(), self.delay);
            std::thread::spawn(move || {
                std::thread::sleep(delay);
                shared.raise();
            });
        }
    }
}

pub struct IssueEngine {
    state: IssueStateFile,
    checks: Vec<Arc<dyn DiagnosticCheck>>,
    clock: Clock,
    notifier: Notifier,
    list: Mutex<List>,
    attempt_handlers: Mutex<Vec<Handler<RepairAttempt>>>,
}

impl IssueEngine {
    pub fn new(state: IssueStateFile, mut checks: Vec<Arc<dyn DiagnosticCheck>>, clock: Clock) -> Self {
        checks.sort_by_key(|c| c.order());
        Self {
            state,
            checks,
            clock,
            notifier: Notifier { delay: NOTIFY_DELAY, shared: Arc::default() },
            list: Mutex::default(),
            attempt_handlers: Mutex::default(),
        }
    }

    /// Changes are announced at most once per this long; zero announces each at once (tests).
    pub fn with_notify_delay(mut self, delay: Duration) -> Self {
        self.notifier.delay = delay;
        self
    }

    fn lock(&self) -> MutexGuard<'_, List> {
        self.list.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Hears that the list changed, on whatever thread noticed (a logging thread, or the notify
    /// timer's), not more often than a couple of times a second. Hand real work to a worker.
    pub fn add_changed_handler(&self, handler: Handler<()>) {
        self.notifier.shared.handlers.lock().unwrap_or_else(|e| e.into_inner()).push(handler);
    }

    /// Hears every repair that is written down, whoever ran it, on the thread that ran it.
    pub fn add_attempt_handler(&self, handler: Handler<RepairAttempt>) {
        self.attempt_handlers.lock().unwrap_or_else(|e| e.into_inner()).push(handler);
    }

    pub fn checks(&self) -> &[Arc<dyn DiagnosticCheck>] {
        &self.checks
    }

    /// The open issues, the most serious first and the most recent first among equals.
    pub fn issues(&self) -> Vec<Issue> {
        let mut issues: Vec<Issue> = self.lock().issues.values().cloned().collect();
        issues.sort_by(|a, b| b.severity.cmp(&a.severity).then_with(|| ticks(&b.last_seen).cmp(&ticks(&a.last_seen))));
        issues
    }

    pub fn ignored(&self) -> Vec<IgnoredIssue> {
        let mut ignored: Vec<IgnoredIssue> = self.lock().ignored.values().cloned().collect();
        ignored.sort_by_key(|i| std::cmp::Reverse(ticks(&i.at)));
        ignored
    }

    /// Loads what the user decided in earlier runs. The caller then runs `scan(STARTUP)` on a
    /// worker once the app has settled (`STARTUP_DELAY`).
    pub fn start(&self) {
        let saved = self.state.load();
        let mut list = self.lock();
        for ignored in saved.ignored {
            list.ignored.insert(ignored.key.clone(), ignored);
        }
        list.attempts.extend(saved.attempts);
    }

    /// Takes one log record. Called for every line on whatever thread wrote it, so the common case,
    /// a line that is not an issue, costs a comparison and a place in the lead-up buffer.
    pub fn ingest(&self, record: LogRecord) {
        let (changed, raised) = {
            let mut list = self.lock();
            let found = log_rules::classify(&record).filter(|m| !self.is_about_own_file(&record) && !list.ignored.contains_key(&m.key));
            let outcome = match found {
                Some(m) => (true, Self::record(&mut list, m, record.clone())),
                None => (false, None),
            };
            list.recent.push_back(record);
            while list.recent.len() > LEAD_UP_LINES {
                list.recent.pop_front();
            }
            outcome
        };
        if changed {
            self.announce(raised.as_ref());
        }
    }

    /// Takes the result of a check that stands for an issue. A failure opens the issue; a pass
    /// closes it, whichever way it was opened, because the check is the proof that it is gone.
    pub fn report(&self, result: &DiagnosticResult) {
        let Some(code) = result.issue_code.as_deref().filter(|c| !c.is_empty()) else { return };
        if result.status == DiagnosticStatus::Skipped {
            return;
        }

        let (changed, raised) = {
            let mut list = self.lock();
            if result.status == DiagnosticStatus::Pass {
                // A repair in progress, or one that just finished, keeps its card: the runner
                // decides what the pass means, and a repaired issue stays visible until dismissed.
                let closes = list.issues.get(code).is_some_and(|i| matches!(i.state, IssueState::Open | IssueState::NeedsUser));
                if closes {
                    list.issues.shift_remove(code);
                }
                (closes, None)
            } else if list.ignored.contains_key(code) {
                (false, None)
            } else {
                let now = (self.clock)();
                let reported = if result.status == DiagnosticStatus::Fail { IssueSeverity::Error } else { IssueSeverity::Warning };
                let detail = if result.recommended_fix.is_empty() {
                    result.reason.clone()
                } else {
                    format!("{} {}", result.reason, result.recommended_fix)
                };
                if let Some(open) = list.issues.get_mut(code) {
                    // A check that still fails is the same occurrence seen again, not another one.
                    // One that fails again after a repair is the issue back.
                    open.last_seen = now;
                    open.detail = detail;
                    if open.state == IssueState::Repaired {
                        open.state = IssueState::Open;
                    }
                    (true, None)
                } else {
                    let title = error_catalog::find(code).map_or(result.check_name.as_str(), |g| g.title);
                    let issue = Issue {
                        detail,
                        ..Issue::new(code, code, log_rules::severity_for(code, reported), title, now)
                    };
                    list.issues.insert(code.to_string(), issue.clone());
                    (true, Some(issue))
                }
            }
        };
        if changed {
            self.announce(raised.as_ref());
        }
    }

    /// Runs the checks of a scope (`check_scope::*`) and reports each result. A check that fails
    /// to run is skipped, not fatal; a cancel ends the scan with `Error::Cancelled`.
    pub fn scan(&self, scope: u8, cancel: &Cancel) -> Result<()> {
        for check in &self.checks {
            if scope != check_scope::ON_DEMAND && check.scope() & scope != scope {
                continue;
            }
            cancel.check()?;
            match check.run(cancel) {
                Ok(result) => self.report(&result),
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                // From this module, so the line is not read back in as an issue about the scan.
                Err(e) => warn!(check = check.name(), error = %e, "Check could not run"),
            }
        }
        Ok(())
    }

    /// Runs one check by name and reports its result. None when there is no such check or it
    /// could not run.
    pub fn run_check(&self, name: &str, cancel: &Cancel) -> Result<Option<DiagnosticResult>> {
        let Some(check) = self.checks.iter().find(|c| text::eq_ignore_case(c.name(), name)) else { return Ok(None) };
        match check.run(cancel) {
            Ok(result) => {
                self.report(&result);
                Ok(Some(result))
            }
            Err(Error::Cancelled) => Err(Error::Cancelled),
            Err(e) => {
                warn!(check = check.name(), error = %e, "Check could not run");
                Ok(None)
            }
        }
    }

    /// Where an issue stands with its repairs, and the sentence that says so on its card.
    pub fn set_state(&self, key: &str, state: IssueState, note: &str) {
        let changed = {
            let mut list = self.lock();
            match list.issues.get_mut(key) {
                Some(issue) if issue.state != state || issue.repair_note != note => {
                    issue.state = state;
                    issue.repair_note = note.to_string();
                    true
                }
                _ => false,
            }
        };
        if changed {
            self.notifier.notify();
        }
    }

    /// Every remembered repair attempt, oldest first.
    pub fn attempts(&self) -> Vec<RepairAttempt> {
        self.lock().attempts.clone()
    }

    pub fn record_attempt(&self, attempt: RepairAttempt) {
        let data = {
            let mut list = self.lock();
            list.attempts.push(attempt.clone());
            let over = list.attempts.len().saturating_sub(MAX_ATTEMPTS);
            list.attempts.drain(..over);
            list.snapshot()
        };
        // The history is part of what the page shows, so a new entry is a change like any other.
        self.notifier.notify();
        for handler in self.attempt_handlers.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            handler(&attempt);
        }
        self.state.save(&data);
    }

    /// Takes an issue off the list for now. It comes back if it happens again.
    pub fn dismiss(&self, key: &str) {
        let removed = self.lock().issues.shift_remove(key).is_some();
        if removed {
            self.notifier.notify();
        }
    }

    /// Takes an issue off the list for good: it is not raised again, in this run or a later one.
    pub fn ignore(&self, key: &str) {
        let data = {
            let mut list = self.lock();
            let title = list.issues.shift_remove(key).map_or_else(|| key.to_string(), |i| i.title);
            list.ignored.insert(key.to_string(), IgnoredIssue { key: key.into(), title, at: (self.clock)() });
            list.snapshot()
        };
        self.notifier.notify();
        self.state.save(&data);
    }

    pub fn stop_ignoring(&self, key: &str) {
        let data = {
            let mut list = self.lock();
            if list.ignored.shift_remove(key).is_none() {
                return;
            }
            list.snapshot()
        };
        self.notifier.notify();
        self.state.save(&data);
    }

    /// Says in the log that an issue was raised, then tells the listeners.
    fn announce(&self, raised: Option<&Issue>) {
        if let Some(issue) = raised {
            info!(code = "issue-raised", issue = %issue.code, severity = issue.severity.name(), title = %issue.title, "Issue raised");
        }
        self.notifier.notify();
    }

    /// The issue when this record opened it; none when it was one more occurrence of an open one.
    fn record(list: &mut List, mut found: IssueMatch, record: LogRecord) -> Option<Issue> {
        if !list.issues.contains_key(&found.key)
            && found.code == UNCLASSIFIED
            && list.issues.values().filter(|i| i.code == UNCLASSIFIED).count() >= MAX_UNCLASSIFIED
        {
            let title = error_catalog::find(OVERFLOW_CODE).map_or("More errors than the list can show", |g| g.title);
            found = IssueMatch {
                key: OVERFLOW_CODE.into(),
                code: OVERFLOW_CODE.into(),
                severity: IssueSeverity::Error,
                title: title.into(),
                detail: found.detail,
            };
        }

        if let Some(open) = list.issues.get_mut(&found.key) {
            // The first occurrence stays; behind it, the most recent few.
            let mut later: Vec<LogRecord> = open.evidence.iter().skip(1).cloned().collect();
            later.push(record.clone());
            let skip = later.len().saturating_sub(LATEST_OCCURRENCES);
            let first = open.evidence.first().cloned();
            open.evidence = first.into_iter().chain(later.into_iter().skip(skip)).collect();
            open.count += 1;
            open.last_seen = record.timestamp;
            open.detail = found.detail;
            // It happened again after it was repaired: it is open again, and the next rung is due.
            if open.state == IssueState::Repaired {
                open.state = IssueState::Open;
            }
            return None;
        }

        let issue = Issue {
            detail: found.detail,
            lead_up: list.recent.iter().cloned().collect(),
            evidence: vec![record.clone()],
            ..Issue::new(&found.key, &found.code, found.severity, &found.title, record.timestamp)
        };
        list.issues.insert(found.key, issue.clone());
        Some(issue)
    }

    /// The store that keeps this engine's own file logs when that file is damaged. Raising an
    /// issue about it would have the engine saving, and failing to save, a list about itself.
    fn is_about_own_file(&self, record: &LogRecord) -> bool {
        record.properties.get("path").is_some_and(|p| text::eq_ignore_case(p, &self.state.path().display().to_string()))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;
    use crate::configuration::JsonStore;
    use crate::configuration::store::tests::TempDir;
    use crate::error::UserFriendlyError;
    use crate::health::clock::{TICKS_PER_MINUTE, shifted};
    use crate::health::exception::tests::win32;
    use crate::health::{ExceptionDetail, IssueReport, LogLevel, RedactionIdentity, ReportEnvironment};
    use crate::json::Stamp;

    pub const AT: &str = "2026-10-05T22:09:08-04:00";

    /// A settable clock for the tests.
    #[derive(Clone)]
    pub struct TestClock(pub Arc<Mutex<Stamp>>);

    impl TestClock {
        pub fn at(text: &str) -> Self {
            Self(Arc::new(Mutex::new(Stamp(text.into()))))
        }
        pub fn now(&self) -> Stamp {
            self.0.lock().unwrap().clone()
        }
        pub fn advance(&self, by: i64) {
            let mut now = self.0.lock().unwrap();
            *now = shifted(&now, by);
        }
        pub fn clock(&self) -> Clock {
            let me = self.clone();
            Arc::new(move || me.now())
        }
    }

    type CheckRun = Box<dyn Fn(&Cancel) -> Result<DiagnosticResult> + Send + Sync>;

    pub struct FakeCheck {
        pub name: String,
        pub scope: u8,
        pub runs: AtomicUsize,
        pub run: CheckRun,
    }

    impl FakeCheck {
        pub fn new(name: &str, scope: u8, run: impl Fn(&Cancel) -> Result<DiagnosticResult> + Send + Sync + 'static) -> Arc<Self> {
            Arc::new(Self { name: name.into(), scope, runs: AtomicUsize::new(0), run: Box::new(run) })
        }
        pub fn runs(&self) -> usize {
            self.runs.load(Ordering::SeqCst)
        }
    }

    impl DiagnosticCheck for FakeCheck {
        fn name(&self) -> &str {
            &self.name
        }
        fn order(&self) -> i32 {
            1
        }
        fn scope(&self) -> u8 {
            self.scope
        }
        fn run(&self, cancel: &Cancel) -> Result<DiagnosticResult> {
            self.runs.fetch_add(1, Ordering::SeqCst);
            (self.run)(cancel)
        }
    }

    pub fn result(status: DiagnosticStatus, code: Option<&str>, reason: &str, fix: &str) -> DiagnosticResult {
        DiagnosticResult {
            reason: reason.into(),
            recommended_fix: fix.into(),
            issue_code: code.map(String::from),
            ..DiagnosticResult::new("Critical Ops", status)
        }
    }

    pub fn failing(code: &str) -> DiagnosticResult {
        result(DiagnosticStatus::Fail, Some(code), "it is broken", "")
    }

    struct Fixture {
        dir: TempDir,
        store: Arc<JsonStore>,
        clock: TestClock,
        announced: Arc<AtomicUsize>,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                dir: TempDir::new("issues"),
                store: Arc::new(JsonStore::new()),
                clock: TestClock::at("2026-10-05T22:00:00-04:00"),
                announced: Arc::default(),
            }
        }

        fn issues_file(&self) -> std::path::PathBuf {
            self.dir.0.join("issues.json")
        }

        /// A run of the app: a new engine over the same file. It is not started, so nothing of
        /// the earlier runs is loaded until a test starts it.
        fn new_run(&self, checks: Vec<Arc<dyn DiagnosticCheck>>) -> IssueEngine {
            let engine = IssueEngine::new(IssueStateFile::new(self.store.clone(), self.issues_file()), checks, self.clock.clock())
                .with_notify_delay(Duration::ZERO);
            let announced = self.announced.clone();
            engine.add_changed_handler(Box::new(move |_| {
                announced.fetch_add(1, Ordering::SeqCst);
            }));
            engine
        }

        fn announced(&self) -> usize {
            self.announced.load(Ordering::SeqCst)
        }
    }

    pub fn coded(level: LogLevel, code: &str, message: &str, error: Option<Error>, source: &str) -> LogRecord {
        LogRecord {
            code: code.into(),
            exception: error.as_ref().map(ExceptionDetail::capture),
            ..LogRecord::new(Stamp(AT.into()), level, source, message)
        }
    }

    const SESSIONS: &str = "optima_app::pages::sessions";

    fn error(code: &str, message: &str) -> LogRecord {
        coded(LogLevel::Error, code, message, None, SESSIONS)
    }

    fn info(message: &str) -> LogRecord {
        coded(LogLevel::Info, "", message, None, "optima_core::launch::orchestrator")
    }

    fn restore_failed() -> LogRecord {
        error("restore-step-failed", "Failed restoring a setting, continuing with remaining restore steps")
    }

    #[test]
    fn an_error_in_the_log_becomes_an_issue_with_what_led_up_to_it() {
        let f = Fixture::new();
        let engine = f.new_run(vec![]);
        engine.ingest(info("[Validating] Checking Google Play Games and Critical Ops…"));
        engine.ingest(info("[ApplyingPerformanceProfile] Applying performance profile…"));

        engine.ingest(LogRecord {
            properties: [("what".to_string(), "power plan".to_string())].into_iter().collect(),
            ..restore_failed()
        });

        let issues = engine.issues();
        assert_eq!(issues.len(), 1);
        let issue = &issues[0];
        assert_eq!(issue.code, "RESTORE_STEP_FAILED");
        assert_eq!(issue.title, "A system setting could not be put back");
        assert_eq!(issue.count, 1);
        assert_eq!(issue.evidence.len(), 1);
        assert_eq!(issue.lead_up.len(), 2);
        assert!(issue.lead_up[0].message.contains("[Validating]"));
        assert!(issue.needs_attention());
    }

    #[test]
    fn a_repeated_error_is_one_issue_with_its_first_and_its_latest_occurrences() {
        let f = Fixture::new();
        let engine = f.new_run(vec![]);
        for i in 1..=20 {
            engine.ingest(LogRecord {
                properties: [("attempt".to_string(), i.to_string())].into_iter().collect(),
                ..coded(LogLevel::Error, "", "Saving the session failed", Some(Error::other("the table is locked")), SESSIONS)
            });
        }

        let issues = engine.issues();
        assert_eq!(issues.len(), 1);
        let issue = &issues[0];
        assert_eq!(issue.count, 20);
        // Twenty lines, six kept: the first, because it is closest to the cause, and the latest five.
        let attempts: Vec<&str> = issue.evidence.iter().map(|r| r.properties["attempt"].as_str()).collect();
        assert_eq!(attempts, ["1", "16", "17", "18", "19", "20"]);
        assert!(issue.detail.contains("the table is locked"));
    }

    #[test]
    fn a_storm_stays_bounded() {
        let f = Fixture::new();
        let engine = f.new_run(vec![]);
        for i in 0..MAX_UNCLASSIFIED + 40 {
            // Every one a different call site.
            engine.ingest(error("", &format!("Failure number {i} in the storm")));
        }

        let issues = engine.issues();
        assert_eq!(issues.len(), MAX_UNCLASSIFIED + 1);
        let overflow: Vec<&Issue> = issues.iter().filter(|i| i.code == OVERFLOW_CODE).collect();
        assert_eq!(overflow.len(), 1);
        assert_eq!(overflow[0].count, 40);
        assert_eq!(overflow[0].title, "More errors than the list can show");
    }

    #[test]
    fn the_engines_own_logs_never_open_issues() {
        let f = Fixture::new();
        let engine = f.new_run(vec![]);

        engine.ingest(coded(LogLevel::Error, "", "Check could not run", None, "optima_core::health::engine"));
        engine.ingest(coded(LogLevel::Error, "", "The issue state could not be saved", None, "optima_core::health::state_file"));

        assert!(engine.issues().is_empty());
        assert_eq!(f.announced(), 0);
    }

    #[test]
    fn a_damaged_issue_file_does_not_raise_an_issue_about_itself() {
        let f = Fixture::new();
        let engine = f.new_run(vec![]);
        let corrupt = |path: &std::path::Path| LogRecord {
            properties: [("path".to_string(), path.display().to_string())].into_iter().collect(),
            ..coded(LogLevel::Error, "settings-corrupt", "corrupt JSON; renamed aside, using defaults", None, "optima_core::configuration::store")
        };

        engine.ingest(corrupt(&f.issues_file()));
        assert!(engine.issues().is_empty());

        // Any other file being damaged is exactly what the issue is for.
        engine.ingest(corrupt(&f.dir.0.join("config.json")));
        let issues = engine.issues();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].code, "SETTINGS_CORRUPT");
    }

    #[test]
    fn a_failing_check_opens_an_issue_and_a_passing_one_closes_it() {
        let f = Fixture::new();
        let engine = f.new_run(vec![]);

        engine.report(&result(
            DiagnosticStatus::Fail,
            Some("GAME_NOT_FOUND"),
            "Critical Ops is not installed in Google Play Games.",
            "Open Google Play Games and install Critical Ops.",
        ));

        let issues = engine.issues();
        assert_eq!(issues.len(), 1);
        let issue = &issues[0];
        assert_eq!(issue.severity, IssueSeverity::Error);
        assert_eq!(issue.title, "Critical Ops is not installed in Google Play Games");
        assert_eq!(issue.detail, "Critical Ops is not installed in Google Play Games. Open Google Play Games and install Critical Ops.");
        assert!(issue.evidence.is_empty());

        engine.report(&result(DiagnosticStatus::Pass, Some("GAME_NOT_FOUND"), "because", ""));
        assert!(engine.issues().is_empty());
    }

    #[test]
    fn a_passing_check_closes_an_issue_the_log_opened() {
        let f = Fixture::new();
        let engine = f.new_run(vec![]);
        let typed = Error::optima(UserFriendlyError::new("GAME_NOT_FOUND", "Critical Ops is not installed in Google Play Games", "Detection found nothing.", &[]));
        engine.ingest(coded(LogLevel::Error, "", "Session failed", Some(typed), SESSIONS));
        assert_eq!(engine.issues().len(), 1);

        // The check is the proof that it is gone, whichever way the issue came in.
        engine.report(&result(DiagnosticStatus::Pass, Some("GAME_NOT_FOUND"), "because", ""));

        assert!(engine.issues().is_empty());
    }

    #[test]
    fn a_check_that_keeps_failing_is_the_same_occurrence_seen_again() {
        let f = Fixture::new();
        let engine = f.new_run(vec![]);
        engine.report(&result(DiagnosticStatus::Warning, Some("HELPER_MISSING"), "missing", ""));
        let first = f.clock.now();
        f.clock.advance(10 * TICKS_PER_MINUTE);

        engine.report(&result(DiagnosticStatus::Warning, Some("HELPER_MISSING"), "still missing", ""));

        let issues = engine.issues();
        assert_eq!(issues.len(), 1);
        let issue = &issues[0];
        assert_eq!(issue.count, 1);
        assert_eq!(issue.first_seen, first);
        assert_eq!(issue.last_seen, f.clock.now());
        assert_eq!(issue.detail, "still missing");
        assert_eq!(issue.severity, IssueSeverity::Warning);
    }

    #[test]
    fn a_result_without_an_issue_code_is_advice_and_stays_off_the_list() {
        let f = Fixture::new();
        let engine = f.new_run(vec![]);

        engine.report(&result(DiagnosticStatus::Warning, None, "Fastest active display runs at 60 Hz.", ""));
        engine.report(&result(DiagnosticStatus::Skipped, Some("GAME_NOT_FOUND"), "because", ""));

        assert!(engine.issues().is_empty());
    }

    #[test]
    fn a_note_is_listed_and_does_not_ask_for_attention() {
        let f = Fixture::new();
        let engine = f.new_run(vec![]);

        engine.report(&result(DiagnosticStatus::Warning, Some("POWER_PLAN_UNAVAILABLE"), "This PC does not offer High performance.", ""));

        let issue = &engine.issues()[0];
        assert_eq!(issue.severity, IssueSeverity::Note);
        assert!(!issue.needs_attention());
    }

    #[test]
    fn a_dismissed_issue_comes_back_when_it_happens_again() {
        let f = Fixture::new();
        let engine = f.new_run(vec![]);
        engine.ingest(restore_failed());

        engine.dismiss("RESTORE_STEP_FAILED");
        assert!(engine.issues().is_empty());

        engine.ingest(restore_failed());
        let issues = engine.issues();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].count, 1);
    }

    #[test]
    fn an_ignored_issue_stays_away_in_the_next_run_too() {
        let f = Fixture::new();
        let engine = f.new_run(vec![]);
        engine.ingest(restore_failed());

        engine.ignore("RESTORE_STEP_FAILED");
        engine.ingest(restore_failed());
        assert!(engine.issues().is_empty());
        let ignored = engine.ignored();
        assert_eq!(ignored.len(), 1);
        assert_eq!(ignored[0].title, "A system setting could not be put back");

        let next_run = f.new_run(vec![]);
        next_run.start();
        next_run.ingest(restore_failed());
        next_run.report(&failing("RESTORE_STEP_FAILED"));
        assert!(next_run.issues().is_empty());
        assert_eq!(next_run.ignored().len(), 1);
    }

    #[test]
    fn an_issue_that_is_no_longer_ignored_is_raised_again() {
        let f = Fixture::new();
        let engine = f.new_run(vec![]);
        engine.ingest(restore_failed());
        engine.ignore("RESTORE_STEP_FAILED");

        engine.stop_ignoring("RESTORE_STEP_FAILED");
        engine.ingest(restore_failed());

        assert_eq!(engine.issues().len(), 1);
        assert!(engine.ignored().is_empty());

        let next_run = f.new_run(vec![]);
        next_run.start();
        assert!(next_run.ignored().is_empty());
    }

    #[test]
    fn the_most_serious_issue_is_first_and_the_most_recent_first_among_equals() {
        let f = Fixture::new();
        let engine = f.new_run(vec![]);
        engine.report(&result(DiagnosticStatus::Warning, Some("POWER_PLAN_UNAVAILABLE"), "because", ""));
        engine.ingest(LogRecord { timestamp: f.clock.now(), ..restore_failed() });
        engine.ingest(LogRecord {
            timestamp: shifted(&f.clock.now(), TICKS_PER_MINUTE),
            ..error("settings-corrupt", "corrupt JSON; renamed aside, using defaults")
        });
        engine.ingest(error("unhandled-exception", "panicked"));

        let codes: Vec<String> = engine.issues().into_iter().map(|i| i.code).collect();
        assert_eq!(codes, ["OPTIMA_CRASHED", "SETTINGS_CORRUPT", "RESTORE_STEP_FAILED", "POWER_PLAN_UNAVAILABLE"]);
    }

    #[test]
    fn every_change_to_the_list_is_announced() {
        let f = Fixture::new();
        let engine = f.new_run(vec![]);

        engine.ingest(info("nothing to see"));
        assert_eq!(f.announced(), 0);

        engine.ingest(restore_failed());
        engine.report(&failing("GAME_NOT_FOUND"));
        engine.report(&result(DiagnosticStatus::Pass, Some("GAME_NOT_FOUND"), "because", ""));
        engine.dismiss("RESTORE_STEP_FAILED");
        // Nothing left to dismiss or to close: nothing changed, nothing announced.
        engine.dismiss("RESTORE_STEP_FAILED");
        engine.report(&result(DiagnosticStatus::Pass, Some("GAME_NOT_FOUND"), "because", ""));

        assert_eq!(f.announced(), 4);
    }

    #[test]
    fn changes_in_a_burst_are_announced_once() {
        let f = Fixture::new();
        let engine = IssueEngine::new(IssueStateFile::new(f.store.clone(), f.issues_file()), vec![], f.clock.clock())
            .with_notify_delay(Duration::from_millis(100));
        let announced = f.announced.clone();
        engine.add_changed_handler(Box::new(move |_| {
            announced.fetch_add(1, Ordering::SeqCst);
        }));

        for i in 0..10 {
            engine.ingest(error("", &format!("failure {i}")));
        }
        assert_eq!(f.announced(), 0);
        std::thread::sleep(Duration::from_millis(600));

        assert_eq!(f.announced(), 1);
    }

    #[test]
    fn a_scan_at_startup_runs_only_the_checks_that_may_run_unasked() {
        let f = Fixture::new();
        let quiet = FakeCheck::new("Disk Space", check_scope::STARTUP, |_| Ok(failing("DISK_SPACE_LOW")));
        let asked = FakeCheck::new("Optima Overhead", check_scope::ON_DEMAND, |_| Ok(failing("HELPER_MISSING")));
        let engine = f.new_run(vec![quiet.clone(), asked.clone()]);

        engine.scan(check_scope::STARTUP, &Cancel::new()).unwrap();

        assert_eq!((quiet.runs(), asked.runs()), (1, 0));
        assert_eq!(engine.issues().iter().map(|i| i.code.as_str()).collect::<Vec<_>>(), ["DISK_SPACE_LOW"]);

        // Asked for from the page, every check runs.
        engine.scan(check_scope::ON_DEMAND, &Cancel::new()).unwrap();
        assert_eq!((quiet.runs(), asked.runs()), (2, 1));
        assert_eq!(engine.issues().len(), 2);
    }

    #[test]
    fn a_check_that_fails_to_run_does_not_stop_the_scan() {
        let f = Fixture::new();
        let broken = FakeCheck::new("Virtualization", check_scope::STARTUP, |_| Err(Error::other("WMI is not answering")));
        let fine = FakeCheck::new("Disk Space", check_scope::STARTUP, |_| Ok(failing("DISK_SPACE_LOW")));
        let engine = f.new_run(vec![broken, fine]);

        engine.scan(check_scope::STARTUP, &Cancel::new()).unwrap();

        assert_eq!(engine.issues().iter().map(|i| i.code.as_str()).collect::<Vec<_>>(), ["DISK_SPACE_LOW"]);
    }

    #[test]
    fn an_issue_copies_as_a_report_that_stands_on_its_own() {
        let f = Fixture::new();
        let engine = f.new_run(vec![]);
        engine.ingest(info("[ApplyingPerformanceProfile] Applying performance profile…"));
        engine.ingest(coded(
            LogLevel::Error,
            "restore-step-failed",
            "Failed restoring power plan, continuing with remaining restore steps",
            Some(win32(5, r"PowerSetActiveScheme failed for C:\Users\alice\plan")),
            "optima_core::recovery",
        ));

        let report = IssueReport::format(
            &engine.issues()[0],
            &ReportEnvironment::new("0.7.5", "Microsoft Windows NT 10.0.26100.0"),
            Some(&RedactionIdentity::new("alice", "GAMING-PC")),
        );

        assert!(report.starts_with("Optima 0.7.5 on Microsoft Windows NT 10.0.26100.0"));
        assert!(report.contains("[ERROR] A system setting could not be put back"));
        assert!(report.contains("code: RESTORE_STEP_FAILED, seen once, first 2026-10-05 22:09:08.000 -04:00"), "{report}");
        assert!(report.contains("How to fix:"));
        assert!(report.contains("Occurrences:"));
        assert!(report.contains("Win32 5: "));
        assert!(report.contains("Leading up to it:"));
        assert!(report.contains("[ApplyingPerformanceProfile]"));
        assert!(!report.to_lowercase().contains("alice"));
    }
}
