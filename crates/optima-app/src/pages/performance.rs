//! Placeholder for Views/PerformanceView.xaml + its view model: the page's agent replaces this file
//! (contract at the top of src/pages/mod.rs).
use std::rc::Rc;

use slint::ComponentHandle;

use crate::shell::Shell;
use crate::{PerformanceState, MainWindow};

pub fn install(ui: &MainWindow, shell: &Rc<Shell>) {
    let weak = ui.as_weak();
    shell.on_page_shown("PERFORMANCE", move |on_screen| {
        if let Some(ui) = weak.upgrade() {
            ui.global::<PerformanceState>().set_on_screen(on_screen);
        }
    });
}