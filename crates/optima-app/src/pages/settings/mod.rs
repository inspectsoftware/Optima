//! SETTINGS (Views/SettingsView.xaml, ViewModels/SettingsViewModel.cs) plus its three dialogs:
//! DiscordPresenceWindow, DiscordLinkWindow (link.rs), SetupWizardWindow (wizard.rs).
mod link;
pub mod model;
mod wizard;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use optima_core::models::{AppSettings, DiscordPresenceOptions};
use optima_core::stats::{CopsApiClient, CopsLookupResult, CopsLookupStatus, tracked_player_query};
use slint::{Color, ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};

use crate::dialogs;
use crate::services;
use crate::shell::Shell;
use crate::{
    AccentSwatch, DiscordPresenceDialog, MainWindow, SavedChip, SavedChipLine, SettingsCardEntry, SettingsRowText, SettingsSectionEntry, SettingsState,
};

struct Page {
    shell: Rc<Shell>,
    nav: model::Nav,
    player: model::PlayerCard,
    tracked_changes: Arc<AtomicU64>,
    chips_width: f32,
    vdd_hint: String,
    discord_options: DiscordPresenceOptions,
    working_presence: DiscordPresenceOptions,
    discord_bot_url: String,
    link_tag: String,
    linked_player: String,
    saved_form: Option<model::Form>,
    tracking: bool,
    confirm_timer: Timer,
}

thread_local! {
    static PAGE: RefCell<Option<Page>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Page) -> R) -> Option<R> {
    PAGE.with(|p| p.borrow_mut().as_mut().map(f))
}

fn window() -> Option<MainWindow> {
    with(|p| p.shell.ui.upgrade()).flatten()
}

fn state(ui: &MainWindow) -> SettingsState<'_> {
    ui.global::<SettingsState>()
}

fn strings(items: &[&str]) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(items.iter().map(|s| SharedString::from(*s)).collect::<Vec<_>>()))
}

fn argb_color(argb: u32) -> Color {
    Color::from_argb_encoded(argb)
}

fn option_at<'a>(options: &'a [&'a str], index: i32, fallback: &'a str) -> String {
    usize::try_from(index).ok().and_then(|i| options.get(i).copied()).unwrap_or(fallback).to_string()
}

pub fn install(ui: &MainWindow, shell: &Rc<Shell>) {
    let tracked_changes = Arc::new(AtomicU64::new(0));
    {
        let changes = tracked_changes.clone();
        shell.ctx.players.add_switching_handler(move || {
            changes.fetch_add(1, Ordering::SeqCst);
        });
    }

    let (vdd_path, vdd_source) = optima_win::driver::settings_location(None);
    let vdd_hint = format!("Leave empty to use {vdd_path} ({vdd_source}).");

    let g = state(ui);
    g.set_theme_options(strings(&model::THEME_OPTIONS));
    g.set_animation_options(strings(&model::ANIMATION_OPTIONS));
    g.set_provider_options(strings(&model::PROVIDER_OPTIONS));
    g.set_log_level_options(strings(&model::LOG_LEVEL_OPTIONS));

    PAGE.with(|p| {
        *p.borrow_mut() = Some(Page {
            shell: shell.clone(),
            nav: model::Nav::default(),
            player: model::PlayerCard::default(),
            tracked_changes,
            chips_width: 800.0,
            vdd_hint,
            discord_options: DiscordPresenceOptions::default(),
            working_presence: DiscordPresenceOptions::default(),
            discord_bot_url: optima_core::linking::DEFAULT_BASE_URL.into(),
            link_tag: String::new(),
            linked_player: String::new(),
            saved_form: None,
            tracking: false,
            confirm_timer: Timer::default(),
        });
    });

    link::install(ui, shell);
    wizard::install(ui, shell);
    install_presence_dialog(ui);

    // Populate initial rows/cards/sections before the first paint so indexed bindings are always in range.
    sync_visibility(ui);
    sync_accent_swatches(ui, optima_core::theming::accent::DEFAULT_ACCENT_HEX);

    g.on_search_edited(|text| {
        with(|p| p.nav.set_search(&text));
        if let Some(ui) = window() {
            sync_visibility(&ui);
        }
    });
    g.on_select_section(|idx| {
        with(|p| p.nav.select(usize::try_from(idx).ok()));
        if let Some(ui) = window() {
            let search = with(|p| p.nav.search.clone()).unwrap_or_default();
            state(&ui).set_search_text(search.into());
            sync_visibility(&ui);
        }
    });

    g.on_track(track);
    g.on_save_tracked(save_tracked);
    g.on_stop_tracking(stop_tracking);
    g.on_use_saved(|key| use_saved(key.to_string()));
    g.on_remove_saved(|key| remove_saved(key.to_string()));
    g.on_chips_width(|w| {
        with(|p| p.chips_width = w);
        if let Some(ui) = window() {
            sync_chips(&ui);
        }
    });

    g.on_edited(on_edited);
    g.on_select_accent(|idx| {
        if let Some((_, hex)) = usize::try_from(idx).ok().and_then(|i| model::ACCENT_PRESETS.get(i))
            && let Some(ui) = window()
        {
            state(&ui).set_accent_hex((*hex).into());
            on_edited();
        }
    });
    g.on_choose_presence(choose_presence);
    g.on_link_discord(link_discord);
    g.on_test_tracker(test_tracker);
    g.on_undo(initialize);
    g.on_save(save);

    // Follow settings changes (such as switching players from the title bar) once the page has been opened.
    {
        let weak = ui.as_weak();
        shell.ctx.settings.on_changed(move |settings| {
            let settings = settings.clone();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let initialized = with(|p| p.saved_form.is_some()).unwrap_or(false);
                if initialized {
                    load_player(&ui, &settings);
                }
            });
        });
    }

    let weak = ui.as_weak();
    shell.on_page_shown("SETTINGS", move |shown| {
        if let Some(ui) = weak.upgrade() {
            state(&ui).set_on_screen(shown);
        }
        if shown {
            initialize();
        }
    });
}

// ---------------------------------------------------------------- layout & visibility

fn current_hints() -> Vec<String> {
    with(|p| {
        let mut hints: Vec<String> = model::ROWS.iter().map(|r| r.hint.to_string()).collect();
        hints[model::ROW_CARD_FIELDS] = model::options_summary(&p.discord_options);
        hints[model::ROW_BOT_LINK] = model::link_summary(&p.linked_player, &p.link_tag);
        hints[model::ROW_VDD_FILE] = p.vdd_hint.clone();
        hints
    })
    .unwrap_or_else(|| model::ROWS.iter().map(|r| r.hint.to_string()).collect())
}

fn sync_visibility(ui: &MainWindow) {
    let hints = current_hints();
    let Some((search, selected)) = with(|p| (p.nav.search.clone(), p.nav.selected)) else { return };
    let vis = model::visibility(&search, selected, &hints);

    let rows: Vec<SettingsRowText> = model::ROWS
        .iter()
        .enumerate()
        .map(|(i, r)| SettingsRowText {
            header: r.header.into(),
            hint: hints[i].clone().into(),
            info: r.info.unwrap_or_default().into(),
            shown: vis.rows[i],
        })
        .collect();
    let cards: Vec<SettingsCardEntry> = model::CARDS
        .iter()
        .enumerate()
        .map(|(i, (_, header))| SettingsCardEntry { header: (*header).into(), shown: vis.cards[i] })
        .collect();
    let sections: Vec<SettingsSectionEntry> = model::SECTIONS
        .iter()
        .enumerate()
        .map(|(i, s)| SettingsSectionEntry { label: s.label.into(), blurb: s.blurb.into(), count: vis.counts[i] as i32, shown: vis.sections[i] })
        .collect();

    let g = state(ui);
    g.set_rows(ModelRc::new(VecModel::from(rows)));
    g.set_cards(ModelRc::new(VecModel::from(cards)));
    g.set_sections(ModelRc::new(VecModel::from(sections)));
    g.set_selected(selected.map_or(-1, |s| s as i32));
    g.set_no_matches(vis.no_matches);
}

fn sync_accent_swatches(ui: &MainWindow, typed: &str) {
    let swatches: Vec<AccentSwatch> = model::ACCENT_PRESETS
        .iter()
        .map(|(name, hex)| AccentSwatch {
            name: (*name).into(),
            color: argb_color(model::hex_argb(hex)),
            selected: model::preset_selected(hex, typed),
        })
        .collect();
    let g = state(ui);
    g.set_swatches(ModelRc::new(VecModel::from(swatches)));
    g.set_accent_preview(argb_color(model::hex_argb(typed)));
}

// ---------------------------------------------------------------- load / form / save bar

fn read_form(ui: &MainWindow) -> model::Form {
    let g = state(ui);
    let (discord_options, discord_bot_url) = with(|p| (p.discord_options.clone(), p.discord_bot_url.clone()))
        .unwrap_or_else(|| (DiscordPresenceOptions::default(), optima_core::linking::DEFAULT_BASE_URL.into()));
    model::Form {
        theme: option_at(&model::THEME_OPTIONS, g.get_theme_index(), "Dark"),
        accent_color: g.get_accent_hex().to_string(),
        discord_presence_enabled: g.get_presence_enabled(),
        discord_presence_in_launcher: g.get_presence_in_launcher(),
        discord_options,
        discord_application_id: g.get_application_id().to_string(),
        discord_bot_url,
        discord_bot_webhook_url: g.get_webhook().to_string(),
        provider: option_at(&model::PROVIDER_OPTIONS, g.get_provider_index(), "Auto"),
        enable_frametime_capture: g.get_frametime_capture(),
        log_level: option_at(&model::LOG_LEVEL_OPTIONS, g.get_log_level_index(), "Information"),
        developer_mode: g.get_developer_mode(),
        keep_in_tray_on_close: g.get_keep_in_tray(),
        check_for_updates_at_start: g.get_update_automatically(),
        animations: option_at(&model::ANIMATION_OPTIONS, g.get_animations_index(), model::ANIMATION_OPTIONS[0]),
        start_with_windows: g.get_start_with_windows(),
        boost_at_start: g.get_boost_at_start(),
        network_reference_host: g.get_reference_host().to_string(),
        enable_watch_mode: g.get_watch_mode(),
        auto_relaunch_on_crash: g.get_crash_relaunch(),
        use_mock_metrics_provider: g.get_mock_metrics(),
        vdd_settings_path: g.get_vdd_path().to_string(),
        manual_install_path: g.get_install_path().to_string(),
        custom_launch_command: g.get_launch_command().to_string(),
    }
}

fn write_form(ui: &MainWindow, f: &model::Form) {
    let g = state(ui);
    g.set_theme_index(model::index_of(&model::THEME_OPTIONS, &f.theme));
    g.set_accent_hex(f.accent_color.clone().into());
    sync_accent_swatches(ui, &f.accent_color);
    g.set_animations_index(model::index_of(&model::ANIMATION_OPTIONS, &f.animations));
    g.set_presence_enabled(f.discord_presence_enabled);
    g.set_presence_in_launcher(f.discord_presence_in_launcher);
    g.set_application_id(f.discord_application_id.clone().into());
    g.set_webhook(f.discord_bot_webhook_url.clone().into());
    g.set_watch_mode(f.enable_watch_mode);
    g.set_crash_relaunch(f.auto_relaunch_on_crash);
    g.set_keep_in_tray(f.keep_in_tray_on_close);
    g.set_start_with_windows(f.start_with_windows);
    g.set_boost_at_start(f.boost_at_start);
    g.set_update_automatically(f.check_for_updates_at_start);
    g.set_provider_index(model::index_of(&model::PROVIDER_OPTIONS, &f.provider));
    g.set_frametime_capture(f.enable_frametime_capture);
    g.set_reference_host(f.network_reference_host.clone().into());
    g.set_install_path(f.manual_install_path.clone().into());
    g.set_vdd_path(f.vdd_settings_path.clone().into());
    g.set_launch_command(f.custom_launch_command.clone().into());
    g.set_log_level_index(model::index_of(&model::LOG_LEVEL_OPTIONS, &f.log_level));
    g.set_developer_mode(f.developer_mode);
    g.set_mock_metrics(f.use_mock_metrics_provider);
}

fn initialize() {
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    shell.background(
        |ctx| {
            let settings = ctx.settings.get();
            let rules = ctx.settings.service.detection_rules().unwrap_or_default();
            (settings, rules)
        },
        |ui, (settings, rules)| {
            let form = model::Form::load(&settings, &rules);
            with(|p| {
                // Re-ask the stats API on revisit when the card has no summary yet.
                if p.player.view.summary.is_empty() {
                    p.player.card_for = None;
                }
                p.discord_options = form.discord_options.clone();
                p.discord_bot_url = form.discord_bot_url.clone();
                p.link_tag = settings.discord_bot_link_tag.clone();
                p.linked_player = settings.discord_bot_linked_player.clone();
                p.saved_form = Some(form.clone());
                p.confirm_timer.stop();
            });
            write_form(ui, &form);
            load_player(ui, &settings);
            sync_visibility(ui);
            let g = state(ui);
            g.set_has_unsaved(false);
            g.set_save_bar_visible(false);
        },
    );
}

fn on_edited() {
    let Some(ui) = window() else { return };
    let current = read_form(&ui);
    sync_accent_swatches(&ui, &current.accent_color);
    let changes = with(|p| p.saved_form.as_ref().map_or(0, |saved| current.changes_from(saved))).unwrap_or(0);
    let g = state(&ui);
    g.set_has_unsaved(changes > 0);
    if changes > 0 {
        with(|p| p.confirm_timer.stop());
        g.set_save_bar_mark("[ ! ]".into());
        g.set_save_bar_text(model::unsaved_text(changes).into());
        g.set_save_bar_visible(true);
    }
}

fn show_save_confirmation(ui: &MainWindow, message: &str) {
    let g = state(ui);
    g.set_save_bar_mark("[ OK ]".into());
    g.set_save_bar_text(message.into());
    g.set_save_bar_visible(true);
    with(|p| {
        p.confirm_timer.stop();
        p.confirm_timer.start(TimerMode::SingleShot, Duration::from_secs(4), || {
            if let Some(ui) = window() {
                let g = state(&ui);
                if !g.get_has_unsaved() {
                    g.set_save_bar_visible(false);
                }
            }
        });
    });
}

fn save() {
    let Some(ui) = window() else { return };
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    let form = read_form(&ui);
    let accent_valid = form.accent_valid();
    let form_bg = form.clone();

    shell.background(
        move |ctx| {
            let saved_settings = ctx.settings.update(|s| form_bg.apply(s));
            let rules = ctx.settings.service.detection_rules().unwrap_or_default();
            if let Err(e) = ctx.settings.service.save_detection_rules(form_bg.apply_rules(rules)) {
                tracing::warn!(error = %e, "Saving detection.json failed");
            }
            let autostart_err = services::apply_autostart(form_bg.start_with_windows);
            let stored_accent = saved_settings.map(|s| s.accent_color).unwrap_or_else(|_| ctx.settings.get().accent_color);
            (stored_accent, autostart_err)
        },
        move |ui, (stored_accent, autostart_err)| {
            let mut captured = form;
            if !accent_valid {
                captured.accent_color = stored_accent.clone();
                state(ui).set_accent_hex(stored_accent.clone().into());
                sync_accent_swatches(ui, &stored_accent);
            }
            with(|p| p.saved_form = Some(captured));
            state(ui).set_has_unsaved(false);
            show_save_confirmation(ui, &model::saved_text(accent_valid, autostart_err.as_deref()));
        },
    );
}

// ---------------------------------------------------------------- PLAYER card

fn sync_player_view(ui: &MainWindow) {
    let Some(view) = with(|p| p.player.view.clone()) else { return };
    let g = state(ui);
    g.set_has_tracked(view.has_player);
    g.set_tracked_name(view.name.into());
    g.set_tracked_initial(view.initial.into());
    g.set_tracked_id_text(view.id_text.into());
    g.set_tracked_summary(view.summary.into());
    g.set_tracked_status(view.status.into());
    g.set_tracked_status_ok(view.status_ok);
    g.set_tracked_saved(view.saved);
}

fn sync_chips(ui: &MainWindow) {
    let Some((chips, width)) = with(|p| (p.player.chips(), p.chips_width)) else { return };
    let no_saved = chips.is_empty();
    let lines: Vec<SavedChipLine> = model::wrap_chips(&chips, width)
        .into_iter()
        .map(|line| SavedChipLine {
            chips: ModelRc::new(VecModel::from(
                line.into_iter()
                    .map(|c| SavedChip { key: c.key.into(), name: c.name.into(), id: c.id.into(), show_id: c.show_id, active: c.active })
                    .collect::<Vec<_>>(),
            )),
        })
        .collect();
    let g = state(ui);
    g.set_chip_lines(ModelRc::new(VecModel::from(lines)));
    g.set_no_saved(no_saved);
}

fn load_player(ui: &MainWindow, settings: &AppSettings) {
    let lookup = with(|p| p.player.load(settings)).flatten();
    sync_player_view(ui);
    sync_chips(ui);
    if let Some(identity) = lookup {
        fill_tracked_summary(identity);
    }
}

fn fill_tracked_summary(identity: model::Identity) {
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    let (ign, id) = identity.clone();
    shell.background(
        move |_ctx| CopsApiClient::new(optima_core::net::shared()).lookup_player(&ign, id),
        move |ui, lookup| {
            with(|p| p.player.summary_arrived(&identity, &lookup));
            sync_player_view(ui);
        },
    );
}

fn track() {
    let Some(ui) = window() else { return };
    let Some((shell, changes_ctr, already_tracking)) = with(|p| (p.shell.clone(), p.tracked_changes.clone(), p.tracking)) else { return };
    if already_tracking {
        return;
    }
    let typed = state(&ui).get_player_query().trim().to_string();
    if typed.is_empty() {
        state(&ui).set_track_message(model::TYPE_FIRST.into());
        return;
    }

    with(|p| p.tracking = true);
    let g = state(&ui);
    g.set_tracking(true);
    g.set_track_message(SharedString::new());
    let changes_before = changes_ctr.load(Ordering::SeqCst);
    let typed_bg = typed.clone();

    shell.background(
        move |_ctx| {
            let api = CopsApiClient::new(optima_core::net::shared());
            tracked_player_query::lookup(&api, &typed_bg)
        },
        move |ui, lookup: CopsLookupResult| {
            with(|p| p.tracking = false);
            state(ui).set_tracking(false);

            if changes_before != changes_ctr.load(Ordering::SeqCst) {
                return;
            }
            let decision = tracked_player_query::decide(&typed, &lookup);
            if !decision.tracks() {
                let msg = if lookup.status == CopsLookupStatus::Error { model::UNREACHABLE.into() } else { model::not_found_text(&typed) };
                state(ui).set_track_message(msg.into());
                return;
            }

            with(|p| p.player.show_decision(&decision, &lookup));
            sync_player_view(ui);

            let Some(shell) = with(|p| p.shell.clone()) else { return };
            let (ign, account_id) = (decision.ign.clone(), decision.account_id);
            let typed_after = typed.clone();
            shell.background(
                move |ctx| ctx.settings.update(|s| AppSettings { player_ign: ign, player_account_id: account_id, ..s }),
                move |ui, saved| match saved {
                    Ok(_) => {
                        if state(ui).get_player_query().trim() == typed_after {
                            state(ui).set_player_query(SharedString::new());
                        }
                    }
                    Err(e) => {
                        state(ui).set_track_message(format!("The player could not be saved: {e}").into());
                        with(|p| p.player.card_for = None);
                        let current = with(|p| p.shell.ctx.settings.get()).unwrap_or_default();
                        load_player(ui, &current);
                    }
                },
            );
        },
    );
}

fn save_tracked() {
    let Some((shell, (ign, id))) = with(|p| (p.shell.clone(), p.player.save_identity())) else { return };
    shell.background(
        move |ctx| ctx.players.save_account(&ign, id),
        |ui, res| {
            if let Err(e) = res {
                state(ui).set_track_message(e.to_string().into());
            }
        },
    );
}

fn stop_tracking() {
    let Some(ui) = window() else { return };
    state(&ui).set_track_message(SharedString::new());
    let Some((shell, changes)) = with(|p| (p.shell.clone(), p.tracked_changes.clone())) else { return };
    changes.fetch_add(1, Ordering::SeqCst);
    shell.background(
        |ctx| ctx.settings.update(|s| AppSettings { player_ign: String::new(), player_account_id: None, ..s }),
        |ui, res| {
            if let Err(e) = res {
                state(ui).set_track_message(format!("The player could not be saved: {e}").into());
            }
        },
    );
}

fn use_saved(key: String) {
    let Some(ui) = window() else { return };
    let Some((shell, account, already_active)) = with(|p| {
        let acct = p.player.saved.iter().find(|a| a.key == key).cloned();
        let active = acct.as_ref().is_some_and(|a| a.matches(&p.player.tracked_ign, p.player.tracked_id));
        (p.shell.clone(), acct, active)
    }) else {
        return;
    };
    let Some(account) = account else { return };
    if already_active {
        return;
    }
    state(&ui).set_track_message(SharedString::new());
    shell.background(
        move |ctx| ctx.players.switch_to(&account),
        |_ui, res| {
            if let Err(e) = res {
                tracing::warn!(error = %e, "Switching tracked player failed");
            }
        },
    );
}

fn remove_saved(key: String) {
    if key.is_empty() {
        return;
    }
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    shell.background(
        move |ctx| ctx.players.remove_account(&key),
        |_ui, res| {
            if let Err(e) = res {
                tracing::warn!(error = %e, "Removing saved player failed");
            }
        },
    );
}

// ---------------------------------------------------------------- Discord presence & link

fn write_presence_dialog(ui: &MainWindow, o: &DiscordPresenceOptions) {
    let d = ui.global::<DiscordPresenceDialog>();
    d.set_name(o.show_player_name);
    d.set_rank(o.show_rank);
    d.set_emblem(o.show_rank_emblem);
    d.set_record(o.show_ranked_record);
    d.set_rating(o.show_ranked_rating);
    d.set_timer(o.show_elapsed_time);
    d.set_status_index(model::status_index(o.status_display));
    d.set_summary(model::presence_summary(o).into());
}

fn read_presence_dialog(ui: &MainWindow) -> DiscordPresenceOptions {
    let d = ui.global::<DiscordPresenceDialog>();
    DiscordPresenceOptions {
        show_player_name: d.get_name(),
        show_rank: d.get_rank(),
        show_rank_emblem: d.get_emblem(),
        show_ranked_record: d.get_record(),
        show_ranked_rating: d.get_rating(),
        show_elapsed_time: d.get_timer(),
        status_display: model::status_display(d.get_status_index()),
    }
}

fn install_presence_dialog(ui: &MainWindow) {
    let d = ui.global::<DiscordPresenceDialog>();
    let weak = ui.as_weak();
    d.on_changed(move || {
        if let Some(ui) = weak.upgrade() {
            let opts = read_presence_dialog(&ui);
            ui.global::<DiscordPresenceDialog>().set_summary(model::presence_summary(&opts).into());
            with(|p| p.working_presence = opts);
        }
    });
    let weak = ui.as_weak();
    d.on_preset(move |idx| {
        let opts = model::preset(idx);
        with(|p| p.working_presence = opts.clone());
        if let Some(ui) = weak.upgrade() {
            write_presence_dialog(&ui, &opts);
        }
    });
}

fn choose_presence() {
    let Some(current) = with(|p| p.discord_options.clone()) else { return };
    dialogs::show_with(
        "discord-presence",
        move |ui| {
            with(|p| p.working_presence = current.clone());
            write_presence_dialog(ui, &current);
        },
        move |answer| {
            if answer != 1 {
                return;
            }
            with(|p| p.discord_options = p.working_presence.clone());
            if let Some(ui) = window() {
                sync_visibility(&ui);
                on_edited();
            }
        },
    );
}

fn link_discord() {
    let Some(ui) = window() else { return };
    let Some((shell, bot_url, tracked_ign, tracked_id)) = with(|p| (p.shell.clone(), p.discord_bot_url.clone(), p.player.tracked_ign.clone(), p.player.tracked_id)) else {
        return;
    };
    let webhook_typed = state(&ui).get_webhook().to_string();

    if let Err(msg) = link::start_link(&shell, &bot_url, &webhook_typed, &tracked_ign, tracked_id, |ui, base_url, webhook_str, tag, player| {
        let has_webhook = !webhook_str.is_empty();
        with(|p| {
            p.discord_bot_url = base_url.clone();
            p.link_tag = tag;
            p.linked_player = player.clone();
            if let Some(saved) = &mut p.saved_form {
                saved.discord_bot_url = base_url;
                saved.discord_bot_webhook_url = webhook_str.clone();
            }
        });
        let g = state(ui);
        g.set_webhook(webhook_str.into());
        sync_visibility(ui);
        g.set_save_bar_mark("[ OK ]".into());
        g.set_save_bar_text(model::linked_text(&player, has_webhook).into());
        g.set_save_bar_visible(true);
    }) {
        let g = state(&ui);
        g.set_save_bar_mark("[ ! ]".into());
        g.set_save_bar_text(msg.into());
        g.set_save_bar_visible(true);
    }
}

fn test_tracker() {
    let Some(ui) = window() else { return };
    let Some((shell, bot_url)) = with(|p| (p.shell.clone(), p.discord_bot_url.clone())) else { return };
    let webhook_typed = state(&ui).get_webhook().to_string();
    link::test_tracker(&shell, &bot_url, &webhook_typed, |ui, mark, text| {
        let g = state(ui);
        g.set_save_bar_mark(mark.into());
        g.set_save_bar_text(text.into());
        g.set_save_bar_visible(true);
    });
}
