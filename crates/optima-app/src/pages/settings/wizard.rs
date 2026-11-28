//! SetupWizardViewModel.cs: first-run setup overlay (ui/dialogs/setup-wizard.slint).
use std::cell::RefCell;
use std::rc::Rc;

use optima_core::models::{DiagnosticResult, DiagnosticStatus};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::pages::settings::model;
use crate::services::{self, FirstRunFix, ReadinessReport};
use crate::shell::Shell;
use crate::{Dialogs, MainWindow, SetupWizardDialog, WizardCheck};

#[derive(Default)]
struct WizardState {
    shell: Option<Rc<Shell>>,
    report: Option<ReadinessReport>,
    shown_ign: String,
    fixing: bool,
    fix_log: Vec<SharedString>,
}

thread_local! {
    static WIZARD: RefCell<WizardState> = RefCell::default();
}

pub fn install(ui: &MainWindow, shell: &Rc<Shell>) {
    WIZARD.with(|w| w.borrow_mut().shell = Some(shell.clone()));
    let g = ui.global::<SetupWizardDialog>();
    g.on_opened(opened);
    g.on_fix_everything(fix_everything);
    g.on_restart_now(restart_now);
    g.on_finish(finish);
}

fn apply_report(ui: &MainWindow, report: ReadinessReport) {
    let g = ui.global::<SetupWizardDialog>();
    let show_fix = report.anything_automatable();
    g.set_firmware_guide(report.firmware_virtualization_off);
    g.set_show_fix_all(show_fix);
    g.set_fix_summary(if show_fix { model::fix_summary(report.hypervisor_features_missing, report.gpg_missing).into() } else { SharedString::new() });
    WIZARD.with(|w| w.borrow_mut().report = Some(report));
}

fn opened() {
    let Some(shell) = WIZARD.with(|w| w.borrow().shell.clone()) else { return };
    let Some(ui) = shell.ui.upgrade() else { return };

    WIZARD.with(|w| {
        let mut w = w.borrow_mut();
        w.report = None;
        w.fixing = false;
        w.fix_log.clear();
    });

    let g = ui.global::<SetupWizardDialog>();
    g.set_detecting(true);
    g.set_headline(model::WIZARD_HEADLINE_START.into());
    g.set_show_fix_all(false);
    g.set_fix_summary(SharedString::new());
    g.set_fixing(false);
    g.set_fix_log(ModelRc::new(VecModel::default()));
    g.set_restart_needed(false);
    g.set_restart_status(SharedString::new());
    g.set_firmware_guide(false);
    g.set_checks(ModelRc::new(VecModel::default()));

    shell.status.refresh();

    shell.background(
        |ctx| {
            let mut results = Vec::new();
            for check in ctx.issues.checks() {
                let res = match check.run(&ctx.stopping) {
                    Ok(r) => r,
                    Err(e) => {
                        tracing::error!(check = check.name(), error = %e, "Diagnostic check crashed in setup wizard");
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
                ctx.issues.report(&res);
                results.push(res);
            }
            let current = ctx.settings.get();
            let analysis = ctx.first_run_fix.analyze();
            (results, current, analysis)
        },
        |ui, (results, current, analysis)| {
            let g = ui.global::<SetupWizardDialog>();
            let rows: Vec<WizardCheck> = results
                .iter()
                .map(|r| {
                    let (tag, kind) = model::check_tag(r.status);
                    WizardCheck { tag: tag.into(), name: r.check_name.clone().into(), kind }
                })
                .collect();
            g.set_checks(ModelRc::new(VecModel::from(rows)));

            let trimmed_ign = current.player_ign.trim().to_string();
            WIZARD.with(|w| w.borrow_mut().shown_ign = trimmed_ign);
            g.set_player_ign(current.player_ign.into());
            g.set_discord_app_id(current.discord_application_id.into());
            g.set_start_with_windows(if current.first_run_completed { current.start_with_windows } else { true });

            match analysis {
                Ok(report) => {
                    apply_report(ui, report);
                    g.set_headline(model::wizard_headline(report.all_good()).into());
                }
                Err(e) => {
                    tracing::warn!(error = %e, "First-run detection failed");
                    g.set_headline(model::WIZARD_HEADLINE_FAILED.into());
                }
            }
            g.set_detecting(false);
        },
    );
}

fn fix_everything() {
    let args = WIZARD.with(|w| {
        let mut w = w.borrow_mut();
        if w.fixing {
            return None;
        }
        let report = w.report?;
        let shell = w.shell.clone()?;
        w.fixing = true;
        Some((shell, report))
    });
    let Some((shell, report)) = args else { return };
    if let Some(ui) = shell.ui.upgrade() {
        ui.global::<SetupWizardDialog>().set_fixing(true);
    }

    shell.background(
        move |ctx| {
            let outcome = ctx.first_run_fix.run_fixes(report, &ctx.stopping);
            let after = ctx.first_run_fix.analyze();
            (outcome, after)
        },
        |ui, (outcome, after)| {
            let g = ui.global::<SetupWizardDialog>();
            match outcome {
                Ok(run) => {
                    let lines = WIZARD.with(|w| {
                        let mut w = w.borrow_mut();
                        w.fix_log.extend(run.log.into_iter().map(SharedString::from));
                        w.fix_log.clone()
                    });
                    g.set_fix_log(ModelRc::new(VecModel::from(lines)));
                    if run.restart_required {
                        g.set_restart_needed(true);
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "Setup wizard fix run failed");
                    let lines = WIZARD.with(|w| {
                        let mut w = w.borrow_mut();
                        w.fix_log.push(SharedString::from(format!("Fixes failed: {e}")));
                        w.fix_log.clone()
                    });
                    g.set_fix_log(ModelRc::new(VecModel::from(lines)));
                }
            }
            if let Ok(report) = after {
                apply_report(ui, report);
            }
            WIZARD.with(|w| w.borrow_mut().fixing = false);
            g.set_fixing(false);
        },
    );
}

fn restart_now() {
    let Some(shell) = WIZARD.with(|w| w.borrow().shell.clone()) else { return };
    let Some(ui) = shell.ui.upgrade() else { return };
    let error = FirstRunFix::schedule_restart();
    ui.global::<SetupWizardDialog>().set_restart_status(model::restart_text(error.as_deref()).into());
}

fn finish() {
    let Some((shell, shown_ign)) = WIZARD.with(|w| {
        let w = w.borrow();
        Some((w.shell.clone()?, w.shown_ign.clone()))
    }) else {
        return;
    };
    let Some(ui) = shell.ui.upgrade() else { return };
    let g = ui.global::<SetupWizardDialog>();
    let start_with_windows = g.get_start_with_windows();
    let typed_ign = g.get_player_ign().to_string();
    let app_id = g.get_discord_app_id().to_string();

    shell.background(
        move |ctx| {
            let typed = typed_ign.trim();
            if typed != shown_ign {
                ctx.players.note_switching();
            }
            if let Err(e) = ctx.settings.update(|s| model::wizard_choices(s, start_with_windows, typed, &shown_ign, &app_id)) {
                tracing::warn!(error = %e, "Saving setup wizard choices failed");
            }
            services::apply_autostart(start_with_windows);
            FirstRunFix::clear_resume();
        },
        |ui, ()| ui.global::<Dialogs>().invoke_answer(0),
    );
}
