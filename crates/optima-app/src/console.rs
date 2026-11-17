//! The live log (LogStreamViewModel.cs) and its floating window (ConsoleWindow, Alt+F9). One state
//! for every place the log shows: the console and DEBUG's Log tab see the same list, filter and
//! detail, as they shared one view model in 0.8.8. The list follows the log only while one of them
//! is on screen (a 150 ms clock, as InAppLogSink flushed); nothing runs while neither is.
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use optima_core::health::{LogRecord, LogReport, RedactionIdentity, ReportEnvironment, redact};
use optima_core::models::error_catalog;
use optima_core::text;
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};

use crate::logging::Hub;
use crate::{ConsoleWindow, LogRow, LogView, MainWindow, Theme};
use slint::winit_030::WinitWindowAccessor;

const LEVELS: [&str; 5] = ["TRACE", "DEBUG", "INFO", "WARN", "ERROR"];
/// How many earlier lines a copied report takes along.
const LEAD_UP_LINES: usize = 15;
const FLUSH: Duration = Duration::from_millis(150);

struct State {
    hub: &'static Hub,
    main: slint::Weak<MainWindow>,
    console: Option<ConsoleWindow>,
    rows: Rc<VecModel<LogRow>>,
    /// The id of each row in `rows`, oldest first.
    ids: Vec<u64>,
    seen_version: u64,
    level: usize,
    search: String,
    tail: bool,
    selected: Option<u64>,
    status: String,
    /// The main window's view is on screen (DEBUG is open and the window is showing).
    main_shown: bool,
    timer: Rc<Timer>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.borrow_mut().as_mut().map(f))
}

fn level_index(level: &str) -> usize {
    LEVELS.iter().position(|l| *l == level).unwrap_or(0)
}

fn passes(record: &LogRecord, level: usize, search: &str) -> bool {
    if level_index(record.level_text()) < level {
        return false;
    }
    // The exception is searched too: a stack frame or a Windows code is often all that is known.
    search.is_empty()
        || text::contains_ignore_case(&record.line(), search)
        || text::contains_ignore_case(&record.source, search)
        || record.exception.as_ref().is_some_and(|e| text::contains_ignore_case(&e.full_text, search))
}

fn row(id: u64, record: &LogRecord) -> LogRow {
    LogRow {
        id: id as i32,
        time: optima_core::health::clock::wall(&record.timestamp).time_millis().into(),
        level: record.level_text().into(),
        source: record.short_source().into(),
        message: record.line().into(),
        has_detail: record.exception.is_some() || !record.error_code().is_empty(),
    }
}

/// Sets up the log state over the hub and the main window. Once, on the UI thread.
pub fn install(hub: &'static Hub, ui: &MainWindow) {
    let state = State {
        hub,
        main: ui.as_weak(),
        console: None,
        rows: Rc::new(VecModel::default()),
        ids: Vec::new(),
        seen_version: u64::MAX,
        level: 0,
        search: String::new(),
        tail: true,
        selected: None,
        status: String::new(),
        main_shown: false,
        timer: Rc::new(Timer::default()),
    };
    STATE.with(|s| *s.borrow_mut() = Some(state));
    wire(&ui.global::<LogView>());
    with(|s| s.push_to(&ui.global::<LogView>()));
}

fn wire(view: &LogView) {
    view.on_level_chosen(|i| {
        with(|s| {
            s.level = i.max(0) as usize;
            s.rebuild();
        });
    });
    view.on_search_edited(|text| {
        with(|s| {
            s.search = text.to_string();
            s.rebuild();
        });
    });
    view.on_select(|id| {
        with(|s| {
            s.selected = Some(id as u64);
            s.refresh_views();
        });
    });
    view.on_close_detail(|| {
        with(|s| {
            s.selected = None;
            s.refresh_views();
        });
    });
    view.on_tail_toggled(|on| {
        with(|s| {
            s.tail = on;
            s.refresh_views();
        });
    });
    view.on_clear(|| {
        with(|s| {
            s.selected = None;
            s.hub.clear();
            s.rebuild();
        });
    });
    view.on_open_folder(|| {
        let folder = with(|s| s.hub.folder().clone()).unwrap_or_default();
        if optima_win::launchers::shell_execute(&folder.to_string_lossy(), None).is_err() {
            with(|s| {
                s.status = "Could not open the log folder.".into();
                s.refresh_views();
            });
        }
    });
    view.on_copy_report(|| {
        with(|s| {
            s.status = s.copy_report();
            s.refresh_views();
        });
    });
    view.on_export(export);
}

/// Every line with its date and whole exception, redacted, where the user says (LogStreamViewModel.Export).
fn export() {
    let owner = with(|s| s.main.upgrade().and_then(|ui| crate::win::hwnd_of(ui.window()))).flatten();
    let now = optima_core::json::unix_ticks_now();
    let local = optima_core::health::clock::at_offset(now, crate::win::local_offset(now)).0;
    let name = format!("optima-export-{}{}{}-{}{}{}.log", &local[..4], &local[5..7], &local[8..10], &local[11..13], &local[14..16], &local[17..19]);
    let Some(path) = crate::win::save_file_dialog(owner, &name, &[("Log file (*.log)", "*.log"), ("Text file (*.txt)", "*.txt")]) else {
        return;
    };
    with(|s| {
        let records: Vec<LogRecord> = s.hub.lines().entries.iter().map(|(_, r)| r.clone()).collect();
        s.status = match std::fs::write(&path, LogReport::format_export(&records, Some(&RedactionIdentity::current()))) {
            Ok(()) => format!("Exported {} lines.", records.len()),
            Err(e) => format!("Could not write the export: {e}"),
        };
        s.refresh_views();
    });
}

impl State {
    fn on_screen(&self) -> bool {
        self.main_shown || self.console.as_ref().is_some_and(|c| c.window().is_visible())
    }

    /// Starts or stops the clock that keeps the list up with the log.
    fn sync_clock(&mut self) {
        if self.on_screen() {
            if !self.timer.running() {
                self.timer.start(TimerMode::Repeated, FLUSH, || {
                    with(State::catch_up);
                });
            }
            self.catch_up();
        } else {
            self.timer.stop();
        }
    }

    fn rebuild(&mut self) {
        let lines = self.hub.lines();
        let (rows, ids): (Vec<LogRow>, Vec<u64>) =
            lines.entries.iter().filter(|(_, r)| passes(r, self.level, &self.search)).map(|(id, r)| (row(*id, r), *id)).unzip();
        drop(lines);
        self.rows.set_vec(rows);
        self.ids = ids;
        self.seen_version = self.hub.version();
        self.refresh_views();
    }

    /// Adds what the log wrote since the last look and drops what it let go of.
    fn catch_up(&mut self) {
        // The console was closed with its own button: the clock rests until a view is back.
        if !self.on_screen() {
            return self.timer.stop();
        }
        let version = self.hub.version();
        if version == self.seen_version {
            return;
        }
        if self.seen_version == u64::MAX {
            return self.rebuild();
        }
        self.seen_version = version;
        let lines = self.hub.lines();
        let oldest = lines.entries.front().map(|(id, _)| *id);
        let newest_shown = self.ids.last().copied();
        let fresh: Vec<(u64, LogRow)> = lines
            .entries
            .iter()
            .filter(|(id, _)| newest_shown.is_none_or(|n| *id > n))
            .filter(|(_, r)| passes(r, self.level, &self.search))
            .map(|(id, r)| (*id, row(*id, r)))
            .collect();
        drop(lines);
        // A cleared or trimmed log: the rows it no longer has go, in one change.
        let gone = match oldest {
            Some(oldest) => self.ids.iter().take_while(|id| **id < oldest).count(),
            None => self.ids.len(),
        };
        if gone > 0 {
            let kept: Vec<LogRow> = (gone..self.rows.row_count()).filter_map(|i| self.rows.row_data(i)).collect();
            self.rows.set_vec(kept);
            self.ids.drain(..gone);
        }
        let added = !fresh.is_empty();
        for (id, r) in fresh {
            self.rows.push(r);
            self.ids.push(id);
        }
        if added || gone > 0 {
            self.refresh_views();
        }
    }

    fn selected_record(&self) -> Option<(usize, LogRecord)> {
        let id = self.selected?;
        let lines = self.hub.lines();
        lines.entries.iter().position(|(i, _)| *i == id).map(|at| (at, lines.entries[at].1.clone()))
    }

    fn copy_report(&self) -> String {
        let Some((at, record)) = self.selected_record() else { return String::new() };
        let lead_up: Vec<LogRecord> = {
            let lines = self.hub.lines();
            lines.entries.iter().skip(at.saturating_sub(LEAD_UP_LINES)).take(at - at.saturating_sub(LEAD_UP_LINES)).map(|(_, r)| r.clone()).collect()
        };
        let environment = ReportEnvironment::new(env!("CARGO_PKG_VERSION"), &optima_win::native::version_string());
        let report = LogReport::format_report(&record, &lead_up, &environment, Some(&RedactionIdentity::current()));
        // The clipboard belongs to whichever program holds it open.
        if crate::win::copy_text(&report) {
            format!("Report copied, with the {} lines before it.", lead_up.len())
        } else {
            "Could not reach the clipboard.".into()
        }
    }

    fn push_to(&self, view: &LogView) {
        view.set_rows(ModelRc::from(self.rows.clone()));
        view.set_level_index(self.level as i32);
        view.set_search(self.search.clone().into());
        view.set_tail(self.tail);
        view.set_status(self.status.clone().into());
        let total = self.hub.lines().entries.len();
        let shown = self.rows.row_count();
        view.set_count_text(if shown == total { format!("{total} lines") } else { format!("{shown} of {total} lines") }.into());
        view.set_follow(view.get_follow().wrapping_add(1));

        let identity = RedactionIdentity::current();
        let selected = self.selected_record().map(|(_, r)| r);
        view.set_has_selection(selected.is_some());
        view.set_selected_id(self.selected.map_or(-1, |id| id as i32));
        let r = selected.unwrap_or_else(|| LogRecord::new(optima_core::json::Stamp::now(), optima_core::health::LogLevel::Info, "", ""));
        let wall = optima_core::health::clock::wall(&r.timestamp);
        view.set_selected_level(r.level_text().into());
        let source = if r.source.is_empty() { "Optima" } else { &r.source };
        view.set_selected_header(format!("{} {}  ·  {source}", wall.date, wall.time_millis()).into());
        view.set_selected_message(redact(&r.message, &identity).into());
        let native = r
            .exception
            .as_ref()
            .and_then(|e| e.native_error_code.map(|code| format!("Windows error {code}: {}", e.native_error_text)))
            .unwrap_or_default();
        view.set_selected_native(native.into());
        let guide = error_catalog::find(r.error_code());
        view.set_guide_code(guide.map_or("", |g| g.code).into());
        view.set_guide_title(guide.map_or("", |g| g.title).into());
        view.set_guide_what(guide.map_or("", |g| g.what_happened).into());
        view.set_guide_why(guide.map_or("", |g| g.why_it_happens).into());
        let fixes: Vec<SharedString> = guide.map(|g| g.how_to_fix.iter().map(|f| SharedString::from(*f)).collect()).unwrap_or_default();
        view.set_guide_fixes(ModelRc::new(VecModel::from(fixes)));
        view.set_selected_exception(r.exception.as_ref().map(|e| redact(&e.full_text, &identity)).unwrap_or_default().into());
        let mut properties: Vec<(&String, &String)> = r.properties.iter().collect();
        properties.sort_by(|a, b| a.0.cmp(b.0));
        let arguments = properties.iter().map(|(k, v)| format!("{k} = {v}")).collect::<Vec<_>>().join("\r\n");
        view.set_selected_arguments(redact(&arguments, &identity).into());
    }

    fn refresh_views(&self) {
        if let Some(ui) = self.main.upgrade() {
            self.push_to(&ui.global::<LogView>());
        }
        if let Some(console) = &self.console {
            self.push_to(&console.global::<LogView>());
        }
    }
}

/// DEBUG is (or is no longer) on screen in the main window.
pub fn main_view_shown(shown: bool) {
    with(|s| {
        s.main_shown = shown;
        s.sync_clock();
    });
}

/// Alt+F9: the console over everything, or away again. Ownerless on purpose: it must be able to
/// sit on top of the game, not the app.
pub fn toggle(dark: bool, accent: Option<&str>) {
    let open = with(|s| s.console.as_ref().is_some_and(|c| c.window().is_visible())).unwrap_or(false);
    if open {
        with(|s| {
            if let Some(c) = &s.console {
                let _ = c.hide();
            }
            s.sync_clock();
        });
        return;
    }
    let exists = with(|s| s.console.is_some()).unwrap_or(false);
    if !exists {
        let Ok(console) = ConsoleWindow::new() else { return };
        optima_app::apply_theme!(console, dark, accent);
        wire(&console.global::<LogView>());
        with(|s| {
            s.push_to(&console.global::<LogView>());
            s.console = Some(console);
        });
    }
    // Shown without taking the foreground from whatever has it (ShowActivated=False): the game.
    let before = crate::win::foreground_window();
    let console = with(|s| s.console.as_ref().map(|c| c.clone_strong())).flatten();
    let Some(console) = console else { return };
    if console.show().is_err() {
        return;
    }
    let weak = console.as_weak();
    let _ = slint::spawn_local(async move {
        let Some(console) = weak.upgrade() else { return };
        if console.window().winit_window().await.is_ok()
            && let Some(hwnd) = crate::win::hwnd_of(console.window())
        {
            crate::win::make_tool_window(hwnd);
            if !before.is_invalid() && before != hwnd {
                crate::win::set_foreground(before);
            }
        }
    });
    with(State::sync_clock);
}

/// Debug builds: the console as an image, when it is open (main.rs dev_snapshots).
#[cfg(debug_assertions)]
pub fn snapshot(path: &str) {
    with(|s| {
        if let Some(c) = s.console.as_ref().filter(|c| c.window().is_visible())
            && let Ok(image) = c.window().take_snapshot()
        {
            let _ = crate::write_bmp(path, image.width(), image.height(), image.as_bytes());
        }
    });
}

/// The console takes the theme too.
pub fn apply_theme(dark: bool, accent: Option<&str>) {
    with(|s| {
        if let Some(c) = &s.console {
            optima_app::apply_theme!(c, dark, accent);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use optima_core::health::LogLevel;
    use optima_core::json::Stamp;

    fn record(level: LogLevel, message: &str) -> LogRecord {
        LogRecord::new(Stamp("2026-11-17T12:00:00.125+02:00".into()), level, "optima_app::shell", message)
    }

    #[test]
    fn the_filter_takes_the_level_and_the_text() {
        let line = record(LogLevel::Warn, "Global hotkey Alt+F9 is already in use");
        assert!(passes(&line, level_index("WARN"), ""));
        assert!(!passes(&line, level_index("ERROR"), ""));
        assert!(passes(&line, 0, "alt+f9"));
        assert!(passes(&line, 0, "SHELL"));
        assert!(!passes(&line, 0, "nothing like it"));
    }

    #[test]
    fn a_row_shows_the_time_the_level_and_the_short_source() {
        let r = row(7, &record(LogLevel::Info, "Optima starting"));
        assert_eq!((r.id, r.time.as_str(), r.level.as_str(), r.source.as_str()), (7, "12:00:00.125", "INFO", "shell"));
        assert!(!r.has_detail);
    }
}
