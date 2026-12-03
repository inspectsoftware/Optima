//! The main window's controller (MainWindow.xaml.cs, MainViewModel.cs, TitleBar, TrayService's
//! window half, Motion.cs, ThemeService.cs): navigation and the rail, the title and player bars,
//! the frame and its dressing, motion, the backdrop, showing and hiding (the tray), and what follows
//! the window being on screen: the hardware monitor, repairs, Discord's launcher card, the pages'
//! shown hooks.
//!
//! The `Shell` lives on the UI thread (an `Rc`); pages get it in `install` (src/pages/mod.rs).
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use optima_app::components::ambient::{Ambient, AmbientState};
use optima_core::launch::{LaunchPhase, TrayVisibilityPolicy, TrayWindowAction};
use optima_core::models::AppSettings;
use optima_core::theming::motion_policy;
use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};

use crate::context::{AppContext, WINDOW_VISIBLE};
use crate::discord::DiscordPresence;
use crate::status::Status;
use crate::updater::Updater;
use crate::{AmbientPool, MainWindow, Motion, PlayerRow, Pointer, Shell as ShellGlobal, StatusState, Theme};

type PageHook = Rc<dyn Fn(bool)>;

/// Every page, in the rail's order, with the C# view model's name the backdrop pours by.
pub const PAGES: [(&str, &str); 13] = [
    ("HOME", "HomeViewModel"),
    ("PLAY", "PlayViewModel"),
    ("PERFORMANCE", "PerformanceViewModel"),
    ("SESSIONS", "SessionsViewModel"),
    ("COMP", "CompViewModel"),
    ("BOOST", "BoostViewModel"),
    ("DISPLAY", "DisplayViewModel"),
    ("SETTINGS", "SettingsViewModel"),
    ("DEBUG", "DebugViewModel"),
    ("NEWS", "NewsViewModel"),
    ("UPDATES", "UpdateLogViewModel"),
    ("LEGAL", "LegalViewModel"),
    ("DEVELOPER", "DeveloperViewModel"),
];

/// The page a name asks for (any case), with the two DEBUG took over: DIAGNOSTICS is its Checks
/// tab, LOGS its Log tab. Unknown names are HOME, as MainViewModel's switch had it.
pub fn resolve_page(name: &str) -> (&'static str, Option<&'static str>) {
    let upper = name.to_ascii_uppercase();
    match upper.as_str() {
        "DIAGNOSTICS" => ("DEBUG", Some("Checks")),
        "LOGS" => ("DEBUG", Some("Log")),
        _ => (PAGES.iter().find(|(k, _)| *k == upper).map_or("HOME", |(k, _)| *k), None),
    }
}

pub struct Shell {
    pub ctx: Arc<AppContext>,
    pub ui: slint::Weak<MainWindow>,
    /// The window itself, kept for the run (everything else holds the weak handle).
    _window: MainWindow,
    pub status: Arc<Status>,
    pub updater: Arc<Updater>,
    pub discord: Arc<DiscordPresence>,
    hooks: RefCell<Vec<(&'static str, PageHook)>>,
    /// The page whose hook last heard `true`.
    on_screen: RefCell<Option<&'static str>>,
    page: Cell<&'static str>,
    debug_tab: Cell<Option<&'static str>>,
    developer_mode: Cell<bool>,
    /// Startup has put the window on screen (or decided not to, for a tray start). Until then the
    /// tray and a second start do not show it: that is the splash handover's job.
    pub window_shown: Cell<bool>,
    visible: Cell<bool>,
    focused: Cell<bool>,
    game_running: Cell<bool>,
    animations: RefCell<String>,
    hwnd: Cell<Option<isize>>,
    dark: Cell<bool>,
    accent: RefCell<String>,
    tray_policy: RefCell<TrayVisibilityPolicy>,
    hidden_for_session: Cell<bool>,
    ambient: RefCell<Ambient>,
    ambient_timer: Timer,
    pointer_at: Cell<Option<(f32, f32)>>,
    pointer_timer: Timer,
    started: Instant,
    /// What Ctrl+Alt+K and TERMINATE PROCESS run. The PLAY page puts its own in (it updates its
    /// steps); until then the game is ended here.
    pub kill_game: RefCell<Option<Rc<dyn Fn()>>>,
}

thread_local! {
    static SHELL: RefCell<Option<Rc<Shell>>> = const { RefCell::new(None) };
}

/// The shell, on the UI thread, once it is installed.
pub fn get() -> Option<Rc<Shell>> {
    SHELL.with(|s| s.borrow().clone())
}

/// Shows the main window if startup has handed it over and it is not up (a dialog needs it).
pub fn bring_up() {
    if let Some(shell) = get()
        && shell.window_shown.get()
        && !shell.visible.get()
    {
        shell.show_window();
    }
}

#[allow(dead_code, reason = "the pages' half of the shell's API: their agents call it")]
impl Shell {
    pub fn current_page(&self) -> &'static str {
        self.page.get()
    }

    /// The window is on screen: shown, not minimized.
    pub fn window_visible(&self) -> bool {
        self.visible.get()
    }

    /// `hook(true)` when `page` comes on screen (opened while the window shows, or the window
    /// comes back with it open), `hook(false)` when it leaves the screen. On the UI thread.
    pub fn on_page_shown(&self, page: &'static str, hook: impl Fn(bool) + 'static) {
        let hook: PageHook = Rc::new(hook);
        if *self.on_screen.borrow() == Some(page) {
            hook(true);
        }
        self.hooks.borrow_mut().push((page, hook));
    }

    /// DEBUG's tab a navigation asked for (DIAGNOSTICS: "Checks", LOGS: "Log"), once.
    pub fn take_debug_tab(&self) -> Option<&'static str> {
        self.debug_tab.take()
    }

    /// Work off the UI thread, then `done` back on it with the result (and the window, if it is
    /// still there). Long work goes here: the core is synchronous.
    pub fn background<T: Send + 'static>(&self, work: impl FnOnce(&AppContext) -> T + Send + 'static, done: impl FnOnce(&MainWindow, T) + Send + 'static) {
        let (ctx, ui) = (self.ctx.clone(), self.ui.clone());
        std::thread::spawn(move || {
            let result = work(&ctx);
            let _ = ui.upgrade_in_event_loop(move |ui| done(&ui, result));
        });
    }

    fn sync_page_hooks(&self) {
        let wanted = self.visible.get().then(|| self.page.get());
        let before = self.on_screen.replace(wanted);
        if before == wanted {
            return;
        }
        let hooks: Vec<(&'static str, PageHook)> = self.hooks.borrow().clone();
        for (page, hook) in &hooks {
            if Some(*page) == before {
                hook(false);
            }
        }
        for (page, hook) in &hooks {
            if Some(*page) == wanted {
                hook(true);
            }
        }
        crate::console::main_view_shown(wanted == Some("DEBUG"));
    }

    /// MainViewModel.Navigate.
    pub fn navigate(&self, name: &str) {
        let (page, tab) = resolve_page(name);
        // The rail hides DEVELOPER with developer mode off; its shortcut respects that too.
        if page == "DEVELOPER" && !self.developer_mode.get() {
            return;
        }
        if tab.is_some() {
            self.debug_tab.set(tab);
        }
        self.page.set(page);
        if let Some(ui) = self.ui.upgrade() {
            let g = ui.global::<ShellGlobal>();
            g.set_page(page.into());
            g.set_breadcrumb(page.into());
        }
        let key = PAGES.iter().find(|(k, _)| *k == page).map_or("HomeViewModel", |(_, vm)| *vm);
        self.pour(|a, now, seconds| a.pour(key, now, seconds));
        self.sync_page_hooks();
    }

    fn toggle_rail(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<ShellGlobal>();
        let collapsed = !g.get_rail_collapsed();
        g.set_rail_collapsed(collapsed);
        let settings = self.ctx.settings.clone();
        std::thread::spawn(move || {
            if let Err(e) = settings.update(|s| AppSettings { rail_collapsed: collapsed, ..s }) {
                tracing::warn!(error = %e, "Could not persist the rail state");
            }
        });
    }

    // ---- motion and the backdrop --------------------------------------------------------------

    fn motion_enabled(&self) -> bool {
        motion_policy::is_enabled(crate::win::system_motion(), Some(&self.animations.borrow()))
            && self.focused.get()
            && self.visible.get()
            && !self.game_running.get()
    }

    fn sync_motion(&self) {
        if let Some(ui) = self.ui.upgrade() {
            let enabled = self.motion_enabled();
            ui.global::<Motion>().set_enabled(enabled);
            if !enabled {
                ui.global::<Pointer>().set_inside(false);
            }
        }
    }

    pub fn set_animations(&self, mode: &str) {
        *self.animations.borrow_mut() = mode.to_string();
        self.sync_motion();
    }

    pub fn set_game_running(&self, running: bool) {
        self.game_running.set(running);
        self.sync_motion();
    }

    fn pour(&self, change: impl FnOnce(&mut Ambient, f64, f64)) {
        let Some(ui) = self.ui.upgrade() else { return };
        let now = self.started.elapsed().as_secs_f64();
        let seconds = ui.global::<Motion>().get_ambient() as f64 / 1000.0;
        change(&mut self.ambient.borrow_mut(), now, seconds);
        self.draw_pools();
        if self.ambient.borrow().moving(now) && !self.ambient_timer.running() {
            // The pools move on a 30 Hz clock while a pour runs, and not at all in between.
            self.ambient_timer.start(TimerMode::Repeated, Duration::from_millis(33), || {
                if let Some(shell) = get()
                    && !shell.draw_pools()
                {
                    shell.ambient_timer.stop();
                }
            });
        }
    }

    /// Puts the pools where they are now; true while a pour is still under way.
    fn draw_pools(&self) -> bool {
        let Some(ui) = self.ui.upgrade() else { return false };
        let now = self.started.elapsed().as_secs_f64();
        let theme = ui.global::<Theme>();
        ui.set_ambient_pools(optima_app::ambient_model!(self.ambient.borrow().at(now), theme.get_accent(), theme.get_info()));
        self.ambient.borrow().moving(now)
    }

    /// The launch's phase as the backdrop's mood (App.xaml.cs).
    pub fn launch_phase(&self, phase: LaunchPhase) {
        let state = match phase {
            LaunchPhase::Failed => AmbientState::Attention,
            LaunchPhase::Idle | LaunchPhase::Completed => AmbientState::Rest,
            _ => AmbientState::Session,
        };
        self.pour(|a, now, seconds| a.set_state(state, now, seconds));
        // The window leaves for a session and comes back after it, if it was up (TrayService).
        let action = self.tray_policy.borrow_mut().on_phase(phase);
        match action {
            TrayWindowAction::Hide => {
                // Already in the tray: nothing to hide, and so nothing to bring back.
                self.hidden_for_session.set(self.visible.get());
                if self.hidden_for_session.get() {
                    self.hide_window();
                }
            }
            TrayWindowAction::Restore if self.hidden_for_session.replace(false) => self.show_window(),
            _ => {}
        }
    }

    // ---- theme ----------------------------------------------------------------------------------

    /// ThemeService.Apply: the palette and the accent family, and the frame's dark mode.
    pub fn apply_theme(&self, settings: &AppSettings) {
        let dark = !settings.theme.eq_ignore_ascii_case("Light");
        if dark == self.dark.get() && optima_core::text::eq_ignore_case(&settings.accent_color, &self.accent.borrow()) {
            return;
        }
        self.dark.set(dark);
        *self.accent.borrow_mut() = settings.accent_color.clone();
        if let Some(ui) = self.ui.upgrade() {
            optima_app::apply_theme!(ui, dark, Some(settings.accent_color.as_str()));
            self.draw_pools();
        }
        crate::console::apply_theme(dark, Some(&settings.accent_color));
        self.dress();
    }

    pub fn theme(&self) -> (bool, String) {
        (self.dark.get(), self.accent.borrow().clone())
    }

    fn dress(&self) {
        let (Some(hwnd), Some(ui)) = (self.hwnd.get(), self.ui.upgrade()) else { return };
        let backdrop = crate::win::apply_dressing(windows::Win32::Foundation::HWND(hwnd as *mut _), self.dark.get());
        ui.global::<ShellGlobal>().set_backdrop_active(backdrop);
    }

    // ---- showing and hiding ---------------------------------------------------------------------

    /// TrayService.ShowMainWindow: up, restored, in front.
    pub fn show_window(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        if ui.window().is_minimized() {
            ui.window().set_minimized(false);
        }
        if self.hwnd.get().is_none() {
            // The first show: 1280 x 820 (MainWindow.xaml), centred on the screen it opens on.
            let (x, y, width, height) = crate::win::centred_on_pointer_monitor(1280.0, 820.0);
            ui.window().set_size(slint::LogicalSize::new(width as f32, height as f32));
            ui.window().set_position(slint::PhysicalPosition::new(x, y));
        }
        if ui.show().is_err() {
            return;
        }
        let weak = ui.as_weak();
        let _ = slint::spawn_local(async move {
            let Some(ui) = weak.upgrade() else { return };
            if ui.window().winit_window().await.is_err() {
                return;
            }
            let Some(hwnd) = crate::win::hwnd_of(ui.window()) else { return };
            if let Some(shell) = get() {
                if shell.hwnd.get() != Some(hwnd.0 as isize) {
                    shell.hwnd.set(Some(hwnd.0 as isize));
                    crate::win::install_chrome(hwnd);
                    shell.dress();
                }
                crate::win::bring_to_front(hwnd);
                shell.sync_visibility();
            }
        });
        self.sync_visibility();
    }

    pub fn hide_window(&self) {
        if let Some(ui) = self.ui.upgrade() {
            let _ = ui.hide();
        }
        self.sync_visibility();
    }

    /// The tray's SHOW: a show by hand ends "hidden for the session".
    pub fn show_by_hand(&self) {
        if !self.window_shown.get() {
            return;
        }
        self.tray_policy.borrow_mut().on_manual_show();
        self.show_window();
    }

    /// The close button and Alt+F4: to the tray when Settings keeps Optima there, else out.
    fn close_requested(&self) {
        if crate::shutdown::is_shutting_down() {
            return;
        }
        if self.ctx.settings.service.current().is_some_and(|s| s.keep_in_tray_on_close) {
            self.hide_window();
        } else if let Some(ui) = self.ui.upgrade() {
            crate::shutdown::request_exit(&self.ctx, &ui);
        }
    }

    /// Everything that follows the window being on screen. Called on every show, hide, minimize,
    /// restore and focus change; does nothing when nothing changed.
    fn sync_visibility(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let visible = ui.window().is_visible() && !ui.window().is_minimized();
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<ShellGlobal>().set_maximized(ui.window().is_maximized());
        }
        let was = self.visible.replace(visible);
        if !visible {
            self.focused.set(false);
        }
        self.sync_motion();
        if was == visible {
            return;
        }
        WINDOW_VISIBLE.store(visible, Ordering::SeqCst);
        let ctx = self.ctx.clone();
        let (status, discord) = (self.status.clone(), self.discord.clone());
        std::thread::spawn(move || {
            // The hardware monitor runs only for a window someone can see.
            if visible {
                if let Err(e) = ctx.hardware.start() {
                    tracing::warn!(error = %e, "Hardware monitor toggle failed");
                }
                // The status loop rests while the window is away; its rows are read as it returns.
                status.refresh_live();
            } else {
                ctx.hardware.stop();
            }
            discord.launcher_visible(visible);
            // Repairs are decided on the moment: the window coming or going is a new one.
            ctx.repairs.evaluate(&ctx.stopping);
        });
        self.sync_page_hooks();
    }

    fn set_players(&self, settings: &AppSettings) {
        let Some(ui) = self.ui.upgrade() else { return };
        let mut rows: Vec<PlayerRow> = settings
            .saved_accounts
            .iter()
            .map(|a| PlayerRow {
                key: a.key.clone().into(),
                name: a.display_name().into(),
                // By id where both have one, so an account saved by id alone is still found.
                active: a.matches(&settings.player_ign, settings.player_account_id),
            })
            .collect();
        let active = rows.iter().find(|r| r.active).map(|r| r.name.clone()).unwrap_or_default();
        // The list must always open with something meaningful, even for a single account.
        if rows.len() <= 1 {
            rows.push(PlayerRow { key: SharedString::new(), name: "No other saved players".into(), active: false });
        }
        let g = ui.global::<ShellGlobal>();
        g.set_players(ModelRc::new(VecModel::from(rows)));
        g.set_active_player(active);
    }

    /// Settings were saved (from any page, or the shell itself).
    pub fn settings_changed(&self, settings: &AppSettings) {
        self.apply_theme(settings);
        self.set_animations(settings.effective_animations());
        self.developer_mode.set(settings.developer_mode);
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<ShellGlobal>().set_developer_mode(settings.developer_mode);
        }
        self.set_players(settings);
        crate::tray::set_watch_mode(settings.enable_watch_mode);
        if let Some(hub) = crate::logging::hub() {
            hub.set_min_level(crate::logging::level_from_setting(&settings.minimum_log_level));
        }
    }

    fn switch_player(&self, key: &str) {
        let settings = self.ctx.settings.get();
        let Some(account) = settings.saved_accounts.iter().find(|a| a.key == key).cloned() else { return };
        if account.matches(&settings.player_ign, settings.player_account_id) {
            return;
        }
        let players = self.ctx.players.clone();
        std::thread::spawn(move || {
            if let Err(e) = players.switch_to(&account) {
                tracing::error!(error = %e, "Switching the active account failed");
            }
        });
    }

    fn remove_player(&self, key: &str) {
        let (players, key) = (self.ctx.players.clone(), key.to_string());
        std::thread::spawn(move || {
            if let Err(e) = players.remove_account(&key) {
                tracing::error!(error = %e, "Removing a saved account failed");
                crate::toasts::show("Player not removed", &format!("The settings could not be saved: {e}"), crate::toasts::ToastKind::Warn, None);
            }
        });
    }

    /// Ctrl+Alt+K and the tray's TERMINATE PROCESS.
    pub fn kill_game(&self) {
        let custom = self.kill_game.borrow().clone();
        if let Some(kill) = custom {
            return kill();
        }
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            ctx.crash_relaunch.note_intentional_exit();
            match ctx.game_terminator.kill_game() {
                Ok(result) => tracing::info!(killed = result.killed, "{}", result.message),
                Err(e) => tracing::warn!(error = %e, "Ending the game failed"),
            }
        });
    }
}

/// Wires the shell into the main window and keeps it for the run. UI thread, once.
pub fn install(ui: &MainWindow, ctx: Arc<AppContext>, settings: &AppSettings) -> Rc<Shell> {
    let status = Status::new(ctx.clone(), ui.as_weak());
    let updater = Updater::new(ctx.clone(), ui.as_weak());
    let discord = DiscordPresence::new(&ctx);
    let shell = Rc::new(Shell {
        ctx: ctx.clone(),
        ui: ui.as_weak(),
        _window: ui.clone_strong(),
        status,
        updater,
        discord,
        hooks: RefCell::default(),
        on_screen: RefCell::default(),
        page: Cell::new("HOME"),
        debug_tab: Cell::new(None),
        developer_mode: Cell::new(settings.developer_mode),
        window_shown: Cell::new(false),
        visible: Cell::new(false),
        focused: Cell::new(false),
        game_running: Cell::new(false),
        animations: RefCell::new(settings.effective_animations().to_string()),
        hwnd: Cell::new(None),
        // Not the theme yet: the first apply_theme below must not take itself for a repeat.
        dark: Cell::new(true),
        accent: RefCell::new(String::from("\u{0}")),
        tray_policy: RefCell::new(TrayVisibilityPolicy::new()),
        hidden_for_session: Cell::new(false),
        ambient: RefCell::new(Ambient::new()),
        ambient_timer: Timer::default(),
        pointer_at: Cell::new(None),
        pointer_timer: Timer::default(),
        started: Instant::now(),
        kill_game: RefCell::default(),
    });
    SHELL.with(|s| *s.borrow_mut() = Some(shell.clone()));

    let g = ui.global::<ShellGlobal>();
    g.set_rail_collapsed(settings.rail_collapsed);
    g.set_developer_mode(settings.developer_mode);
    g.on_navigate(|page| {
        if let Some(shell) = get() {
            shell.navigate(&page);
        }
    });
    g.on_toggle_rail(|| {
        if let Some(shell) = get() {
            shell.toggle_rail();
        }
    });
    g.on_minimize(|| {
        if let Some(shell) = get()
            && let Some(ui) = shell.ui.upgrade()
        {
            ui.window().set_minimized(true);
            shell.sync_visibility();
        }
    });
    g.on_toggle_maximize(|| {
        if let Some(shell) = get()
            && let Some(ui) = shell.ui.upgrade()
        {
            let maximized = !ui.window().is_maximized();
            ui.window().set_maximized(maximized);
            ui.global::<ShellGlobal>().set_maximized(maximized);
        }
    });
    g.on_close(|| {
        if let Some(shell) = get() {
            shell.close_requested();
        }
    });
    g.on_switch_player(|key| {
        if let Some(shell) = get() {
            shell.switch_player(&key);
        }
    });
    g.on_remove_player(|key| {
        if let Some(shell) = get() {
            shell.remove_player(&key);
        }
    });
    ui.global::<StatusState>().on_refresh(|| {
        if let Some(shell) = get() {
            shell.status.refresh();
        }
    });

    ui.window().on_close_requested(|| {
        if let Some(shell) = get() {
            shell.close_requested();
        }
        slint::CloseRequestResponse::KeepWindowShown
    });
    ui.window().on_winit_window_event(|window, event| {
        let Some(shell) = get() else { return EventResult::Propagate };
        match event {
            WindowEvent::Focused(focused) => {
                shell.focused.set(*focused);
                shell.sync_visibility();
            }
            WindowEvent::CursorMoved { position, .. } => {
                if let Some(ui) = shell.ui.upgrade()
                    && ui.global::<Motion>().get_enabled()
                {
                    let scale = window.scale_factor();
                    shell.pointer_at.set(Some((position.x as f32 / scale, position.y as f32 / scale)));
                    if !shell.pointer_timer.running() {
                        shell.pointer_timer.start(TimerMode::SingleShot, POINTER_FRAME, apply_pointer);
                    }
                }
            }
            WindowEvent::CursorLeft { .. } => {
                shell.pointer_at.set(None);
                if let Some(ui) = shell.ui.upgrade() {
                    ui.global::<Pointer>().set_inside(false);
                }
            }
            WindowEvent::Resized(_) | WindowEvent::Occluded(_) => shell.sync_visibility(),
            _ => {}
        }
        EventResult::Propagate
    });

    shell.settings_changed(settings);
    shell.ambient.borrow_mut().pour("HomeViewModel", 0.0, 0.0);
    shell.draw_pools();
    shell.navigate("HOME");
    shell
}

const POINTER_FRAME: Duration = Duration::from_millis(33);

fn apply_pointer() {
    let Some(shell) = get() else { return };
    let Some((x, y)) = shell.pointer_at.take() else { return };
    if let Some(ui) = shell.ui.upgrade()
        && ui.global::<Motion>().get_enabled()
    {
        let p = ui.global::<Pointer>();
        p.set_x(x);
        p.set_y(y);
        p.set_inside(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_resolve_as_the_rail_and_the_old_names_ask() {
        assert_eq!(resolve_page("boost"), ("BOOST", None));
        assert_eq!(resolve_page("DIAGNOSTICS"), ("DEBUG", Some("Checks")));
        assert_eq!(resolve_page("logs"), ("DEBUG", Some("Log")));
        assert_eq!(resolve_page("NOWHERE"), ("HOME", None));
        assert_eq!(PAGES.len(), 13);
        assert_eq!(PAGES[10], ("UPDATES", "UpdateLogViewModel"));
    }
}
