//! The pages: the contract every page follows.
//!
//! FILES. A page is two files, named after its rail key in lower case (table below):
//! - `ui/pages/<name>.slint` exports a global `<Name>State` (everything the page shows as `in`
//!   properties, everything it can do as callbacks) and `export component <Name>Page`. The page
//!   reads its own global, the shell's shared globals (`StatusState`, `UpdateState`; PLAY sets
//!   `Shell.session-tag`) and the component library in ui/components. ui/app.slint imports both and
//!   exports the global; a new global or struct the page's Rust needs is exported there too.
//! - `src/pages/<name>.rs` has `pub fn install(ui: &MainWindow, shell: &Rc<Shell>)`, called once on
//!   the UI thread after the window is built and before it is shown. It sets the global's callbacks
//!   and starts loading what the page shows.
//!
//! SHOWN AND HIDDEN. `shell.on_page_shown("<KEY>", |on_screen| ...)`: true when the page comes on
//! screen (opened with the window showing, or the window coming back with it open), false when it
//! leaves (another page, the tray, minimized). Start and stop a page's polling there: nothing of a
//! page runs while nobody can see it. The page component is created on open and dropped on leave
//! (`if Shell.page == ...` in app.slint), so what must outlive a visit lives in the global.
//!
//! SERVICES. `shell.ctx` is the `AppContext` (src/context.rs): every service, `Send + Sync`. The
//! core is synchronous, so it is never called on the UI thread: `shell.background(|ctx| work,
//! |ui, result| show)` runs `work` on a worker and `show` back on the UI thread. For a loop, spawn a
//! thread holding `ui.as_weak()`, push with `weak.upgrade_in_event_loop`, and end it on
//! `ctx.stopping` or when the page leaves the screen. Live values go in fixed-size boxes and motion
//! runs on `Motion.frame` (the stage 1 rules, ui/components/theme.slint). Settings change only
//! through `ctx.settings.update(...)`, never `ctx.settings.service`, so the theme, the tray, Discord
//! and the shell hear it (`ctx.settings.on_changed` to hear it too).
//! Shared shell state: `shell.status` (StatusViewModel: `refresh`, `detected_game`), `shell.updater`
//! (UpdateViewModel, bound to `UpdateState`), `shell.navigate(key)`, `shell.take_debug_tab()` (DEBUG:
//! "Checks" or "Log" when DIAGNOSTICS or LOGS was asked for), `shell.kill_game` and `ctx.relaunch`
//! (PLAY puts its own in), `ctx.raw_mouse` (COMP: start/stop/counts/polling_rate_hz, UI thread).
//! The BOOST page turns Boost on at start when `boost_at_start` is set (BoostViewModel did).
//!
//! TOASTS AND DIALOGS. `toasts::show(title, text, ToastKind, Some(("label", Box::new(|| ...))))`
//! from any thread. `dialogs::ask / confirm / notice` (GlassDialog) on the UI thread with a callback
//! for the answer, `dialogs::ask_blocking` from a worker. A dialog of its own is a view in
//! ui/dialogs (placeholders are there for the known ones) opened with `dialogs::show_with(key,
//! setup, answered)`; see src/dialogs.rs.
//!
//! | key         | global           | page             | files       |
//! |-------------|------------------|------------------|-------------|
//! | HOME        | HomeState        | HomePage         | home        |
//! | PLAY        | PlayState        | PlayPage         | play        |
//! | PERFORMANCE | PerformanceState | PerformancePage  | performance |
//! | SESSIONS    | SessionsState    | SessionsPage     | sessions    |
//! | COMP        | CompState        | CompPage         | comp        |
//! | BOOST       | BoostState       | BoostPage        | boost       |
//! | DISPLAY     | DisplayState     | DisplayPage      | display     |
//! | SETTINGS    | SettingsState    | SettingsPage     | settings    |
//! | DEBUG       | DebugState       | DebugPage        | debug       |
//! | NEWS        | NewsState        | NewsPage         | news        |
//! | UPDATES     | UpdatesState     | UpdatesPage      | updates     |
//! | LEGAL       | LegalState       | LegalPage        | legal       |
//! | DEVELOPER   | DeveloperState   | DeveloperPage    | developer   |
//!
//! DEBUG's Log tab is `LogStream { }` from ui/shell/log-stream.slint: the console's list, filter and
//! detail, kept up by src/console.rs while DEBUG is on screen.
use std::rc::Rc;

use crate::MainWindow;
use crate::shell::Shell;

pub mod boost;
pub mod comp;
pub mod debug;
pub mod developer;
pub mod display;
pub mod home;
pub mod legal;
pub mod news;
pub mod performance;
pub mod play;
pub mod sessions;
pub mod settings;
pub mod updates;

/// Every page's `install`, in the rail's order.
pub fn install_all(ui: &MainWindow, shell: &Rc<Shell>) {
    home::install(ui, shell);
    play::install(ui, shell);
    performance::install(ui, shell);
    sessions::install(ui, shell);
    comp::install(ui, shell);
    boost::install(ui, shell);
    display::install(ui, shell);
    settings::install(ui, shell);
    debug::install(ui, shell);
    news::install(ui, shell);
    updates::install(ui, shell);
    legal::install(ui, shell);
    developer::install(ui, shell);
}
