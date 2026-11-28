//! UPDATES (Views/UpdateLogView.xaml, ViewModels/UpdateLogViewModel.cs): build version &
//! timestamp, shared UpdateState box, and shipped CHANGELOG.md parsed into sections.
use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

use optima_core::configuration::changelog;
use optima_core::health::clock::{at_offset, wall};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::context::app_directory;
use crate::shell::Shell;
use crate::{MainWindow, UpdateLogEntry, UpdatesState};

fn shipped_file(name: &str) -> Option<PathBuf> {
    let beside_exe = app_directory().join(name);
    if beside_exe.is_file() {
        return Some(beside_exe);
    }
    #[cfg(debug_assertions)]
    {
        let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").join(name);
        if repo.is_file() {
            return Some(repo);
        }
    }
    None
}

fn build_info_text() -> String {
    let version = env!("CARGO_PKG_VERSION");
    let built = std::env::current_exe()
        .ok()
        .and_then(|p| fs::metadata(p).ok())
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| {
            let ticks = (d.as_nanos() / 100) as i64;
            let stamp = at_offset(ticks, crate::win::local_offset(ticks));
            let w = wall(&stamp);
            format!("{} {}", w.date, w.time.get(..5).unwrap_or(&w.time))
        })
        .unwrap_or_else(|| "unknown".into());
    format!("version {version} · built {built}")
}

pub fn install(ui: &MainWindow, shell: &Rc<Shell>) {
    let loaded = Rc::new(RefCell::new(false));
    let weak = ui.as_weak();
    let shell_ref = shell.clone();

    shell.on_page_shown("UPDATES", move |on_screen| {
        if let Some(ui) = weak.upgrade() {
            ui.global::<UpdatesState>().set_on_screen(on_screen);
        }
        if on_screen && !*loaded.borrow() {
            *loaded.borrow_mut() = true;
            if let Some(ui) = weak.upgrade() {
                ui.global::<UpdatesState>().set_build_info(build_info_text().into());
            }
            shell_ref.background(
                |_ctx| -> Result<Option<Vec<changelog::ChangelogEntry>>, String> {
                    let Some(path) = shipped_file("CHANGELOG.md") else {
                        return Ok(None);
                    };
                    let text = fs::read_to_string(&path).map_err(|e| e.to_string())?;
                    Ok(Some(changelog::parse(&text)))
                },
                |ui, res| {
                    let g = ui.global::<UpdatesState>();
                    match res {
                        Ok(None) => g.set_status("CHANGELOG.md was not found next to the executable".into()),
                        Ok(Some(entries)) => {
                            if entries.is_empty() {
                                g.set_status("the changelog is empty".into());
                            } else {
                                g.set_status(SharedString::new());
                            }
                            let rows: Vec<UpdateLogEntry> = entries
                                .into_iter()
                                .map(|e| UpdateLogEntry {
                                    title: e.title.into(),
                                    date: e.date.into(),
                                    changes: ModelRc::new(VecModel::from(
                                        e.changes.into_iter().map(SharedString::from).collect::<Vec<_>>(),
                                    )),
                                })
                                .collect();
                            g.set_entries(ModelRc::new(VecModel::from(rows)));
                        }
                        Err(e) => {
                            tracing::error!(error = %e, "Reading the changelog failed");
                            g.set_status("the changelog could not be read · see logs".into());
                        }
                    }
                },
            );
        }
    });
}
