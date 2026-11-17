//! The log (Logging/ and App.xaml.cs's Serilog setup). One `tracing` subscriber of our own that does
//! three things with each event: writes it as a JSON line with its fields flattened to
//! `logs\optima-YYYYMMDD.log` (the format optima_core::health::LogRecord reads, see its docs),
//! hands it to a reader (the issue engine) on the thread that logged it, and keeps the latest lines
//! for the log console and DEBUG's Log tab. tracing-subscriber's JSON layer would need a second
//! visitor for the in-app half; one small subscriber is less.
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use optima_core::health::{LogLevel, LogRecord};
use optima_core::json::{Stamp, unix_ticks_now};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::subscriber::Interest;
use tracing::{Event, Level, Metadata, Subscriber};

/// How many lines the in-app list keeps, and how far past that it may grow before a trim (a trim
/// per arriving line was one list change per line at steady state).
pub const MAX_LINES: usize = 2000;
const TRIM_BATCH: usize = 250;
/// Records held for a reader that has not attached yet (how the last run ended, a service that
/// failed to build).
const MAX_EARLY: usize = 512;
/// Serilog's retainedFileCountLimit.
const KEEP_FILES: usize = 14;

type Reader = Box<dyn Fn(LogRecord) + Send + Sync>;

pub struct Hub {
    /// The lowest level written (a LogLevel as u8), from Settings' minimum log level.
    min: AtomicU8,
    folder: PathBuf,
    file: Mutex<Option<(String, File)>>,
    reader: Mutex<Option<Arc<Reader>>>,
    early: Mutex<Option<Vec<LogRecord>>>,
    lines: Mutex<Lines>,
    /// Counts every line kept, so a view knows whether it is behind.
    version: AtomicU64,
}

#[derive(Default)]
pub struct Lines {
    pub entries: VecDeque<(u64, LogRecord)>,
    next_id: u64,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

static HUB: OnceLock<Arc<Hub>> = OnceLock::new();

/// Installs the subscriber over the data folder's logs directory. Once, first thing at start.
pub fn init(folder: PathBuf) -> Arc<Hub> {
    let hub = HUB.get_or_init(|| {
        Arc::new(Hub {
            min: AtomicU8::new(LogLevel::Info as u8),
            folder,
            file: Mutex::new(None),
            reader: Mutex::new(None),
            early: Mutex::new(Some(Vec::new())),
            lines: Mutex::new(Lines::default()),
            version: AtomicU64::new(0),
        })
    });
    let _ = tracing::subscriber::set_global_default(Dispatch(hub.clone()));
    hub.clone()
}

pub fn hub() -> Option<&'static Arc<Hub>> {
    HUB.get()
}

/// Settings' level names (LogStreamViewModel.ToSerilogLevel) as the level written from.
pub fn level_from_setting(name: &str) -> LogLevel {
    match name {
        "Trace" | "TRACE" => LogLevel::Trace,
        "Debug" | "DEBUG" => LogLevel::Debug,
        "Warning" | "WARN" => LogLevel::Warn,
        // Critical has no level of its own any more: errors are the most there is.
        "Error" | "ERROR" | "Critical" | "CRITICAL" => LogLevel::Error,
        _ => LogLevel::Info,
    }
}

fn level_of(level: &Level) -> LogLevel {
    match *level {
        Level::TRACE => LogLevel::Trace,
        Level::DEBUG => LogLevel::Debug,
        Level::INFO => LogLevel::Info,
        Level::WARN => LogLevel::Warn,
        _ => LogLevel::Error,
    }
}

/// "2026-11-13T13:55:42.066859Z", as tracing-subscriber's JSON formatter writes the time.
pub fn utc_text(unix_ticks: i64) -> String {
    let whole = Stamp::from_unix_ticks(unix_ticks - unix_ticks.rem_euclid(10_000_000)).0;
    format!("{}.{:06}Z", &whole[..19], unix_ticks.rem_euclid(10_000_000) / 10)
}

/// The file a line written at this instant goes to: the PC's local date, as Serilog named them.
pub fn file_name(unix_ticks: i64) -> String {
    let local = unix_ticks + i64::from(crate::win::local_offset(unix_ticks)) * 600_000_000;
    let date = &Stamp::from_unix_ticks(local).0[..10];
    format!("optima-{}{}{}.log", &date[..4], &date[5..7], &date[8..10])
}

fn is_log_file(name: &str) -> bool {
    name.len() == "optima-20261113.log".len()
        && name.starts_with("optima-")
        && name.ends_with(".log")
        && name[7..15].bytes().all(|b| b.is_ascii_digit())
}

/// An event's fields in the order they were written.
pub type Fields = Vec<(String, serde_json::Value)>;

struct Collect<'a>(&'a mut Fields);

impl Visit for Collect<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.push((field.name().into(), value.into()));
    }
    fn record_i64(&mut self, field: &Field, value: i64) {
        self.0.push((field.name().into(), value.into()));
    }
    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0.push((field.name().into(), value.into()));
    }
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.0.push((field.name().into(), value.into()));
    }
    fn record_bool(&mut self, field: &Field, value: bool) {
        self.0.push((field.name().into(), value.into()));
    }
    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        self.0.push((field.name().into(), value.to_string().into()));
    }
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.push((field.name().into(), format!("{value:?}").into()));
    }
}

/// One log line as the file holds it.
/// Written member by member: serde_json's map sorts its keys, and the line keeps tracing-subscriber's
/// order (time, level, target, message, then the fields as the call wrote them).
pub fn json_line(unix_ticks: i64, level: LogLevel, target: &str, fields: Fields) -> String {
    let text = |v: &str| serde_json::Value::from(v).to_string();
    let message = fields.iter().find(|(k, _)| k == "message").map_or_else(|| text(""), |(_, v)| v.to_string());
    let mut line = format!(
        "{{\"timestamp\":{},\"level\":{},\"target\":{},\"message\":{message}",
        text(&utc_text(unix_ticks)),
        text(level.text()),
        text(target)
    );
    for (name, value) in fields.iter().filter(|(k, _)| k != "message") {
        line.push_str(&format!(",{}:{value}", text(name)));
    }
    line.push('}');
    line
}

impl Hub {
    pub fn set_min_level(&self, level: LogLevel) {
        self.min.store(level as u8, Ordering::SeqCst);
    }

    fn wants(&self, meta: &Metadata<'_>) -> bool {
        let level = level_of(meta.level());
        // Other crates (winit, the HTTP stack) only have their warnings written: at Trace they
        // would bury Optima's own lines.
        let floor = if meta.target().starts_with("optima") { self.min.load(Ordering::Relaxed) } else { (LogLevel::Warn as u8).max(self.min.load(Ordering::Relaxed)) };
        level as u8 >= floor
    }

    /// Gives every record to `reader` on the thread that logged it, those logged before it
    /// attached first, in order (InAppLogSink.Attach).
    pub fn attach(&self, reader: impl Fn(LogRecord) + Send + Sync + 'static) {
        let reader: Arc<Reader> = Arc::new(Box::new(reader));
        let early = lock(&self.early).replace(Vec::new()).unwrap_or_default();
        for record in early {
            reader(record);
        }
        // What the reader logged while the early records were replayed.
        let during = lock(&self.early).take().unwrap_or_default();
        *lock(&self.reader) = Some(reader.clone());
        for record in during {
            reader(record);
        }
    }

    pub fn version(&self) -> u64 {
        self.version.load(Ordering::SeqCst)
    }

    pub fn lines(&self) -> MutexGuard<'_, Lines> {
        lock(&self.lines)
    }

    pub fn clear(&self) {
        lock(&self.lines).entries.clear();
        self.version.fetch_add(1, Ordering::SeqCst);
    }

    pub fn folder(&self) -> &PathBuf {
        &self.folder
    }

    fn write(&self, now: i64, line: &str) {
        let name = file_name(now);
        let mut file = lock(&self.file);
        if file.as_ref().is_none_or(|(open, _)| *open != name) {
            let _ = fs::create_dir_all(&self.folder);
            *file = OpenOptions::new().create(true).append(true).open(self.folder.join(&name)).ok().map(|f| (name, f));
            self.prune();
        }
        if let Some((_, f)) = file.as_mut() {
            // One write per line: a crash loses at most the line being written.
            let _ = f.write_all(format!("{line}\n").as_bytes());
        }
    }

    fn prune(&self) {
        let Ok(entries) = fs::read_dir(&self.folder) else { return };
        let mut files: Vec<String> = entries.flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| is_log_file(n)).collect();
        files.sort();
        let excess = files.len().saturating_sub(KEEP_FILES);
        for old in &files[..excess] {
            let _ = fs::remove_file(self.folder.join(old));
        }
    }

    fn keep(&self, record: &LogRecord) {
        let mut lines = lock(&self.lines);
        let id = lines.next_id;
        lines.next_id += 1;
        lines.entries.push_back((id, record.clone()));
        if lines.entries.len() > MAX_LINES + TRIM_BATCH {
            let excess = lines.entries.len() - MAX_LINES;
            lines.entries.drain(..excess);
        }
        drop(lines);
        self.version.fetch_add(1, Ordering::SeqCst);
    }

    fn hand(&self, record: LogRecord) {
        let reader = lock(&self.reader).clone();
        match reader {
            // Outside every lock: the reader logs too, and that line comes straight back here.
            Some(reader) => reader(record),
            None => {
                if let Some(early) = lock(&self.early).as_mut().filter(|e| e.len() < MAX_EARLY) {
                    early.push(record);
                }
            }
        }
    }

    /// Writes, keeps and hands on one line (the subscriber's event, and the panic hook's).
    pub fn emit(&self, level: LogLevel, target: &str, fields: Fields) {
        let now = unix_ticks_now();
        let line = json_line(now, level, target, fields);
        self.write(now, &line);
        // The file's own reader turns it into the record, so the list and the issue engine see
        // exactly what a later read of the file would.
        if let Some(record) = LogRecord::parse(&line, crate::win::local_offset) {
            self.keep(&record);
            self.hand(record);
        }
    }
}

struct Dispatch(Arc<Hub>);

impl Subscriber for Dispatch {
    fn register_callsite(&self, _: &'static Metadata<'static>) -> Interest {
        // Asked each time: the level can change at run time.
        Interest::sometimes()
    }

    fn enabled(&self, meta: &Metadata<'_>) -> bool {
        meta.is_event() && self.0.wants(meta)
    }

    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut fields = Fields::new();
        event.record(&mut Collect(&mut fields));
        let meta = event.metadata();
        self.0.emit(level_of(meta.level()), meta.target(), fields);
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_reads_back_as_the_record_it_was() {
        let fields: Fields = vec![
            ("message".into(), "Restore step failed".into()),
            ("code".into(), "restore-step-failed".into()),
            ("step".into(), "display".into()),
            ("error".into(), "The device is gone".into()),
            ("attempts".into(), 3.into()),
        ];
        let line = json_line(17_630_000_000_000_000, LogLevel::Warn, "optima_core::recovery", fields);
        assert!(line.starts_with(r#"{"timestamp":"#), "{line}");

        let record = LogRecord::parse(&line, |_| 0).unwrap();
        assert_eq!(record.level, LogLevel::Warn);
        assert_eq!(record.source, "optima_core::recovery");
        assert_eq!(record.message, "Restore step failed");
        assert_eq!(record.code, "restore-step-failed");
        assert!(record.exception.is_some());
        assert_eq!(record.properties.get("step").map(String::as_str), Some("display"));
        assert_eq!(record.properties.get("attempts").map(String::as_str), Some("3"));
    }

    #[test]
    fn the_time_is_written_as_tracing_subscriber_writes_it() {
        assert_eq!(utc_text(17_630_000_000_123_456), "2025-11-13T02:13:20.012345Z");
        assert!(Stamp(utc_text(17_630_000_000_123_456)).unix_ticks().is_some());
    }

    #[test]
    fn only_dated_logs_are_counted_for_the_fourteen_kept() {
        assert!(is_log_file("optima-20261113.log"));
        assert!(!is_log_file("optima-watchdog-20261113.log"));
        assert!(!is_log_file("optima-export-20261113-101010.log"));
        assert!(file_name(unix_ticks_now()).starts_with("optima-20"));
    }

    #[test]
    fn settings_names_map_to_the_levels_written() {
        assert_eq!(level_from_setting("Information"), LogLevel::Info);
        assert_eq!(level_from_setting("Warning"), LogLevel::Warn);
        assert_eq!(level_from_setting("Trace"), LogLevel::Trace);
        assert_eq!(level_from_setting("Critical"), LogLevel::Error);
    }
}
