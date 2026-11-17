//! UpdateViewModel.cs: the update notice on HOME and on the UPDATES page, one state shown twice. A
//! start asks whether a newer Optima is out (when Settings allows it), and asks again every six
//! hours while Optima runs. A newer one is downloaded, verified and installed by itself, never while
//! the game runs; Windows still asks once for administrator approval. Nothing downloaded is run
//! unless it carries Optima's signature (optima_core::updates).
use std::sync::{Arc, Mutex};
use std::time::Duration;

use optima_core::error::Cancel;
use optima_core::updates::{RELEASES_PAGE, UpdateCheckStatus, UpdateRelease, current_version};
use slint::{ComponentHandle, SharedString};

use crate::context::AppContext;
use crate::{MainWindow, UpdateState};

/// No pages, no questions, no restart of Windows, and start Optima again when done (installer.iss
/// reads /relaunch).
pub const SETUP_ARGUMENTS: &str = "/SILENT /SUPPRESSMSGBOXES /NORESTART /relaunch=1";
const RECHECK: Duration = Duration::from_secs(6 * 3600);

#[derive(Default, Clone)]
struct View {
    banner_visible: bool,
    banner_text: String,
    problem: String,
    status: String,
    busy: bool,
    available: bool,
}

#[derive(Default)]
struct State {
    view: View,
    release: Option<UpdateRelease>,
    dismissed: bool,
    /// The player said No to the setup's prompt: not asked again by itself this run.
    declined: bool,
}

pub struct Updater {
    ctx: Arc<AppContext>,
    ui: slint::Weak<MainWindow>,
    state: Mutex<State>,
}

impl Updater {
    pub fn new(ctx: Arc<AppContext>, ui: slint::Weak<MainWindow>) -> Arc<Self> {
        let updater = Arc::new(Self { ctx, ui, state: Mutex::default() });
        if let Some(ui) = updater.ui.upgrade() {
            let state = ui.global::<UpdateState>();
            let me = Arc::downgrade(&updater);
            state.on_check_now(move || {
                if let Some(me) = me.upgrade() {
                    std::thread::spawn(move || me.check_now());
                }
            });
            let me = Arc::downgrade(&updater);
            state.on_install(move || {
                if let Some(me) = me.upgrade() {
                    std::thread::spawn(move || me.install());
                }
            });
            let me = Arc::downgrade(&updater);
            state.on_dismiss(move || {
                if let Some(me) = me.upgrade() {
                    me.edit(|s| {
                        s.dismissed = true;
                        s.view.banner_visible = false;
                    });
                }
            });
            let me = Arc::downgrade(&updater);
            state.on_open_releases(move || {
                if let Some(me) = me.upgrade()
                    && optima_win::launchers::shell_execute(RELEASES_PAGE, None).is_err()
                {
                    me.edit(|s| s.view.problem = format!("The releases page could not be opened: {RELEASES_PAGE}"));
                }
            });
        }
        updater
    }

    fn edit(&self, change: impl FnOnce(&mut State)) {
        let view = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            change(&mut s);
            s.view.clone()
        };
        let _ = self.ui.upgrade_in_event_loop(move |ui| {
            let g = ui.global::<UpdateState>();
            g.set_banner_visible(view.banner_visible);
            g.set_banner_text(SharedString::from(view.banner_text));
            g.set_problem(SharedString::from(view.problem));
            g.set_status(SharedString::from(view.status));
            g.set_busy(view.busy);
            g.set_available(view.available);
        });
    }

    /// The check a start makes by itself, then the same every six hours. On a thread of its own.
    pub fn start(self: &Arc<Self>) {
        let (me, stop) = (Arc::downgrade(self), self.ctx.stopping.clone());
        std::thread::Builder::new()
            .name("updates".into())
            .spawn(move || {
                loop {
                    let Some(me) = me.upgrade() else { return };
                    let busy = me.state.lock().unwrap_or_else(|e| e.into_inner()).view.busy;
                    if me.ctx.settings.get().check_for_updates_at_start && !busy {
                        me.check(&stop);
                        me.install_by_itself();
                    }
                    drop(me);
                    if !stop.sleep(RECHECK) {
                        return;
                    }
                }
            })
            .ok();
    }

    /// Asked for by hand: a notice that was put off comes back.
    pub fn check_now(&self) {
        if self.state.lock().unwrap_or_else(|e| e.into_inner()).view.busy {
            return;
        }
        self.edit(|s| {
            s.dismissed = false;
            s.view.status = "asking GitHub...".into();
        });
        self.check(&self.ctx.stopping);
    }

    fn check(&self, cancel: &Cancel) {
        let result = self.ctx.updates.check(cancel);
        self.edit(|s| {
            s.view.status = result.detail.clone();
            if result.status != UpdateCheckStatus::Available {
                return;
            }
            let Some(release) = result.release.clone() else { return };
            s.view.available = true;
            s.view.problem.clear();
            s.view.banner_text = format!("Optima {} is available. You have {}.", release.version_text(), current_version().three());
            s.view.banner_visible = !s.dismissed;
            s.release = Some(release);
        });
    }

    /// Not while the game runs (the update closes Optima, which ends the session), nor after a No.
    fn install_by_itself(&self) {
        let (available, declined, version) = {
            let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (s.view.available, s.declined, s.release.as_ref().map(|r| r.version_text()))
        };
        if !available || declined || self.ctx.game_running() {
            return;
        }
        tracing::info!(version = version.as_deref().unwrap_or_default(), "Installing Optima {} by itself", version.as_deref().unwrap_or_default());
        self.install();
    }

    pub fn install(&self) {
        let (release, available) = {
            let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.view.busy {
                return;
            }
            (s.release.clone(), s.view.banner_text.clone())
        };
        let Some(release) = release else { return };
        if self.ctx.game_running() {
            self.edit(|s| s.view.problem = "Close Critical Ops first. Optima restarts to update, and that would end your session.".into());
            return;
        }
        let version = release.version_text();
        self.edit(|s| {
            s.view.busy = true;
            s.view.problem.clear();
            s.view.banner_text = format!("Downloading Optima {version}...");
        });
        let progress = |done: f64| self.edit(|s| s.view.banner_text = format!("Downloading Optima {version}... {:.0}%", done * 100.0));
        let download = self.ctx.updates.download(&release, Some(&progress), &self.ctx.stopping);
        let Some(setup) = download.setup_path else {
            self.edit(|s| {
                s.view.busy = false;
                s.view.problem = download.detail.clone();
                s.view.banner_text = available.clone();
            });
            return;
        };

        self.edit(|s| s.view.banner_text = "Waiting for Windows: the setup asks for administrator approval once.".into());
        match crate::win::run_elevated_setup(&setup, SETUP_ARGUMENTS) {
            Ok(()) => {
                tracing::info!(version = %version, "Update {version} started; closing for it");
                self.edit(|s| s.view.banner_text = format!("Installing Optima {version}. Optima closes now and opens again when it is done."));
                // An update ends with the setup replacing this process: out without the exit questions.
                let _ = slint::invoke_from_event_loop(|| crate::shutdown::shutdown_now(0));
            }
            Err(crate::win::SetupStart::Declined) => self.edit(|s| {
                s.declined = true;
                s.view.busy = false;
                s.view.problem = "Windows asked for administrator approval and the answer was No. Optima was not updated.".into();
                s.view.banner_text = available.clone();
            }),
            Err(crate::win::SetupStart::Failed(message)) => {
                tracing::warn!(error = %message, "The update setup could not be started");
                self.edit(|s| {
                    s.view.busy = false;
                    s.view.problem = format!("The setup could not be started: {message}");
                    s.view.banner_text = available.clone();
                });
            }
        }
    }
}
