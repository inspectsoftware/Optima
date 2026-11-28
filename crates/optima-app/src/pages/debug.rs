//! DEBUG (Views/DebugView.xaml + DebugTabs/*, ViewModels/DebugViewModel.cs,
//! IssuesViewModel.cs, ChecksViewModel.cs, CrashesViewModel.cs): Issues, Checks + 10s driver
//! latency scan, Log (driven by src/console.rs), Crashes, and Error Guide.
use std::cell::RefCell;
use std::fmt::Write;
use std::fs;
use std::path::Path;
use std::rc::Rc;

use optima_core::health::clock::{at_offset, ticks, wall};
use optima_core::health::launch_support::RELOAD_DRIVER_REPAIR;
use optima_core::health::{
    DriverLatency, Issue, IssueReport, IssueSeverity, IssueState, RedactionIdentity, RepairOutcome, RepairTier, RepairTrigger, ReportEnvironment,
    driver_latency_scan, redact,
};
use optima_core::ipc::{IpcCommand, IpcRequest};
use optima_core::json::{Stamp, unix_ticks_now};
use optima_core::models::{AppSettings, AutoRepairMode, DiagnosticResult, DiagnosticStatus, ErrorCatalogEntry, error_catalog};
use optima_core::monitoring::GamePresence;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::context::AppContext;
use crate::dialogs;
use crate::services::{RepairService, export_redacted_zip};
use crate::shell::Shell;
use crate::toasts::repair_about;
use crate::{
    DebugCheckRow, DebugCrashRow, DebugGuideRow, DebugHistoryRow, DebugIgnoredRow, DebugIssue, DebugRepair, DebugState, MainWindow, PlayState,
    SetupWizardDialog,
};

const HISTORY_ROWS: usize = 15;
const LATENCY_SCAN_SECONDS: u32 = 10;

fn mode_index_of(mode: AutoRepairMode) -> i32 {
    match mode {
        AutoRepairMode::Off => 0,
        AutoRepairMode::SafeOnly => 1,
        AutoRepairMode::Escalate => 2,
    }
}

fn mode_from_index(idx: i32) -> AutoRepairMode {
    match idx {
        0 => AutoRepairMode::Off,
        1 => AutoRepairMode::SafeOnly,
        _ => AutoRepairMode::Escalate,
    }
}

fn mode_text(idx: i32) -> &'static str {
    match idx {
        0 => "Optima lists what it finds and repairs nothing until you press a button.",
        2 => "Safe repairs first. Where they do not help, Optima goes on by itself to the ones that interrupt or need administrator rights. Never while a game is running, and never a prompt over a hidden window.",
        _ => "Repairs that are reversible, need no administrator rights and interrupt nothing run by themselves. Anything more waits for you.",
    }
}

fn plural(count: usize, noun: &str) -> String {
    if count == 1 { format!("1 {noun}") } else { format!("{count} {noun}s") }
}

fn local_wall(stamp: &Stamp) -> (String, String) {
    let t = stamp.unix_ticks().unwrap_or(0);
    let local = at_offset(t, crate::win::local_offset(t));
    let w = wall(&local);
    (w.date.to_string(), w.time.to_string())
}

fn local_now_hms() -> String {
    let now = unix_ticks_now();
    let local = at_offset(now, crate::win::local_offset(now));
    let w = wall(&local);
    w.time.get(..8).unwrap_or(&w.time).to_string()
}

fn format_seen(issue: &Issue) -> String {
    let now = unix_ticks_now();
    let today = at_offset(now, crate::win::local_offset(now));
    let today_date = wall(&today).date;

    let (first_date, first_time) = local_wall(&issue.first_seen);
    let (last_date, last_time) = local_wall(&issue.last_seen);
    let fmt = |date: &str, time: &str| {
        if first_date == today_date {
            time.get(..8).unwrap_or(time).to_string()
        } else {
            format!("{date} {}", time.get(..5).unwrap_or(time))
        }
    };
    let f = fmt(&first_date, &first_time);
    let l = fmt(&last_date, &last_time);
    if issue.count > 1 {
        format!("seen {} times · first {f} · last {l}", issue.count)
    } else if ticks(&issue.last_seen) - ticks(&issue.first_seen) > 60 * 10_000_000 {
        format!("since {f} · still there at {l}")
    } else {
        format!("seen at {f}")
    }
}

fn format_evidence(issue: &Issue, identity: &RedactionIdentity) -> String {
    if issue.evidence.is_empty() {
        return String::new();
    }
    let mut text = String::new();
    for record in &issue.evidence {
        let (_, time) = local_wall(&record.timestamp);
        let t_ms = time.get(..12).unwrap_or(&time);
        let source = if record.source.is_empty() { "Optima" } else { &record.source };
        let _ = writeln!(text, "{t_ms} {} {source}: {}", record.level_text(), record.message);
        if let Some(ex) = &record.exception {
            let _ = writeln!(text, "{}", ex.full_text);
        }
    }
    if !issue.lead_up.is_empty() {
        let _ = writeln!(text, "\nleading up to the first:");
        for earlier in &issue.lead_up {
            let (_, time) = local_wall(&earlier.timestamp);
            let t_ms = time.get(..12).unwrap_or(&time);
            let _ = writeln!(text, "  {t_ms} {:<8} {}: {}", earlier.level_text(), earlier.short_source(), earlier.line());
        }
    }
    redact(text.trim_end(), identity)
}

fn severity_tag(issue: &Issue) -> &'static str {
    if issue.state == IssueState::Repaired {
        return "REPAIRED";
    }
    match issue.severity {
        IssueSeverity::Critical => "CRITICAL",
        IssueSeverity::Error => "ERROR",
        IssueSeverity::Warning => "WARN",
        IssueSeverity::Note => "NOTE",
    }
}

fn severity_level(sev: IssueSeverity) -> &'static str {
    match sev {
        IssueSeverity::Critical => "CRITICAL",
        IssueSeverity::Error => "ERROR",
        IssueSeverity::Warning => "WARN",
        IssueSeverity::Note => "INFO",
    }
}

fn check_status_code(status: DiagnosticStatus) -> i32 {
    match status {
        DiagnosticStatus::Pass => 0,
        DiagnosticStatus::Warning => 1,
        DiagnosticStatus::Fail => 2,
        DiagnosticStatus::Skipped => 3,
    }
}

fn check_row_of(r: &DiagnosticResult) -> DebugCheckRow {
    DebugCheckRow {
        name: r.check_name.clone().into(),
        status: check_status_code(r.status),
        reason: r.reason.clone().into(),
        fix: r.recommended_fix.clone().into(),
        details: r.details.clone().into(),
    }
}

fn summarize_checks(results: &[DiagnosticResult]) -> String {
    let passed = results.iter().filter(|r| r.status == DiagnosticStatus::Pass).count();
    let warned = results.iter().filter(|r| r.status == DiagnosticStatus::Warning).count();
    let failed = results.iter().filter(|r| r.status == DiagnosticStatus::Fail).count();
    let total = results.len();
    match (failed, warned) {
        (0, 0) => format!("All good. {passed}/{total} checks passed."),
        (0, w) => format!("{passed}/{total} passed, {w} warning(s), nothing blocking."),
        (f, 0) => format!("{f} check(s) need attention."),
        (f, w) => format!("{f} check(s) need attention, {w} warning(s)."),
    }
}

fn filter_guide(query: &str) -> Vec<DebugGuideRow> {
    let q = query.trim();
    error_catalog::ALL
        .iter()
        .filter(|e| {
            q.is_empty()
                || optima_core::text::contains_ignore_case(e.code, q)
                || optima_core::text::contains_ignore_case(e.title, q)
                || optima_core::text::contains_ignore_case(e.what_happened, q)
        })
        .map(guide_row_of)
        .collect()
}

fn guide_row_of(e: &ErrorCatalogEntry) -> DebugGuideRow {
    DebugGuideRow {
        code: e.code.into(),
        title: e.title.into(),
        what: e.what_happened.into(),
        why: e.why_it_happens.into(),
        fixes: ModelRc::new(VecModel::from(e.how_to_fix.iter().map(|s| SharedString::from(*s)).collect::<Vec<_>>())),
    }
}

struct DebugPageState {
    ui: slint::Weak<MainWindow>,
    shell: Rc<Shell>,
    initialized: bool,
    checks_running: bool,
    scanning_issues: bool,
    latency_scanning: bool,
    results: Vec<DiagnosticResult>,
    latency_result: Option<DiagnosticResult>,
    guide_search: String,
}

thread_local! {
    static STATE: RefCell<Option<DebugPageState>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut DebugPageState) -> R) -> Option<R> {
    STATE.with(|cell| cell.borrow_mut().as_mut().map(f))
}

fn window() -> Option<MainWindow> {
    STATE.with(|cell| cell.borrow().as_ref().and_then(|p| p.ui.upgrade()))
}

fn state(ui: &MainWindow) -> DebugState<'_> {
    ui.global::<DebugState>()
}

pub fn install(ui: &MainWindow, shell: &Rc<Shell>) {
    let initial_mode = mode_index_of(shell.ctx.settings.get().auto_repair);

    STATE.with(|cell| {
        *cell.borrow_mut() = Some(DebugPageState {
            ui: ui.as_weak(),
            shell: shell.clone(),
            initialized: false,
            checks_running: false,
            scanning_issues: false,
            latency_scanning: false,
            results: Vec::new(),
            latency_result: None,
            guide_search: String::new(),
        });
    });

    let g = state(ui);
    g.set_mode_index(initial_mode);
    g.set_mode_text(mode_text(initial_mode).into());
    g.set_guide(ModelRc::new(VecModel::from(filter_guide(""))));

    // Tab switching
    g.on_tab_chosen(|idx| {
        if let Some(ui) = window() {
            state(&ui).set_tab(idx);
        }
    });

    // Issues tab callbacks
    g.on_scan_now(scan_issues_now);
    g.on_mode_chosen(choose_repair_mode);
    g.on_run_repair(|issue_key, repair_id, title| run_repair(&issue_key, &repair_id, &title));
    g.on_dismiss(|key| {
        if let Some(shell) = with(|p| p.shell.clone()) {
            shell.ctx.issues.dismiss(&key);
        }
    });
    g.on_ignore(|key| {
        let Some(shell) = with(|p| p.shell.clone()) else { return };
        let k = key.to_string();
        shell.background(
            move |ctx| ctx.issues.ignore(&k),
            |ui, ()| state(ui).set_issues_status("ignored; it is listed under IGNORED and can be brought back".into()),
        );
    });
    g.on_stop_ignoring(|key| {
        let Some(shell) = with(|p| p.shell.clone()) else { return };
        let k = key.to_string();
        shell.background(
            move |ctx| ctx.issues.stop_ignoring(&k),
            |ui, ()| state(ui).set_issues_status("no longer ignored; it will be raised when it happens again".into()),
        );
    });
    g.on_copy_report(|key| copy_issue_report(&key));

    // Checks tab callbacks
    g.on_run_all(|| run_all_checks(false));
    g.on_scan_latency(scan_driver_latency);
    g.on_refresh_heartbeat(refresh_heartbeat);
    g.on_restart_platform(restart_platform);
    g.on_redetect(redetect);
    g.on_open_graphics_settings(|| {
        if let Some(ui) = window() {
            let msg = format!("graphics settings: {}", RepairService::open_settings_page("ms-settings:display-advancedgraphics"));
            state(&ui).set_repair_status(msg.into());
        }
    });
    g.on_open_apps_settings(|| {
        if let Some(ui) = window() {
            let msg = format!("installed apps: {}", RepairService::open_settings_page("ms-settings:appsfeatures"));
            state(&ui).set_repair_status(msg.into());
        }
    });
    g.on_restore_backups(|| {
        if let Some((ui, shell)) = window().zip(with(|p| p.shell.clone())) {
            let msg = shell.ctx.repair_service.restore_settings_backups();
            state(&ui).set_repair_status(msg.into());
        }
    });
    g.on_support_archive(create_support_archive);
    g.on_rerun_setup(|| {
        dialogs::show_with("setup-wizard", |ui| ui.global::<SetupWizardDialog>().invoke_opened(), |_| {});
    });

    // Crashes tab callbacks
    g.on_capture_crash(capture_crash_now);
    g.on_open_crashes_folder(open_crashes_folder);
    g.on_export_crash(|path| export_crash_redacted(&path));

    // Error guide tab callbacks
    g.on_guide_search_edited(|q| {
        let query = q.to_string();
        with(|p| p.guide_search = query.clone());
        if let Some(ui) = window() {
            state(&ui).set_guide(ModelRc::new(VecModel::from(filter_guide(&query))));
        }
    });
    g.on_copy_error(|code| {
        let Some(ui) = window() else { return };
        if let Some(entry) = error_catalog::find(&code) {
            let text = error_catalog::format_plaintext(entry);
            let msg = if crate::win::copy_text(&text) {
                format!("Copied {}.", entry.code)
            } else {
                "Could not reach the clipboard.".into()
            };
            state(&ui).set_guide_status(msg.into());
        }
    });

    // Live updates from IssueEngine and CrashSentinel.
    shell.ctx.issues.add_changed_handler(Box::new(|_| {
        let _ = slint::invoke_from_event_loop(refresh_issues);
    }));
    shell.ctx.crash_sentinel.add_bundle_handler(Box::new(|_| {
        let _ = slint::invoke_from_event_loop(load_crashes);
    }));

    // Handle navigation to DEBUG (and legacy DIAGNOSTICS -> Checks / LOGS -> Log).
    shell.on_page_shown("DEBUG", |on_screen| {
        if let Some(ui) = window() {
            state(&ui).set_on_screen(on_screen);
            if on_screen {
                if let Some(shell) = crate::shell::get()
                    && let Some(tab) = shell.take_debug_tab()
                {
                    let idx = match tab {
                        "Checks" => 1,
                        "Log" => 2,
                        _ => 0,
                    };
                    state(&ui).set_tab(idx);
                }
                let need_init = with(|p| {
                    if !p.initialized {
                        p.initialized = true;
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
                if need_init {
                    load_crashes();
                    refresh_heartbeat();
                    if with(|p| p.results.is_empty()).unwrap_or(true) {
                        run_all_checks(false);
                    }
                }
            }
        }
    });

    refresh_issues();
}

// ---------------------------------------------------------------- Issues

fn refresh_issues() {
    let Some(ui) = window() else { return };
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    let ctx = &shell.ctx;
    let identity = RedactionIdentity::current();

    let current = ctx.issues.issues();
    let issue_rows: Vec<DebugIssue> = current
        .iter()
        .map(|issue| {
            let repairs: Vec<DebugRepair> = ctx
                .repairs
                .actions_for(issue)
                .into_iter()
                .map(|a| {
                    let tooltip = match a.tier() {
                        RepairTier::Elevated => format!("{} Needs administrator rights.", a.changes()),
                        RepairTier::Disruptive => format!("{} Interrupts what is running.", a.changes()),
                        RepairTier::Safe => a.changes().to_string(),
                    };
                    DebugRepair { id: a.id().into(), title: a.title().into(), tooltip: tooltip.into() }
                })
                .collect();
            let guide = error_catalog::find(&issue.code);
            let guide_fixes: Vec<SharedString> = guide
                .map(|g| g.how_to_fix.iter().map(|s| SharedString::from(*s)).collect())
                .unwrap_or_default();
            DebugIssue {
                key: issue.key.clone().into(),
                code: issue.code.clone().into(),
                title: issue.title.clone().into(),
                tag: severity_tag(issue).into(),
                level: severity_level(issue.severity).into(),
                repaired: issue.state == IssueState::Repaired,
                repairing: issue.state == IssueState::Repairing,
                detail: redact(&issue.detail, &identity).into(),
                repair_note: issue.repair_note.clone().into(),
                seen: format_seen(issue).into(),
                repairs: ModelRc::new(VecModel::from(repairs)),
                has_guide: guide.is_some(),
                guide_what: guide.map_or("", |g| g.what_happened).into(),
                guide_why: guide.map_or("", |g| g.why_it_happens).into(),
                guide_fixes: ModelRc::new(VecModel::from(guide_fixes)),
                evidence: format_evidence(issue, &identity).into(),
            }
        })
        .collect();

    let ignored_rows: Vec<DebugIgnoredRow> = ctx
        .issues
        .ignored()
        .into_iter()
        .map(|ig| {
            let (d, t) = local_wall(&ig.at);
            let since = format!("{d} {}", t.get(..5).unwrap_or(&t));
            DebugIgnoredRow { key: ig.key.into(), title: ig.title.into(), since: since.into() }
        })
        .collect();

    let attempts = ctx.issues.attempts();
    let history_rows: Vec<DebugHistoryRow> = attempts
        .iter()
        .rev()
        .take(HISTORY_ROWS)
        .map(|a| {
            let (d, t) = local_wall(&a.at);
            let when = format!("{d} {}", t.get(..5).unwrap_or(&t));
            let who = match a.trigger {
                RepairTrigger::User => "you",
                RepairTrigger::Launch => "Optima, in a launch",
                RepairTrigger::Background => "Optima",
            };
            let what = if a.repair_id == RELOAD_DRIVER_REPAIR {
                "reload the display driver".to_string()
            } else {
                ctx.repairs.title_for(&a.repair_id)
            };
            let outcome = match a.outcome {
                RepairOutcome::Fixed => "done",
                RepairOutcome::NotNeeded => "nothing needed",
                RepairOutcome::NeedsUser => "left to you",
                RepairOutcome::Failed => "did not work",
            };
            DebugHistoryRow {
                when: when.into(),
                who: who.into(),
                what: what.into(),
                about: repair_about(a).into(),
                outcome: outcome.into(),
                summary: redact(&a.summary, &identity).into(),
                worked: matches!(a.outcome, RepairOutcome::Fixed | RepairOutcome::NotNeeded),
            }
        })
        .collect();

    let notes = current.iter().filter(|i| !i.needs_attention()).count();
    let attention = current.len() - notes;
    let headline = match (attention, notes) {
        (0, 0) => "All clear. Nothing is wrong that Optima can see.".into(),
        (0, n) => format!("Nothing needs attention. {} below.", plural(n, "note")),
        (a, 0) => format!("{} {} attention.", plural(a, "issue"), if a == 1 { "needs" } else { "need" }),
        (a, n) => format!("{} {} attention, and {}.", plural(a, "issue"), if a == 1 { "needs" } else { "need" }, plural(n, "note")),
    };
    let label = if attention > 0 { format!("ISSUES {attention}") } else { "ISSUES".into() };

    let g = state(&ui);
    g.set_issues_label(label.into());
    g.set_headline(headline.into());
    g.set_has_issues(!current.is_empty());
    g.set_issues(ModelRc::new(VecModel::from(issue_rows)));
    g.set_ignored(ModelRc::new(VecModel::from(ignored_rows)));
    g.set_history(ModelRc::new(VecModel::from(history_rows)));
}

fn choose_repair_mode(idx: i32) {
    let Some(ui) = window() else { return };
    let mode = mode_from_index(idx);
    state(&ui).set_mode_text(mode_text(idx).into());
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    shell.background(
        move |ctx| {
            if ctx.settings.get().auto_repair != mode
                && let Err(e) = ctx.settings.update(|s| AppSettings { auto_repair: mode, ..s })
            {
                tracing::warn!(error = %e, "Saving automatic repair mode failed");
            }
        },
        |_, ()| {},
    );
}

fn scan_issues_now() {
    let Some(ui) = window() else { return };
    let start = with(|p| {
        if p.scanning_issues {
            return false;
        }
        p.scanning_issues = true;
        true
    })
    .unwrap_or(false);
    if !start {
        return;
    }
    let g = state(&ui);
    g.set_scanning(true);
    g.set_issues_status("running the checks…".into());
    run_all_checks(true);
}

fn run_repair(issue_key: &str, repair_id: &str, title: &str) {
    let Some(ui) = window() else { return };
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    state(&ui).set_issues_status(format!("{title}…").into());
    let (k, r, t) = (issue_key.to_string(), repair_id.to_string(), title.to_string());
    shell.background(
        move |ctx| ctx.repairs.run(&k, &r, &ctx.stopping),
        move |ui, res| {
            let msg = match res {
                Ok(out) => match out.outcome {
                    RepairOutcome::Fixed => format!("done: {t}"),
                    RepairOutcome::NotNeeded => "nothing needed doing".into(),
                    RepairOutcome::NeedsUser => "the rest is yours; see the card".into(),
                    RepairOutcome::Failed => "it did not work; see the card".into(),
                },
                Err(e) => {
                    tracing::warn!(error = %e, "Repair could not be run");
                    "the repair could not be run; its error is on the Log tab".into()
                }
            };
            state(ui).set_issues_status(msg.into());
        },
    );
}

fn copy_issue_report(key: &str) {
    let Some(ui) = window() else { return };
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    let Some(issue) = shell.ctx.issues.issues().into_iter().find(|i| i.key == key) else { return };
    let env = ReportEnvironment::new(env!("CARGO_PKG_VERSION"), &optima_win::native::version_string());
    let report = IssueReport::format(&issue, &env, None);
    let msg = if crate::win::copy_text(&report) { "report copied" } else { "could not reach the clipboard" };
    state(&ui).set_issues_status(msg.into());
}

// ---------------------------------------------------------------- Checks

fn sync_checks_ui(ui: &MainWindow) {
    let Some((rows, summary)) = with(|p| {
        let rows: Vec<DebugCheckRow> = p.results.iter().map(check_row_of).collect();
        let summary = summarize_checks(&p.results);
        (rows, summary)
    }) else {
        return;
    };
    let g = state(ui);
    g.set_results(ModelRc::new(VecModel::from(rows)));
    g.set_summary(summary.into());
}

fn run_all_checks(from_issues_scan: bool) {
    let Some(ui) = window() else { return };
    let Some(shell) = with(|p| {
        if p.checks_running {
            return None;
        }
        p.checks_running = true;
        p.results.clear();
        Some(p.shell.clone())
    })
    .flatten() else {
        if from_issues_scan {
            with(|p| p.scanning_issues = false);
            state(&ui).set_scanning(false);
        }
        return;
    };

    let g = state(&ui);
    g.set_checks_running(true);
    g.set_results(ModelRc::new(VecModel::default()));

    shell.background(
        |ctx| {
            let mut results = Vec::new();
            for check in ctx.issues.checks() {
                if ctx.stopping.is_cancelled() {
                    break;
                }
                let result = match check.run(&ctx.stopping) {
                    Ok(r) => r,
                    Err(optima_core::Error::Cancelled) => break,
                    Err(e) => {
                        tracing::error!(check = check.name(), error = %e, "Diagnostic check crashed");
                        DiagnosticResult {
                            check_name: check.name().into(),
                            status: DiagnosticStatus::Fail,
                            reason: "The check itself failed. Its error is on the Log tab.".into(),
                            recommended_fix: String::new(),
                            details: String::new(),
                            issue_code: None,
                        }
                    }
                };
                ctx.issues.report(&result);
                let step_result = result.clone();
                results.push(result);
                let _ = slint::invoke_from_event_loop(move || {
                    with(|p| p.results.push(step_result));
                    if let Some(ui) = window() {
                        sync_checks_ui(&ui);
                    }
                });
            }
            results
        },
        move |ui, _done| {
            with(|p| {
                p.checks_running = false;
                if let Some(lat) = p.latency_result.clone() {
                    p.results.push(lat);
                }
                if from_issues_scan {
                    p.scanning_issues = false;
                }
            });
            let g = state(ui);
            g.set_checks_running(false);
            sync_checks_ui(ui);
            if from_issues_scan {
                g.set_scanning(false);
                g.set_issues_status(format!("checked at {}", local_now_hms()).into());
            }
        },
    );
}

fn scan_driver_latency() {
    let Some(ui) = window() else { return };
    let Some((shell, game_running)) = with(|p| {
        if p.latency_scanning {
            return None;
        }
        let running = p.shell.ctx.presence.current() != GamePresence::NotRunning;
        if !running {
            p.latency_scanning = true;
        }
        Some((p.shell.clone(), running))
    })
    .flatten() else {
        return;
    };

    if game_running {
        state(&ui).set_latency_status("close Critical Ops first, then scan".into());
        return;
    }

    state(&ui).set_latency_scanning(true);
    state(&ui).set_latency_status(format!("recording drivers for {LATENCY_SCAN_SECONDS} seconds…").into());
    ui.global::<PlayState>().set_latency_scanning(true);

    shell.background(
        |ctx| -> Result<Result<DiagnosticResult, String>, String> {
            match ctx.elevation.ensure_started(&ctx.stopping) {
                Ok(true) => {}
                Ok(false) => return Ok(Err("needs administrator rights; the helper did not start".into())),
                Err(e) => return Err(e.to_string()),
            }
            let req = IpcRequest::new(IpcCommand::RunLatencyScan).arg("durationSeconds", LATENCY_SCAN_SECONDS.to_string());
            let resp = ctx.elevation.send(req, &ctx.stopping).map_err(|e| e.to_string())?;
            if !resp.success {
                return Ok(Err(format!("the scan failed: {}", resp.error)));
            }
            if ctx.presence.current() != GamePresence::NotRunning {
                return Ok(Err("Critical Ops started during the scan; close it and scan again".into()));
            }
            let drivers: Vec<DriverLatency> = resp
                .data
                .get("drivers")
                .and_then(|json| serde_json::from_str(json).ok())
                .unwrap_or_default();
            let result = driver_latency_scan::to_result(&drivers, LATENCY_SCAN_SECONDS);
            for report in driver_latency_scan::reports(&result) {
                ctx.issues.report(&report);
            }
            Ok(Ok(result))
        },
        |ui, outcome| {
            with(|p| p.latency_scanning = false);
            state(ui).set_latency_scanning(false);
            ui.global::<PlayState>().set_latency_scanning(false);
            match outcome {
                Ok(Ok(result)) => {
                    let checks_running = with(|p| {
                        let prev_name = p.latency_result.as_ref().map(|r| r.check_name.clone());
                        if let Some(name) = prev_name {
                            p.results.retain(|r| r.check_name != name);
                        }
                        p.latency_result = Some(result.clone());
                        if !p.checks_running {
                            p.results.push(result);
                        }
                        p.checks_running
                    })
                    .unwrap_or(false);
                    if !checks_running {
                        sync_checks_ui(ui);
                    }
                    state(ui).set_latency_status(format!("scanned at {}", local_now_hms()).into());
                }
                Ok(Err(msg)) => state(ui).set_latency_status(msg.into()),
                Err(e) => {
                    tracing::error!(error = %e, "The driver latency scan failed");
                    state(ui).set_latency_status("the scan failed; its error is on the Log tab".into());
                }
            }
        },
    );
}

fn refresh_heartbeat() {
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    shell.background(
        |ctx| ctx.repair_service.heartbeat(),
        |ui, res| match res {
            Ok(text) => state(ui).set_heartbeat(text.into()),
            Err(e) => {
                tracing::error!(error = %e, "Reading the platform heartbeat failed");
                state(ui).set_repair_status("Reading the platform heartbeat failed. Its error is on the Log tab.".into());
            }
        },
    );
}

fn restart_platform() {
    let Some(ui) = window() else { return };
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    state(&ui).set_repair_status("restarting Google Play Games...".into());
    shell.background(
        |ctx| {
            let status = ctx.repair_service.restart_platform(&ctx.stopping)?;
            let hb = ctx.repair_service.heartbeat()?;
            Ok::<_, optima_core::Error>((status, hb))
        },
        |ui, res| match res {
            Ok((status, hb)) => {
                let g = state(ui);
                g.set_repair_status(status.into());
                g.set_heartbeat(hb.into());
            }
            Err(e) => {
                tracing::error!(error = %e, "Restarting Google Play Games failed");
                state(ui).set_repair_status("Restarting Google Play Games failed. Its error is on the Log tab.".into());
            }
        },
    );
}

fn redetect() {
    let Some(ui) = window() else { return };
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    state(&ui).set_repair_status("re-detecting...".into());
    shell.background(
        |ctx| ctx.repair_service.redetect(),
        |ui, res| match res {
            Ok(msg) => state(ui).set_repair_status(msg.into()),
            Err(e) => {
                tracing::error!(error = %e, "Re-detecting installation failed");
                state(ui).set_repair_status("Re-detecting the installation failed. Its error is on the Log tab.".into());
            }
        },
    );
}

fn create_support_archive() {
    let Some((shell, results)) = with(|p| (p.shell.clone(), p.results.clone())) else { return };
    shell.background(
        move |ctx| ctx.repair_service.create_support_archive(&results),
        |ui, msg| state(ui).set_repair_status(msg.into()),
    );
}

// ---------------------------------------------------------------- Crashes

fn list_crash_bundles(ctx: &AppContext) -> Vec<DebugCrashRow> {
    let dir = &ctx.paths.crashes_directory;
    let mut folders: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    folders.sort_by(|a, b| b.cmp(a));
    folders
        .into_iter()
        .take(20)
        .map(|path| {
            let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let modified_ticks = fs::metadata(&path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| (d.as_nanos() / 100) as i64)
                .unwrap_or(0);
            let stamp = at_offset(modified_ticks, crate::win::local_offset(modified_ticks));
            let w = wall(&stamp);
            let captured = format!("{} {}", w.date, w.time.get(..5).unwrap_or(&w.time));
            DebugCrashRow { name: name.into(), captured: captured.into(), path: path.to_string_lossy().to_string().into() }
        })
        .collect()
}

fn load_crashes() {
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    shell.background(
        |ctx| list_crash_bundles(ctx),
        |ui, rows| state(ui).set_crashes(ModelRc::new(VecModel::from(rows))),
    );
}

fn capture_crash_now() {
    let Some(ui) = window() else { return };
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    state(&ui).set_crash_status("capturing...".into());
    shell.background(
        |ctx| ctx.crash_sentinel.capture_manual(),
        |ui, folder| {
            let msg = match folder {
                Some(path) => {
                    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                    format!("captured {name}")
                }
                None => "capture failed, its error is on the Log tab".into(),
            };
            state(ui).set_crash_status(msg.into());
            load_crashes();
        },
    );
}

fn open_crashes_folder() {
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    let dir = shell.ctx.paths.crashes_directory.clone();
    let _ = fs::create_dir_all(&dir);
    if let Err(e) = optima_win::launchers::shell_execute(&dir.to_string_lossy(), None) {
        tracing::warn!(error = %e, "Opening crashes folder failed");
    }
}

fn export_crash_redacted(path_str: &str) {
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    let path = path_str.to_string();
    shell.background(
        move |_ctx| export_redacted_zip(Path::new(&path)),
        |ui, res| {
            let msg = match res {
                Ok(zip) => {
                    let name = zip.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                    format!("redacted zip ready: {name}")
                }
                Err(e) => {
                    tracing::warn!(error = %e, "Redacted crash export failed");
                    "export failed, its error is on the Log tab".into()
                }
            };
            state(ui).set_crash_status(msg.into());
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarize_checks_matches_every_combination() {
        let pass = DiagnosticResult::new("A", DiagnosticStatus::Pass);
        let warn = DiagnosticResult::new("B", DiagnosticStatus::Warning);
        let fail = DiagnosticResult::new("C", DiagnosticStatus::Fail);
        assert_eq!(summarize_checks(&[pass.clone()]), "All good. 1/1 checks passed.");
        assert_eq!(summarize_checks(&[pass.clone(), warn.clone()]), "1/2 passed, 1 warning(s), nothing blocking.");
        assert_eq!(summarize_checks(&[pass.clone(), fail.clone()]), "1 check(s) need attention.");
        assert_eq!(summarize_checks(&[pass, warn, fail]), "1 check(s) need attention, 1 warning(s).");
    }

    #[test]
    fn guide_filter_matches_case_insensitively() {
        let all = filter_guide("");
        assert_eq!(all.len(), error_catalog::ALL.len());
        let vdd = filter_guide("vdd_no_display");
        assert!(vdd.iter().any(|r| r.code.as_str() == "VDD_NO_DISPLAY"));
    }
}
