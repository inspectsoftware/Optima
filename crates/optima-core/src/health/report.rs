//! The text forms of the log and of issues that leave the app (LogReport.cs, IssueReport.cs): a
//! line of the export, the report copied from a log line's detail pane, and an issue as text that
//! stands on its own. A report has to stand on its own, because the person who can fix the problem
//! is rarely at the PC it happened on: it carries the build, the full error with the code Windows
//! returned, what the error guide says about it, and the lines that led up to it. All of them are
//! redacted here, so no caller can forget to. Lines end in CRLF, as 0.8.8's did.

use std::fmt::Write;

use super::clock::{ticks, wall};
use super::{Issue, LogRecord, RedactionIdentity, redact};
use crate::models::error_catalog;

/// Which build on which Windows a report comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportEnvironment {
    pub app_version: String,
    /// `Environment.OSVersion.VersionString` ("Microsoft Windows NT 10.0.19044.0").
    pub os_version: String,
}

impl ReportEnvironment {
    pub fn new(app_version: &str, os_version: &str) -> Self {
        Self { app_version: app_version.into(), os_version: os_version.into() }
    }
}

const NL: &str = "\r\n";

fn redacted(text: &str, identity: Option<&RedactionIdentity>) -> String {
    match identity {
        Some(i) => redact(text, i),
        None => redact(text, &RedactionIdentity::current()),
    }
}

pub struct LogReport;

impl LogReport {
    pub fn format_export(records: &[LogRecord], identity: Option<&RedactionIdentity>) -> String {
        let mut text = String::new();
        for record in records {
            let _ = write!(text, "{} [{}] {}: {}{NL}", wall(&record.timestamp).full(), record.level_text(), record.source, record.message);
            if let Some(e) = &record.exception {
                let _ = write!(text, "{}{NL}", e.full_text);
            }
        }
        redacted(&text, identity)
    }

    pub fn format_report(record: &LogRecord, lead_up: &[LogRecord], environment: &ReportEnvironment, identity: Option<&RedactionIdentity>) -> String {
        let mut text = String::new();
        let _ = write!(text, "Optima {} on {}{NL}", environment.app_version, environment.os_version);
        let source = if record.source.is_empty() { "Optima" } else { &record.source };
        let _ = write!(text, "{}  {}  {source}{NL}", wall(&record.timestamp).full(), record.level_text());
        let _ = write!(text, "{}{NL}", record.message);

        if let Some(e) = &record.exception
            && let Some(native) = e.native_error_code
        {
            let _ = write!(text, "{NL}Windows error {native}: {}{NL}", e.native_error_text);
        }

        let code = record.error_code();
        if let Some(guide) = error_catalog::find(code) {
            let _ = write!(text, "{NL}{}{NL}", error_catalog::format_plaintext(guide));
        } else if !code.is_empty() {
            let _ = write!(text, "{NL}code: {code}{NL}");
        }

        if let Some(e) = &record.exception {
            let _ = write!(text, "{NL}Exception:{NL}{}{NL}", e.full_text);
        }

        if !record.properties.is_empty() {
            let _ = write!(text, "{NL}Arguments:{NL}");
            let mut fields: Vec<_> = record.properties.iter().collect();
            fields.sort_by(|a, b| a.0.cmp(b.0));
            for (name, value) in fields {
                let _ = write!(text, "  {name} = {value}{NL}");
            }
        }

        append_lead_up(&mut text, lead_up);
        redacted(text.trim_end(), identity)
    }
}

/// The lines before the one a report is about, one each, in the short form of the log list.
fn append_lead_up(text: &mut String, lead_up: &[LogRecord]) {
    if lead_up.is_empty() {
        return;
    }
    let _ = write!(text, "{NL}Leading up to it:{NL}");
    for earlier in lead_up {
        let _ = write!(
            text,
            "  {} {:<8} {}: {}{NL}",
            wall(&earlier.timestamp).time_millis(),
            earlier.level_text(),
            earlier.short_source(),
            earlier.line()
        );
    }
}

pub struct IssueReport;

impl IssueReport {
    /// An issue as text for the clipboard: what it is, how often and since when, what the error
    /// guide says, every kept occurrence with its whole error, and what led up to the first one.
    pub fn format(issue: &Issue, environment: &ReportEnvironment, identity: Option<&RedactionIdentity>) -> String {
        let mut text = String::new();
        let _ = write!(text, "Optima {} on {}{NL}", environment.app_version, environment.os_version);
        let _ = write!(text, "[{}] {}{NL}", issue.severity.name().to_uppercase(), issue.title);
        let seen = if issue.count == 1 { ", seen once".to_string() } else { format!(", seen {} times", issue.count) };
        let _ = write!(text, "code: {}{seen}, first {}", issue.code, wall(&issue.first_seen).full());
        if ticks(&issue.last_seen) != ticks(&issue.first_seen) {
            let _ = write!(text, ", last {}", wall(&issue.last_seen).full());
        }
        text.push_str(NL);
        if !issue.detail.is_empty() {
            let _ = write!(text, "{}{NL}", issue.detail);
        }

        if let Some(guide) = error_catalog::find(&issue.code) {
            let _ = write!(text, "{NL}{}{NL}", error_catalog::format_plaintext(guide));
        }

        if !issue.evidence.is_empty() {
            let kept = issue.evidence.len();
            if issue.count as usize > kept {
                let _ = write!(text, "{NL}Occurrences (the first and the latest {} of {}):{NL}", kept - 1, issue.count);
            } else {
                let _ = write!(text, "{NL}Occurrences:{NL}");
            }
            for record in &issue.evidence {
                let source = if record.source.is_empty() { "Optima" } else { &record.source };
                let _ = write!(text, "{} [{}] {source}: {}{NL}", wall(&record.timestamp).full(), record.level_text(), record.message);
                if let Some(e) = &record.exception {
                    let _ = write!(text, "{}{NL}", e.full_text);
                }
            }
        }

        append_lead_up(&mut text, &issue.lead_up);
        redacted(text.trim_end(), identity)
    }
}
