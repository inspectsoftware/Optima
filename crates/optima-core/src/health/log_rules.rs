//! Which log records are issues (LogRuleTable.cs). Pure, so every rule is a test.
//!
//! The rules go from specific to general. A line from a known place (a crash handler, the restore
//! path) carries the `code` field that place writes, and is the issue that place stands for. A
//! line that names an Optima error code (its error's, or an `error_code` field) is that code. And
//! any error nothing claims is still an issue, UNCLASSIFIED, with everything it carried: no rule
//! set knows every fault, so the promise is not that every fault is recognised but that no error
//! goes by unlisted.
//!
//! 0.8.8 matched the start of each message's template. 0.9.0 matches a stable `code` field
//! instead, so rewording a message never breaks a rule. `RULES` is the list of codes the app's log
//! calls must write, and where each one is written.

use super::{IssueSeverity, LogLevel, LogRecord};
use crate::models::error_catalog;
use crate::text;

/// The engine's own target. Its lines never become issues, or one bad line would feed itself.
pub const OWN_TARGET: &str = "optima_core::health";

pub const UNCLASSIFIED: &str = "UNCLASSIFIED";

/// What a log record turns out to be: which issue, how serious, and what to call it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueMatch {
    pub key: String,
    pub code: String,
    pub severity: IssueSeverity,
    pub title: String,
    pub detail: String,
}

/// One rule: the `code` a log line carries, and the issue it raises.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogRule {
    /// The value of the line's `code` field (kebab-case).
    pub code: &'static str,
    /// The error guide's code of the issue it raises.
    pub issue_code: &'static str,
    pub severity: IssueSeverity,
    /// The code covers many unrelated failures (any background task, any unexpected error), so the
    /// issue is one per place it came from rather than one for the lot.
    pub per_call_site: bool,
    /// Where 0.8.8 wrote the line, and what it said: the call site that must write this code.
    pub written_by: &'static str,
}

const fn rule(code: &'static str, issue_code: &'static str, severity: IssueSeverity, per_call_site: bool, written_by: &'static str) -> LogRule {
    LogRule { code, issue_code, severity, per_call_site, written_by }
}

pub const RULES: &[LogRule] = &[
    rule("unhandled-ui-exception", "OPTIMA_CRASHED", IssueSeverity::Critical, false,
        "App.xaml.cs:667 \"Unhandled UI exception\" (a failure on the UI thread)"),
    rule("unhandled-exception", "OPTIMA_CRASHED", IssueSeverity::Critical, false,
        "App.xaml.cs:107 \"Unhandled AppDomain exception\" (0.9.0: the panic hook)"),
    rule("previous-run-fatal", "PREVIOUS_RUN_CRASHED", IssueSeverity::Error, false,
        "App.xaml.cs:450 \"The previous run of Optima ended on a fatal error at {At}, on {Origin}: {Summary}\""),
    rule("previous-run-unclean", "UNCLEAN_EXIT", IssueSeverity::Note, false,
        "App.xaml.cs:455 \"The previous run of Optima ({Version}, started {StartedAt}) did not shut down normally\""),
    rule("background-task-failed", "BACKGROUND_TASK_FAILED", IssueSeverity::Error, true,
        "App.xaml.cs:111 \"Unobserved task exception\" (0.9.0: a worker thread's failure)"),
    rule("restore-step-failed", "RESTORE_STEP_FAILED", IssueSeverity::Error, false,
        "Recovery/RecoveryService.cs:176 \"Failed restoring {What}, continuing with remaining restore steps\""),
    rule("emergency-restore-failed", "RESTORE_STEP_FAILED", IssueSeverity::Error, false,
        "App.xaml.cs:710 \"Emergency restore timed out ...\" and :715 \"Emergency restore failed ...\""),
    rule("settings-recovered", "SETTINGS_RECOVERED", IssueSeverity::Note, false,
        "Configuration/JsonStore.cs:223 \"Corrupt JSON at {Path}; recovered from the backup of the previous save\" (configuration::store)"),
    rule("settings-corrupt", "SETTINGS_CORRUPT", IssueSeverity::Error, false,
        "Configuration/JsonStore.cs:210 \"Corrupt JSON at {Path}; renaming aside and using defaults\" (configuration::store)"),
    rule("helper-missing", "HELPER_MISSING", IssueSeverity::Error, false,
        "Platform.Windows/Elevation/ElevationBrokerClient.cs:99 \"Elevated helper not found at {Path}\""),
    rule("shield-missing", "SHIELD_MISSING", IssueSeverity::Error, false,
        "Protection/ShieldLoader.cs:156 \"Optima Shield is missing from {Path}\""),
    rule("session-failed-unexpectedly", "UNEXPECTED", IssueSeverity::Error, true,
        "Launch/LaunchOrchestrator.cs:374 \"Unexpected session failure during {Phase}\""),
    rule("session-task-faulted", "UNEXPECTED", IssueSeverity::Error, true,
        "App/ViewModels/PlayViewModel.cs:409 \"Session task faulted\""),
    rule("detection-pattern", "DETECTION_PATTERN_UNSUPPORTED", IssueSeverity::Warning, false,
        "detection::engine rule_pattern / rule_patterns (new in 0.9.0, already written): a detection.json pattern Rust regex cannot compile"),
];

/// Codes whose weight is not the weight of the line that reported them. A power plan the PC
/// does not offer is logged as a warning, and is something to know rather than something wrong.
const CODE_SEVERITY: &[(&str, IssueSeverity)] = &[
    ("POWER_PLAN_UNAVAILABLE", IssueSeverity::Note),
    ("UNCLEAN_EXIT", IssueSeverity::Note),
    // Settings of Windows that cost frame rate but are the player's to choose, not faults.
    ("MEMORY_INTEGRITY_ON", IssueSeverity::Note),
    ("HYPERVISOR_SCHEDULER_NOT_ROOT", IssueSeverity::Note),
    // A driver call past 500 us is worth knowing; only past a millisecond is it the issue.
    ("DRIVER_LATENCY_ELEVATED", IssueSeverity::Note),
];

/// Every code a rule or a check can raise, for the test that holds the guide to them.
pub fn codes() -> Vec<&'static str> {
    let mut codes: Vec<&'static str> = Vec::new();
    for code in RULES.iter().map(|r| r.issue_code) {
        if !codes.contains(&code) {
            codes.push(code);
        }
    }
    codes.extend([
        UNCLASSIFIED,
        "ISSUES_OVERFLOW",
        "VIRTUALIZATION_OFF",
        "HYPERVISOR_OFF",
        "DISK_SPACE_LOW",
        "VDD_RESTORE_PENDING",
        "MEMORY_INTEGRITY_ON",
        "HYPERVISOR_SCHEDULER_NOT_ROOT",
        "DRIVER_LATENCY_HIGH",
        "DRIVER_LATENCY_ELEVATED",
    ]);
    codes
}

/// The weight an issue of this code has, whoever reported it and at whatever level.
pub fn severity_for(code: &str, reported: IssueSeverity) -> IssueSeverity {
    CODE_SEVERITY.iter().find(|(c, _)| text::eq_ignore_case(c, code)).map_or(reported, |(_, s)| *s)
}

pub fn classify(record: &LogRecord) -> Option<IssueMatch> {
    if record.level < LogLevel::Warn || record.source.starts_with(OWN_TARGET) {
        return None;
    }

    if let Some(rule) = RULES.iter().find(|r| !record.code.is_empty() && r.code == record.code) {
        return Some(matched(rule.issue_code, rule.severity, record, rule.per_call_site));
    }

    // A line that names its own code: a typed error, or a step that was skipped.
    let code = record.error_code();
    if !code.is_empty() {
        let reported = if record.level >= LogLevel::Error { IssueSeverity::Error } else { IssueSeverity::Warning };
        return Some(matched(code, reported, record, false));
    }

    // A warning nobody claims is a line in the log. An error nobody claims is still an issue.
    (record.level >= LogLevel::Error).then(|| matched(UNCLASSIFIED, IssueSeverity::Error, record, true))
}

fn matched(code: &str, reported: IssueSeverity, record: &LogRecord, per_call_site: bool) -> IssueMatch {
    let guide = error_catalog::find(code);
    // The unclassified have no title of their own; what the line said is the only name they have.
    let title = match guide {
        Some(g) if code != UNCLASSIFIED => g.title.to_string(),
        _ => shorten(&record.message, 140),
    };
    IssueMatch {
        key: if per_call_site { call_site_key(code, record) } else { code.to_string() },
        code: code.to_string(),
        severity: severity_for(code, reported),
        title,
        detail: record.line(),
    }
}

/// The same place failing the same way is the same issue, whatever values the line carried: the
/// key is made of the message (values go in fields) and where the error came from, never of the
/// fields.
fn call_site_key(code: &str, record: &LogRecord) -> String {
    let (kind, frame) = record.exception.as_ref().map_or(("", ""), |e| (e.type_name.as_str(), e.top_frame.as_str()));
    [code, &record.source, &record.message, kind, frame].join("|")
}

fn shorten(text: &str, length: usize) -> String {
    let line = text.split(['\r', '\n']).next().unwrap_or_default();
    if line.chars().count() <= length {
        line.to_string()
    } else {
        line.chars().take(length - 1).chain(['…']).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{Error, UserFriendlyError};
    use crate::health::ExceptionDetail;
    use crate::health::exception::tests::win32;
    use crate::health::log_record::tests::AT;
    use crate::json::Stamp;

    /// A log line as the app writes it: a message, the rule's code, an error, the fields.
    pub fn line(level: LogLevel, message: &str, code: &str, error: Option<Error>, source: &str) -> LogRecord {
        LogRecord {
            code: code.into(),
            exception: error.as_ref().map(ExceptionDetail::capture),
            ..LogRecord::new(Stamp(AT.into()), level, source, message)
        }
    }

    const PAGE: &str = "optima_app::pages::player_stats";

    /// An error from a given place, as a panic or a worker's failure records it.
    fn from_place(message: &str, location: &str) -> LogRecord {
        LogRecord {
            code: "background-task-failed".into(),
            exception: Some(ExceptionDetail::from_log(message, "", location)),
            ..LogRecord::new(Stamp(AT.into()), LogLevel::Error, "optima_app", "A background task failed")
        }
    }

    #[test]
    fn a_line_below_a_warning_is_never_an_issue() {
        for level in [LogLevel::Trace, LogLevel::Debug, LogLevel::Info] {
            assert_eq!(classify(&line(level, "panicked", "unhandled-exception", None, PAGE)), None);
        }
    }

    #[test]
    fn a_warning_nobody_claims_stays_a_line_in_the_log() {
        assert_eq!(classify(&line(LogLevel::Warn, "Global hotkey is already in use", "", None, PAGE)), None);
    }

    #[test]
    fn every_error_nobody_claims_becomes_an_unclassified_issue() {
        let m = classify(&line(LogLevel::Error, "Page initialization failed", "", Some(Error::other("no such table")), PAGE)).unwrap();

        assert_eq!(m.code, UNCLASSIFIED);
        assert_eq!(m.severity, IssueSeverity::Error);
        // It has no title of its own; what the line said is the only name it has.
        assert_eq!(m.title, "Page initialization failed");
        assert!(m.detail.contains("no such table"));
    }

    #[test]
    fn the_same_call_site_collapses_to_one_issue() {
        let first = classify(&LogRecord {
            properties: [("page".to_string(), "SESSIONS".to_string())].into_iter().collect(),
            ..line(LogLevel::Error, "Page initialization failed", "", Some(Error::other("first time")), PAGE)
        });
        let second = classify(&LogRecord {
            properties: [("page".to_string(), "DISPLAY".to_string())].into_iter().collect(),
            ..line(LogLevel::Error, "Page initialization failed", "", Some(Error::other("second time")), PAGE)
        });

        // Different pages, different errors: the same line of code failing the same way.
        assert_eq!(first.unwrap().key, second.unwrap().key);
    }

    #[test]
    fn different_places_are_different_issues() {
        let here = classify(&from_place("x", "src/stats.rs:10")).unwrap();
        let elsewhere = classify(&from_place("x", "src/news.rs:99")).unwrap();

        assert_eq!(here.code, "BACKGROUND_TASK_FAILED");
        assert_eq!(elsewhere.code, "BACKGROUND_TASK_FAILED");
        assert_ne!(here.key, elsewhere.key);
    }

    #[test]
    fn a_line_that_names_its_code_is_that_code() {
        let typed = classify(&line(
            LogLevel::Error,
            "Session failed",
            "",
            Some(Error::optima(UserFriendlyError::new("VDD_NO_DISPLAY", "The virtual display did not appear", "It never attached.", &[]))),
            PAGE,
        ))
        .unwrap();
        let named = classify(&LogRecord {
            properties: [("error_code".to_string(), "LAUNCH_STEP_SKIPPED".to_string())].into_iter().collect(),
            ..line(LogLevel::Warn, "Session step skipped", "launch-step-skipped", None, PAGE)
        })
        .unwrap();

        assert_eq!((typed.key.as_str(), typed.code.as_str(), typed.severity), ("VDD_NO_DISPLAY", "VDD_NO_DISPLAY", IssueSeverity::Error));
        // The guide's title, not the log line's wording.
        assert_eq!(typed.title, "The virtual display did not appear");
        assert_eq!((named.code.as_str(), named.severity), ("LAUNCH_STEP_SKIPPED", IssueSeverity::Warning));
    }

    #[test]
    fn a_power_plan_the_pc_does_not_offer_is_a_note_not_a_problem() {
        let m = classify(&LogRecord {
            properties: [("error_code".to_string(), "POWER_PLAN_UNAVAILABLE".to_string())].into_iter().collect(),
            ..line(LogLevel::Warn, "Session step skipped", "launch-step-skipped", None, PAGE)
        })
        .unwrap();

        // Logged as a warning, and on a Modern Standby PC it is logged every session. A list that
        // carried it as a warning would never be empty there.
        assert_eq!(m.severity, IssueSeverity::Note);
    }

    #[test]
    fn the_launch_failure_that_started_this_is_recognised() {
        let m = classify(&line(
            LogLevel::Error,
            "Unexpected session failure",
            "session-failed-unexpectedly",
            Some(win32(2, "PowerSetActiveScheme(8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c) failed")),
            "optima_core::launch::orchestrator",
        ))
        .unwrap();

        assert_eq!(m.code, "UNEXPECTED");
        assert_eq!(m.title, "Something went wrong during the session");
        assert!(m.detail.contains("(Win32 2"));
    }

    #[test]
    fn a_line_from_a_known_place_is_the_code_that_place_stands_for() {
        for (level, code, issue, severity) in [
            (LogLevel::Error, "unhandled-ui-exception", "OPTIMA_CRASHED", IssueSeverity::Critical),
            (LogLevel::Error, "unhandled-exception", "OPTIMA_CRASHED", IssueSeverity::Critical),
            (LogLevel::Error, "previous-run-fatal", "PREVIOUS_RUN_CRASHED", IssueSeverity::Error),
            (LogLevel::Warn, "previous-run-unclean", "UNCLEAN_EXIT", IssueSeverity::Note),
            (LogLevel::Error, "restore-step-failed", "RESTORE_STEP_FAILED", IssueSeverity::Error),
            (LogLevel::Warn, "emergency-restore-failed", "RESTORE_STEP_FAILED", IssueSeverity::Error),
            (LogLevel::Error, "settings-corrupt", "SETTINGS_CORRUPT", IssueSeverity::Error),
            (LogLevel::Warn, "settings-recovered", "SETTINGS_RECOVERED", IssueSeverity::Note),
            (LogLevel::Error, "helper-missing", "HELPER_MISSING", IssueSeverity::Error),
            (LogLevel::Error, "shield-missing", "SHIELD_MISSING", IssueSeverity::Error),
            (LogLevel::Warn, "detection-pattern", "DETECTION_PATTERN_UNSUPPORTED", IssueSeverity::Warning),
        ] {
            let m = classify(&line(level, "whatever the message says", code, None, PAGE)).unwrap();

            assert_eq!((m.code.as_str(), m.key.as_str(), m.severity), (issue, issue, severity), "{code}");
        }
    }

    #[test]
    fn an_unsupported_detection_pattern_tells_the_player_the_built_in_rule_is_used() {
        // What detection::engine writes for a pattern Rust's regex cannot compile.
        let record = LogRecord {
            exception: Some(ExceptionDetail::from_log("look-around, including look-ahead and look-behind, is not supported", "", "")),
            properties: [("pattern".to_string(), "^(?!Steam).*$".to_string())].into_iter().collect(),
            ..line(LogLevel::Warn, "detection.json pattern not supported; using the built-in rule", "detection-pattern", None, "optima_core::detection::engine")
        };

        let m = classify(&record).unwrap();

        assert_eq!(m.code, "DETECTION_PATTERN_UNSUPPORTED");
        assert!(m.title.contains("detection.json"));
        assert!(m.detail.contains("look-around"));
        let guide = error_catalog::find(&m.code).unwrap();
        assert!(guide.what_happened.contains("built-in"));
    }

    #[test]
    fn the_engines_own_lines_are_never_read_back_in() {
        let own = line(LogLevel::Error, "Check could not run", "", None, "optima_core::health::engine");

        assert_eq!(classify(&own), None);
    }

    #[test]
    fn every_code_a_rule_can_raise_is_in_the_guide() {
        let missing: Vec<&str> = codes().into_iter().filter(|c| error_catalog::find(c).is_none()).collect();

        assert!(missing.is_empty(), "issue codes without a guide entry: {missing:?}");
    }

    #[test]
    fn every_rule_has_its_own_kebab_case_code_and_says_where_it_is_written() {
        for (i, r) in RULES.iter().enumerate() {
            assert!(r.code.chars().all(|c| c.is_ascii_lowercase() || c == '-'), "{}", r.code);
            assert!(RULES[..i].iter().all(|o| o.code != r.code), "{} twice", r.code);
            assert!(!r.written_by.is_empty());
        }
    }
}
