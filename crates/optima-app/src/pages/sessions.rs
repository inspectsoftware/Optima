//! SESSIONS (Views/SessionsView.xaml, ViewModels/SessionsViewModel.cs, GuidedBenchmarkViewModel.cs):
//! weekly digest + CSV/PDF export, FPS trends + per-profile bars, WHAT HELPS boost effect panel,
//! session history + per-session detail drill-down + API stats refresh, match history with
//! add/edit/delete, guided A/B benchmark and profile benchmark comparison.
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

use optima_core::boost::player_keys;
use optima_core::configuration::profile_hash;
use optima_core::error::Cancel;
use optima_core::exports::simple_pdf;
use optima_core::health::clock::{at_offset, wall};
use optima_core::json::{Stamp, unix_ticks_now};
use optima_core::models::{LaunchKind, LaunchProfile, MatchRecord, SessionRecord, TweakStatus};
use optima_core::statistics::{
    BOOST_MINIMUM_SESSIONS, BenchmarkPlanState, BenchmarkRunOutcome, BoostEffect, GuidedBenchmarkPlan, aggregate_stats, boost_effects,
    compare, compare_per_run, session_trend,
};
use optima_core::stats::{
    CopsApiClient, CopsModeStats, DEFAULT_ATTEMPTS, DEFAULT_MATCH_SESSIONS, DEFAULT_RETRY_DELAY, FetchProfile, SessionStatsRefresher,
    tracked_player_digest::{build_weekly, to_csv},
};
use optima_core::text;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::context::AppContext;
use crate::shell::Shell;
use crate::{
    MainWindow, SessionBoostEffectRow, SessionHistoryRow, SessionInfoRow, SessionMatchRow, SessionProfileTrendRow, SessionsState,
};

const TREND_LENGTH: usize = 20;
const MATCH_MODES: [&str; 3] = ["ranked", "casual", "custom"];
const MATCH_RESULTS: [&str; 2] = ["win", "loss"];
const RUN_OPTIONS: [usize; 3] = [3, 5, 7];

pub fn format_short_stamp(stamp: Option<&Stamp>) -> String {
    let Some(stamp) = stamp else { return String::new() };
    let w = wall(stamp);
    let md = w.date.get(5..).unwrap_or(&w.date);
    let hm = w.time.get(..5).unwrap_or(&w.time);
    format!("{md} {hm}")
}

pub fn format_full_stamp(stamp: Option<&Stamp>) -> String {
    let Some(stamp) = stamp else { return String::new() };
    let w = wall(stamp);
    format!("{} {}", w.date, w.time)
}

pub fn format_duration(d: Duration) -> String {
    let secs = d.as_secs();
    format!("{:02}:{:02}:{:02}", secs / 3600, (secs % 3600) / 60, secs % 60)
}

pub fn format_network(record: &SessionRecord) -> String {
    match &record.network {
        Some(n) => format!("{:.0} ms · {:.1} jit · {:.1}%", n.average_ping_ms, n.jitter_ms, n.packet_loss_pct),
        None => String::new(),
    }
}

pub fn format_signed_int(value: Option<f64>) -> String {
    let rounded = value.unwrap_or(0.0).round() as i64;
    if rounded > 0 {
        format!("+{rounded}")
    } else {
        rounded.to_string()
    }
}

pub fn boost_effect_row(e: &BoostEffect) -> SessionBoostEffectRow {
    let has = e.has_enough();
    let low_text = if has {
        format!(
            "1% low {:.0} vs {:.0} ({})",
            e.one_percent_low_on.unwrap_or(0.0),
            e.one_percent_low_off.unwrap_or(0.0),
            format_signed_int(e.one_percent_low_delta()),
        )
    } else {
        format!("too few sessions · needs {BOOST_MINIMUM_SESSIONS} on and {BOOST_MINIMUM_SESSIONS} off")
    };
    let average_text = if has {
        format!(
            "avg {:.0} vs {:.0} ({})",
            e.average_fps_on.unwrap_or(0.0),
            e.average_fps_off.unwrap_or(0.0),
            format_signed_int(e.average_fps_delta()),
        )
    } else {
        String::new()
    };
    SessionBoostEffectRow {
        name: e.name.into(),
        count_text: format!("{} on · {} off", e.sessions_on, e.sessions_off).into(),
        low_text: low_text.into(),
        average_text: average_text.into(),
    }
}

pub fn history_row(record: &SessionRecord, config_changed: bool) -> SessionHistoryRow {
    let kind = match record.launch_kind {
        LaunchKind::Watch => "WATCH",
        LaunchKind::Benchmark => "BENCH",
        LaunchKind::Play => "PLAY",
    };
    let has = record.stats.has_data();
    SessionHistoryRow {
        started: format_short_stamp(record.started_at.as_ref()).into(),
        profile: record.profile_name.clone().into(),
        kind: kind.into(),
        duration: format_duration(record.duration).into(),
        avg_fps: if has { format!("{:.0}", record.stats.average_fps) } else { "-".into() }.into(),
        one_percent_low: if has { format!("{:.0}", record.stats.one_percent_low_fps) } else { "-".into() }.into(),
        p99: if has { format!("{:.1} ms", record.stats.p99_frametime_ms) } else { "-".into() }.into(),
        network: format_network(record).into(),
        config_tag: if config_changed { "CFG" } else { "" }.into(),
    }
}

pub fn match_row(m: &MatchRecord) -> SessionMatchRow {
    let kda = if m.kills.is_none() && m.deaths.is_none() {
        "-".to_string()
    } else {
        let f = |v: Option<i64>| v.map_or_else(|| "?".to_string(), |n| n.to_string());
        format!("{}/{}/{}", f(m.kills), f(m.deaths), f(m.assists))
    };
    SessionMatchRow {
        started: format_short_stamp(m.started_at.as_ref()).into(),
        mode_tag: m.mode.to_ascii_uppercase().into(),
        result_text: m.result.to_ascii_uppercase().into(),
        is_win: m.result.eq_ignore_ascii_case("win"),
        kda: kda.into(),
        map: m.map.clone().unwrap_or_default().into(),
        source_tag: m.source.to_ascii_uppercase().into(),
    }
}

pub fn detail_rows(record: &SessionRecord) -> Vec<SessionInfoRow> {
    let mut rows = vec![
        info("Started", format_full_stamp(record.started_at.as_ref())),
        info("Profile", format!("{} · {}", record.profile_name, record.profile_hash)),
        info("Kind", record.launch_kind.name().to_ascii_lowercase()),
        info("Duration", format_duration(record.duration)),
    ];
    if record.stats.has_data() {
        rows.push(info("Average FPS", format!("{:.1}", record.stats.average_fps)));
        rows.push(info("1% low", format!("{:.1}", record.stats.one_percent_low_fps)));
        rows.push(info("0.1% low", format!("{:.1}", record.stats.point_one_percent_low_fps)));
        rows.push(info("Average frametime", format!("{:.2} ms", record.stats.average_frametime_ms)));
        rows.push(info("P95 / P99 frametime", format!("{:.2} / {:.2} ms", record.stats.p95_frametime_ms, record.stats.p99_frametime_ms)));
    } else {
        rows.push(info("FPS data", "not captured for this session".into()));
    }
    if record.network.is_some() {
        rows.push(info("Network", format_network(record)));
    }
    rows.push(match &record.stats_baseline {
        Some(b) => info("API snapshot", format!("season {} totals kept · refresh stats can re-query it", b.season)),
        None => info("API snapshot", "none stored · this session cannot be re-queried".into()),
    });
    if let Some(delta) = &record.stats_delta {
        let mut add = |label: &str, s: CopsModeStats| {
            if !s.is_zero() {
                rows.push(info(label, format!("{}/{}/{} · {}W-{}L", s.kills, s.deaths, s.assists, s.wins, s.losses)));
            }
        };
        add("Ranked (this session)", delta.ranked);
        add("Casual (this session)", delta.casual);
        add("Custom (this session)", delta.custom);
    }
    if let Some(v) = &record.game_version
        && !v.is_empty()
    {
        rows.push(info("Game version", v.clone()));
    }
    rows
}

fn info(label: &str, value: String) -> SessionInfoRow {
    SessionInfoRow { label: label.into(), value: value.into() }
}

pub fn profile_trend_rows(history: &[SessionRecord]) -> Vec<SessionProfileTrendRow> {
    let mut by_name: Vec<(String, Vec<SessionRecord>)> = Vec::new();
    for s in history.iter().filter(|s| s.stats.has_data()) {
        if let Some((_, list)) = by_name.iter_mut().find(|(n, _)| text::eq_ignore_case(n, &s.profile_name)) {
            list.push(s.clone());
        } else {
            by_name.push((s.profile_name.clone(), vec![s.clone()]));
        }
    }
    let mut groups: Vec<(String, f64, usize)> = by_name
        .into_iter()
        .filter_map(|(name, list)| {
            let stats = aggregate_stats(&list);
            stats.has_data().then_some((name, stats.average_fps, list.len()))
        })
        .collect();
    groups.sort_by(|a, b| b.1.total_cmp(&a.1));
    let max = groups.iter().map(|g| g.1).fold(0.0_f64, f64::max).max(1.0);
    groups
        .into_iter()
        .map(|(name, avg, count)| SessionProfileTrendRow {
            name: name.into(),
            average_fps: avg as f32,
            bar_maximum: max as f32,
            average_text: format!("{avg:.0} fps").into(),
            count_text: if count == 1 { "1 session".into() } else { format!("{count} sessions") }.into(),
        })
        .collect()
}

pub fn trend_legend(values: &[f64], config_changes: usize) -> String {
    if values.is_empty() {
        return "no completed sessions with fps data yet".into();
    }
    let min = values.iter().copied().fold(f64::INFINITY, f64::min);
    let max = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let avg = values.iter().sum::<f64>() / values.len() as f64;
    let changes = match config_changes {
        0 => String::new(),
        1 => " · 1 config change".into(),
        n => format!(" · {n} config changes"),
    };
    format!("avg fps · last {} sessions · oldest to newest · {min:.0} min · {avg:.0} avg · {max:.0} max{changes}", values.len())
}

pub fn samples_legend(samples: &[f64]) -> String {
    let min = samples.iter().copied().fold(f64::INFINITY, f64::min);
    let max = samples.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let avg = samples.iter().sum::<f64>() / samples.len() as f64;
    format!("fps per second · {} samples · {min:.0} min · {avg:.0} avg · {max:.0} max", samples.len())
}

fn today_yyyymmdd() -> String {
    let now = unix_ticks_now();
    let local = at_offset(now, crate::win::local_offset(now));
    wall(&local).date.replace('-', "")
}

fn now_local_stamp() -> Stamp {
    let now = unix_ticks_now();
    at_offset(now, crate::win::local_offset(now))
}

fn parse_count(text: &str) -> Option<i64> {
    text.trim().parse::<i64>().ok().filter(|v| *v >= 0)
}

fn make_refresher<'a>(ctx: &'a AppContext) -> SessionStatsRefresher<'a> {
    let fetch: FetchProfile<'a> = Box::new(|ign, account_id, _cancel| {
        let lookup = CopsApiClient::new(optima_core::net::shared()).lookup_player(ign, account_id);
        if lookup.is_found() { lookup.profile } else { None }
    });
    SessionStatsRefresher::new(&*ctx.session_store, &ctx.settings.service, fetch, Box::new(move || ctx.game_running()))
}

fn enabled_tweak_ids(ctx: &AppContext) -> Vec<String> {
    let mut ids: Vec<String> = ctx
        .tweaks
        .states()
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s.status == TweakStatus::Enabled)
        .map(|s| s.definition.id)
        .collect();
    ids.sort();
    ids
}

struct Guided {
    plan: Option<GuidedBenchmarkPlan>,
    cancel: Option<Cancel>,
    cancel_requested: bool,
    run_log: Vec<String>,
}

impl Default for Guided {
    fn default() -> Self {
        Self { plan: None, cancel: None, cancel_requested: false, run_log: Vec::new() }
    }
}

struct Page {
    shell: Rc<Shell>,
    rows: Vec<(SessionRecord, bool)>,
    selected_id: Option<i64>,
    matches: Vec<MatchRecord>,
    editing_match_id: Option<i64>,
    profiles: Vec<LaunchProfile>,
    refreshing_stats: bool,
    refreshing_matches: bool,
    guided: Guided,
}

thread_local! {
    static PAGE: RefCell<Option<Page>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Page) -> R) -> Option<R> {
    PAGE.with(|p| p.borrow_mut().as_mut().map(f))
}

pub fn install(ui: &MainWindow, shell: &Rc<Shell>) {
    PAGE.with(|p| {
        *p.borrow_mut() = Some(Page {
            shell: shell.clone(),
            rows: Vec::new(),
            selected_id: None,
            matches: Vec::new(),
            editing_match_id: None,
            profiles: Vec::new(),
            refreshing_stats: false,
            refreshing_matches: false,
            guided: Guided::default(),
        });
    });

    let g = ui.global::<SessionsState>();
    g.on_export_csv(export_csv);
    g.on_export_pdf(export_pdf);
    g.on_reload(|| reload(None));
    g.on_refresh_stats(refresh_stats);
    g.on_select_row(|idx| select_row_index(idx as usize));
    g.on_refresh_matches(refresh_matches);
    g.on_edit_match(|idx| edit_match(idx as usize));
    g.on_delete_match(|idx| delete_match(idx as usize));
    g.on_save_match_form(save_match_form);
    g.on_guided_start_plan(guided_start_plan);
    g.on_guided_run_next(guided_run_next);
    g.on_guided_cancel_plan(guided_cancel_plan);
    g.on_compare(compare_profiles);

    shell.on_page_shown("SESSIONS", |on_screen| {
        if on_screen {
            reload(None);
        }
    });
}

struct ReloadBundle {
    history: Vec<SessionRecord>,
    profiles: Vec<LaunchProfile>,
    matches: Vec<MatchRecord>,
    player_keys: Vec<String>,
}

fn reload(reselect_id: Option<i64>) {
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    shell.background(
        |ctx| {
            let history = ctx.session_store.session_summaries(200).unwrap_or_else(|e| {
                tracing::error!(error = %e, "Loading session history failed");
                Vec::new()
            });
            let profiles = ctx.profiles.profiles().unwrap_or_default();
            let matches = ctx.session_store.matches(50).unwrap_or_default();
            let settings = ctx.settings.get();
            ReloadBundle { history, profiles, matches, player_keys: player_keys(&settings) }
        },
        move |ui, bundle| apply_reload(ui, bundle, reselect_id),
    );
}

fn apply_reload(ui: &MainWindow, bundle: ReloadBundle, reselect_id: Option<i64>) {
    let trend = session_trend(&bundle.history, TREND_LENGTH);
    let changed_ids: HashSet<i64> = trend.iter().filter(|p| p.config_changed).map(|p| p.session.id).collect();
    let new_rows: Vec<(SessionRecord, bool)> = bundle.history.iter().cloned().map(|r| {
        let changed = changed_ids.contains(&r.id);
        (r, changed)
    }).collect();

    let selected_idx = with(|p| {
        let same_rows = new_rows.len() == p.rows.len() && new_rows.iter().zip(&p.rows).all(|(a, b)| a == b);
        if !same_rows || reselect_id.is_some() {
            p.rows = new_rows;
        }
        let target_id = reselect_id.or(p.selected_id);
        let idx = target_id
            .and_then(|id| p.rows.iter().position(|(r, _)| r.id == id))
            .or_else(|| (!p.rows.is_empty()).then_some(0));
        p.selected_id = idx.map(|i| p.rows[i].0.id);

        let same_profiles = p.profiles == bundle.profiles;
        if !same_profiles {
            p.profiles = bundle.profiles.clone();
        }
        p.matches = bundle.matches.clone();
        (idx, same_profiles)
    });

    let Some((selected_idx, same_profiles)) = selected_idx else { return };
    let g = ui.global::<SessionsState>();

    // Weekly digest
    let digest = build_weekly(&bundle.history, unix_ticks_now());
    g.set_has_weekly(digest.session_count > 0);
    g.set_weekly_headline(digest.headline().into());
    g.set_weekly_details(
        if digest.session_count == 0 {
            String::new()
        } else {
            format!(
                "win rate {} · 1% low {:.0} · best of {} sessions",
                digest.win_rate_text(),
                digest.one_percent_low.unwrap_or(0.0),
                digest.session_count
            )
        }
        .into(),
    );

    // Trends
    let trend_vals: Vec<f64> = trend.iter().map(|p| p.session.stats.average_fps).collect();
    let changes = trend.iter().filter(|p| p.config_changed).count();
    g.set_has_trend(!trend_vals.is_empty());
    g.set_trend_values(ModelRc::new(VecModel::from(trend_vals.iter().map(|v| *v as f32).collect::<Vec<_>>())));
    g.set_trend_legend(trend_legend(&trend_vals, changes).into());
    g.set_profile_trends(ModelRc::new(VecModel::from(profile_trend_rows(&bundle.history))));

    // What helps
    let has_boost = bundle.history.iter().any(|s| s.boost.is_some());
    let keys: Vec<&str> = bundle.player_keys.iter().map(String::as_str).collect();
    let effects: Vec<SessionBoostEffectRow> = boost_effects(&bundle.history, &keys).iter().map(boost_effect_row).collect();
    g.set_has_boost_records(has_boost);
    g.set_boost_effects(ModelRc::new(VecModel::from(effects)));

    // History table
    let ui_rows: Vec<SessionHistoryRow> = with(|p| p.rows.iter().map(|(r, c)| history_row(r, *c)).collect()).unwrap_or_default();
    g.set_rows(ModelRc::new(VecModel::from(ui_rows)));
    g.set_selected_row(selected_idx.map_or(-1, |i| i as i32));

    // Profiles dropdowns (keep current selection when list didn't change)
    if !same_profiles {
        let names: Vec<SharedString> = bundle.profiles.iter().map(|p| SharedString::from(p.name.as_str())).collect();
        g.set_profile_names(ModelRc::new(VecModel::from(names)));
        if g.get_guided_profile_a() < 0 && !bundle.profiles.is_empty() {
            g.set_guided_profile_a(0);
        }
        if g.get_guided_profile_b() < 0 && bundle.profiles.len() > 1 {
            g.set_guided_profile_b(1);
        }
        if g.get_compare_profile_a() < 0 && !bundle.profiles.is_empty() {
            g.set_compare_profile_a(0);
        }
        if g.get_compare_profile_b() < 0 && bundle.profiles.len() > 1 {
            g.set_compare_profile_b(1);
        }
    }

    push_matches(ui, &bundle.matches);
    if let Some(idx) = selected_idx {
        show_detail(ui, idx);
    } else {
        g.set_has_detail(false);
    }
}

fn push_matches(ui: &MainWindow, matches: &[MatchRecord]) {
    let g = ui.global::<SessionsState>();
    let rows: Vec<SessionMatchRow> = matches.iter().map(match_row).collect();
    g.set_matches(ModelRc::new(VecModel::from(rows)));
    let ranked: Vec<&MatchRecord> = matches.iter().filter(|m| m.mode == "ranked").collect();
    let summary = if ranked.is_empty() {
        String::new()
    } else {
        let wins = ranked.iter().filter(|m| m.result.eq_ignore_ascii_case("win")).count();
        let losses = ranked.len() - wins;
        format!("ranked {wins}W - {losses}L over {} listed", ranked.len())
    };
    g.set_matches_summary(summary.into());
}

fn select_row_index(idx: usize) {
    let Some(ui) = with(|p| {
        if let Some((r, _)) = p.rows.get(idx) {
            p.selected_id = Some(r.id);
        }
        p.shell.ui.upgrade()
    })
    .flatten() else {
        return;
    };
    ui.global::<SessionsState>().set_selected_row(idx as i32);
    show_detail(&ui, idx);
}

fn show_detail(ui: &MainWindow, idx: usize) {
    let Some((shell, record)) = with(|p| Some((p.shell.clone(), p.rows.get(idx)?.0.clone()))).flatten() else {
        ui.global::<SessionsState>().set_has_detail(false);
        return;
    };
    let g = ui.global::<SessionsState>();
    g.set_has_detail(true);
    g.set_detail_rows(ModelRc::new(VecModel::from(detail_rows(&record))));
    let tweaks = if record.tweak_ids.is_empty() { "no tweaks were enabled".into() } else { record.tweak_ids.join(" · ") };
    g.set_detail_tweaks(tweaks.into());

    if record.fps_samples.len() > 1 {
        apply_samples(&g, &record.fps_samples);
        return;
    }
    g.set_detail_values(ModelRc::new(VecModel::<f32>::default()));
    g.set_detail_sparkline_legend("".into());
    let id = record.id;
    shell.background(
        move |ctx| ctx.session_store.sessions_by_ids(&[id]).ok().and_then(|v| v.into_iter().next()).map(|s| s.fps_samples).unwrap_or_default(),
        move |ui, samples| {
            let still_selected = with(|p| p.selected_id == Some(id)).unwrap_or(false);
            if still_selected && samples.len() > 1 {
                apply_samples(&ui.global::<SessionsState>(), &samples);
            }
        },
    );
}

fn apply_samples(g: &SessionsState, samples: &[f64]) {
    g.set_detail_values(ModelRc::new(VecModel::from(samples.iter().map(|v| *v as f32).collect::<Vec<_>>())));
    g.set_detail_sparkline_legend(samples_legend(samples).into());
}

fn export_csv() {
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    let owner = shell.ui.upgrade().and_then(|ui| crate::win::hwnd_of(ui.window()));
    let name = format!("optima-sessions-{}.csv", today_yyyymmdd());
    let Some(path) = crate::win::save_file_dialog(owner, &name, &[("CSV (*.csv)", "*.csv")]) else { return };
    shell.background(
        move |ctx| {
            let history = ctx.session_store.session_summaries(500)?;
            std::fs::write(&path, to_csv(&history))?;
            Ok::<_, optima_core::Error>(format!("Exported {} sessions to {}.", history.len(), path.display()))
        },
        |ui, result| {
            let msg = match result {
                Ok(m) => m,
                Err(e) => format!("Could not write the export: {e}"),
            };
            ui.global::<SessionsState>().set_status_message(msg.into());
        },
    );
}

fn export_pdf() {
    let Some((shell, rows)) = with(|p| (p.shell.clone(), p.rows.iter().take(60).map(|(r, c)| history_row(r, *c)).collect::<Vec<_>>())) else {
        return;
    };
    let owner = shell.ui.upgrade().and_then(|ui| crate::win::hwnd_of(ui.window()));
    let name = format!("optima-weekly-{}.pdf", today_yyyymmdd());
    let Some(path) = crate::win::save_file_dialog(owner, &name, &[("PDF (*.pdf)", "*.pdf")]) else { return };
    let formatted_rows: Vec<String> = rows
        .into_iter()
        .map(|r| format!("{}  {:<18} {:<6} {}  {:>6} fps  {}", r.started, r.profile, r.kind, r.duration, r.avg_fps, r.network))
        .collect();
    shell.background(
        move |ctx| {
            let history = ctx.session_store.session_summaries(500)?;
            let digest = build_weekly(&history, unix_ticks_now());
            let mut lines = vec![
                "WEEKLY DIGEST".to_string(),
                digest.headline(),
                if digest.session_count == 0 {
                    String::new()
                } else {
                    format!("win rate {} · 1% low {:.0}", digest.win_rate_text(), digest.one_percent_low.unwrap_or(0.0))
                },
                String::new(),
                "SESSIONS (newest first)".to_string(),
            ];
            lines.extend(formatted_rows);
            std::fs::write(&path, simple_pdf(&lines, "Optima sessions"))?;
            Ok::<_, optima_core::Error>(format!("Exported to {}.", path.display()))
        },
        |ui, result| {
            let msg = match result {
                Ok(m) => m,
                Err(e) => format!("Could not write the export: {e}"),
            };
            ui.global::<SessionsState>().set_status_message(msg.into());
        },
    );
}

fn sync_can_refresh(ui: &MainWindow) {
    let can = with(|p| !p.refreshing_stats && !p.refreshing_matches).unwrap_or(true);
    ui.global::<SessionsState>().set_can_refresh(can);
}

fn refresh_stats() {
    let Some((shell, target)) = with(|p| {
        if p.refreshing_stats || p.refreshing_matches {
            return None;
        }
        let target = p
            .selected_id
            .and_then(|id| p.rows.iter().find(|(r, _)| r.id == id))
            .or_else(|| p.rows.first())
            .map(|(r, _)| (r.id, format_short_stamp(r.started_at.as_ref())));
        let ui = p.shell.ui.upgrade()?;
        let g = ui.global::<SessionsState>();
        let Some((id, started)) = target else {
            g.set_stats_refresh_ok(false);
            g.set_stats_refresh_status("No session to refresh yet - play one first.".into());
            return None;
        };
        p.refreshing_stats = true;
        g.set_can_refresh(false);
        g.set_stats_refresh_ok(false);
        g.set_stats_refresh_status(format!("asking the stats API about {started}...").into());
        Some((p.shell.clone(), id))
    })
    .flatten() else {
        return;
    };

    shell.background(
        move |ctx| make_refresher(ctx).refresh(target, DEFAULT_ATTEMPTS, DEFAULT_RETRY_DELAY, &ctx.stopping),
        move |ui, result| {
            with(|p| p.refreshing_stats = false);
            sync_can_refresh(ui);
            let g = ui.global::<SessionsState>();
            match result {
                Ok(res) => {
                    let updated = res.updated();
                    g.set_stats_refresh_ok(updated);
                    g.set_stats_refresh_status(res.message.into());
                    if updated {
                        reload(Some(target));
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, session = target, "Refreshing the stats failed");
                    g.set_stats_refresh_ok(false);
                    g.set_stats_refresh_status("the stats refresh failed - see the log for details.".into());
                }
            }
        },
    );
}

fn refresh_matches() {
    let Some(shell) = with(|p| {
        if p.refreshing_stats || p.refreshing_matches {
            return None;
        }
        let ui = p.shell.ui.upgrade()?;
        let g = ui.global::<SessionsState>();
        p.refreshing_matches = true;
        g.set_can_refresh(false);
        g.set_matches_refresh_ok(false);
        g.set_matches_refresh_status("asking the stats API about the recent sessions...".into());
        Some(p.shell.clone())
    })
    .flatten() else {
        return;
    };

    shell.background(
        |ctx| make_refresher(ctx).refresh_recent_matches(DEFAULT_MATCH_SESSIONS, DEFAULT_ATTEMPTS, DEFAULT_RETRY_DELAY, &ctx.stopping),
        |ui, result| {
            with(|p| p.refreshing_matches = false);
            sync_can_refresh(ui);
            let g = ui.global::<SessionsState>();
            match result {
                Ok(res) => {
                    let updated = res.updated();
                    g.set_matches_refresh_ok(updated);
                    g.set_matches_refresh_status(res.message.into());
                    if updated {
                        let keep = with(|p| p.selected_id).flatten();
                        reload(keep);
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "Refreshing the recent matches from the API failed");
                    g.set_matches_refresh_ok(false);
                    g.set_matches_refresh_status("the matches refresh failed - see the log for details.".into());
                }
            }
        },
    );
}

fn edit_match(idx: usize) {
    with(|p| {
        let (Some(m), Some(ui)) = (p.matches.get(idx).cloned(), p.shell.ui.upgrade()) else { return };
        p.editing_match_id = Some(m.id);
        let g = ui.global::<SessionsState>();
        g.set_match_form_label("save edit".into());
        let mode_idx = MATCH_MODES.iter().position(|x| x.eq_ignore_ascii_case(&m.mode)).unwrap_or(0) as i32;
        let res_idx = MATCH_RESULTS.iter().position(|x| x.eq_ignore_ascii_case(&m.result)).unwrap_or(0) as i32;
        g.set_add_mode_index(mode_idx);
        g.set_add_result_index(res_idx);
        g.set_add_kills(m.kills.map(|v| v.to_string()).unwrap_or_default().into());
        g.set_add_deaths(m.deaths.map(|v| v.to_string()).unwrap_or_default().into());
        g.set_add_assists(m.assists.map(|v| v.to_string()).unwrap_or_default().into());
        g.set_add_map(m.map.unwrap_or_default().into());
    });
}

fn clear_match_form(ui: &MainWindow) {
    with(|p| p.editing_match_id = None);
    let g = ui.global::<SessionsState>();
    g.set_match_form_label("add match".into());
    g.set_add_kills("".into());
    g.set_add_deaths("".into());
    g.set_add_assists("".into());
    g.set_add_map("".into());
}

fn save_match_form() {
    let Some((shell, record, is_edit)) = with(|p| {
        let ui = p.shell.ui.upgrade()?;
        let g = ui.global::<SessionsState>();
        let mode = MATCH_MODES.get(g.get_add_mode_index().max(0) as usize).copied().unwrap_or("ranked");
        let result = MATCH_RESULTS.get(g.get_add_result_index().max(0) as usize).copied().unwrap_or("win");
        let map_raw = g.get_add_map().to_string();
        let map = (!map_raw.trim().is_empty()).then(|| map_raw.trim().to_string());
        let editing = p.editing_match_id;
        let original = editing.and_then(|id| p.matches.iter().find(|m| m.id == id).cloned());
        let record = MatchRecord {
            id: editing.unwrap_or(0),
            session_id: original.as_ref().and_then(|o| o.session_id),
            started_at: original.as_ref().and_then(|o| o.started_at.clone()).or_else(|| Some(now_local_stamp())),
            mode: mode.into(),
            result: result.into(),
            kills: parse_count(&g.get_add_kills()),
            deaths: parse_count(&g.get_add_deaths()),
            assists: parse_count(&g.get_add_assists()),
            map,
            source: if editing.is_some() { "edited" } else { "manual" }.into(),
            note: original.and_then(|o| o.note),
        };
        Some((p.shell.clone(), record, editing.is_some()))
    })
    .flatten() else {
        return;
    };

    shell.background(
        move |ctx| {
            if is_edit {
                ctx.session_store.update_match(&record)?;
            } else {
                ctx.session_store.save_match(&record)?;
            }
            ctx.session_store.matches(50)
        },
        |ui, result| match result {
            Ok(matches) => {
                clear_match_form(ui);
                with(|p| p.matches = matches.clone());
                push_matches(ui, &matches);
            }
            Err(e) => tracing::warn!(error = %e, "Saving match failed"),
        },
    );
}

fn delete_match(idx: usize) {
    let Some((shell, id)) = with(|p| Some((p.shell.clone(), p.matches.get(idx)?.id))).flatten() else { return };
    shell.background(
        move |ctx| {
            ctx.session_store.delete_match(id)?;
            ctx.session_store.matches(50)
        },
        move |ui, result| match result {
            Ok(matches) => {
                let was_editing = with(|p| p.editing_match_id == Some(id)).unwrap_or(false);
                if was_editing {
                    clear_match_form(ui);
                }
                with(|p| p.matches = matches.clone());
                push_matches(ui, &matches);
            }
            Err(e) => tracing::warn!(error = %e, "Deleting match failed"),
        },
    );
}

// ---- Guided A/B benchmark --------------------------------------------------------------------

fn guided_start_plan() {
    let Some((shell, profile_a, profile_b, runs)) = with(|p| {
        let ui = p.shell.ui.upgrade()?;
        let g = ui.global::<SessionsState>();
        let a = p.profiles.get(g.get_guided_profile_a().max(0) as usize).cloned();
        let b = p.profiles.get(g.get_guided_profile_b().max(0) as usize).cloned();
        let (Some(a), Some(b)) = (a, b) else {
            g.set_guided_status("pick both profiles first".into());
            return None;
        };
        if text::eq_ignore_case(&a.name, &b.name) {
            g.set_guided_status("pick two different profiles".into());
            return None;
        }
        let runs = RUN_OPTIONS.get(g.get_guided_runs_index().max(0) as usize).copied().unwrap_or(3);
        Some((p.shell.clone(), a, b, runs))
    })
    .flatten() else {
        return;
    };

    shell.background(
        move |ctx| {
            let tweaks = enabled_tweak_ids(ctx);
            let hash_a = profile_hash(&profile_a);
            let hash_b = profile_hash(&profile_b);
            (profile_a.name, profile_b.name, runs, tweaks, hash_a, hash_b)
        },
        |ui, (name_a, name_b, runs, tweaks, hash_a, hash_b)| {
            let mut plan = GuidedBenchmarkPlan::new(&name_a, &name_b, runs);
            plan.set_baseline(&tweaks, &hash_a, &hash_b);
            let progress = plan.progress();
            with(|p| {
                p.guided.plan = Some(plan);
                p.guided.cancel = Some(Cancel::new());
                p.guided.cancel_requested = false;
                p.guided.run_log.clear();
            });
            let g = ui.global::<SessionsState>();
            g.set_guided_run_log(ModelRc::new(VecModel::<SharedString>::default()));
            g.set_guided_has_result(false);
            g.set_guided_plan_active(true);
            g.set_guided_can_run_next(true);
            g.set_guided_progress(progress.into());
            g.set_guided_status("plan ready · every run launches the game, plays until you quit it, then counts".into());
        },
    );
}

fn finish_plan_ui(ui: &MainWindow) {
    let progress = with(|p| {
        p.guided.cancel = None;
        p.guided.plan.as_ref().map(GuidedBenchmarkPlan::progress).unwrap_or_default()
    })
    .unwrap_or_default();
    let g = ui.global::<SessionsState>();
    g.set_guided_plan_active(false);
    g.set_guided_can_run_next(false);
    g.set_guided_progress(progress.into());
}

fn guided_run_next() {
    let Some((shell, name_a, name_b, cancel)) = with(|p| {
        let plan = p.guided.plan.as_ref()?;
        if plan.state != BenchmarkPlanState::AwaitingNextRun {
            return None;
        }
        let cancel = p.guided.cancel.clone()?;
        Some((p.shell.clone(), plan.profile_a.clone(), plan.profile_b.clone(), cancel))
    })
    .flatten() else {
        return;
    };

    shell.background(
        move |ctx| {
            let cur_a = ctx.profiles.profile(&name_a)?;
            let cur_b = ctx.profiles.profile(&name_b)?;
            let tweaks = enabled_tweak_ids(ctx);
            Ok::<_, optima_core::Error>((tweaks, profile_hash(&cur_a), profile_hash(&cur_b)))
        },
        move |ui, baseline_check| {
            let (tweaks, hash_a, hash_b) = match baseline_check {
                Ok(v) => v,
                Err(e) => {
                    tracing::error!(error = %e, "Guided benchmark drift check failed");
                    with(|p| {
                        if let Some(plan) = p.guided.plan.as_mut() {
                            plan.abort();
                        }
                    });
                    finish_plan_ui(ui);
                    ui.global::<SessionsState>().set_guided_status("the run failed unexpectedly · see logs".into());
                    return;
                }
            };

            let next = with(|p| {
                let plan = p.guided.plan.as_mut()?;
                let drift = plan.check_drift(&tweaks, &hash_a, &hash_b);
                if drift.has_drift {
                    plan.abort();
                    return Some(Err(drift.message));
                }
                let next_name = plan.next_profile_name()?.to_string();
                let run_number = plan.completed_runs() + 1;
                plan.begin_run();
                Some(Ok((p.shell.clone(), next_name, run_number, plan.progress())))
            })
            .flatten();

            let (shell, profile_name, run_number, progress) = match next {
                Some(Ok(v)) => v,
                Some(Err(msg)) => {
                    finish_plan_ui(ui);
                    ui.global::<SessionsState>().set_guided_status(format!("FAIL · {msg}").into());
                    return;
                }
                None => return,
            };

            let g = ui.global::<SessionsState>();
            g.set_guided_can_run_next(false);
            g.set_guided_progress(progress.into());
            g.set_guided_status("session running · quit the game when the round is done".into());

            let run_profile = profile_name.clone();
            shell.background(
                move |ctx| {
                    let profile = ctx.profiles.profile(&run_profile)?;
                    if !ctx.orchestrator.is_session_active()
                        && let Some(capture) = &ctx.capture
                    {
                        let cap = capture.clone();
                        std::thread::spawn(move || {
                            cap.ensure_helper();
                        });
                    }
                    Ok::<_, optima_core::Error>(ctx.orchestrator.run_session(&profile, LaunchKind::Benchmark, false, &cancel))
                },
                move |ui, result| match result {
                    Ok(launch) => {
                        let has_data = launch.session.as_ref().is_some_and(|s| s.stats.has_data());
                        let session_id = launch.session.as_ref().map_or(0, |s| s.id);
                        let avg_fps = launch.session.as_ref().map_or(0.0, |s| s.stats.average_fps);
                        let err_title = launch.error.as_ref().map_or("failed", |e| e.title.as_str()).to_string();

                        let next_action = with(|p| {
                            let plan = p.guided.plan.as_mut()?;
                            let outcome = plan.report_result(launch.success, has_data, session_id);
                            let line = match outcome {
                                BenchmarkRunOutcome::Accepted => format!("OK · run {run_number} · {profile_name} · {avg_fps:.0} fps avg"),
                                BenchmarkRunOutcome::Retry => {
                                    let why = if launch.success { "no fps data captured" } else { &err_title };
                                    format!("RETRY · run {run_number} · {profile_name} · {why} · re-queued")
                                }
                                BenchmarkRunOutcome::Aborted => format!("FAIL · run {run_number} · {profile_name} · too many failed attempts"),
                            };
                            p.guided.run_log.push(line);
                            if p.guided.cancel_requested && plan.state != BenchmarkPlanState::Completed {
                                plan.abort();
                            }
                            let log: Vec<SharedString> = p.guided.run_log.iter().map(SharedString::from).collect();
                            Some((
                                p.shell.clone(),
                                plan.state,
                                plan.progress(),
                                p.guided.cancel_requested,
                                log,
                                plan.profile_a.clone(),
                                plan.profile_b.clone(),
                                plan.accepted_session_ids_a().to_vec(),
                                plan.accepted_session_ids_b().to_vec(),
                            ))
                        })
                        .flatten();

                        let Some((shell, state, progress, cancelled, log, pa, pb, ids_a, ids_b)) = next_action else { return };
                        let g = ui.global::<SessionsState>();
                        g.set_guided_run_log(ModelRc::new(VecModel::from(log)));

                        match state {
                            BenchmarkPlanState::Completed => {
                                finish_plan_ui(ui);
                                g.set_guided_status("plan complete".into());
                                shell.background(
                                    move |ctx| {
                                        let sa = ctx.session_store.sessions_by_ids(&ids_a).unwrap_or_default();
                                        let sb = ctx.session_store.sessions_by_ids(&ids_b).unwrap_or_default();
                                        (compare_per_run(&pa, &sa, &pb, &sb), compare(&pa, &sa, &pb, &sb))
                                    },
                                    |ui, (per_run, pooled)| {
                                        let g = ui.global::<SessionsState>();
                                        g.set_guided_has_result(true);
                                        g.set_guided_res_profile_a(per_run.profile_a.into());
                                        g.set_guided_res_profile_b(per_run.profile_b.into());
                                        g.set_guided_res_mean_a(format!("{:.1}", per_run.mean_fps_a).into());
                                        g.set_guided_res_mean_b(format!("{:.1}", per_run.mean_fps_b).into());
                                        g.set_guided_res_runs_a(per_run.runs_a.to_string().into());
                                        g.set_guided_res_runs_b(per_run.runs_b.to_string().into());
                                        g.set_guided_res_verdict(per_run.verdict.into());
                                        g.set_guided_res_meaningful(per_run.is_statistically_meaningful);
                                        g.set_guided_res_pooled(pooled.verdict.into());
                                        reload(None);
                                    },
                                );
                            }
                            BenchmarkPlanState::Aborted => {
                                finish_plan_ui(ui);
                                g.set_guided_status(
                                    if cancelled { "plan cancelled · all settings were restored" } else { "plan aborted" }.into(),
                                );
                            }
                            _ => {
                                g.set_guided_can_run_next(true);
                                g.set_guided_progress(progress.into());
                                g.set_guided_status("ready for the next run".into());
                            }
                        }
                    }
                    Err(e) => {
                        tracing::error!(error = %e, "Guided benchmark run failed");
                        with(|p| {
                            if let Some(plan) = p.guided.plan.as_mut() {
                                plan.abort();
                            }
                        });
                        finish_plan_ui(ui);
                        ui.global::<SessionsState>().set_guided_status("the run failed unexpectedly · see logs".into());
                    }
                },
            );
        },
    );
}

fn guided_cancel_plan() {
    let Some((ui, running)) = with(|p| {
        let ui = p.shell.ui.upgrade()?;
        let plan = p.guided.plan.as_mut()?;
        p.guided.cancel_requested = true;
        if plan.state == BenchmarkPlanState::Running {
            if let Some(c) = &p.guided.cancel {
                c.cancel();
            }
            return Some((ui, true));
        }
        plan.abort();
        Some((ui, false))
    })
    .flatten() else {
        return;
    };
    if running {
        ui.global::<SessionsState>().set_guided_status("cancelling · restoring settings".into());
    } else {
        finish_plan_ui(&ui);
        ui.global::<SessionsState>().set_guided_status("plan cancelled".into());
    }
}

// ---- Benchmark comparison --------------------------------------------------------------------

fn compare_profiles() {
    let Some((shell, name_a, name_b)) = with(|p| {
        let ui = p.shell.ui.upgrade()?;
        let g = ui.global::<SessionsState>();
        let a = p.profiles.get(g.get_compare_profile_a().max(0) as usize)?.name.clone();
        let b = p.profiles.get(g.get_compare_profile_b().max(0) as usize)?.name.clone();
        Some((p.shell.clone(), a, b))
    })
    .flatten() else {
        return;
    };

    shell.background(
        move |ctx| {
            let sa = ctx.session_store.sessions_by_profile(&name_a).unwrap_or_default();
            let sb = ctx.session_store.sessions_by_profile(&name_b).unwrap_or_default();
            compare(&name_a, &sa, &name_b, &sb)
        },
        |ui, cmp| {
            let g = ui.global::<SessionsState>();
            g.set_has_comparison(true);
            g.set_cmp_profile_a(cmp.profile_a.into());
            g.set_cmp_profile_b(cmp.profile_b.into());
            g.set_cmp_avg_a(format!("{:.0}", cmp.stats_a.average_fps).into());
            g.set_cmp_avg_b(format!("{:.0}", cmp.stats_b.average_fps).into());
            g.set_cmp_low_a(format!("{:.0}", cmp.stats_a.one_percent_low_fps).into());
            g.set_cmp_low_b(format!("{:.0}", cmp.stats_b.one_percent_low_fps).into());
            g.set_cmp_verdict(cmp.verdict.into());
            g.set_cmp_meaningful(cmp.is_statistically_meaningful);
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use optima_core::models::SessionStats;

    #[test]
    fn stamps_and_durations_format_as_in_088() {
        let s = Stamp("2026-11-17T14:05:09+02:00".into());
        assert_eq!(format_short_stamp(Some(&s)), "11-17 14:05");
        assert_eq!(format_full_stamp(Some(&s)), "2026-11-17 14:05:09");
        assert_eq!(format_duration(Duration::from_secs(3661)), "01:01:01");
    }

    #[test]
    fn boost_effect_row_shows_medians_or_too_few() {
        let few = BoostEffect {
            key: "timer",
            name: "Timer resolution",
            sessions_on: 1,
            sessions_off: 2,
            one_percent_low_on: None,
            one_percent_low_off: None,
            average_fps_on: None,
            average_fps_off: None,
        };
        let r = boost_effect_row(&few);
        assert!(r.low_text.contains("too few sessions"));
        assert!(r.average_text.is_empty());

        let enough = BoostEffect {
            key: "timer",
            name: "Timer resolution",
            sessions_on: 4,
            sessions_off: 3,
            one_percent_low_on: Some(150.0),
            one_percent_low_off: Some(140.0),
            average_fps_on: Some(245.0),
            average_fps_off: Some(248.0),
        };
        let r = boost_effect_row(&enough);
        assert_eq!(r.low_text.as_str(), "1% low 150 vs 140 (+10)");
        assert_eq!(r.average_text.as_str(), "avg 245 vs 248 (-3)");
    }

    #[test]
    fn trend_legend_and_profile_trends_order_by_fps() {
        assert_eq!(trend_legend(&[], 0), "no completed sessions with fps data yet");
        assert_eq!(trend_legend(&[100.0, 200.0], 1), "avg fps · last 2 sessions · oldest to newest · 100 min · 150 avg · 200 max · 1 config change");
        let a = SessionRecord { stats: SessionStats { average_fps: 180.0, sample_count: 100, ..Default::default() }, ..SessionRecord::new("Balanced", "g") };
        let b = SessionRecord { stats: SessionStats { average_fps: 240.0, sample_count: 100, ..Default::default() }, ..SessionRecord::new("Competitive", "g") };
        let rows = profile_trend_rows(&[a, b]);
        assert_eq!((rows[0].name.as_str(), rows[1].name.as_str()), ("Competitive", "Balanced"));
        assert_eq!(rows[0].count_text.as_str(), "1 session");
    }

    #[test]
    fn match_row_formats_kda_and_win_flag() {
        let m = MatchRecord {
            id: 1,
            session_id: None,
            started_at: Some(Stamp("2026-11-17T09:30:00+02:00".into())),
            mode: "ranked".into(),
            result: "win".into(),
            kills: Some(18),
            deaths: Some(9),
            assists: Some(4),
            map: Some("Bureau".into()),
            source: "auto".into(),
            note: None,
        };
        let row = match_row(&m);
        assert!(row.is_win);
        assert_eq!((row.mode_tag.as_str(), row.kda.as_str(), row.source_tag.as_str()), ("RANKED", "18/9/4", "AUTO"));
    }
}
