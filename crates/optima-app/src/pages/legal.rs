//! LEGAL (Views/LegalView.xaml, ViewModels/LegalViewModel.cs): static disclosures plus the
//! shipped LICENSE and THIRD-PARTY-NOTICES.md files read beside the executable.
use std::cell::RefCell;
use std::fs;
#[cfg(debug_assertions)]
use std::path::PathBuf;
use std::rc::Rc;

use slint::ComponentHandle;

use crate::context::app_directory;
use crate::shell::Shell;
use crate::{LegalState, MainWindow};

fn read_shipped(name: &str) -> String {
    let beside = app_directory().join(name);
    let path = if beside.is_file() {
        Some(beside)
    } else {
        #[cfg(debug_assertions)]
        {
            let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").join(name);
            repo.is_file().then_some(repo)
        }
        #[cfg(not(debug_assertions))]
        {
            None
        }
    };
    let Some(path) = path else {
        return format!("{name} was not found next to the executable.");
    };
    match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) => format!("{name} could not be read: {e}"),
    }
}

pub fn install(ui: &MainWindow, shell: &Rc<Shell>) {
    let loaded = Rc::new(RefCell::new(false));
    let weak = ui.as_weak();
    let shell_ref = shell.clone();

    shell.on_page_shown("LEGAL", move |on_screen| {
        if let Some(ui) = weak.upgrade() {
            ui.global::<LegalState>().set_on_screen(on_screen);
        }
        if on_screen && !*loaded.borrow() {
            *loaded.borrow_mut() = true;
            shell_ref.background(
                |_ctx| (read_shipped("LICENSE"), read_shipped("THIRD-PARTY-NOTICES.md")),
                |ui, (license, notices)| {
                    let g = ui.global::<LegalState>();
                    g.set_license_text(license.into());
                    g.set_third_party_text(notices.into());
                },
            );
        }
    });
}
