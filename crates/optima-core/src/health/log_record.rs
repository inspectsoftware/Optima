//! One log line with everything it carried (LogRecord.cs). 0.9.0 writes the log as one JSON object
//! per line, as `tracing-subscriber`'s JSON formatter writes it with the event's fields flattened:
//!
//! `{"timestamp":"2026-11-13T13:55:42.066859Z","level":"INFO","target":"optima_app::launch","message":"Launch started","code":"launch-start","profile":"Default"}`
//!
//! The fields Optima gives a meaning: `code` (the stable name the issue rules match, see
//! `log_rules`), `error` (an error's text, `error = %e`), `error_code` (the Optima error code of an
//! `Error::Optima`, which its `Display` does not carry) and `location` (where a panic happened).
//! Every other field is a property, shown in a report.

use indexmap::IndexMap;
use serde_json::Value;

use super::clock::at_offset;
use super::exception::ExceptionDetail;
use crate::crashes::LocalOffset;
use crate::json::Stamp;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

impl LogLevel {
    /// The level as the page shows it, which is also how the log writes it.
    pub fn text(self) -> &'static str {
        match self {
            Self::Trace => "TRACE",
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Self::Trace, Self::Debug, Self::Info, Self::Warn, Self::Error].into_iter().find(|l| l.text().eq_ignore_ascii_case(text.trim()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogRecord {
    pub timestamp: Stamp,
    pub level: LogLevel,
    /// The tracing target ("optima_app::launch"); empty for a line with none.
    pub source: String,
    /// The message as written, without the error. Values go in fields, so for a well-written call
    /// site this is the same on every line it writes (what C# called the template).
    pub message: String,
    /// The stable code the issue rules match ("restore-step-failed"); empty when the line has none.
    pub code: String,
    pub exception: Option<ExceptionDetail>,
    /// The line's other fields.
    pub properties: IndexMap<String, String>,
}

/// Fields of the formatter's own, or of spans, that are not the event's to show.
const META: &[&str] = &["timestamp", "level", "target", "message", "code", "error", "fields", "span", "spans", "threadName", "threadId", "filename", "line_number"];

fn text_of(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

impl LogRecord {
    pub fn new(timestamp: Stamp, level: LogLevel, source: &str, message: &str) -> Self {
        Self {
            timestamp,
            level,
            source: source.into(),
            message: message.into(),
            code: String::new(),
            exception: None,
            properties: IndexMap::new(),
        }
    }

    /// One line of the log file; none for a line that is not a JSON object with a known level.
    /// The timestamp is moved to the PC's offset, so every time shown is local.
    pub fn parse(line: &str, offset: LocalOffset) -> Option<Self> {
        // An IndexMap keeps the fields in the order the line has them.
        let mut fields: IndexMap<String, Value> = serde_json::from_str(line.trim()).ok()?;
        // Not flattened: the event's fields are under "fields".
        if let Some(Value::Object(inner)) = fields.shift_remove("fields") {
            for (k, v) in inner {
                fields.entry(k).or_insert(v);
            }
        }
        let get = |name: &str| fields.get(name).map(text_of).unwrap_or_default();
        let level = LogLevel::parse(&get("level"))?;
        let written = Stamp(get("timestamp"));
        let at = written.unix_ticks()?;
        let error = get("error");
        let exception =
            (!error.is_empty()).then(|| ExceptionDetail::from_log(&error, &get("error_code"), &get("location")));
        let properties = fields
            .iter()
            .filter(|(k, _)| !META.contains(&k.as_str()) && !k.starts_with("log."))
            .map(|(k, v)| (k.clone(), text_of(v)))
            .collect();
        Some(Self {
            timestamp: at_offset(at, offset(at)),
            level,
            source: get("target"),
            message: get("message"),
            code: get("code"),
            exception,
            properties,
        })
    }

    /// The last part of the source: "launch" for "optima_app::launch".
    pub fn short_source(&self) -> &str {
        self.source.rsplit("::").next().unwrap_or_default()
    }

    pub fn level_text(&self) -> &'static str {
        self.level.text()
    }

    /// The Optima error code the line is about: the error's own, else an `error_code` field.
    /// Empty when the line has neither.
    pub fn error_code(&self) -> &str {
        match &self.exception {
            Some(e) if !e.error_code.is_empty() => &e.error_code,
            _ => self.properties.get("error_code").map(String::as_str).unwrap_or_default(),
        }
    }

    /// The line as the log list shows it: the message, and the short form of the error. A
    /// message that already says what the error says is not followed by it a second time; a
    /// Windows error code always is, because the message never carries that.
    pub fn line(&self) -> String {
        match &self.exception {
            Some(e) if e.native_error_code.is_some() || !self.message.contains(&e.message) => {
                format!("{} ({})", self.message, e.summary())
            }
            _ => self.message.clone(),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::error::{Error, UserFriendlyError};
    use crate::health::exception::tests::win32;
    use crate::health::{LogReport, RedactionIdentity, ReportEnvironment};

    pub const AT: &str = "2026-10-05T22:09:08.968-04:00";

    fn alice() -> RedactionIdentity {
        RedactionIdentity::new("alice", "GAMING-PC")
    }

    fn build() -> ReportEnvironment {
        ReportEnvironment::new("0.7.5", "Microsoft Windows NT 10.0.26100.0")
    }

    pub fn line(level: LogLevel, message: &str, error: Option<Error>, source: &str, properties: &[(&str, &str)], seconds_earlier: i64) -> LogRecord {
        LogRecord {
            exception: error.as_ref().map(ExceptionDetail::capture),
            properties: properties.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            ..LogRecord::new(
                crate::health::clock::shifted(&Stamp(AT.into()), -seconds_earlier * crate::health::clock::TICKS_PER_SECOND),
                level,
                source,
                message,
            )
        }
    }

    fn simple(level: LogLevel, message: &str) -> LogRecord {
        line(level, message, None, "optima_core::launch::orchestrator", &[], 0)
    }

    /// The line the whole debugging center started from.
    fn the_launch_failure() -> LogRecord {
        line(
            LogLevel::Error,
            "Unexpected session failure during ApplyingPerformanceProfile",
            Some(win32(2, "PowerSetActiveScheme(8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c) failed")),
            "optima_core::launch::orchestrator",
            &[("phase", "ApplyingPerformanceProfile")],
            0,
        )
    }

    #[test]
    fn the_level_reads_as_the_page_shows_it() {
        for (level, expected) in [(LogLevel::Trace, "TRACE"), (LogLevel::Debug, "DEBUG"), (LogLevel::Info, "INFO"), (LogLevel::Warn, "WARN"), (LogLevel::Error, "ERROR")] {
            assert_eq!(simple(level, "x").level_text(), expected);
            assert_eq!(LogLevel::parse(expected), Some(level));
        }
    }

    #[test]
    fn the_list_shows_the_last_part_of_the_source_and_the_record_keeps_all_of_it() {
        let record = simple(LogLevel::Info, "x");

        assert_eq!(record.short_source(), "orchestrator");
        assert_eq!(record.source, "optima_core::launch::orchestrator");
        assert_eq!(line(LogLevel::Info, "Optima exited", None, "", &[], 0).short_source(), "");
    }

    #[test]
    fn the_line_carries_the_short_form_of_its_error() {
        assert_eq!(simple(LogLevel::Info, "plain").line(), "plain");
        assert!(
            the_launch_failure()
                .line()
                .starts_with("Unexpected session failure during ApplyingPerformanceProfile (Error: PowerSetActiveScheme(8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c) failed (Win32 2")
        );
    }

    #[test]
    fn a_message_that_already_says_what_the_error_says_is_not_followed_by_it_again() {
        let typed = Error::optima(UserFriendlyError::new("POWER_PLAN_UNAVAILABLE", "This PC does not offer that power plan", "Windows does not list it.", &[]));

        let record = line(
            LogLevel::Warn,
            "Session step skipped (POWER_PLAN_UNAVAILABLE): This PC does not offer that power plan",
            Some(typed),
            "optima_core::launch::orchestrator",
            &[],
            0,
        );

        assert_eq!(record.line(), "Session step skipped (POWER_PLAN_UNAVAILABLE): This PC does not offer that power plan");
    }

    #[test]
    fn a_windows_error_code_is_always_on_the_line() {
        let record = line(LogLevel::Error, "PowerSetActiveScheme failed", Some(win32(5, "PowerSetActiveScheme failed")), "x", &[], 0);

        assert!(record.line().starts_with("PowerSetActiveScheme failed (Error: PowerSetActiveScheme failed (Win32 5"));
    }

    #[test]
    fn the_error_code_comes_from_the_error_before_the_fields() {
        let typed = Error::optima(UserFriendlyError::new("VDD_NO_DISPLAY", "The virtual display did not appear", "It never attached.", &[]));
        let named = [("error_code", "LAUNCH_STEP_SKIPPED")];

        assert_eq!(line(LogLevel::Error, "Session failed", Some(typed), "x", &named, 0).error_code(), "VDD_NO_DISPLAY");
        assert_eq!(line(LogLevel::Warn, "Session step skipped", None, "x", &named, 0).error_code(), "LAUNCH_STEP_SKIPPED");
        assert_eq!(simple(LogLevel::Info, "nothing coded").error_code(), "");
    }

    #[test]
    fn an_export_line_has_its_date_its_full_source_and_its_whole_error() {
        let export = LogReport::format_export(&[line(LogLevel::Info, "Optima starting", None, "", &[], 0), the_launch_failure()], Some(&alice()));

        assert!(export.starts_with("2026-10-05 22:09:08.968 -04:00 [INFO] : Optima starting"), "{export}");
        assert!(export.contains(
            "2026-10-05 22:09:08.968 -04:00 [ERROR] optima_core::launch::orchestrator: Unexpected session failure during ApplyingPerformanceProfile"
        ));
        assert!(export.contains("PowerSetActiveScheme(8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c) failed (os error 2)"));
        assert!(export.contains("Win32 2: "));
    }

    #[test]
    fn an_export_is_redacted() {
        let record = simple(LogLevel::Warn, r"Could not read C:\Users\alice\AppData\Local\Optima\config.json on GAMING-PC, token=abc123");

        let export = LogReport::format_export(&[record], Some(&alice()));

        assert!(!export.to_lowercase().contains("alice"));
        assert!(!export.contains("GAMING-PC"));
        assert!(!export.contains("abc123"));
        assert!(export.contains(r"C:\Users\[user]\AppData\Local\Optima\config.json on [machine], token=[REDACTED]"));
    }

    #[test]
    fn a_report_stands_on_its_own() {
        let lead_up = [
            line(LogLevel::Info, "[Validating] Checking Google Play Games and Critical Ops…", None, "optima_core::launch::orchestrator", &[], 2),
            line(LogLevel::Info, "[ApplyingPerformanceProfile] Applying performance profile…", None, "optima_core::launch::orchestrator", &[], 1),
        ];

        let report = LogReport::format_report(&the_launch_failure(), &lead_up, &build(), Some(&alice()));

        // Which build on which Windows, when, and from where.
        assert!(report.starts_with("Optima 0.7.5 on Microsoft Windows NT 10.0.26100.0"));
        assert!(report.contains("2026-10-05 22:09:08.968 -04:00  ERROR  optima_core::launch::orchestrator"));
        // What Windows said: the part the original log line never had.
        assert!(report.contains("Windows error 2: "));
        // The whole error, the line's fields, and how it got there.
        assert!(report.contains("Exception:"));
        assert!(report.contains("  phase = ApplyingPerformanceProfile"));
        assert!(report.contains("Leading up to it:"));
        assert!(report.contains("22:09:06.968 INFO     orchestrator: [Validating] Checking Google Play Games and Critical Ops…"), "{report}");
        assert!(report.find("[Validating]") < report.find("[ApplyingPerformanceProfile] Applying"));
    }

    #[test]
    fn a_report_brings_the_guides_entry_for_a_known_code() {
        let record = line(
            LogLevel::Warn,
            "Session step skipped (POWER_PLAN_UNAVAILABLE): This PC does not offer that power plan",
            None,
            "x",
            &[("error_code", "POWER_PLAN_UNAVAILABLE")],
            0,
        );

        let report = LogReport::format_report(&record, &[], &build(), Some(&alice()));

        assert!(report.contains("[POWER_PLAN_UNAVAILABLE] This PC does not offer that power plan"));
        assert!(report.contains("How to fix:"));
        assert!(!report.contains("Leading up to it:"));
    }

    #[test]
    fn a_report_names_a_code_the_guide_does_not_know() {
        let record = line(LogLevel::Error, "Something new", None, "x", &[("error_code", "NOT_IN_THE_GUIDE")], 0);

        assert!(LogReport::format_report(&record, &[], &build(), Some(&alice())).contains("code: NOT_IN_THE_GUIDE"));
    }

    #[test]
    fn a_report_is_redacted() {
        let failed = Error::other(r"The process cannot access C:\Users\alice\AppData\Local\Optima\sessions.db");

        let report = LogReport::format_report(&line(LogLevel::Error, "Saving the session failed for alice", Some(failed), "x", &[], 0), &[], &build(), Some(&alice()));

        assert!(!report.to_lowercase().contains("alice"));
        assert!(report.contains(r"C:\Users\[user]\AppData\Local\Optima\sessions.db"));
    }

    #[test]
    fn a_line_of_the_new_log_format_is_read_with_its_fields() {
        let text = r#"{"timestamp":"2026-11-13T13:55:42.066859Z","level":"INFO","target":"optima_app::launch","message":"Launch started","code":"launch-start","profile":"Default","attempt":2}"#;

        let record = LogRecord::parse(text, |_| 120).unwrap();

        assert_eq!(record.timestamp.0, "2026-11-13T15:55:42.066859+02:00");
        assert_eq!((record.level, record.source.as_str(), record.message.as_str()), (LogLevel::Info, "optima_app::launch", "Launch started"));
        assert_eq!(record.code, "launch-start");
        assert_eq!(record.short_source(), "launch");
        assert_eq!(record.properties.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect::<Vec<_>>(), [("profile", "Default"), ("attempt", "2")]);
        assert_eq!(record.exception, None);
    }

    #[test]
    fn an_error_line_brings_its_error_its_code_and_where_it_came_from() {
        let text = r#"{"timestamp":"2026-11-13T13:55:42Z","level":"ERROR","target":"optima_app::launch","fields":{"message":"Session failed","code":"session-failed","error":"The virtual display did not appear","error_code":"VDD_NO_DISPLAY"},"span":{"name":"x"}}"#;

        let record = LogRecord::parse(text, |_| 0).unwrap();

        assert_eq!(record.level, LogLevel::Error);
        assert_eq!(record.message, "Session failed");
        assert_eq!(record.code, "session-failed");
        assert_eq!(record.error_code(), "VDD_NO_DISPLAY");
        assert_eq!(record.exception.as_ref().unwrap().message, "The virtual display did not appear");
        assert_eq!(record.line(), "Session failed (The virtual display did not appear)");
        assert_eq!(record.properties.keys().collect::<Vec<_>>(), ["error_code"]);
    }

    #[test]
    fn a_line_that_is_not_a_log_record_is_none() {
        for text in ["", "not json", "[1,2]", r#"{"level":"INFO","message":"no time"}"#, r#"{"timestamp":"2026-11-13T13:55:42Z","level":"LOUD"}"#] {
            assert_eq!(LogRecord::parse(text, |_| 0), None, "{text}");
        }
    }
}
