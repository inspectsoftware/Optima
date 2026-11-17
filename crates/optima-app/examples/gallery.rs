//! The component gallery: every component of ui/components in one window (ui/gallery.slint).
//!
//!   cargo run -p optima-app --example gallery -- [--light] [--tab 0|1|2] [--dial-on] [--open-combo] [--shot out.bmp [--shot-ms 3200]]
//!
//! `--shot` renders the window once it has settled, writes it to a BMP and quits.
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use optima_app::components::ambient::{Ambient, AmbientState};
use optima_app::{ambient_model, apply_theme, install_components};
use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel};

include!(concat!(env!("OUT_DIR"), "/gallery.rs"));

/// xorshift: fake data only.
fn next(seed: &mut u64) -> f32 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    (*seed % 10_000) as f32 / 10_000.0
}

fn main() {
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("skia-software".into())
        .select()
        .expect("the winit backend with Skia's software renderer");

    let args: Vec<String> = std::env::args().collect();
    let value = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let shot = value("--shot");

    let ui = Gallery::new().expect("create the gallery");
    install_components!(ui);
    apply_theme!(ui, !args.iter().any(|a| a == "--light"), Some("#E8B45A"));
    ui.set_tab(value("--tab").and_then(|t| t.parse().ok()).unwrap_or(0));

    // The backdrop: pours run on a 30 Hz timer and stop when they land.
    let started = Instant::now();
    let ambient = Rc::new(RefCell::new(Ambient::new()));
    let pour_timer = Rc::new(Timer::default());
    let draw_pools = {
        let (weak, ambient) = (ui.as_weak(), ambient.clone());
        Rc::new(move || {
            let Some(ui) = weak.upgrade() else { return false };
            let now = started.elapsed().as_secs_f64();
            let theme = ui.global::<Theme>();
            ui.set_ambient_pools(ambient_model!(ambient.borrow().at(now), theme.get_accent(), theme.get_info()));
            ambient.borrow().moving(now)
        })
    };
    {
        let (weak, ambient, timer, draw) = (ui.as_weak(), ambient.clone(), pour_timer.clone(), draw_pools.clone());
        ui.on_pour(move |page, state| {
            let Some(ui) = weak.upgrade() else { return };
            let now = started.elapsed().as_secs_f64();
            let seconds = ui.global::<Motion>().get_ambient() as f64 / 1000.0;
            let mut a = ambient.borrow_mut();
            match state {
                0 => a.set_state(AmbientState::Rest, now, seconds),
                1 => a.set_state(AmbientState::Session, now, seconds),
                2 => a.set_state(AmbientState::Attention, now, seconds),
                _ => a.pour(&page, now, seconds),
            }
            drop(a);
            let draw = draw.clone();
            let stop = Rc::downgrade(&timer);
            timer.start(TimerMode::Repeated, Duration::from_millis(33), move || {
                if !draw()
                    && let Some(t) = stop.upgrade()
                {
                    t.stop();
                }
            });
        });
    }
    ambient.borrow_mut().pour("HomeViewModel", 0.0, 0.0);
    draw_pools();

    {
        let (weak, draw) = (ui.as_weak(), draw_pools.clone());
        ui.on_theme_changed(move |dark, accent| {
            if let Some(ui) = weak.upgrade() {
                apply_theme!(ui, dark, Some(accent.as_str()));
                draw();
            }
        });
    }

    // Sparkline data: one sample a second.
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut series: Vec<f32> = Vec::with_capacity(60);
    let mut fps = 238.0f32;
    for _ in 0..60 {
        fps = (fps + 8.0 * (next(&mut seed) - 0.5) + 0.08 * (238.0 - fps)).clamp(200.0, 260.0);
        series.push(fps);
    }
    ui.set_spark_values(ModelRc::new(VecModel::from(series.clone())));
    let data_timer = Timer::default();
    {
        let weak = ui.as_weak();
        data_timer.start(TimerMode::Repeated, Duration::from_secs(1), move || {
            let last = *series.last().unwrap_or(&238.0);
            series.remove(0);
            series.push((last + 8.0 * (next(&mut seed) - 0.5) + 0.08 * (238.0 - last)).clamp(200.0, 260.0));
            if let Some(ui) = weak.upgrade() {
                ui.set_spark_values(ModelRc::new(VecModel::from(series.clone())));
            }
        });
    }

    // Motion only while focused (C# Motion.Enabled), and the pointer for the glass highlight.
    {
        let weak = ui.as_weak();
        let still = shot.is_some();
        ui.window().on_winit_window_event(move |window, event| {
            let Some(ui) = weak.upgrade() else { return EventResult::Propagate };
            match event {
                WindowEvent::Focused(focused) if !still => ui.global::<Motion>().set_enabled(*focused),
                WindowEvent::CursorMoved { position, .. } => {
                    let scale = window.scale_factor();
                    let p = ui.global::<Pointer>();
                    p.set_x(position.x as f32 / scale);
                    p.set_y(position.y as f32 / scale);
                    p.set_inside(true);
                }
                WindowEvent::CursorLeft { .. } => ui.global::<Pointer>().set_inside(false),
                _ => {}
            }
            EventResult::Propagate
        });
    }

    // A click on the dial as soon as it shows, as the user would: it plays the ignition.
    ui.set_dial_auto(args.iter().any(|a| a == "--dial-on"));
    ui.set_combo_auto(args.iter().any(|a| a == "--open-combo"));

    let shot_timer = Timer::default();
    if let Some(path) = shot {
        let weak = ui.as_weak();
        shot_timer.start(TimerMode::SingleShot, Duration::from_millis(value("--shot-ms").and_then(|v| v.parse().ok()).unwrap_or(3200)), move || {
            if let Some(ui) = weak.upgrade() {
                match ui.window().take_snapshot() {
                    Ok(img) => {
                        if let Err(e) = write_bmp(&path, img.width(), img.height(), img.as_bytes()) {
                            eprintln!("gallery: cannot write {path}: {e}");
                        }
                    }
                    Err(e) => eprintln!("gallery: snapshot failed: {e}"),
                }
            }
            let _ = slint::quit_event_loop();
        });
    }

    ui.show().expect("show the gallery");
    slint::run_event_loop().expect("run the event loop");
}

/// RGBA rows to a 32-bit bottom-up BMP (dev tool: screenshots without an image crate).
fn write_bmp(path: &str, width: u32, height: u32, rgba: &[u8]) -> std::io::Result<()> {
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
