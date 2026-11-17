//! Optima.Core.Health: the debugging center. The log and the checks feed an issue list
//! (`IssueEngine`); a policy decides which repairs may run unasked (`policy`), a runner runs them
//! (`RepairRunner`); the crash marker says how the previous run ended; reports and exports leave
//! the app redacted.
//!
//! Wiring, in the app:
//! - a tracing layer turns every event into a `LogRecord` (or the log tail is read with
//!   `LogRecord::parse`) and hands it to `IssueEngine::ingest`;
//! - `IssueEngine::start`, then `scan(check_scope::STARTUP)` on a worker after `STARTUP_DELAY`;
//! - `IssueEngine::add_changed_handler` repaints the page and asks a worker to run
//!   `RepairRunner::evaluate`; the app also calls `evaluate` when the game closes, the window
//!   comes back or the auto-repair mode changes;
//! - the launch takes `HealthLaunchSupport` as its `abstractions::LaunchSupport`;
//! - `CrashMarker::begin` first thing at start, `record_fatal` from the panic hook, `end` on a
//!   normal exit.

pub mod checks;
pub mod clock;
pub mod crash_marker;
pub mod driver_latency;
pub mod engine;
pub mod exception;
pub mod issue;
pub mod launch_support;
pub mod log_record;
pub mod log_rules;
pub mod policy;
pub mod redactor;
pub mod repair;
pub mod repairs;
pub mod report;
pub mod runner;
pub mod state_file;

pub use crash_marker::{CrashMarker, FatalRecord, PreviousRun};
pub use driver_latency::{DriverLatency, DriverLatencyTally, driver_latency_scan};
pub use engine::IssueEngine;
pub use exception::ExceptionDetail;
pub use issue::{Issue, IssueSeverity, IssueState};
pub use launch_support::HealthLaunchSupport;
pub use log_record::{LogLevel, LogRecord};
pub use log_rules::IssueMatch;
pub use policy::{RepairDecision, RepairRequest, RepairStep, RepairVerdict};
pub use redactor::{RedactionIdentity, redact};
pub use repair::{RepairAction, RepairAttempt, RepairOutcome, RepairPlan, RepairResult, RepairTier, RepairTrigger, repair_catalog};
pub use report::{IssueReport, LogReport, ReportEnvironment};
pub use runner::{Announce, RepairEnvironment, RepairRunner};
pub use state_file::{IgnoredIssue, IssueStateData, IssueStateFile};

pub use crate::models::AutoRepairMode;
