//! HOME (Views/HomeView.xaml, ViewModels/HomeViewModel.cs, HomeWidgets.cs,
//! PlayerStatsViewModel.cs): customizable widget board (up to 10 cards from any tab), system
//! inventory, live performance tiles, Critical Ops update banner and the current player's public
//! profile.
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::time::{Duration, Instant};

use optima_core::models::{AppSettings, GpuVendor, HardwareMetrics};
use optima_core::news::{CopsNewsService, latest_live_version};
use optima_core::stats::rank_ladder;
use optima_core::stats::{CopsApiClient, CopsLookupResult, CopsLookupStatus, CopsModeStats};
use optima_core::theming::accent;
use slint::{Color, ComponentHandle, ModelRc, SharedString, VecModel};

use crate::shell::Shell;
use crate::{
    CompState, DebugState, DisplayState, HomeCatalogEntry, HomeCatalogGroup, HomeModeRow, HomeState, HomeWidgetSlot, MainWindow, NewsState, SessionsState,
};

const MAX_ON_HOME: usize = 10;
const PLAYER_CACHE_LIFETIME: Duration = Duration::from_secs(5 * 60);

struct WidgetDef {
    id: &'static str,
    title: &'static str,
    tab: &'static str,
}

const CATALOG: &[WidgetDef] = &[
    WidgetDef { id: "status", title: "Status", tab: "HOME" },
    WidgetDef { id: "system", title: "System", tab: "HOME" },
    WidgetDef { id: "performance", title: "Performance", tab: "HOME" },
    WidgetDef { id: "launch", title: "Launch", tab: "HOME" },
    WidgetDef { id: "player", title: "Player", tab: "HOME" },
    WidgetDef { id: "sessions", title: "Recent sessions", tab: "SESSIONS" },
    WidgetDef { id: "trends", title: "Profile trends", tab: "SESSIONS" },
    WidgetDef { id: "display", title: "Displays", tab: "DISPLAY" },
    WidgetDef { id: "comp", title: "Network and thermals", tab: "COMP" },
    WidgetDef { id: "news", title: "Critical Ops news", tab: "NEWS" },
    WidgetDef { id: "diagnostics", title: "Diagnostics", tab: "DIAGNOSTICS" },
];

const DEFAULT_WIDGETS: &[&str] = &["status", "system", "performance", "launch", "player"];

fn find_widget(id: &str) -> Option<&'static WidgetDef> {
    CATALOG.iter().find(|w| w.id.eq_ignore_ascii_case(id))
}

fn saved_layout(settings: &AppSettings) -> Vec<String> {
    let raw: Vec<&str> = match &settings.home_widgets {
        None => DEFAULT_WIDGETS.to_vec(),
        Some(list) => list.iter().map(String::as_str).collect(),
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for id in raw {
        if let Some(def) = find_widget(id)
            && seen.insert(def.id)
        {
            out.push(def.id.to_string());
            if out.len() >= MAX_ON_HOME {
                break;
            }
        }
    }
    out
}

fn layout_matches(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| x.eq_ignore_ascii_case(y))
}

fn format_mode_row(mode: &str, stats: CopsModeStats) -> HomeModeRow {
    let kd = if stats.deaths == 0 {
        stats.kills.to_string()
    } else {
        format!("{:.2}", stats.kills as f64 / stats.deaths as f64)
    };
    HomeModeRow {
        mode: mode.into(),
        kills: stats.kills.to_string().into(),
        deaths: stats.deaths.to_string().into(),
        assists: stats.assists.to_string().into(),
        record: format!("{}W / {}L", stats.wins, stats.losses).into(),
        kd: kd.into(),
    }
}

fn hex_to_color(hex: &str) -> Color {
    let rgb = accent::try_parse(Some(hex))
        .or_else(|| accent::try_parse(Some(accent::DEFAULT_ACCENT_HEX)))
        .unwrap_or(0xFF6A2B);
    Color::from_rgb_u8(((rgb >> 16) & 0xFF) as u8, ((rgb >> 8) & 0xFF) as u8, (rgb & 0xFF) as u8)
}

struct HomePageState {
    ui: slint::Weak<MainWindow>,
    shell: Rc<Shell>,
    on_screen: bool,
    editing: bool,
    widgets: Vec<String>,
    sources_started: HashSet<String>,

    // Player stats cache / concurrency guard (PlayerStatsViewModel.cs).
    fetched_at: Option<Instant>,
    fetched_for: (String, Option<i64>),
    player_loading: bool,
    player_reload_pending: bool,
}

thread_local! {
    static STATE: RefCell<Option<HomePageState>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut HomePageState) -> R) -> Option<R> {
    STATE.with(|cell| cell.borrow_mut().as_mut().map(f))
}

fn window() -> Option<MainWindow> {
    STATE.with(|cell| cell.borrow().as_ref().and_then(|p| p.ui.upgrade()))
}

fn state(ui: &MainWindow) -> HomeState<'_> {
    ui.global::<HomeState>()
}

pub fn install(ui: &MainWindow, shell: &Rc<Shell>) {
    let settings = shell.ctx.settings.get();
    let initial_layout = saved_layout(&settings);

    STATE.with(|cell| {
        *cell.borrow_mut() = Some(HomePageState {
            ui: ui.as_weak(),
            shell: shell.clone(),
            on_screen: false,
            editing: false,
            widgets: initial_layout,
            sources_started: HashSet::new(),
            fetched_at: None,
            fetched_for: (String::new(), None),
            player_loading: false,
            player_reload_pending: false,
        });
    });

    sync_widget_models(ui);

    let g = state(ui);
    g.on_toggle_edit_widgets(|| {
        let Some(ui) = window() else { return };
        let Some(editing) = with(|p| {
            p.editing = !p.editing;
            p.editing
        }) else {
            return;
        };
        let g = state(&ui);
        g.set_editing_widgets(editing);
        g.set_widget_message(SharedString::new());
    });
    g.on_add_widget(|id| add_widget(&id));
    g.on_remove_widget(|id| remove_widget(&id));
    g.on_move_widget_up(|idx| move_widget(idx, -1));
    g.on_move_widget_down(|idx| move_widget(idx, 1));
    g.on_refresh_player(|| {
        with(|p| {
            p.fetched_at = None;
            p.fetched_for = (String::new(), None);
        });
        load_player(true);
    });

    shell.on_page_shown("HOME", |on_screen| {
        with(|p| p.on_screen = on_screen);
        if let Some(ui) = window() {
            state(&ui).set_on_screen(on_screen);
        }
    });

    // React to settings changes (external layout edits or changed player IGN / account id).
    shell.ctx.settings.on_changed(|updated| {
        let updated = updated.clone();
        let _ = slint::invoke_from_event_loop(move || on_settings_changed(updated));
    });

    // Live hardware metrics -> HOME performance tiles (+ COMP thermals when comp widget is shown).
    shell.ctx.hardware.add_metrics_handler(Box::new(|metrics| {
        let metrics = *metrics;
        let _ = slint::invoke_from_event_loop(move || on_metrics(metrics));
    }));

    // Defer waking borrowed tab sources until after every page's install() has wired its callbacks.
    let _ = slint::invoke_from_event_loop(start_widget_sources);

    // Startup loads: system inventory, game version check, and player profile.
    load_system_inventory(shell);
    check_game_version(shell);
    load_player(false);
}

fn sync_widget_models(ui: &MainWindow) {
    let Some((slots, groups)) = with(|p| {
        let slots: Vec<HomeWidgetSlot> = p
            .widgets
            .iter()
            .filter_map(|id| find_widget(id))
            .map(|def| HomeWidgetSlot { id: def.id.into(), title: def.title.into() })
            .collect();

        let mut tab_order: Vec<&'static str> = Vec::new();
        for def in CATALOG {
            if !tab_order.contains(&def.tab) {
                tab_order.push(def.tab);
            }
        }
        let groups: Vec<HomeCatalogGroup> = tab_order
            .into_iter()
            .map(|tab| {
                let caption = if tab == "HOME" { "the widgets HOME owns".to_string() } else { format!("from the {tab} tab") };
                let items: Vec<HomeCatalogEntry> = CATALOG
                    .iter()
                    .filter(|d| d.tab == tab)
                    .map(|d| HomeCatalogEntry {
                        id: d.id.into(),
                        title: d.title.into(),
                        on_home: p.widgets.iter().any(|w| w.eq_ignore_ascii_case(d.id)),
                    })
                    .collect();
                HomeCatalogGroup { caption: caption.into(), items: ModelRc::new(VecModel::from(items)) }
            })
            .collect();
        (slots, groups)
    }) else {
        return;
    };

    let g = state(ui);
    g.set_widgets(ModelRc::new(VecModel::from(slots)));
    g.set_catalog(ModelRc::new(VecModel::from(groups)));
}

fn persist_layout() {
    let Some((shell, layout)) = with(|p| (p.shell.clone(), p.widgets.clone())) else { return };
    shell.background(
        move |ctx| {
            let _ = ctx.settings.update(|s| AppSettings { home_widgets: Some(layout), ..s });
        },
        |_, _| {},
    );
}

fn add_widget(id: &str) {
    let Some(ui) = window() else { return };
    let Some(def) = find_widget(id) else { return };
    let outcome = with(|p| {
        if p.widgets.iter().any(|w| w.eq_ignore_ascii_case(def.id)) {
            return Err(None);
        }
        if p.widgets.len() >= MAX_ON_HOME {
            return Err(Some(format!(
                "HOME holds {MAX_ON_HOME} widgets at most. Take one off HOME first before adding another."
            )));
        }
        p.widgets.push(def.id.to_string());
        Ok(())
    });
    match outcome {
        Some(Ok(())) => {
            state(&ui).set_widget_message(SharedString::new());
            sync_widget_models(&ui);
            start_widget_sources();
            persist_layout();
        }
        Some(Err(Some(msg))) => state(&ui).set_widget_message(msg.into()),
        _ => {}
    }
}

fn remove_widget(id: &str) {
    let Some(ui) = window() else { return };
    let removed = with(|p| {
        let before = p.widgets.len();
        p.widgets.retain(|w| !w.eq_ignore_ascii_case(id));
        p.widgets.len() != before
    });
    if removed == Some(true) {
        state(&ui).set_widget_message(SharedString::new());
        sync_widget_models(&ui);
        persist_layout();
    }
}

fn move_widget(index: i32, delta: i32) {
    let Some(ui) = window() else { return };
    let moved = with(|p| {
        let Ok(cur) = usize::try_from(index) else { return false };
        let target = index + delta;
        let Ok(dst) = usize::try_from(target) else { return false };
        if cur >= p.widgets.len() || dst >= p.widgets.len() || cur == dst {
            return false;
        }
        p.widgets.swap(cur, dst);
        true
    });
    if moved == Some(true) {
        state(&ui).set_widget_message(SharedString::new());
        sync_widget_models(&ui);
        persist_layout();
    }
}

fn start_widget_sources() {
    let Some(ui) = window() else { return };
    let to_start: Vec<String> = with(|p| {
        let mut newly = Vec::new();
        for id in &p.widgets {
            let key = id.to_ascii_lowercase();
            if p.sources_started.insert(key.clone()) {
                newly.push(key);
            }
        }
        newly
    })
    .unwrap_or_default();

    for id in to_start {
        match id.as_str() {
            "sessions" | "trends" => ui.global::<SessionsState>().invoke_reload(),
            "display" => ui.global::<DisplayState>().invoke_refresh(),
            "comp" => ui.global::<CompState>().invoke_refresh_wifi(),
            "news" => ui.global::<NewsState>().invoke_refresh(),
            "diagnostics" => ui.global::<DebugState>().invoke_run_all(),
            _ => {}
        }
    }
}

fn on_settings_changed(updated: AppSettings) {
    let Some(ui) = window() else { return };
    let layout = saved_layout(&updated);
    let identity = (updated.player_ign.trim().to_string(), updated.player_account_id);

    let (layout_changed, player_changed) = with(|p| {
        let lc = !layout_matches(&p.widgets, &layout);
        if lc {
            p.widgets = layout;
        }
        let pc = !(p.fetched_for == identity && p.fetched_at.is_some());
        if pc {
            p.fetched_for = identity;
            p.fetched_at = None;
        }
        (lc, pc)
    })
    .unwrap_or((false, false));

    if layout_changed {
        sync_widget_models(&ui);
        start_widget_sources();
    }
    if player_changed {
        load_player(true);
    }
}

fn on_metrics(metrics: HardwareMetrics) {
    let Some(ui) = window() else { return };
    let g = state(&ui);
    g.set_cpu_usage(format!("{:.0}%", metrics.cpu_utilization_percent).into());
    g.set_gpu_usage(format!("{:.0}%", metrics.gpu_utilization_percent).into());
    g.set_ram_usage(format!("{:.1}G", metrics.ram_used_bytes as f64 / (1024.0 * 1024.0 * 1024.0)).into());
    g.set_gpu_temp_text(metrics.gpu_temperature_celsius.map_or_else(String::new, |t| format!("{t:.0}°C")).into());
    g.set_cpu_percent(metrics.cpu_utilization_percent as f32);
    g.set_gpu_percent(metrics.gpu_utilization_percent as f32);
    let ram_pct = if metrics.ram_total_bytes > 0 { 100.0 * metrics.ram_used_bytes as f64 / metrics.ram_total_bytes as f64 } else { 0.0 };
    g.set_ram_percent(ram_pct as f32);

    // Keep COMP thermals fresh when the comp widget is visible on HOME.
    let show_comp = with(|p| p.on_screen && p.widgets.iter().any(|w| w.eq_ignore_ascii_case("comp"))).unwrap_or(false);
    if show_comp {
        let c = ui.global::<CompState>();
        c.set_cpu_thermal_text(crate::pages::comp::format_thermal(None, metrics.cpu_utilization_percent).into());
        c.set_gpu_thermal_text(crate::pages::comp::format_thermal(metrics.gpu_temperature_celsius, metrics.gpu_utilization_percent).into());
    }
}

fn load_system_inventory(shell: &Rc<Shell>) {
    shell.background(
        |ctx| ctx.system_info.inventory().ok(),
        |ui, inv| {
            let Some(inv) = inv else { return };
            let mut gpus: Vec<_> = inv.gpus.iter().filter(|g| !g.name.to_ascii_lowercase().contains("virtual")).collect();
            gpus.sort_by_key(|g| std::cmp::Reverse(g.vendor == GpuVendor::Nvidia));
            let gpu_name = gpus.first().map(|g| g.name.as_str()).unwrap_or("Unknown");
            let ram_gb = format!("{:.0} GB", inv.total_ram_bytes as f64 / (1024.0 * 1024.0 * 1024.0));
            let g = state(ui);
            g.set_gpu_text(gpu_name.into());
            g.set_cpu_text(inv.cpu_name.into());
            g.set_ram_text(ram_gb.into());
            g.set_windows_text(inv.windows_version.into());
        },
    );
}

fn check_game_version(shell: &Rc<Shell>) {
    shell.background(
        |ctx| {
            let entries = CopsNewsService::new(&ctx.paths, optima_core::net::shared()).entries();
            let latest = latest_live_version(&entries)?.to_string();
            let stored = ctx.settings.get().last_known_game_version;
            let banner = if !stored.is_empty() && stored != latest {
                Some(format!(
                    "Critical Ops updated to {latest}. Optima has not been validated against this version yet; tracking and saved profiles may need a re-check."
                ))
            } else {
                None
            };
            if stored != latest {
                let _ = ctx.settings.update(|s| AppSettings { last_known_game_version: latest, ..s });
            }
            banner
        },
        |ui, banner| {
            if let Some(text) = banner {
                state(ui).set_game_update_banner(text.into());
            }
        },
    );
}

fn load_player(force: bool) {
    let Some(ui) = window() else { return };
    let Some((shell, ign, account_id)) = with(|p| {
        if p.player_loading {
            if force {
                p.player_reload_pending = true;
            }
            return None;
        }
        let settings = p.shell.ctx.settings.get();
        let ign = settings.player_ign.trim().to_string();
        let account_id = settings.player_account_id;
        p.fetched_for = (ign.clone(), account_id);

        if ign.is_empty() && !account_id.is_some_and(|id| id > 0) {
            return Some((p.shell.clone(), ign, account_id));
        }
        if !force
            && let Some(at) = p.fetched_at
            && at.elapsed() < PLAYER_CACHE_LIFETIME
        {
            return None;
        }
        p.player_loading = true;
        Some((p.shell.clone(), ign, account_id))
    })
    .flatten() else {
        return;
    };

    if ign.is_empty() && !account_id.is_some_and(|id| id > 0) {
        clear_player(&ui, "No account set. Add your in-game name or account id in Settings.");
        return;
    }

    state(&ui).set_player_refreshing(true);
    shell.background(
        move |_ctx| CopsApiClient::new(optima_core::net::shared()).lookup_player(&ign, account_id),
        |ui, lookup| {
            state(ui).set_player_refreshing(false);
            if lookup.is_found() {
                show_player(ui, &lookup);
            } else {
                let msg = if lookup.status == CopsLookupStatus::NotFound {
                    "Player not found. Check the in-game name and account id in Settings."
                } else {
                    "The stats API could not be reached. Check the connection and try refresh."
                };
                clear_player(ui, msg);
            }

            let pending = with(|p| {
                p.player_loading = false;
                std::mem::take(&mut p.player_reload_pending)
            })
            .unwrap_or(false);
            if pending {
                load_player(true);
            }
        },
    );
}

fn show_player(ui: &MainWindow, lookup: &CopsLookupResult) {
    let Some(profile) = lookup.profile.as_ref() else { return };
    with(|p| p.fetched_at = Some(Instant::now()));

    let player_name = match profile.clan_tag.as_deref() {
        Some(tag) if !tag.is_empty() => format!("[{tag}] {}", profile.name),
        _ => profile.name.clone(),
    };
    let clan_text = match (profile.clan_name.as_deref(), profile.clan_tag.as_deref()) {
        (None, _) => String::new(),
        (Some(name), None) => name.to_string(),
        (Some(name), Some(tag)) => format!("[{tag}] {name}"),
    };
    let level_text = if profile.level > 0 { format!("Level {}", profile.level) } else { "---".into() };
    let account_id_text = if profile.user_id > 0 { profile.user_id.to_string() } else { "---".into() };
    let season_text = profile.current_season().map_or_else(|| "No season data".into(), |s| format!("Season {}", s.season));

    let g = state(ui);
    g.set_player_name(player_name.into());
    g.set_clan_text(clan_text.into());
    g.set_level_text(level_text.into());
    g.set_account_id_text(account_id_text.into());
    g.set_season_text(season_text.into());

    let rank = rank_ladder::resolve(profile.rank, profile.mmr);
    if let (Some(info), Some(mmr)) = (rank, profile.mmr.filter(|m| *m > 0)) {
        let division = rank_ladder::division(profile.rank, profile.mmr);
        let rank_text = match division {
            Some(d) => format!("{} {d}", info.short_name()),
            None => info.name.to_string(),
        };
        g.set_has_rank(true);
        g.set_rank_text(rank_text.into());
        g.set_rank_color(hex_to_color(info.color_hex));
        g.set_rank_tier(info.tier);
        g.set_rank_division(division.unwrap_or(0));
        g.set_elo_text(format!("{mmr} elo").into());
    } else {
        g.set_has_rank(false);
        g.set_rank_text(SharedString::new());
        g.set_rank_tier(-1);
        g.set_rank_division(0);
        g.set_elo_text(SharedString::new());
    }

    let modes = if let Some(current) = profile.current_season() {
        vec![
            format_mode_row("RANKED", current.ranked),
            format_mode_row("CASUAL", current.casual),
            format_mode_row("CUSTOM", current.custom),
        ]
    } else {
        vec![
            format_mode_row("RANKED", CopsModeStats::ZERO),
            format_mode_row("CASUAL", CopsModeStats::ZERO),
            format_mode_row("CUSTOM", CopsModeStats::ZERO),
        ]
    };
    g.set_player_modes(ModelRc::new(VecModel::from(modes)));
    g.set_has_profile(true);
    g.set_player_status(lookup.detail.clone().into());
}

fn clear_player(ui: &MainWindow, status: &str) {
    let g = state(ui);
    g.set_player_name("---".into());
    g.set_clan_text(SharedString::new());
    g.set_has_rank(false);
    g.set_rank_text(SharedString::new());
    g.set_rank_tier(-1);
    g.set_rank_division(0);
    g.set_elo_text(SharedString::new());
    g.set_level_text("---".into());
    g.set_account_id_text("---".into());
    g.set_season_text("---".into());
    g.set_player_modes(ModelRc::new(VecModel::default()));
    g.set_has_profile(false);
    g.set_player_status(status.into());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_layout_defaults_filters_unknown_dedupes_and_caps() {
        assert_eq!(saved_layout(&AppSettings::default()), vec!["status", "system", "performance", "launch", "player"]);

        let custom = AppSettings {
            home_widgets: Some(vec![
                "friends".into(),
                "STATUS".into(),
                "status".into(),
                "system".into(),
                "performance".into(),
                "launch".into(),
                "player".into(),
                "sessions".into(),
                "trends".into(),
                "display".into(),
                "comp".into(),
                "news".into(),
                "diagnostics".into(),
            ]),
            ..Default::default()
        };
        let layout = saved_layout(&custom);
        assert_eq!(layout.len(), MAX_ON_HOME);
        assert_eq!(layout[0], "status");
        assert!(!layout.contains(&"friends".to_string()));
        assert!(!layout.contains(&"diagnostics".to_string()));
    }

    #[test]
    fn mode_row_formats_kd_and_record() {
        let zero = format_mode_row("RANKED", CopsModeStats { kills: 12, deaths: 0, assists: 3, wins: 2, losses: 0 });
        assert_eq!(zero.kd.as_str(), "12");
        assert_eq!(zero.record.as_str(), "2W / 0L");

        let ratio = format_mode_row("CASUAL", CopsModeStats { kills: 15, deaths: 4, assists: 2, wins: 3, losses: 1 });
        assert_eq!(ratio.kd.as_str(), "3.75");
        assert_eq!(ratio.record.as_str(), "3W / 1L");
    }
}
