//! One thing that is wrong, however often it happened (Issue.cs). A failing call that is retried
//! every ten seconds writes a hundred log lines and is still one problem; the issue is that one
//! problem, with its first occurrence, its latest ones, and what the log said on the way in.

use super::LogRecord;
use crate::json::Stamp;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IssueSeverity {
    /// Worth knowing, nothing to do. Listed, never counted on the rail.
    Note,
    Warning,
    Error,
    Critical,
}

impl IssueSeverity {
    pub fn name(self) -> &'static str {
        match self {
            Self::Note => "Note",
            Self::Warning => "Warning",
            Self::Error => "Error",
            Self::Critical => "Critical",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IssueState {
    Open,
    /// A repair is running for it right now.
    Repairing,
    /// A repair ran and, where there is a check to prove it, the check passes. Kept on the list so
    /// what was done can be seen.
    Repaired,
    /// The next step is the player's: a repair that waits for a click, a restart, a prompt that was declined.
    NeedsUser,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    /// What makes two occurrences the same issue. Stable across runs, so an ignore holds.
    pub key: String,
    /// The error guide's code for it. Every issue has one, so every issue has an explanation.
    pub code: String,
    pub severity: IssueSeverity,
    pub title: String,
    /// What this occurrence said, as opposed to what the guide says about the code in general.
    pub detail: String,
    pub first_seen: Stamp,
    pub last_seen: Stamp,
    /// How many times the log reported it. An issue a check raised stays at one.
    pub count: u32,
    /// The first occurrence and the most recent few. Empty for an issue a check raised.
    pub evidence: Vec<LogRecord>,
    /// What the log said just before the first occurrence.
    pub lead_up: Vec<LogRecord>,
    pub state: IssueState,
    /// What was last done about it or what it is waiting for, in a sentence.
    pub repair_note: String,
}

impl Issue {
    pub fn new(key: &str, code: &str, severity: IssueSeverity, title: &str, seen: Stamp) -> Self {
        Self {
            key: key.into(),
            code: code.into(),
            severity,
            title: title.into(),
            detail: String::new(),
            first_seen: seen.clone(),
            last_seen: seen,
            count: 1,
            evidence: Vec::new(),
            lead_up: Vec::new(),
            state: IssueState::Open,
            repair_note: String::new(),
        }
    }

    /// Counted on the rail: more than a note, and not already repaired.
    pub fn needs_attention(&self) -> bool {
        self.severity >= IssueSeverity::Warning && self.state != IssueState::Repaired
    }
}
