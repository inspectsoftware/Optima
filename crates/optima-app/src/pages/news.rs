//! Placeholder for Views/NewsView.xaml + its view model: the page's agent replaces this file
//! (contract at the top of src/pages/mod.rs).
use std::rc::Rc;

use slint::ComponentHandle;

use crate::shell::Shell;
use crate::{NewsState, MainWindow};

pub fn install(ui: &MainWindow, shell: &Rc<Shell>) {
    let weak = ui.as_weak();
    shell.on_page_shown("NEWS", move |on_screen| {
        if let Some(ui) = weak.upgrade() {
            ui.global::<NewsState>().set_on_screen(on_screen);
        }
    });
}