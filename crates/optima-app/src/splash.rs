//! SplashHost.cs + SplashWindow + SplashSurface: the launch card, on the UI thread while the
//! services are built on a worker. Every moment is optima_core::theming::splash at the time of
//! the frame, on a 60 Hz clock that runs only while the card is up.
//!
//! The handover: once the intro has played, the card clears its stage in place (the mark and the
//! name leave as they did while the card grew in 0.8.8), the main window is shown, and the card
//! fades off. Slint cannot animate a window's bounds smoothly, so the card does not grow to the
//! window's place (the plan's "Visible changes").
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use optima_core::theming::splash::{self, GROW_MS, INTRO_MS, REVEAL_MS};
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};

use crate::SplashWindow;
use slint::winit_030::WinitWindowAccessor;

const FRAME: Duration = Duration::from_millis(16);
/// However the splash fares, the window is on screen by then.
const PATIENCE: Duration = Duration::from_secs(4);
/// Time for the main window's first frame to reach the screen under the card.
const FIRST_FRAME: Duration = Duration::from_millis(120);

type Then = Box<dyn FnOnce()>;

struct State {
    window: SplashWindow,
    animate: bool,
    started: Instant,
    grow_at: Option<f64>,
    reveal_at: Option<f64>,
    target: f32,
    shown: f32,
    covered: Option<Then>,
    timer: Rc<Timer>,
}

#[derive(Clone)]
pub struct Splash(Rc<RefCell<Option<State>>>);

fn floats(values: impl IntoIterator<Item = f64>) -> ModelRc<f32> {
    ModelRc::new(VecModel::from(values.into_iter().map(|v| v as f32).collect::<Vec<_>>()))
}

impl Splash {
    /// Puts the card up, centred on the monitor under the pointer. None when it cannot be made;
    /// the start goes on without it.
    pub fn show(animate: bool, version: &str) -> Option<Self> {
        let window = SplashWindow::new().ok()?;
        window.set_version(SharedString::from(version));
        let (x, y, _, _) = crate::win::centred_on_pointer_monitor(460.0, 340.0);
        window.window().set_position(slint::PhysicalPosition::new(x, y));
        window.show().ok()?;
        let weak = window.as_weak();
        let _ = slint::spawn_local(async move {
            let Some(w) = weak.upgrade() else { return };
            if w.window().winit_window().await.is_ok()
                && let Some(hwnd) = crate::win::hwnd_of(w.window())
            {
                crate::win::make_tool_window(hwnd);
            }
        });
        let timer = Rc::new(Timer::default());
        let splash = Splash(Rc::new(RefCell::new(Some(State {
            window,
            animate,
            started: Instant::now(),
            grow_at: None,
            reveal_at: None,
            target: 0.0,
            shown: 0.0,
            covered: None,
            timer: timer.clone(),
        }))));
        let me = splash.clone();
        timer.start(TimerMode::Repeated, FRAME, move || me.tick());
        splash.tick();
        Some(splash)
    }

    /// Names the startup stage under the mark; `fraction` fills the line beneath it.
    pub fn set_status(&self, text: &str, fraction: f32) {
        if let Some(s) = self.0.borrow_mut().as_mut() {
            s.window.set_status(SharedString::from(text));
            s.target = fraction.clamp(0.0, 1.0);
        }
    }

    pub fn set_accent(&self, accent: slint::Color) {
        if let Some(s) = self.0.borrow().as_ref() {
            s.window.set_accent(accent);
        }
    }

    fn now(s: &State) -> f64 {
        // A still splash stands at the end of its intro, and its beats are over as they begin.
        if s.animate { s.started.elapsed().as_secs_f64() * 1000.0 } else { INTRO_MS }
    }

    fn tick(&self) {
        let covered = {
            let mut guard = self.0.borrow_mut();
            let Some(s) = guard.as_mut() else { return };
            let now = Self::now(s);
            let frame = splash::at(now, s.grow_at.map(|g| now - g), s.reveal_at.map(|r| now - r));
            s.shown += (s.target - s.shown) * if s.animate { 0.12 } else { 1.0 };
            let w = &s.window;
            w.set_fraction(s.shown);
            w.set_square_scale(frame.square_scale as f32);
            w.set_square_rotation(frame.square_rotation as f32);
            w.set_square_opacity(frame.square_opacity as f32);
            w.set_blade_offset(floats(frame.blades.iter().map(|b| b.offset)));
            w.set_blade_opacity(floats(frame.blades.iter().map(|b| b.opacity)));
            w.set_blade_flash(floats(frame.blades.iter().map(|b| b.flash)));
            w.set_mark_rotation(frame.mark_rotation as f32);
            w.set_mark_scale(frame.mark_scale as f32);
            w.set_letter_opacity(floats(frame.letter_opacity));
            w.set_letter_rise(floats(frame.letter_rise));
            w.set_text_opacity(frame.text_opacity as f32);
            w.set_fade(frame.fade as f32);
            if frame.fade <= 0.0 {
                // Gone: the window goes with the state, on the next turn (this is its timer's callback).
                if let Some(state) = guard.take() {
                    let _ = state.window.hide();
                    state.timer.stop();
                    Timer::single_shot(Duration::ZERO, move || drop(state));
                }
                return;
            }
            if frame.grow >= 1.0 { s.covered.take() } else { None }
        };
        if let Some(covered) = covered {
            covered();
        }
    }

    /// The handover: once the intro has played the card clears its stage, then `show_window`
    /// runs (it shows the main window), then the card fades off. `show_window` runs within
    /// PATIENCE whatever happens to the card.
    pub fn hand_over(&self, show_window: impl FnOnce() + 'static) {
        let show_window: Rc<RefCell<Option<Then>>> = Rc::new(RefCell::new(Some(Box::new(show_window))));
        let once = {
            let show_window = show_window.clone();
            move || {
                if let Some(f) = show_window.borrow_mut().take() {
                    f();
                }
            }
        };
        let fallback = once.clone();
        Timer::single_shot(PATIENCE, move || {
            if show_window.borrow().is_some() {
                tracing::warn!("The splash did not hand over in time; the window is shown without it");
            }
            fallback();
        });

        let wait = self.0.borrow().as_ref().map_or(0.0, |s| if s.animate { (INTRO_MS - Self::now(s)).max(0.0) } else { 0.0 });
        let me = self.clone();
        Timer::single_shot(Duration::from_millis(wait as u64), move || {
            let animate = {
                let mut guard = me.0.borrow_mut();
                let Some(s) = guard.as_mut() else { return once() };
                s.target = 1.0;
                let now = Self::now(s);
                s.grow_at = Some(if s.animate { now } else { now - GROW_MS });
                let me = me.clone();
                s.covered = Some(Box::new(move || {
                    once();
                    let me2 = me.clone();
                    Timer::single_shot(FIRST_FRAME, move || me2.reveal());
                }));
                s.animate
            };
            if !animate {
                me.tick();
            }
        });
    }

    fn reveal(&self) {
        let still = {
            let mut guard = self.0.borrow_mut();
            let Some(s) = guard.as_mut() else { return };
            let now = Self::now(s);
            s.reveal_at = Some(if s.animate { now } else { now - REVEAL_MS });
            !s.animate
        };
        if still {
            self.tick();
        }
    }

    /// Debug builds: the card as an image (main.rs, OPTIMA_SNAPSHOT_SPLASH_MS).
    #[cfg(debug_assertions)]
    pub fn snapshot(&self, path: &str) {
        if let Some(s) = self.0.borrow().as_ref()
            && let Ok(image) = s.window.window().take_snapshot()
        {
            let _ = crate::write_bmp(path, image.width(), image.height(), image.as_bytes());
        }
    }

    /// Takes the card down at once (a start that failed).
    pub fn close(&self) {
        if let Some(state) = self.0.borrow_mut().take() {
            state.timer.stop();
            let _ = state.window.hide();
        }
    }
}
