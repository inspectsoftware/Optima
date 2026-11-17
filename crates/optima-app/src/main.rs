//! Optima.exe (port of Optima.App).
#![windows_subsystem = "windows"]

slint::include_modules!();

fn main() {
    // Skia's software renderer: the stage 1 gate's choice (lowest memory, the full look).
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("skia-software".into())
        .select()
        .expect("the winit backend with Skia's software renderer");
    let ui = MainWindow::new().expect("create the main window");
    ui.run().expect("run the event loop");
}
