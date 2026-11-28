//! Optima.exe (port of Optima.App): App.xaml.cs's start and exit. The UI runs on this thread; the
//! services are built on a worker while the splash plays, and every long job runs on a worker.
#![windows_subsystem = "windows"]

slint::include_modules!();

mod console;
mod context;
mod dialogs;
mod discord;
mod logging;
mod online;
mod pages;
mod services;
mod shell;
mod shutdown;
mod splash;
mod status;
mod toasts;
mod tray;
mod updater;
mod win;

use std::cell::RefCell;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use optima_core::abstractions::DriverState;
use optima_core::configuration::AppPaths;
use optima_core::configuration::display_choice;
use optima_core::health::clock::at_offset;
use optima_core::health::{CrashMarker, ExceptionDetail, PreviousRun};
use optima_core::json::{Stamp, unix_ticks_now};
use optima_core::models::AppSettings;
use optima_core::monitoring::GamePresence;
use optima_core::protection::ShieldPresence;
use optima_core::theming::motion_policy;
use slint::ComponentHandle;

use context::{AppContext, WINDOW_VISIBLE};
use dialogs::Tone;
use toasts::ToastKind;
use tray::TrayEvent;

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The local time as .NET's DateTimeOffset.Now writes it.
fn now_local() -> Stamp {
    let now = unix_ticks_now();
    at_offset(now, win::local_offset(now))
}

thread_local! {
    static SPLASH: RefCell<Option<splash::Splash>> = const { RefCell::new(None) };
}

/// For the panic hook: what it needs to put the PC back, once the services exist.
static RECOVERY: OnceLock<Arc<dyn optima_core::abstractions::RecoveryService>> = OnceLock::new();
static MAIN_THREAD: OnceLock<std::thread::ThreadId> = OnceLock::new();

/// Done once the main window is on screen, or at once for a tray start: the prompts startup
/// raises wait for it, so none comes up over the splash.
#[derive(Default)]
struct WindowShown {
    shown: Mutex<bool>,
    changed: Condvar,
}

impl WindowShown {
    fn set(&self) {
        *self.shown.lock().unwrap() = true;
        self.changed.notify_all();
    }

    fn wait(&self) {
        let mut shown = self.shown.lock().unwrap();
        while !*shown {
            shown = self.changed.wait(shown).unwrap();
        }
    }
}

fn main() {
    let tray_start = std::env::args().skip(1).any(|a| a.eq_ignore_ascii_case("--tray"));
    let _ = MAIN_THREAD.set(std::thread::current().id());

    // Before anything else, and before the log is opened: a second instance must exit quietly
    // without touching files the first one owns, and bring the running one back instead.
    let Some(instance) = win::SingleInstance::acquire() else {
        win::SingleInstance::signal_existing();
        return;
    };

    let paths = AppPaths::from_environment();
    let created = paths.ensure_created();
    let hub = logging::init(paths.logs_directory.clone());
    if let Err(e) = created {
        tracing::error!(error = %e, path = %paths.root.display(), "The data folder could not be created");
    }

    // Says how the previous run ended and marks this one as started. A process that dies takes its
    // last log lines with it, so the previous run's fatal error is written into this run's log.
    let marker = Arc::new(CrashMarker::new(&paths.health_directory));
    install_panic_hook(marker.clone());
    let previous = marker.begin(VERSION, now_local());
    report_previous_run(&previous);
    tracing::info!(version = VERSION, "Optima starting (version {VERSION})");
    std::thread::spawn(services::repoint_autostart_if_stale);

    // Skia's software renderer: the stage 1 gate's choice (lowest memory, the full look).
    if let Err(e) = slint::BackendSelector::new().backend_name("winit".into()).renderer_name("skia-software".into()).select() {
        tracing::error!(error = %e, "The winit backend with Skia's software renderer could not start");
        win::message_box("Optima could not start its window.\n\nDetails were written to the log folder.", true);
        return;
    }

    // The splash is up before the settings service exists, so the one preference it follows is
    // read straight from the file. Whether it moves follows that preference only: at launch nothing
    // of Optima is in the foreground yet, and that must not freeze the splash.
    if !tray_start {
        let animate = motion_policy::is_enabled(win::client_area_animation(), Some(&read_animation_mode(&paths)));
        let card = splash::Splash::show(animate, &format!("v{VERSION}"));
        if let Some(card) = &card {
            card.set_status("starting", 0.1);
            #[cfg(debug_assertions)]
            if let (Some(prefix), Some(ms)) = (std::env::var_os("OPTIMA_SNAPSHOT"), std::env::var("OPTIMA_SNAPSHOT_SPLASH_MS").ok().and_then(|v| v.parse().ok())) {
                let (card, path) = (card.clone(), format!("{}-splash.bmp", prefix.to_string_lossy()));
                slint::Timer::single_shot(Duration::from_millis(ms), move || card.snapshot(&path));
            }
        }
        SPLASH.with(|s| *s.borrow_mut() = card);
    }

    // The tray and the hotkeys live from now on, window or not.
    tray::create(on_tray_event);
    let window_shown = Arc::new(WindowShown::default());
    instance.listen(|| {
        let _ = slint::invoke_from_event_loop(|| {
            if let Some(shell) = shell::get() {
                shell.show_by_hand();
            }
        });
    });

    with_splash(|s| s.set_status("building services", 0.3));
    {
        let window_shown = window_shown.clone();
        std::thread::spawn(move || {
            let announce: optima_core::health::Announce = Box::new(|issue, action, cancel| {
                toasts::confirm_countdown(&format!("About to {}", action.title()), &format!("Because: {}. {}", issue.title, action.changes()), Duration::from_secs(5), cancel)
            });
            let ctx = AppContext::build(paths, announce);
            let _ = RECOVERY.set(ctx.recovery.clone());
            let _ = slint::invoke_from_event_loop(move || finish_startup(ctx, hub, tray_start, previous, window_shown));
        });
    }

    // The loop outlives every window: the tray keeps the app alive.
    if let Err(e) = slint::run_event_loop_until_quit() {
        tracing::error!(error = %e, "The event loop ended with an error");
    }
    exit(instance, &marker);
}

fn with_splash(f: impl FnOnce(&splash::Splash)) {
    SPLASH.with(|s| {
        if let Some(card) = s.borrow().as_ref() {
            f(card);
        }
    });
}

/// The animation choice, read before anything else is loaded: "System" (do what Windows says) when
/// it cannot be read. A configuration from before the choice has the old checkbox in its place,
/// and unticked meant "always on".
fn read_animation_mode(paths: &AppPaths) -> String {
    let Ok(text) = std::fs::read(&paths.config_file) else { return motion_policy::SYSTEM.into() };
    let Ok(Some(serde_json::Value::Object(config))) = optima_core::json::from_slice::<serde_json::Value>(&text) else {
        return motion_policy::SYSTEM.into();
    };
    match (config.get("animations"), config.get("followWindowsMotion")) {
        (Some(serde_json::Value::String(mode)), _) => mode.clone(),
        (_, Some(serde_json::Value::Bool(false))) => motion_policy::ON.into(),
        _ => motion_policy::SYSTEM.into(),
    }
}

fn report_previous_run(previous: &PreviousRun) {
    if let Some(fatal) = &previous.fatal {
        let at = optima_core::health::clock::wall(&fatal.at);
        tracing::error!(
            code = "previous-run-fatal",
            at = %format!("{} {}", at.date, at.time),
            origin = %fatal.origin,
            "The previous run of Optima ended on a fatal error at {} {}, on {}: {}\n{}",
            at.date,
            at.time,
            fatal.origin,
            fatal.summary,
            fatal.full_text
        );
    } else if previous.ended_uncleanly {
        let started = previous.started_at.as_ref().map(|s| {
            let w = optima_core::health::clock::wall(s);
            format!("{} {}", w.date, w.time)
        });
        tracing::warn!(
            code = "previous-run-unclean",
            version = %previous.version,
            "The previous run of Optima ({}, started {}) did not shut down normally: it was ended from outside, or the PC lost power",
            previous.version,
            started.unwrap_or_default()
        );
    }
}

/// App.OnDispatcherUnhandledException / UnhandledException with `panic = "abort"`: the fatal
/// record first (it is what survives), the log line, the emergency restore, the message, out.
fn install_panic_hook(marker: Arc<CrashMarker>) {
    std::panic::set_hook(Box::new(move |info| {
        let location = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "panic".into());
        let on_ui = MAIN_THREAD.get() == Some(&std::thread::current().id());
        let origin = if on_ui { "the UI thread" } else { "a background thread" };
        marker.record_fatal(origin, &ExceptionDetail::from_panic(&message, &location), now_local());
        let code = if on_ui { "unhandled-ui-exception" } else { "unhandled-exception" };
        // RUST_BACKTRACE=1 adds where it came from (a release build has no symbols to name).
        let trace = std::backtrace::Backtrace::capture();
        let trace = if trace.status() == std::backtrace::BacktraceStatus::Captured { trace.to_string() } else { String::new() };
        tracing::error!(code, location = %location, error = %message, backtrace = %trace, "Unhandled panic on {origin}");
        with_splash_closed();
        emergency_restore();
        win::message_box(
            "Optima hit an unexpected error and will close.\n\nAny temporary system changes have been rolled back. Details were written to the log folder.",
            true,
        );
        // A debug build unwinds by default; the app ends here either way, as 0.8.8 did.
        std::process::exit(1);
    }));
}

fn with_splash_closed() {
    // The splash is topmost in the middle of the screen, which is where the message box opens.
    let _ = SPLASH.try_with(|s| {
        if let Ok(card) = s.try_borrow()
            && let Some(card) = card.as_ref()
        {
            card.close();
        }
    });
}

/// Never leave temporary system changes behind, even on a crash. On a thread of its own and
/// bounded, so a wedged device call cannot hang the exit.
fn emergency_restore() {
    let Some(recovery) = RECOVERY.get().cloned() else { return };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = recovery.pending().and_then(|p| match p {
            Some(snapshot) => recovery.restore(&snapshot).map(|_| ()),
            None => Ok(()),
        });
        let _ = tx.send(result);
    });
    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::error!(code = "emergency-restore-failed", error = %e, "Emergency restore failed; the recovery prompt will appear on next start"),
        Err(_) => tracing::warn!(code = "emergency-restore-failed", "Emergency restore timed out; the recovery prompt will appear on next start"),
    }
}

fn on_tray_event(event: TrayEvent) {
    let Some(shell) = shell::get() else { return };
    match event {
        TrayEvent::Show => shell.show_by_hand(),
        TrayEvent::TerminateGame | TrayEvent::KillGame => shell.kill_game(),
        TrayEvent::ToggleWatchMode => {
            let settings = shell.ctx.settings.clone();
            std::thread::spawn(move || {
                if let Err(e) = settings.update(|s| AppSettings { enable_watch_mode: !s.enable_watch_mode, ..s }) {
                    tracing::warn!(error = %e, "Could not toggle watch mode from the tray");
                }
            });
        }
        TrayEvent::Navigate(page) => {
            shell.show_by_hand();
            shell.navigate(page);
        }
        TrayEvent::Exit => {
            if let Some(ui) = shell.ui.upgrade() {
                shutdown::request_exit(&shell.ctx, &ui);
            }
        }
        TrayEvent::Console => {
            let (dark, accent) = shell.theme();
            console::toggle(dark, Some(&accent));
        }
    }
}

/// The UI thread's half of the start, once the services exist: the window, the pages, the loops.
fn finish_startup(ctx: Arc<AppContext>, hub: Arc<logging::Hub>, tray_start: bool, previous: PreviousRun, window_shown: Arc<WindowShown>) {
    // From here on the issue list reads every log line, the ones already written included. Started
    // first: it loads what the user chose to ignore, and those lines are read against that list.
    ctx.issues.start();
    {
        let issues = ctx.issues.clone();
        hub.attach(move |record| issues.ingest(record));
    }

    with_splash(|s| s.set_status("reading settings", 0.65));
    let settings = ctx.settings.get();
    if let Some(accent) = optima_core::theming::accent::try_parse(Some(&settings.accent_color)) {
        with_splash(|s| s.set_accent(slint::Color::from_argb_encoded(accent)));
    }

    with_splash(|s| s.set_status("preparing the window", 0.85));
    let ui = match MainWindow::new() {
        Ok(ui) => ui,
        Err(e) => {
            tracing::error!(code = "unhandled-ui-exception", error = %e, "The main window could not be built");
            with_splash_closed();
            win::message_box("Optima hit an unexpected error and will close.\n\nDetails were written to the log folder.", true);
            return shutdown::shutdown_now(1);
        }
    };
    optima_app::install_components!(ui);
    toasts::install(&ui);
    dialogs::install(&ui);
    // The hub lives for the whole process (logging::init keeps it in a static).
    console::install(logging::hub().expect("installed in main"), &ui);
    let shell = shell::install(&ui, ctx.clone(), &settings);
    pages::install_all(&ui, &shell);
    {
        let weak = ui.as_weak();
        ctx.settings.on_changed(move |s| {
            let s = s.clone();
            let _ = weak.upgrade_in_event_loop(move |_| {
                if let Some(shell) = shell::get() {
                    shell.settings_changed(&s);
                }
            });
        });
    }

    if tray_start {
        // Never shown, so motion stays off for a window nobody can see.
        shell.window_shown.set(true);
        window_shown.set();
    } else {
        let card = SPLASH.with(|s| s.borrow_mut().take());
        let shown = window_shown.clone();
        let reveal = move || {
            if let Some(shell) = shell::get() {
                shell.window_shown.set(true);
                shell.show_window();
            }
            shown.set();
        };
        match card {
            Some(card) => {
                card.set_status("ready", 1.0);
                card.hand_over(reveal);
            }
            None => reveal(),
        }
    }

    start_services(&shell);
    #[cfg(debug_assertions)]
    dev_snapshots();
    let (ctx2, shown) = (ctx.clone(), window_shown);
    std::thread::spawn(move || initialize(ctx2, shown, previous));
}

/// Debug builds only, for checking the windows without a screen capture (which would take in
/// whatever else is on the screen): OPTIMA_SNAPSHOT=<file prefix> renders each window of the app
/// to <prefix>-<page>.bmp. OPTIMA_SNAPSHOT_PAGES (comma-separated rail keys, default HOME) are
/// opened one after another, OPTIMA_SNAPSHOT_MS apart (default 2500, the first after twice that);
/// OPTIMA_SNAPSHOT_CONSOLE opens the console first, OPTIMA_SNAPSHOT_TOAST puts up a sample toast,
/// OPTIMA_SNAPSHOT_SPLASH_MS renders the splash that long after it opened.
/// The app exits after the last.
#[cfg(debug_assertions)]
fn dev_snapshots() {
    let Some(prefix) = std::env::var_os("OPTIMA_SNAPSHOT").map(|p| p.to_string_lossy().to_string()) else { return };
    let pages: Vec<String> = std::env::var("OPTIMA_SNAPSHOT_PAGES").unwrap_or_else(|_| "HOME".into()).split(',').map(str::to_string).collect();
    let step = std::env::var("OPTIMA_SNAPSHOT_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(2500u64);
    if std::env::var_os("OPTIMA_SNAPSHOT_TOAST").is_some() {
        toasts::show("Optima repaired: Google Play Games was not running", "Started Google Play Games.", ToastKind::Ok, Some(("details", Box::new(|| navigate("DEBUG")))));
    }
    if std::env::var_os("OPTIMA_SNAPSHOT_CONSOLE").is_some()
        && let Some(shell) = shell::get()
    {
        let (dark, accent) = shell.theme();
        console::toggle(dark, Some(&accent));
    }
    for (i, page) in pages.into_iter().enumerate() {
        let prefix = prefix.clone();
        let at = Duration::from_millis(step * (i as u64 + 2));
        slint::Timer::single_shot(at.saturating_sub(Duration::from_millis(step / 2)), {
            let page = page.clone();
            move || {
                if let Some(shell) = shell::get() {
                    shell.navigate(&page);
                }
            }
        });
        slint::Timer::single_shot(at, move || {
            if let Some(shell) = shell::get()
                && let Some(ui) = shell.ui.upgrade()
                && let Ok(image) = ui.window().take_snapshot()
            {
                let _ = write_bmp(&format!("{prefix}-{page}.bmp"), image.width(), image.height(), image.as_bytes());
            }
            console::snapshot(&format!("{prefix}-console.bmp"));
        });
    }
    let all = std::env::var("OPTIMA_SNAPSHOT_PAGES").map(|p| p.split(',').count()).unwrap_or(1) as u64;
    slint::Timer::single_shot(Duration::from_millis(step * (all + 2)), || shutdown::shutdown_now(0));
}

/// RGBA rows to a 32-bit bottom-up BMP (dev tool, as the gallery's).
#[cfg(debug_assertions)]
pub fn write_bmp(path: &str, width: u32, height: u32, rgba: &[u8]) -> std::io::Result<()> {
    let size = 54 + rgba.len() as u32;
    let mut out = Vec::with_capacity(size as usize);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(width as i32).to_le_bytes());
    out.extend_from_slice(&(height as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&[0u8; 24]);
    for row in rgba.chunks_exact(width as usize * 4).rev() {
        for [r, g, b, _] in row.as_chunks::<4>().0 {
            out.extend_from_slice(&[*b, *g, *r, 255]);
        }
    }
    std::fs::write(path, out)
}

/// What App.OnStartup started once the window existed.
fn start_services(shell: &std::rc::Rc<shell::Shell>) {
    let ctx = &shell.ctx;
    ctx.crash_sentinel.start(&ctx.presence);
    // The stats arm: public-profile deltas around each run (needs the player's name or id).
    ctx.enricher.start(&ctx.presence);
    {
        let discord = shell.discord.clone();
        std::thread::spawn(move || discord.start());
    }
    {
        let weak = shell.ui.clone();
        online::start(ctx, move |text| {
            let _ = weak.upgrade_in_event_loop(move |ui| ui.global::<StatusState>().set_online_text(text.into()));
        });
    }
    ctx.crash_relaunch.start(&ctx.presence);
    ctx.session_tweaks.start();
    sync_session_tweaks(ctx, &ctx.settings.get());
    {
        let me = Arc::downgrade(ctx);
        ctx.settings.on_changed(move |s| {
            if let Some(ctx) = me.upgrade() {
                sync_session_tweaks(&ctx, s);
            }
        });
    }
    ctx.priority_guard.start(Some(&ctx.presence));
    ctx.standby_cleaner.start();
    ctx.timer_service.start();
    ctx.demotion.start();
    ctx.extras.start();
    ctx.wifi.start();
    watch_boost_for_sessions(ctx);

    // Repairs are decided on the moment: whenever the list or the moment changes, look again.
    let evaluate = {
        let me = Arc::downgrade(ctx);
        move || {
            if let Some(ctx) = me.upgrade() {
                std::thread::spawn(move || ctx.repairs.evaluate(&ctx.stopping));
            }
        }
    };
    {
        let (evaluate, me, weak) = (evaluate.clone(), Arc::downgrade(ctx), shell.ui.clone());
        ctx.issues.add_changed_handler(Box::new(move |_| {
            evaluate();
            // The issue count rides on the rail, so a problem is visible from any page.
            if let Some(ctx) = me.upgrade() {
                let count = ctx.issues.issues().iter().filter(|i| i.needs_attention()).count() as i32;
                let _ = weak.upgrade_in_event_loop(move |ui| ui.global::<Shell>().set_debug_badge(count));
            }
        }));
    }
    {
        let evaluate = evaluate.clone();
        ctx.orchestrator.add_session_ended_handler(Box::new(move |_| evaluate()));
    }
    {
        let evaluate = evaluate.clone();
        ctx.settings.on_changed(move |_| evaluate());
    }
    {
        // The startup checks, once the app has settled.
        let me = Arc::downgrade(ctx);
        std::thread::spawn(move || {
            std::thread::sleep(optima_core::health::engine::STARTUP_DELAY);
            if let Some(ctx) = me.upgrade() {
                let _ = ctx.issues.scan(optima_core::abstractions::check_scope::STARTUP, &ctx.stopping);
            }
        });
    }

    // Whatever Optima repaired without being asked, it says: in the window when the window is
    // there, from the tray when it is not, and not at all over a game.
    {
        let me = Arc::downgrade(ctx);
        ctx.issues.add_attempt_handler(Box::new(move |attempt| {
            if attempt.trigger == optima_core::health::RepairTrigger::User {
                return;
            }
            let Some(ctx) = me.upgrade() else { return };
            let (title, text, kind) = toasts::describe_repair(attempt);
            if WINDOW_VISIBLE.load(std::sync::atomic::Ordering::SeqCst) {
                let action: Box<dyn FnOnce() + Send> = Box::new(|| navigate("DEBUG"));
                toasts::show(&title, &text, kind, Some(("details", action)));
            } else if !ctx.game_running() {
                let _ = slint::invoke_from_event_loop(move || tray::show_balloon(&title, &text));
            }
        }));
    }

    // Protected play: started at PLAY (its one prompt belongs there), and here for a game watch
    // mode found running, without a prompt. A session that is not protected is said at once,
    // wherever the player is looking: before a tournament match is the only time it is of use.
    {
        let me = Arc::downgrade(ctx);
        ctx.watch.add_watch_session_started_handler(Box::new(move |_| {
            if let Some(ctx) = me.upgrade() {
                std::thread::spawn(move || {
                    let _ = ctx.shield.start("watch", false, &ctx.stopping);
                });
            }
        }));
        let me = Arc::downgrade(ctx);
        ctx.orchestrator.add_session_ended_handler(Box::new(move |_| {
            if let Some(ctx) = me.upgrade() {
                ctx.shield.session_ended();
            }
        }));
        ctx.shield.add_changed_handler(Box::new(|state| {
            let running = state.kind == ShieldPresence::Protected;
            let unprotected = state.kind == ShieldPresence::Unprotected;
            let message = state.message.clone();
            let _ = slint::invoke_from_event_loop(move || {
                // Anyone who looks at the tray can tell that the module is running.
                tray::set_tip(if running { "Optima · Shield running" } else { "Optima" });
                if !unprotected {
                    return;
                }
                const TITLE: &str = "This session is not protected";
                if WINDOW_VISIBLE.load(std::sync::atomic::Ordering::SeqCst) {
                    toasts::show(TITLE, &message, ToastKind::Warn, Some(("settings", Box::new(|| navigate("SETTINGS")))));
                } else {
                    tray::show_balloon(TITLE, &message);
                }
            });
        }));
    }

    {
        let (evaluate, weak) = (evaluate, shell.ui.clone());
        ctx.presence.add_presence_handler(Box::new(move |change| {
            if change.current == GamePresence::NotRunning {
                evaluate();
            }
            if win::set_own_priority(change.current == GamePresence::InGame) {
                tracing::info!("Optima process priority set to {}", if change.current == GamePresence::InGame { "BelowNormal" } else { "Normal" });
            }
            // Decoration stops for the whole run: a drifting backdrop behind a game is cost with no
            // one watching it. Starting counts: the emulator is already up then.
            let running = change.current != GamePresence::NotRunning;
            let _ = weak.upgrade_in_event_loop(move |_| {
                if let Some(shell) = shell::get() {
                    shell.set_game_running(running);
                }
            });
        }));
    }
    {
        let weak = shell.ui.clone();
        ctx.orchestrator.add_progress_handler(Box::new(move |progress| {
            let phase = progress.phase;
            let _ = weak.upgrade_in_event_loop(move |_| {
                if let Some(shell) = shell::get() {
                    shell.launch_phase(phase);
                }
            });
        }));
    }
    shell.updater.start();
}

/// From a toast's action (sent from any thread, run on the UI thread).
fn navigate(page: &'static str) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(shell) = shell::get() {
            shell.show_by_hand();
            shell.navigate(page);
        }
    });
}

fn sync_session_tweaks(ctx: &AppContext, s: &AppSettings) {
    let mut ids = Vec::new();
    if s.session_tweak_game_bar_off {
        ids.push("session-gamebar-off".to_string());
    }
    if s.session_tweak_fse_off {
        ids.push("session-fse-off".to_string());
    }
    ctx.session_tweaks.set_enabled_ids(ids);
}

/// Feeds every Boost service's status to the recorder each saved session keeps, so the Sessions
/// page can compare sessions by what Boost did in them. Subscribed first, then read once.
fn watch_boost_for_sessions(ctx: &Arc<AppContext>) {
    let r = ctx.boost_recorder.clone();
    let rec = || r.clone();
    let x = rec();
    ctx.priority_guard.add_status_handler(Box::new(move |s| x.observe_priority_guard(s)));
    let x = rec();
    ctx.standby_cleaner.add_status_handler(Box::new(move |s| x.observe_cleaner(s.state == optima_win::monitoring::StandbyCleanerState::Running, s.purges)));
    let x = rec();
    ctx.timer_service.add_status_handler(Box::new(move |s| x.observe_timer(s)));
    let x = rec();
    ctx.demotion.add_status_handler(Box::new(move |s| x.observe_demotion(s)));
    let x = rec();
    ctx.extras.add_status_handler(Box::new(move |s| x.observe_extras(s)));
    let x = rec();
    ctx.wifi.add_status_handler(Box::new(move |s| x.observe_wifi(s)));
    r.observe_priority_guard(&ctx.priority_guard.status());
    let cleaner = ctx.standby_cleaner.status();
    r.observe_cleaner(cleaner.state == optima_win::monitoring::StandbyCleanerState::Running, cleaner.purges);
    r.observe_timer(&ctx.timer_service.status());
    r.observe_demotion(&ctx.demotion.status());
    r.observe_extras(&ctx.extras.status());
    r.observe_wifi(&ctx.wifi.status());
}

/// MainViewModel.InitializeAsync, on a worker: the recovery prompt, the first-run wizard, the
/// display choice's move, the session store, the status rows, the presence loop and watch mode.
fn initialize(ctx: Arc<AppContext>, window_shown: Arc<WindowShown>, previous: PreviousRun) {
    match ctx.recovery.pending() {
        // The run before crashed and could not finish its emergency restore: it promised that
        // temporary changes were rolled back, so they are, without asking.
        Ok(Some(snapshot)) if previous.fatal.is_some() => {
            tracing::warn!("A crash left system changes behind; restoring them now");
            if let Err(e) = ctx.recovery.restore(&snapshot) {
                tracing::error!(code = "emergency-restore-failed", error = %e, "Emergency restore failed; the recovery prompt will appear on next start");
            }
        }
        Ok(Some(snapshot)) => {
            window_shown.wait();
            let answer = dialogs::ask_blocking(
                "Restore previous system settings?",
                "Optima did not shut down cleanly last time and some system settings may still be modified (display, power plan, process tuning). Restoring puts the previous values back now.",
                Tone::Warning,
                &["Keep as is", "Restore"],
            );
            let done = if answer == 1 { ctx.recovery.restore(&snapshot).map(|_| ()) } else { ctx.recovery.clear_pending() };
            if let Err(e) = done {
                tracing::error!(error = %e, "Startup initialization failed");
            }
        }
        Ok(None) => {}
        Err(e) => tracing::error!(error = %e, "Startup initialization failed"),
    }

    let settings = ctx.settings.get();
    if !settings.first_run_completed {
        window_shown.wait();
        // The setup wizard is its own dialog (ui/dialogs/setup-wizard.slint).
        let _ = slint::invoke_from_event_loop(|| dialogs::show("setup-wizard", |_| {}));
    }

    // Before PLAY loads its profiles: a selection naming a retired built-in moves over first.
    move_display_choice(&ctx, !settings.first_run_completed);

    if let Err(e) = ctx.session_store.initialize() {
        // A history that cannot be opened must not take the status rows and the rest with it.
        tracing::error!(error = %e, "The session store could not be opened");
    }
    if let Some(shell_status) = status_of_shell() {
        shell_status.refresh();
    }
    {
        let ctx = ctx.clone();
        std::thread::Builder::new().name("presence".into()).spawn(move || ctx.presence.run(&ctx.stopping)).ok();
    }
    if let Err(e) = ctx.watch.start() {
        tracing::error!(error = %e, "Startup initialization failed");
    }
    background_status_loop(&ctx);
}

/// The status rows' owner lives on the UI thread; this hands its Arc over.
fn status_of_shell() -> Option<Arc<status::Status>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = slint::invoke_from_event_loop(move || {
        let _ = tx.send(shell::get().map(|s| s.status.clone()));
    });
    rx.recv_timeout(Duration::from_secs(5)).ok().flatten()
}

/// Once, on the first start of a build that has the display as one choice: fills it in from the
/// profile that was selected. A failure leaves it for the next start.
fn move_display_choice(ctx: &AppContext, fresh_install: bool) {
    let settings = ctx.settings.get();
    if settings.virtual_display_enabled.is_some() && !settings.virtual_display_awaits_driver {
        return;
    }
    let profiles = match ctx.profiles.profiles() {
        Ok(p) => p,
        Err(e) => return tracing::warn!(error = %e, "The display choice could not be moved out of the profiles yet"),
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let driver = ctx.driver.clone();
    std::thread::spawn(move || {
        let _ = tx.send(driver.state());
    });
    let installed = match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(state)) => state == DriverState::Installed,
        _ => return tracing::warn!("The display choice could not be moved out of the profiles yet"),
    };
    if let Err(e) = ctx.settings.update(|s| display_choice::migrate(s, &profiles, fresh_install, installed)) {
        tracing::warn!(error = %e, "The display choice could not be moved out of the profiles yet");
    }
}

/// Every 10 s: the game's processes for the hardware monitor, and the live status rows while the
/// window is on screen (nobody reads them in the tray or minimized, which is where it sits
/// through a game; they are read once as the window returns).
fn background_status_loop(ctx: &Arc<AppContext>) {
    let status = status_of_shell();
    let mut had_game = false;
    loop {
        if ctx.presence.current() != GamePresence::NotRunning {
            if let Ok(tracked) = ctx.process_monitor.tracked_processes() {
                use optima_core::abstractions::TrackedProcessKind::{Emulator, GameWindow};
                let ids: Vec<i32> = tracked.iter().filter(|p| matches!(p.kind, Emulator | GameWindow)).map(|p| p.process_id).collect();
                ctx.hardware.set_game_process_ids(&ids);
                had_game = true;
            }
        } else if had_game {
            ctx.hardware.set_game_process_ids(&[]);
            had_game = false;
        }
        if WINDOW_VISIBLE.load(std::sync::atomic::Ordering::SeqCst)
            && let Some(status) = &status
        {
            status.refresh_live();
        }
        if !ctx.stopping.sleep(Duration::from_secs(10)) {
            return;
        }
    }
}

/// App.OnExit: a running session ends while its services are still up (capture stops, the system
/// is put back, the session is saved); the Shield is told to go; the services stop, bounded, so
/// one that hangs never keeps a dead instance alive.
fn exit(instance: win::SingleInstance, marker: &CrashMarker) {
    tray::remove();
    let ctx = shell::get().map(|s| {
        s.discord.stop();
        s.ctx.clone()
    });
    if let Some(ctx) = &ctx {
        if !ctx.orchestrator.stop(Duration::from_secs(10)) {
            tracing::warn!("The running session did not end within 10 seconds; the recovery prompt will appear on next start");
        }
        ctx.shield.stop();
        ctx.stopping.cancel();
        let services = ctx.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            // Each puts back what it holds on Windows.
            services.watch.stop();
            services.priority_guard.dispose();
            services.timer_service.dispose();
            services.demotion.dispose();
            services.extras.dispose();
            services.wifi.dispose();
            services.session_tweaks.dispose();
            services.hardware.stop();
            // `std::process::exit` skips Drop on AppContext, so tell Optima.Watchdog.exe to stop
            // explicitly and wait for it to close the pipe before releasing SingleInstance (an
            // in-app update deletes the install folder as soon as the mutex disappears).
            if services.elevation.is_connected() {
                let cancel = optima_core::error::Cancel::new();
                let timer_cancel = cancel.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(2));
                    timer_cancel.cancel();
                });
                let _ = services.elevation.send(optima_core::ipc::IpcRequest::new(optima_core::ipc::IpcCommand::Shutdown), &cancel);
                let deadline = std::time::Instant::now() + Duration::from_millis(1500);
                while services.elevation.is_connected() && std::time::Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
            let _ = tx.send(());
        });
        if rx.recv_timeout(Duration::from_secs(5)).is_err() {
            tracing::error!("Stopping the services stalled past 5 seconds; forcing exit");
        }
    }
    drop(instance);
    marker.end();
    tracing::info!("Optima exited");
    std::process::exit(shutdown::exit_code());
}
