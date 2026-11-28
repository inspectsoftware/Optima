//! DISPLAY (Views/DisplayView.xaml, ViewModels/DisplayViewModel.cs) and the Custom Resolution
//! overlay dialog (Views/CustomResolutionWindow.xaml / .xaml.cs).
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use indexmap::IndexMap;
use optima_core::abstractions::{DriverState, VirtualDisplayMaintenance, VirtualDisplayProvider};
use optima_core::error::{Cancel, Error, UserFriendlyError};
use optima_core::health::clock::at_offset;
use optima_core::json::unix_ticks_now;
use optima_core::launch::{DisplayCheckFix, DisplayCheckState, DisplayCheckStep, DisplaySetupCheck, custom_resolution};
use optima_core::models::{AppSettings, DisplayInfo, DisplayMode, DisplayOverride, error_catalog};
use optima_core::monitoring::GamePresence;
use optima_win::driver::{installer::BUNDLED_DRIVER_FOLDER, mtt_vdd::DEVICE_NAME_MARKER};
use optima_win::elevation::HELPER_EXE;
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};

use crate::context::{AppContext, app_directory};
use crate::dialogs::{self, Tone};
use crate::shell::Shell;
use crate::{CustomResolutionDialog, Dialogs, DisplayCheckRow, DisplayMonitorRow, DisplayState, MainWindow};

const KNOWN_SIZES: [(i32, i32); 5] = [(1280, 720), (1600, 900), (1920, 1080), (2560, 1440), (3840, 2160)];
const KNOWN_RATES: [i32; 6] = [60, 90, 120, 144, 165, 240];
const KEEP_SECONDS: i32 = 15;

// ---------------------------------------------------------------- DisplayPresentation

fn override_key(display: &DisplayInfo) -> &str {
    if display.device_path.is_empty() { &display.device_name } else { &display.device_path }
}

fn custom_name(display: &DisplayInfo, overrides: &IndexMap<String, DisplayOverride>) -> Option<String> {
    overrides.get(override_key(display)).and_then(|o| o.custom_name.clone()).filter(|n| !n.trim().is_empty())
}

fn arrange_displays(
    displays: &[DisplayInfo],
    overrides: &IndexMap<String, DisplayOverride>,
    hide_inactive: bool,
    show_hidden: bool,
) -> Vec<DisplayInfo> {
    let mut indexed: Vec<(usize, i32, DisplayInfo)> = displays
        .iter()
        .enumerate()
        .filter(|(_, d)| {
            let hidden = overrides.get(override_key(d)).is_some_and(|o| o.hidden);
            if hidden && !show_hidden {
                return false;
            }
            if hide_inactive && !d.is_active {
                return false;
            }
            true
        })
        .map(|(i, d)| {
            let sort = overrides.get(override_key(d)).and_then(|o| o.sort_index).unwrap_or(i32::MAX);
            (i, sort, d.clone())
        })
        .collect();
    indexed.sort_by_key(|(orig, sort, _)| (*sort, *orig));
    indexed.into_iter().map(|(_, _, d)| d).collect()
}

fn describe_error(err: &UserFriendlyError) -> String {
    let mut lines: Vec<String> = Vec::new();
    if !err.title.trim().is_empty() {
        lines.push(err.title.clone());
    }
    if !err.explanation.trim().is_empty() {
        lines.push(err.explanation.clone());
    }
    for fix in &err.suggested_fixes {
        lines.push(format!("· {fix}"));
    }
    lines.join("\r\n")
}

fn system_uptime() -> Duration {
    Duration::from_millis(unsafe { windows::Win32::System::SystemInformation::GetTickCount64() })
}

fn restart_is_owed(ctx: &AppContext) -> bool {
    ctx.settings.get().driver_restart_pending(unix_ticks_now(), system_uptime())
}

fn check_row_of(step: &DisplayCheckStep) -> DisplayCheckRow {
    let advice = if step.state == DisplayCheckState::Failed
        && let Some(code) = step.error_code.as_deref()
        && let Some(entry) = error_catalog::find(code)
    {
        entry
            .how_to_fix
            .iter()
            .filter(|f| !f.to_ascii_lowercase().contains("check my setup"))
            .map(|f| format!("· {f}"))
            .collect::<Vec<_>>()
            .join("\r\n")
    } else {
        String::new()
    };
    let detail = [step.detail.as_str(), advice.as_str()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\r\n");

    let (mark, st) = match step.state {
        DisplayCheckState::Passed => ("OK", 1),
        DisplayCheckState::Failed => ("FAILED", 2),
        DisplayCheckState::Running => ("...", 0),
        DisplayCheckState::Skipped => ("SKIPPED", 0),
        DisplayCheckState::NotReached => ("-", 0),
    };
    let fix_label = match step.fix {
        DisplayCheckFix::InstallDriver => "Install driver",
        DisplayCheckFix::ReloadDriver => "Reload driver",
        _ => "",
    };
    DisplayCheckRow {
        id: step.id.into(),
        title: step.title.into(),
        detail: detail.into(),
        mark: mark.into(),
        state: st,
        fix_label: fix_label.into(),
    }
}

fn choice_note(use_vdd: bool, driver_installed: bool) -> &'static str {
    if !use_vdd {
        "Off: Critical Ops runs on your own screen."
    } else if driver_installed {
        "Turned on when you press PLAY, before Critical Ops starts, and off again when it closes or its process ends. Nothing about your screens is kept changed."
    } else {
        "The driver is not installed, so the game will run on your own screen until it is."
    }
}

fn original_name(d: &DisplayInfo) -> &str {
    if !d.adapter_name.is_empty() { &d.adapter_name } else { &d.friendly_name }
}

// ---------------------------------------------------------------- Custom Resolution dialog state

#[derive(Default)]
struct CustomResState {
    monitors: Vec<DisplayInfo>,
    selected_index: Option<usize>,
    modes: Vec<DisplayMode>,
    rates: Vec<i32>,
    saved: Option<DisplayMode>,
    go_back_to: Option<DisplayMode>,
    go_back_device: Option<String>,
    keep_left: i32,
    working: bool,
    keep_timer: Timer,
}

// ---------------------------------------------------------------- Page state

struct MonitorEntry {
    info: DisplayInfo,
    custom_name: Option<String>,
    hidden: bool,
    editing: bool,
    edit_name: String,
}

struct DisplayPageState {
    ui: slint::Weak<MainWindow>,
    shell: Rc<Shell>,
    busy: bool,
    driver_installed: bool,
    use_vdd: bool,
    sizes: Vec<(i32, i32)>,
    rates: Vec<i32>,
    size_index: usize,
    rate_index: usize,
    check_steps: Vec<DisplayCheckStep>,
    safety_topology: Option<String>,
    all_displays: Vec<DisplayInfo>,
    rows: Vec<MonitorEntry>,
    hide_inactive: bool,
    show_hidden: bool,
    initialized: bool,
    custom_res: CustomResState,
}

impl DisplayPageState {
    fn chosen_mode(&self) -> DisplayMode {
        let (w, h) = self.sizes.get(self.size_index).copied().unwrap_or((1920, 1080));
        let hz = self.rates.get(self.rate_index).copied().unwrap_or(240);
        DisplayMode::new(w, h, hz)
    }

    fn game_is_running(&self) -> bool {
        self.shell.ctx.orchestrator.is_session_active() || self.shell.ctx.presence.current() != GamePresence::NotRunning
    }
}

thread_local! {
    static STATE: RefCell<Option<DisplayPageState>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut DisplayPageState) -> R) -> Option<R> {
    STATE.with(|cell| cell.borrow_mut().as_mut().map(f))
}

fn window() -> Option<MainWindow> {
    STATE.with(|cell| cell.borrow().as_ref().and_then(|p| p.ui.upgrade()))
}

fn state(ui: &MainWindow) -> DisplayState<'_> {
    ui.global::<DisplayState>()
}

pub fn install(ui: &MainWindow, shell: &Rc<Shell>) {
    let settings = shell.ctx.settings.get();
    let blank = DisplaySetupCheck::blank();

    STATE.with(|cell| {
        *cell.borrow_mut() = Some(DisplayPageState {
            ui: ui.as_weak(),
            shell: shell.clone(),
            busy: false,
            driver_installed: false,
            use_vdd: settings.virtual_display_enabled == Some(true),
            sizes: KNOWN_SIZES.to_vec(),
            rates: KNOWN_RATES.to_vec(),
            size_index: 2,
            rate_index: 5,
            check_steps: blank.clone(),
            safety_topology: None,
            all_displays: Vec::new(),
            rows: Vec::new(),
            hide_inactive: settings.hide_inactive_displays,
            show_hidden: false,
            initialized: false,
            custom_res: CustomResState::default(),
        });
    });

    show_steps(ui, &blank);
    apply_choice_from_settings(ui, &settings);

    let g = state(ui);
    g.set_hide_inactive(settings.hide_inactive_displays);
    g.on_refresh(refresh);
    g.on_install_driver(install_driver);
    g.on_uninstall_driver(uninstall_driver);
    g.on_open_drivers_folder(open_drivers_folder);
    g.on_use_virtual_display_toggled(|v| {
        with(|p| p.use_vdd = v);
        save_choice();
    });
    g.on_size_chosen(|idx| {
        with(|p| {
            if let Ok(i) = usize::try_from(idx)
                && i < p.sizes.len()
            {
                p.size_index = i;
            }
        });
        save_choice();
    });
    g.on_rate_chosen(|idx| {
        with(|p| {
            if let Ok(i) = usize::try_from(idx)
                && i < p.rates.len()
            {
                p.rate_index = i;
            }
        });
        save_choice();
    });
    g.on_test_display(|| run_steps(Duration::from_secs(15)));
    g.on_run_check(|| run_steps(Duration::from_secs(2)));
    g.on_fix_step(|id| fix_step(&id));
    g.on_emergency_restore(emergency_restore);
    g.on_open_custom_resolution(open_custom_resolution);
    g.on_hide_inactive_toggled(|v| {
        let Some(shell) = with(|p| {
            p.hide_inactive = v;
            p.shell.clone()
        }) else {
            return;
        };
        rebuild_rows();
        shell.background(
            move |ctx| {
                let _ = ctx.settings.update(|s| AppSettings { hide_inactive_displays: v, ..s });
            },
            |_, _| {},
        );
    });
    g.on_show_hidden_toggled(|v| {
        with(|p| p.show_hidden = v);
        rebuild_rows();
    });
    g.on_move_monitor_up(|idx| move_monitor(idx, -1));
    g.on_move_monitor_down(|idx| move_monitor(idx, 1));
    g.on_start_rename(start_rename);
    g.on_edit_name_changed(|idx, text| {
        with(|p| {
            if let Some(row) = p.rows.get_mut(idx as usize) {
                row.edit_name = text.to_string();
            }
        });
    });
    g.on_save_name(save_name);
    g.on_cancel_rename(cancel_rename);
    g.on_toggle_hidden(toggle_hidden);

    wire_custom_resolution(ui);

    shell.on_page_shown("DISPLAY", |on_screen| {
        if let Some(ui) = window() {
            state(&ui).set_on_screen(on_screen);
        }
        if on_screen {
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
                refresh();
            }
        }
    });

    shell.ctx.settings.on_changed(|s| {
        let dev = s.developer_mode;
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = window() {
                state(&ui).set_developer_mode(dev);
            }
        });
    });
}

fn apply_choice_from_settings(ui: &MainWindow, settings: &AppSettings) {
    let Some((sizes_str, size_idx, rates_str, rate_idx, use_vdd, driver_installed)) = with(|p| {
        let target_size = (settings.virtual_display_width, settings.virtual_display_height);
        if !p.sizes.contains(&target_size) {
            p.sizes.push(target_size);
        }
        let target_rate = settings.virtual_display_refresh_rate;
        if !p.rates.contains(&target_rate) {
            p.rates.push(target_rate);
        }
        p.size_index = p.sizes.iter().position(|s| *s == target_size).unwrap_or(0);
        p.rate_index = p.rates.iter().position(|r| *r == target_rate).unwrap_or(0);
        p.use_vdd = settings.virtual_display_enabled == Some(true);

        let sizes_str: Vec<SharedString> = p.sizes.iter().map(|(w, h)| format!("{w} x {h}").into()).collect();
        let rates_str: Vec<SharedString> = p.rates.iter().map(|r| r.to_string().into()).collect();
        (sizes_str, p.size_index as i32, rates_str, p.rate_index as i32, p.use_vdd, p.driver_installed)
    }) else {
        return;
    };
    let g = state(ui);
    g.set_sizes(ModelRc::new(VecModel::from(sizes_str)));
    g.set_size_index(size_idx);
    g.set_refresh_rates(ModelRc::new(VecModel::from(rates_str)));
    g.set_rate_index(rate_idx);
    g.set_use_virtual_display(use_vdd);
    g.set_choice_note(choice_note(use_vdd, driver_installed).into());
    g.set_developer_mode(settings.developer_mode);
}

fn save_choice() {
    let Some((shell, enabled, mode, driver_installed)) = with(|p| (p.shell.clone(), p.use_vdd, p.chosen_mode(), p.driver_installed)) else {
        return;
    };
    if let Some(ui) = window() {
        state(&ui).set_choice_note(choice_note(enabled, driver_installed).into());
    }
    shell.background(
        move |ctx| {
            ctx.settings.update(|s| AppSettings {
                virtual_display_enabled: Some(enabled),
                virtual_display_awaits_driver: s.virtual_display_awaits_driver && !enabled,
                virtual_display_width: mode.width,
                virtual_display_height: mode.height,
                virtual_display_refresh_rate: mode.refresh_rate,
                ..s
            })
        },
        |ui, res| {
            if let Err(e) = res {
                state(ui).set_status_message(format!("That choice could not be saved: {e}").into());
            }
        },
    );
}

fn show_steps(ui: &MainWindow, steps: &[DisplayCheckStep]) {
    with(|p| p.check_steps = steps.to_vec());
    let rows: Vec<DisplayCheckRow> = steps.iter().map(check_row_of).collect();
    state(ui).set_check_rows(ModelRc::new(VecModel::from(rows)));
}

struct RefreshPayload {
    settings: AppSettings,
    displays: Vec<DisplayInfo>,
    driver_state: DriverState,
    restart_owed: bool,
    provider_name: String,
    vdd_active: bool,
    vdd_mode_text: String,
}

fn refresh() {
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    shell.background(
        |ctx| -> optima_core::Result<RefreshPayload> {
            let settings = ctx.settings.get();
            let displays = ctx.display.displays()?;
            let driver_state = ctx.driver.state()?;
            let restart_owed = restart_is_owed(ctx);
            let provider_name = ctx.virtual_display.name().to_string();
            let vdd_active = ctx.virtual_display.is_display_active().unwrap_or(false);
            let vdd_mode_text = ctx
                .virtual_display
                .current_mode()
                .ok()
                .flatten()
                .map_or_else(|| "Off".into(), |m| m.to_string());
            Ok(RefreshPayload { settings, displays, driver_state, restart_owed, provider_name, vdd_active, vdd_mode_text })
        },
        |ui, res| match res {
            Ok(p) => {
                let installed = p.driver_state == DriverState::Installed;
                let can_install = p.driver_state == DriverState::NotInstalledPackageAvailable;
                let restart_req = installed && p.restart_owed;
                let badge = if !installed {
                    "NOT INSTALLED"
                } else if restart_req {
                    "RESTART NEEDED"
                } else {
                    "INSTALLED"
                };
                let detail = match p.driver_state {
                    DriverState::Installed if restart_req => {
                        "Windows asked for a restart to finish installing the driver. The virtual display will not appear until you restart."
                    }
                    DriverState::Installed => {
                        "The virtual display driver is on this PC. It stays switched off until a game session, or a test below, turns it on."
                    }
                    DriverState::NotInstalledPackageAvailable => {
                        "Optima installs it for you. Windows asks for administrator approval once, and nothing appears on your screens until you use it."
                    }
                    DriverState::NotInstalledNoPackage => {
                        "This build of Optima has no driver package, so there is nothing to install. Everything else works without it, and Critical Ops runs on your own screen."
                    }
                };
                with(|st| {
                    st.driver_installed = installed;
                    st.all_displays = p.displays;
                });
                apply_choice_from_settings(ui, &p.settings);
                rebuild_rows();

                let g = state(ui);
                g.set_driver_installed(installed);
                g.set_can_install_driver(can_install);
                g.set_driver_badge(badge.into());
                g.set_driver_detail(detail.into());
                g.set_provider_name(p.provider_name.into());
                g.set_virtual_display_active(p.vdd_active);
                g.set_virtual_display_mode_text(p.vdd_mode_text.into());
            }
            Err(e) => {
                tracing::error!(error = %e, "Display refresh failed");
                state(ui).set_status_message("Could not read display information. See the log on the Debug page.".into());
            }
        },
    );
}

fn run_steps(hold: Duration) {
    let Some(ui) = window() else { return };
    let Some((shell, mode, running)) = with(|p| {
        if p.busy {
            return None;
        }
        let running = p.game_is_running();
        if !running {
            p.busy = true;
        }
        Some((p.shell.clone(), p.chosen_mode(), running))
    })
    .flatten() else {
        return;
    };

    if running {
        state(&ui).set_status_message("Not while Critical Ops is running: this switches your screens around. Close the game first.".into());
        return;
    }

    let g = state(&ui);
    g.set_busy(true);
    g.set_status_message(SharedString::new());
    g.set_test_status(SharedString::new());

    shell.background(
        move |ctx| {
            let before = ctx.display.capture_topology().ok();
            let settings_ref = ctx.settings.clone();
            let check = DisplaySetupCheck::new(
                ctx.driver.clone(),
                ctx.virtual_display.clone(),
                ctx.display.clone(),
                Box::new(|| app_directory().join(HELPER_EXE).is_file()),
                Box::new(move || settings_ref.get().driver_restart_pending(unix_ticks_now(), system_uptime())),
            );
            let on_step = |steps: &[DisplayCheckStep]| {
                let copy = steps.to_vec();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = window() {
                        show_steps(&ui, &copy);
                    }
                });
            };
            let on_hold = |left: u64| {
                let text = if left > 0 {
                    format!("The virtual display is on. {left} second{} left, then everything is put back.", if left == 1 { "" } else { "s" })
                } else {
                    String::new()
                };
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = window() {
                        state(&ui).set_test_status(text.into());
                    }
                });
            };
            let res = check.run(mode, hold, &on_step, &on_hold, &ctx.stopping);
            if let Ok(steps) = &res
                && steps.iter().all(|s| matches!(s.state, DisplayCheckState::Passed | DisplayCheckState::Skipped))
            {
                let _ = ctx.settings.update(|s| AppSettings { driver_restart_asked_at: None, ..s });
            }
            (before, res)
        },
        |ui, (before, res)| {
            with(|p| p.busy = false);
            let g = state(ui);
            g.set_busy(false);
            g.set_test_status(SharedString::new());
            match res {
                Ok(steps) => {
                    show_steps(ui, &steps);
                    if steps.iter().find(|s| s.id == DisplaySetupCheck::PUT_BACK).is_some_and(|s| s.state == DisplayCheckState::Failed)
                        && let Some(topo) = before
                    {
                        with(|p| p.safety_topology = Some(topo));
                        g.set_can_emergency_restore(true);
                    }
                    if steps.iter().all(|s| matches!(s.state, DisplayCheckState::Passed | DisplayCheckState::Skipped)) {
                        let mode_detail = steps
                            .iter()
                            .find(|s| s.id == DisplaySetupCheck::MODE)
                            .map(|s| s.detail.as_str())
                            .unwrap_or_default();
                        g.set_status_message(
                            format!("Everything works. The virtual display turned on at {mode_detail} and was put back.").into(),
                        );
                    }
                }
                Err(Error::Cancelled) => {}
                Err(e) => {
                    tracing::error!(error = %e, "The display check could not be run");
                    g.set_status_message("The check could not be run. See the log on the Debug page.".into());
                }
            }
            refresh();
            if let Some(shell) = crate::shell::get() {
                shell.status.refresh();
            }
        },
    );
}

fn fix_step(step_id: &str) {
    let fix = with(|p| p.check_steps.iter().find(|s| s.id == step_id).map(|s| s.fix)).flatten();
    match fix {
        Some(DisplayCheckFix::InstallDriver) => install_driver(),
        Some(DisplayCheckFix::ReloadDriver) => reload_driver(),
        _ => {}
    }
}

fn reload_driver() {
    let Some(ui) = window() else { return };
    let Some(shell) = with(|p| {
        if p.busy {
            return None;
        }
        p.busy = true;
        Some(p.shell.clone())
    })
    .flatten() else {
        return;
    };
    state(&ui).set_busy(true);
    state(&ui).set_status_message(SharedString::new());

    shell.background(
        |ctx| ctx.virtual_display.reload_driver(),
        |ui, res| {
            with(|p| p.busy = false);
            state(ui).set_busy(false);
            match res {
                Ok(()) => {
                    refresh();
                    run_steps(Duration::from_secs(2));
                }
                Err(Error::Optima(err)) => {
                    state(ui).set_status_message(describe_error(&err).into());
                    refresh();
                }
                Err(e) => {
                    tracing::error!(error = %e, "Display reload failed");
                    state(ui).set_status_message("That did not work. See the log on the Debug page for details.".into());
                    refresh();
                }
            }
            if let Some(shell) = crate::shell::get() {
                shell.status.refresh();
            }
        },
    );
}

fn emergency_restore() {
    let Some(ui) = window() else { return };
    let Some((shell, topo)) = with(|p| {
        if p.busy {
            return None;
        }
        let topo = p.safety_topology.clone()?;
        p.busy = true;
        Some((p.shell.clone(), topo))
    })
    .flatten() else {
        return;
    };
    state(&ui).set_busy(true);
    state(&ui).set_status_message(SharedString::new());

    shell.background(
        move |ctx| -> optima_core::Result<()> {
            ctx.display.restore_topology(&topo)?;
            ctx.virtual_display.restore_original_state()?;
            Ok(())
        },
        |ui, res| {
            with(|p| p.busy = false);
            let g = state(ui);
            g.set_busy(false);
            match res {
                Ok(()) => {
                    with(|p| p.safety_topology = None);
                    g.set_can_emergency_restore(false);
                    g.set_status_message("Your screens are back the way they were before the check.".into());
                }
                Err(Error::Optima(err)) => g.set_status_message(describe_error(&err).into()),
                Err(e) => {
                    tracing::error!(error = %e, "Emergency display restore failed");
                    g.set_status_message("That did not work. See the log on the Debug page for details.".into());
                }
            }
            refresh();
            if let Some(shell) = crate::shell::get() {
                shell.status.refresh();
            }
        },
    );
}

fn install_driver() {
    let Some(ui) = window() else { return };
    let Some(shell) = with(|p| {
        if p.busy {
            return None;
        }
        p.busy = true;
        Some(p.shell.clone())
    })
    .flatten() else {
        return;
    };
    let g = state(&ui);
    g.set_busy(true);
    g.set_status_message(SharedString::new());
    g.set_driver_problem(SharedString::new());

    shell.background(
        |ctx| -> optima_core::Result<_> {
            let result = ctx.driver.install(&Cancel::new())?;
            if result.success {
                let asked = if result.restart_required {
                    let now = unix_ticks_now();
                    Some(at_offset(now, crate::win::local_offset(now)))
                } else {
                    None
                };
                let _ = ctx.settings.update(|s| AppSettings { driver_restart_asked_at: asked, ..s });
            }
            Ok(result)
        },
        |ui, res| {
            with(|p| p.busy = false);
            let g = state(ui);
            g.set_busy(false);
            match res {
                Ok(r) if r.success => {
                    let msg = if r.restart_required {
                        "Driver installed. Restart Windows to finish, then come back to this page."
                    } else {
                        "Driver installed. Press \"Test for 15 seconds\" below to see the virtual display."
                    };
                    g.set_status_message(msg.into());
                }
                Ok(r) => {
                    if let Some(err) = r.error {
                        g.set_driver_problem(describe_error(&err).into());
                    }
                }
                Err(Error::Optima(err)) => g.set_status_message(describe_error(&err).into()),
                Err(e) => {
                    tracing::error!(error = %e, "Driver install failed");
                    g.set_status_message("That did not work. See the log on the Debug page for details.".into());
                }
            }
            refresh();
            if let Some(shell) = crate::shell::get() {
                shell.status.refresh();
            }
        },
    );
}

fn uninstall_driver() {
    if with(|p| p.busy).unwrap_or(true) {
        return;
    }
    dialogs::confirm(
        "Remove the virtual display driver?",
        "The virtual display stops working until the driver is installed again, and Critical Ops runs on your own screen. Windows asks for administrator approval once.",
        "Cancel",
        "Remove driver",
        Tone::Danger,
        |confirmed| {
            if !confirmed {
                return;
            }
            let Some(ui) = window() else { return };
            let Some(shell) = with(|p| {
                if p.busy {
                    return None;
                }
                p.busy = true;
                Some(p.shell.clone())
            })
            .flatten() else {
                return;
            };
            let g = state(&ui);
            g.set_busy(true);
            g.set_status_message(SharedString::new());
            g.set_driver_problem(SharedString::new());

            shell.background(
                |ctx| -> optima_core::Result<_> {
                    let result = ctx.driver.uninstall(&Cancel::new())?;
                    if result.success {
                        let _ = ctx.settings.update(|s| AppSettings { driver_restart_asked_at: None, ..s });
                    }
                    Ok(result)
                },
                |ui, res| {
                    with(|p| p.busy = false);
                    let g = state(ui);
                    g.set_busy(false);
                    match res {
                        Ok(r) if r.success => {
                            g.set_status_message("Driver removed. Install it again from this page whenever you want it back.".into());
                        }
                        Ok(r) => {
                            if let Some(err) = r.error {
                                g.set_driver_problem(describe_error(&err).into());
                            }
                        }
                        Err(Error::Optima(err)) => g.set_status_message(describe_error(&err).into()),
                        Err(e) => {
                            tracing::error!(error = %e, "Driver uninstall failed");
                            g.set_status_message("That did not work. See the log on the Debug page for details.".into());
                        }
                    }
                    refresh();
                    if let Some(shell) = crate::shell::get() {
                        shell.status.refresh();
                    }
                },
            );
        },
    );
}

fn open_drivers_folder() {
    let folder = app_directory().join(BUNDLED_DRIVER_FOLDER);
    if let Err(e) = optima_win::launchers::shell_execute(&folder.to_string_lossy(), None) {
        tracing::warn!(error = %e, folder = %folder.display(), "Could not open the drivers folder");
        if let Some(ui) = window() {
            state(&ui).set_status_message(format!("Could not open {}.", folder.display()).into());
        }
    }
}

// ---------------------------------------------------------------- Monitors list

fn rebuild_rows() {
    let Some(ui) = window() else { return };
    let Some((models, count)) = with(|p| {
        let overrides = p.shell.ctx.settings.get().display_overrides;
        let arranged = arrange_displays(&p.all_displays, &overrides, p.hide_inactive, p.show_hidden);
        p.rows = arranged
            .into_iter()
            .map(|d| {
                let cn = custom_name(&d, &overrides);
                let hidden = overrides.get(override_key(&d)).is_some_and(|o| o.hidden);
                MonitorEntry { edit_name: cn.clone().unwrap_or_default(), info: d, custom_name: cn, hidden, editing: false }
            })
            .collect();
        (rows_to_slint(&p.rows), p.rows.len())
    }) else {
        return;
    };
    let g = state(&ui);
    g.set_display_rows(ModelRc::new(VecModel::from(models)));
    g.set_monitors_header(format!("MONITORS ({count})").into());
}

fn rows_to_slint(rows: &[MonitorEntry]) -> Vec<DisplayMonitorRow> {
    rows.iter()
        .map(|r| {
            let orig = original_name(&r.info);
            let displayed = r.custom_name.as_deref().unwrap_or(orig);
            DisplayMonitorRow {
                device_name: r.info.device_name.clone().into(),
                displayed_name: displayed.into(),
                original_name: orig.into(),
                current_mode: r.info.current_mode.to_string().into(),
                is_primary: r.info.is_primary,
                is_active: r.info.is_active,
                is_hidden: r.hidden,
                editing: r.editing,
                edit_name: r.edit_name.clone().into(),
            }
        })
        .collect()
}

fn sync_rows_ui() {
    let Some(ui) = window() else { return };
    if let Some(models) = with(|p| rows_to_slint(&p.rows)) {
        state(&ui).set_display_rows(ModelRc::new(VecModel::from(models)));
    }
}

fn start_rename(idx: i32) {
    with(|p| {
        if let Some(r) = p.rows.get_mut(idx as usize) {
            r.edit_name = r.custom_name.clone().unwrap_or_default();
            r.editing = true;
        }
    });
    sync_rows_ui();
}

fn cancel_rename(idx: i32) {
    with(|p| {
        if let Some(r) = p.rows.get_mut(idx as usize) {
            r.editing = false;
        }
    });
    sync_rows_ui();
}

fn save_name(idx: i32) {
    let Some((shell, key, name)) = with(|p| {
        let r = p.rows.get_mut(idx as usize)?;
        r.editing = false;
        let trimmed = r.edit_name.trim().to_string();
        let key = override_key(&r.info).to_string();
        Some((p.shell.clone(), key, if trimmed.is_empty() { None } else { Some(trimmed) }))
    })
    .flatten() else {
        return;
    };
    update_override(&shell, key, move |o| DisplayOverride { custom_name: name, ..o });
}

fn toggle_hidden(idx: i32) {
    let Some((shell, key)) = with(|p| {
        let r = p.rows.get(idx as usize)?;
        Some((p.shell.clone(), override_key(&r.info).to_string()))
    })
    .flatten() else {
        return;
    };
    update_override(&shell, key, |o| DisplayOverride { hidden: !o.hidden, ..o });
}

fn move_monitor(idx: i32, delta: i32) {
    let Some((shell, keys)) = with(|p| {
        let Ok(cur) = usize::try_from(idx) else { return None };
        let Ok(dst) = usize::try_from(idx + delta) else { return None };
        if cur >= p.rows.len() || dst >= p.rows.len() || cur == dst {
            return None;
        }
        p.rows.swap(cur, dst);
        let keys: Vec<String> = p.rows.iter().map(|r| override_key(&r.info).to_string()).collect();
        Some((p.shell.clone(), keys))
    })
    .flatten() else {
        return;
    };
    shell.background(
        move |ctx| {
            let _ = ctx.settings.update(|mut s| {
                for (i, key) in keys.iter().enumerate() {
                    let entry = s.display_overrides.entry(key.clone()).or_default();
                    entry.sort_index = Some(i as i32);
                }
                s
            });
        },
        |_, ()| rebuild_rows(),
    );
}

fn update_override(shell: &Rc<Shell>, key: String, mutate: impl FnOnce(DisplayOverride) -> DisplayOverride + Send + 'static) {
    shell.background(
        move |ctx| {
            let _ = ctx.settings.update(|mut s| {
                let current = s.display_overrides.get(&key).cloned().unwrap_or_default();
                let updated = mutate(current);
                if updated.is_empty() {
                    s.display_overrides.shift_remove(&key);
                } else {
                    s.display_overrides.insert(key, updated);
                }
                s
            });
        },
        |_, ()| {
            rebuild_rows();
            if let Some(shell) = crate::shell::get() {
                shell.status.refresh();
            }
        },
    );
}

// ---------------------------------------------------------------- Custom Resolution dialog

fn wire_custom_resolution(ui: &MainWindow) {
    let d = ui.global::<CustomResolutionDialog>();
    d.on_monitor_chosen(|idx| {
        with(|p| p.custom_res.selected_index = usize::try_from(idx).ok());
        load_selected_monitor_modes();
    });
    d.on_size_edited(update_custom_res_form);
    d.on_preset(|w, h| {
        if let Some(ui) = window() {
            let d = ui.global::<CustomResolutionDialog>();
            d.set_width_text(w);
            d.set_height_text(h);
            update_custom_res_form();
        }
    });
    d.on_rate_chosen(|_| {});
    d.on_apply(apply_custom_res);
    d.on_restore(restore_custom_res);
    d.on_keep(keep_custom_res);
    d.on_go_back(|| go_back_custom_res(false));
    d.on_request_close(|| {
        let has_pending = with(|p| p.custom_res.go_back_to.is_some()).unwrap_or(false);
        if has_pending {
            go_back_custom_res(true);
        } else if let Some(ui) = window() {
            ui.global::<Dialogs>().invoke_answer(-1);
        }
    });
}

fn open_custom_resolution() {
    with(|p| {
        p.custom_res.keep_timer.stop();
        p.custom_res.monitors.clear();
        p.custom_res.selected_index = None;
        p.custom_res.modes.clear();
        p.custom_res.rates.clear();
        p.custom_res.saved = None;
        p.custom_res.go_back_to = None;
        p.custom_res.go_back_device = None;
        p.custom_res.working = false;
    });
    dialogs::show_with(
        "custom-resolution",
        |ui| {
            let d = ui.global::<CustomResolutionDialog>();
            d.set_monitors(ModelRc::new(VecModel::default()));
            d.set_monitor_index(-1);
            d.set_width_text(SharedString::new());
            d.set_height_text(SharedString::new());
            d.set_rates(ModelRc::new(VecModel::default()));
            d.set_rate_index(-1);
            d.set_listed_text(SharedString::new());
            d.set_keep_visible(false);
            d.set_message(SharedString::new());
            d.set_form_enabled(true);
            d.set_apply_enabled(false);
            d.set_restore_enabled(false);
            d.set_restore_label("Restore".into());
            load_custom_res_monitors(None);
        },
        |_| {
            // If closed via Esc/X during the 15s countdown, revert before finishing.
            let pending = with(|p| {
                p.custom_res.keep_timer.stop();
                let prev = p.custom_res.go_back_to.take();
                let dev = p.custom_res.go_back_device.take();
                prev.zip(dev).map(|(m, d)| (p.shell.clone(), d, m))
            })
            .flatten();
            if let Some((shell, device, previous)) = pending {
                shell.background(
                    move |ctx| {
                        let _ = ctx.display.apply_mode(&device, previous);
                    },
                    |_, ()| {
                        refresh();
                        if let Some(shell) = crate::shell::get() {
                            shell.status.refresh();
                        }
                    },
                );
            } else {
                refresh();
                if let Some(shell) = crate::shell::get() {
                    shell.status.refresh();
                }
            }
        },
    );
}

fn load_custom_res_monitors(keep_device: Option<String>) {
    let Some(shell) = with(|p| p.shell.clone()) else { return };
    let vdd_marker = DEVICE_NAME_MARKER.to_ascii_lowercase();
    shell.background(
        move |ctx| -> optima_core::Result<Vec<DisplayInfo>> {
            let all = ctx.display.displays()?;
            Ok(all
                .into_iter()
                .filter(|d| d.is_active && d.has_monitor && !d.adapter_name.to_ascii_lowercase().contains(&vdd_marker))
                .collect())
        },
        move |ui, res| match res {
            Ok(monitors) => {
                let labels: Vec<SharedString> = monitors
                    .iter()
                    .map(|m| format!("{}{} · {}", m.friendly_name, if m.is_primary { " (main)" } else { "" }, m.current_mode).into())
                    .collect();
                let pick = keep_device
                    .as_deref()
                    .and_then(|dev| monitors.iter().position(|m| m.device_name == dev))
                    .or_else(|| monitors.iter().position(|m| m.is_primary))
                    .or_else(|| (!monitors.is_empty()).then_some(0));
                with(|p| {
                    p.custom_res.monitors = monitors;
                    p.custom_res.selected_index = pick;
                });
                let d = ui.global::<CustomResolutionDialog>();
                d.set_monitors(ModelRc::new(VecModel::from(labels)));
                d.set_monitor_index(pick.map_or(-1, |i| i as i32));
                load_selected_monitor_modes();
            }
            Err(e) => {
                tracing::error!(error = %e, "The monitors could not be read for custom resolution");
                ui.global::<CustomResolutionDialog>()
                    .set_message("Could not read your monitors. See the log on the Debug page.".into());
            }
        },
    );
}

fn load_selected_monitor_modes() {
    let Some((shell, device, current_mode)) = with(|p| {
        let idx = p.custom_res.selected_index?;
        let m = p.custom_res.monitors.get(idx)?;
        Some((p.shell.clone(), m.device_name.clone(), m.current_mode))
    })
    .flatten() else {
        update_custom_res_form();
        return;
    };
    let dev_check = device.clone();
    shell.background(
        move |ctx| -> optima_core::Result<(Vec<DisplayMode>, Option<DisplayMode>)> {
            let modes = ctx.display.supported_modes(&device)?;
            let saved = ctx.display.saved_mode(&device)?;
            Ok((modes, saved))
        },
        move |ui, res| match res {
            Ok((modes, saved)) => {
                let still_selected = with(|p| {
                    let cur = p.custom_res.selected_index.and_then(|i| p.custom_res.monitors.get(i));
                    if cur.is_some_and(|m| m.device_name == dev_check) {
                        p.custom_res.modes = modes;
                        p.custom_res.saved = saved;
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
                if !still_selected {
                    return;
                }
                let d = ui.global::<CustomResolutionDialog>();
                if d.get_width_text().is_empty() && d.get_height_text().is_empty() {
                    d.set_width_text(current_mode.width.to_string().into());
                    d.set_height_text(current_mode.height.to_string().into());
                }
                update_custom_res_form();
            }
            Err(e) => {
                tracing::error!(error = %e, device = %dev_check, "The monitor modes could not be read");
                ui.global::<CustomResolutionDialog>()
                    .set_message("Could not read what this monitor offers. See the log on the Debug page.".into());
            }
        },
    );
}

fn update_custom_res_form() {
    let Some(ui) = window() else { return };
    let d = ui.global::<CustomResolutionDialog>();
    let w_txt = d.get_width_text().to_string();
    let h_txt = d.get_height_text().to_string();
    let cur_rate_idx = d.get_rate_index();

    let Some((rates_str, rate_idx, listed, idle, apply_en, restore_en, restore_lbl)) = with(|p| {
        let cr = &mut p.custom_res;
        let selected = cr.selected_index.and_then(|i| cr.monitors.get(i));
        let current = selected.map(|m| m.current_mode).unwrap_or(DisplayMode::new(0, 0, 0));
        let parsed = custom_resolution::try_parse(Some(&w_txt), Some(&h_txt));

        let prev_rate = usize::try_from(cur_rate_idx).ok().and_then(|i| cr.rates.get(i).copied());
        let rates = match parsed {
            Some((w, h)) => custom_resolution::rates_for(&cr.modes, w, h, current.refresh_rate),
            None => Vec::new(),
        };
        let next_idx = prev_rate
            .and_then(|kept| rates.iter().position(|r| *r == kept))
            .or_else(|| (!rates.is_empty()).then_some(0));
        cr.rates = rates.clone();

        let listed = match parsed {
            None => "Enter a size of at least 640 x 480.",
            Some((w, h)) if custom_resolution::is_listed(&cr.modes, w, h) => "On this monitor's list.",
            Some(_) => "Not on this monitor's list. Windows will refuse it until you add it in your graphics card's settings.",
        };
        let idle = !cr.working && cr.go_back_to.is_none();
        let apply_en = idle && parsed.is_some() && selected.is_some();
        let restore_en = idle && selected.is_some() && custom_resolution::can_restore(current, cr.saved);
        let restore_lbl = cr.saved.map_or_else(|| "Restore".into(), |s| format!("Restore {s}"));
        let rates_str: Vec<SharedString> = rates.into_iter().map(|r| r.to_string().into()).collect();
        (rates_str, next_idx.map_or(-1, |i| i as i32), listed, idle, apply_en, restore_en, restore_lbl)
    }) else {
        return;
    };

    d.set_rates(ModelRc::new(VecModel::from(rates_str)));
    d.set_rate_index(rate_idx);
    d.set_listed_text(listed.into());
    d.set_form_enabled(idle);
    d.set_apply_enabled(apply_en);
    d.set_restore_enabled(restore_en);
    d.set_restore_label(restore_lbl.into());
}

fn custom_res_game_blocks(ui: &MainWindow) -> bool {
    if !with(|p| p.game_is_running()).unwrap_or(false) {
        return false;
    }
    ui.global::<CustomResolutionDialog>()
        .set_message("Not while Critical Ops is running: this switches your screens around. Close the game first.".into());
    true
}

fn apply_custom_res() {
    let Some(ui) = window() else { return };
    if custom_res_game_blocks(&ui) {
        return;
    }
    let d = ui.global::<CustomResolutionDialog>();
    let w_txt = d.get_width_text().to_string();
    let h_txt = d.get_height_text().to_string();
    let r_idx = d.get_rate_index();
    let Some((w, h)) = custom_resolution::try_parse(Some(&w_txt), Some(&h_txt)) else { return };
    let Some((device, previous, rate)) = with(|p| {
        let cr = &p.custom_res;
        let m = cr.selected_index.and_then(|i| cr.monitors.get(i))?;
        let rate = usize::try_from(r_idx).ok().and_then(|i| cr.rates.get(i).copied())?;
        Some((m.device_name.clone(), m.current_mode, rate))
    })
    .flatten() else {
        return;
    };
    let mode = DisplayMode::new(w, h, rate);
    if mode == previous {
        d.set_message(format!("This monitor already runs at {mode}.").into());
        return;
    }
    d.set_message(SharedString::new());
    change_custom_res_mode(device.clone(), mode, move |ok| {
        if !ok {
            return;
        }
        with(|p| {
            p.custom_res.go_back_to = Some(previous);
            p.custom_res.go_back_device = Some(device);
            p.custom_res.keep_left = KEEP_SECONDS;
            p.custom_res.keep_timer.start(TimerMode::Repeated, Duration::from_secs(1), on_keep_tick);
        });
        if let Some(ui) = window() {
            let d = ui.global::<CustomResolutionDialog>();
            d.set_keep_text(keep_countdown_text(KEEP_SECONDS).into());
            d.set_keep_visible(true);
            update_custom_res_form();
        }
    });
}

fn restore_custom_res() {
    let Some(ui) = window() else { return };
    if custom_res_game_blocks(&ui) {
        return;
    }
    let Some((device, saved)) = with(|p| {
        let m = p.custom_res.selected_index.and_then(|i| p.custom_res.monitors.get(i))?;
        let saved = p.custom_res.saved?;
        Some((m.device_name.clone(), saved))
    })
    .flatten() else {
        return;
    };
    ui.global::<CustomResolutionDialog>().set_message(SharedString::new());
    change_custom_res_mode(device, saved, move |ok| {
        if ok && let Some(ui) = window() {
            ui.global::<CustomResolutionDialog>().set_message(format!("Back to {saved}.").into());
        }
    });
}

fn keep_countdown_text(left: i32) -> String {
    format!("Keep this resolution? Going back in {left} second{}.", if left == 1 { "" } else { "s" })
}

fn stop_keep_countdown() {
    with(|p| {
        p.custom_res.keep_timer.stop();
        p.custom_res.go_back_to = None;
        p.custom_res.go_back_device = None;
    });
    if let Some(ui) = window() {
        ui.global::<CustomResolutionDialog>().set_keep_visible(false);
    }
}

fn keep_custom_res() {
    stop_keep_countdown();
    if let Some(ui) = window() {
        ui.global::<CustomResolutionDialog>()
            .set_message("Kept. It lasts until you restore it here or restart the PC.".into());
        update_custom_res_form();
    }
}

fn on_keep_tick() {
    let left = with(|p| {
        p.custom_res.keep_left -= 1;
        p.custom_res.keep_left
    })
    .unwrap_or(0);
    if left > 0 {
        if let Some(ui) = window() {
            ui.global::<CustomResolutionDialog>().set_keep_text(keep_countdown_text(left).into());
        }
    } else {
        go_back_custom_res(false);
    }
}

fn go_back_custom_res(close_after: bool) {
    let Some((device, previous)) = with(|p| {
        p.custom_res.keep_timer.stop();
        let prev = p.custom_res.go_back_to.take()?;
        let dev = p.custom_res.go_back_device.take()?;
        Some((dev, prev))
    })
    .flatten() else {
        if close_after && let Some(ui) = window() {
            ui.global::<Dialogs>().invoke_answer(-1);
        }
        return;
    };
    if let Some(ui) = window() {
        ui.global::<CustomResolutionDialog>().set_keep_visible(false);
    }
    change_custom_res_mode(device, previous, move |ok| {
        if close_after {
            if let Some(ui) = window() {
                ui.global::<Dialogs>().invoke_answer(-1);
            }
        } else if ok
            && let Some(ui) = window()
        {
            ui.global::<CustomResolutionDialog>().set_message(format!("Back to {previous}.").into());
        }
    });
}

fn change_custom_res_mode(device: String, mode: DisplayMode, done: impl FnOnce(bool) + 'static) {
    let Some(shell) = with(|p| {
        p.custom_res.working = true;
        p.shell.clone()
    }) else {
        return;
    };
    update_custom_res_form();
    let dev_keep = device.clone();
    let done = RefCell::new(Some(done));
    // `done` is called on UI thread via our thread-local slot pattern? No, we can hold a UI-thread
    // callback in STATE or simply pass it through a thread_local pending callback! Even simpler:
    // keep one `Option<Box<dyn FnOnce(bool)>>` in a thread_local so `shell.background`'s `done` is `Send`.
    CUSTOM_RES_DONE.with(|slot| *slot.borrow_mut() = done.into_inner().map(|f| Box::new(f) as Box<dyn FnOnce(bool)>));

    shell.background(
        move |ctx| ctx.display.apply_mode(&device, mode),
        move |ui, res| {
            with(|p| p.custom_res.working = false);
            let ok = match res {
                Ok(()) => {
                    load_custom_res_monitors(Some(dev_keep));
                    true
                }
                Err(Error::Optima(err)) if err.code == "DISPLAY_MODE_UNSUPPORTED" => {
                    ui.global::<CustomResolutionDialog>().set_message(
                        format!(
                            "Windows refused {mode} on this monitor because it is not on the monitor's list. Add it once as a custom resolution in NVIDIA Control Panel, AMD Software, Intel Graphics Command Center or Custom Resolution Utility (CRU), then press Apply again."
                        )
                        .into(),
                    );
                    false
                }
                Err(Error::Optima(err)) => {
                    ui.global::<CustomResolutionDialog>().set_message(describe_error(&err).into());
                    false
                }
                Err(e) => {
                    tracing::error!(error = %e, "Applying custom resolution failed");
                    ui.global::<CustomResolutionDialog>()
                        .set_message("That did not work. See the log on the Debug page for details.".into());
                    false
                }
            };
            update_custom_res_form();
            if let Some(cb) = CUSTOM_RES_DONE.with(|slot| slot.borrow_mut().take()) {
                cb(ok);
            }
        },
    );
}

thread_local! {
    static CUSTOM_RES_DONE: RefCell<Option<Box<dyn FnOnce(bool)>>> = const { RefCell::new(None) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrange_displays_filters_inactive_and_hidden_and_orders_by_sort_index() {
        let a = DisplayInfo { device_path: "p1".into(), is_active: true, ..DisplayInfo::new(r"\\.\DISPLAY1", "One") };
        let b = DisplayInfo { device_path: "p2".into(), is_active: false, ..DisplayInfo::new(r"\\.\DISPLAY2", "Two") };
        let c = DisplayInfo { device_path: "p3".into(), is_active: true, ..DisplayInfo::new(r"\\.\DISPLAY3", "Three") };
        let mut ov = IndexMap::new();
        ov.insert("p3".into(), DisplayOverride { sort_index: Some(0), ..Default::default() });
        ov.insert("p1".into(), DisplayOverride { sort_index: Some(1), hidden: true, ..Default::default() });

        let visible = arrange_displays(&[a.clone(), b.clone(), c.clone()], &ov, true, false);
        assert_eq!(visible.iter().map(|d| d.device_name.as_str()).collect::<Vec<_>>(), vec![r"\\.\DISPLAY3"]);

        let with_hidden = arrange_displays(&[a, b, c], &ov, false, true);
        assert_eq!(
            with_hidden.iter().map(|d| d.device_name.as_str()).collect::<Vec<_>>(),
            vec![r"\\.\DISPLAY3", r"\\.\DISPLAY1", r"\\.\DISPLAY2"]
        );
    }

    #[test]
    fn failed_check_row_appends_error_guide_without_recursive_self_reference() {
        let step = DisplayCheckStep {
            id: DisplaySetupCheck::APPEARS,
            title: "The virtual display turns on",
            state: DisplayCheckState::Failed,
            detail: "No virtual display appeared.".into(),
            fix: DisplayCheckFix::ReloadDriver,
            error_code: Some("VDD_NO_DISPLAY".into()),
        };
        let row = check_row_of(&step);
        assert_eq!(row.mark.as_str(), "FAILED");
        assert_eq!(row.state, 2);
        assert_eq!(row.fix_label.as_str(), "Reload driver");
        assert!(row.detail.contains("No virtual display appeared."));
        assert!(!row.detail.to_ascii_lowercase().contains("check my setup"));
    }
}
