//! AppShutdown.cs: the one way out of the app. `request_exit` asks about the virtual display driver
//! first (when it is installed and the player has not said "do not ask again"); `shutdown_now`
//! leaves at once (an update, a fatal error). Either ends the event loop; main then stops the
//! session and the services, bounded, and releases the single-instance mutex.
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use optima_core::abstractions::DriverState;
use optima_core::models::AppSettings;
use slint::ComponentHandle;

use crate::context::AppContext;
use crate::dialogs::{self, Tone};
use crate::{DriverExitDialog, MainWindow};

static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);
static ASKING: AtomicBool = AtomicBool::new(false);
static EXIT_CODE: AtomicI32 = AtomicI32::new(0);

pub fn is_shutting_down() -> bool {
    SHUTTING_DOWN.load(Ordering::SeqCst)
}

pub fn exit_code() -> i32 {
    EXIT_CODE.load(Ordering::SeqCst)
}

/// Out now, without questions. Any thread.
pub fn shutdown_now(code: i32) {
    SHUTTING_DOWN.store(true, Ordering::SeqCst);
    EXIT_CODE.store(code, Ordering::SeqCst);
    let _ = slint::quit_event_loop();
}

/// EXIT from the tray, or closing the window without "keep in tray". UI thread.
pub fn request_exit(ctx: &Arc<AppContext>, ui: &MainWindow) {
    if is_shutting_down() || ASKING.swap(true, Ordering::SeqCst) {
        return;
    }
    // Answered once with "do not ask again": the driver stays, and closing is just closing.
    if ctx.settings.service.current().is_some_and(|s| !s.ask_about_driver_on_exit) {
        ASKING.store(false, Ordering::SeqCst);
        return shutdown_now(0);
    }
    let (ctx, weak) = (ctx.clone(), ui.as_weak());
    std::thread::spawn(move || {
        // Bounded: the query has no timeout of its own, and nothing can close the app while this
        // waits. A device list that does not come is an exit without the question.
        let (tx, rx) = mpsc::channel();
        let driver = ctx.driver.clone();
        std::thread::spawn(move || {
            let _ = tx.send(driver.state());
        });
        let installed = match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(state)) => state == DriverState::Installed,
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "Could not check the virtual display driver before exit");
                false
            }
            Err(_) => {
                tracing::warn!("Could not check the virtual display driver before exit");
                false
            }
        };
        if !installed {
            ASKING.store(false, Ordering::SeqCst);
            return shutdown_now(0);
        }
        let _ = weak.upgrade_in_event_loop(move |ui| ask_about_driver(ctx, &ui));
    });
}

fn ask_about_driver(ctx: Arc<AppContext>, ui: &MainWindow) {
    ui.global::<DriverExitDialog>().set_do_not_ask_again(false);
    let weak = ui.as_weak();
    dialogs::show("driver-exit", move |answer| {
        ASKING.store(false, Ordering::SeqCst);
        let Some(ui) = weak.upgrade() else { return shutdown_now(0) };
        // DriverExitChoice: 0 Cancel, 1 Keep, 2 Uninstall; closing it is Cancel.
        let choice = if (1..=2).contains(&answer) { answer } else { 0 };
        let do_not_ask = choice != 0 && ui.global::<DriverExitDialog>().get_do_not_ask_again();
        let name = ["Cancel", "Keep", "Uninstall"][choice as usize];
        tracing::info!(choice = name, "Exit with the driver still installed: user chose {name}");
        if do_not_ask && let Err(e) = ctx.settings.update(|s| AppSettings { ask_about_driver_on_exit: false, ..s }) {
            // Then it asks once more next time; not a reason to stay open.
            tracing::warn!(error = %e, "The answer to the exit question could not be saved");
        }
        match choice {
            1 => shutdown_now(0),
            2 => uninstall_then_exit(ctx),
            _ => {}
        }
    });
}

fn uninstall_then_exit(ctx: Arc<AppContext>) {
    std::thread::spawn(move || {
        let result = ctx.driver.uninstall(&optima_core::Cancel::new());
        match result {
            Ok(r) if r.success => {
                tracing::info!("Virtual display driver removed on exit");
                shutdown_now(0);
            }
            other => {
                let error = match other {
                    Ok(r) => r.error,
                    Err(e) => Some(optima_core::error::UserFriendlyError::new("", &e.to_string(), "", &[])),
                };
                tracing::warn!(title = error.as_ref().map_or("", |e| e.title.as_str()), "Driver uninstall on exit failed: {}", error.as_ref().map_or("", |e| e.title.as_str()));
                let detail = match &error {
                    Some(e) => format!("{}\n{}", e.title, e.suggested_fixes.first().cloned().unwrap_or_default()).trim_end().to_string(),
                    None => "The elevated helper did not report a reason.".into(),
                };
                let body = format!("{detail} Try again from the Display page, or close Optima and choose \"Keep driver\".");
                let _ = slint::invoke_from_event_loop(move || {
                    dialogs::notice("The driver could not be removed, so Optima stays open", &body, Tone::Warning);
                });
            }
        }
    });
}
