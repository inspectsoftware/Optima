//! The launch splash as a pure function of time (SplashTimeline.cs). The mark is four blades
//! around a square: the square appears, the blades fly in clockwise and lock, the name is set.
//! When the app is ready the card grows to the main window's place and covers it, the mark and the
//! name leaving as it grows; the window is shown underneath, and once it has drawn the splash
//! fades off it.

use std::f64::consts::PI;

use super::motion::{clamp, ease_in_out, ease_out};

/// The intro always plays in full, however fast startup was.
pub const INTRO_MS: f64 = 1600.0;
pub const GROW_MS: f64 = 450.0;
pub const REVEAL_MS: f64 = 300.0;
pub const LETTERS: usize = 6;

const BLADE_FIRST_MS: f64 = 200.0;
const BLADE_STAGGER_MS: f64 = 130.0;
const BLADE_TRAVEL_MS: f64 = 360.0;
const BLADE_DISTANCE: f64 = 420.0;

/// One of the four blades of the mark: how far it still is from home, and how visible.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SplashBlade {
    pub offset: f64,
    pub opacity: f64,
    pub flash: f64,
}

/// One moment of the splash. Distances are in the logo's own units (the artwork is 1254 units
/// square); rotations in degrees. `grow` runs 0 to 1 while the card grows to the main window's
/// bounds, and `fade` runs 1 to 0 while it then lets the window through.
#[derive(Debug, Clone, PartialEq)]
pub struct SplashFrame {
    pub square_scale: f64,
    pub square_rotation: f64,
    pub square_opacity: f64,
    pub blades: [SplashBlade; 4],
    pub mark_rotation: f64,
    pub mark_scale: f64,
    pub sweep: f64,
    pub sweep_opacity: f64,
    pub letter_opacity: [f64; LETTERS],
    pub letter_rise: [f64; LETTERS],
    pub text_opacity: f64,
    pub grow: f64,
    pub fade: f64,
}

/// `t`: milliseconds since the splash appeared. `grow_t`: since the card started to grow to the
/// main window, none while the app is still starting. `reveal_t`: since the main window was drawn
/// under the grown card, none until then.
pub fn at(t: f64, grow_t: Option<f64>, reveal_t: Option<f64>) -> SplashFrame {
    let square_in = clamp(t / 250.0);
    let blades: [SplashBlade; 4] = std::array::from_fn(|i| {
        let p = (t - BLADE_FIRST_MS - i as f64 * BLADE_STAGGER_MS) / BLADE_TRAVEL_MS;
        // Brightest as the blade seats, gone a moment later.
        let flash = if p > 0.7 && p < 1.7 { (PI * (p - 0.7)).sin() } else { 0.0 };
        SplashBlade { offset: BLADE_DISTANCE * (1.0 - ease_out(clamp(p))), opacity: clamp(p * 3.0), flash }
    });

    let lock_in = ease_out(clamp((t - 950.0) / 300.0));
    let sweep = clamp((t - 1000.0) / 380.0);
    let letter_opacity: [f64; LETTERS] = std::array::from_fn(|i| clamp((t - 1150.0 - i as f64 * 45.0) / 180.0));
    let letter_rise = letter_opacity.map(|p| 8.0 * (1.0 - ease_out(p)));
    let breathe = if t > INTRO_MS { 0.006 * ((t - INTRO_MS) / 900.0).sin() } else { 0.0 };

    let frame = SplashFrame {
        square_scale: ease_out(square_in),
        square_rotation: 45.0 * (1.0 - ease_out(square_in)),
        square_opacity: clamp(t / 120.0),
        blades,
        mark_rotation: -8.0 * (1.0 - lock_in),
        mark_scale: 0.96 + 0.04 * lock_in + breathe,
        sweep,
        sweep_opacity: if sweep > 0.0 && sweep < 1.0 { (PI * sweep).sin() } else { 0.0 },
        letter_opacity,
        letter_rise,
        text_opacity: clamp((t - 1400.0) / 200.0),
        grow: 0.0,
        fade: 1.0,
    };

    let Some(g) = grow_t else { return frame };

    let grow = ease_in_out(clamp(g / GROW_MS));
    let text_gone = 1.0 - clamp(g / 150.0);
    let mark_gone = 1.0 - clamp(grow * 1.6);
    SplashFrame {
        // Out the way they came.
        blades: frame.blades.map(|b| SplashBlade { offset: b.offset + 520.0 * grow, opacity: b.opacity * mark_gone, flash: 0.0 }),
        square_opacity: frame.square_opacity * mark_gone,
        letter_opacity: frame.letter_opacity.map(|v| v * text_gone),
        text_opacity: frame.text_opacity * text_gone,
        sweep_opacity: 0.0,
        grow,
        // Solid until the window is drawn underneath: a card that let anything through before then
        // would show the desktop where the window is about to be. Slow to start, so a window whose
        // first frame reaches the screen a moment late is still covered.
        fade: reveal_t.map_or(1.0, |r| 1.0 - ease_in_out(clamp(r / REVEAL_MS))),
        ..frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: f64, b: f64) -> bool {
        (a - b).abs() < 5e-7
    }

    #[test]
    fn when_the_intro_ends_the_mark_is_whole_and_still_and_the_name_is_set() {
        let end = at(INTRO_MS, None, None);

        for blade in end.blades {
            assert!(near(blade.offset, 0.0) && near(blade.opacity, 1.0) && near(blade.flash, 0.0), "{blade:?}");
        }
        assert!(near(end.square_scale, 1.0));
        assert!(near(end.square_rotation, 0.0));
        assert!(near(end.mark_rotation, 0.0));
        assert!(near(end.mark_scale, 1.0));
        assert!(near(end.sweep_opacity, 0.0));
        assert!(end.letter_opacity.iter().all(|o| near(*o, 1.0)));
        assert!(near(end.text_opacity, 1.0));
        assert!(near(end.grow, 0.0));
        assert!(near(end.fade, 1.0));
    }

    #[test]
    fn the_square_comes_first_then_the_blades_clockwise() {
        let early = at(180.0, None, None);
        assert!(early.square_opacity > 0.9);
        assert!(early.blades.iter().all(|b| near(b.opacity, 0.0)));

        // Mid-assembly no blade is further along than the one before it. (Compared by how far it
        // has appeared, not by distance: a landing blade overshoots home before it settles.)
        let mid = at(420.0, None, None);
        for i in 0..3 {
            assert!(mid.blades[i].opacity >= mid.blades[i + 1].opacity);
        }
        assert!(mid.blades[0].opacity > mid.blades[3].opacity);
    }

    #[test]
    fn the_name_is_set_letter_by_letter() {
        let mid = at(1300.0, None, None);

        for i in 0..LETTERS - 1 {
            assert!(mid.letter_opacity[i] >= mid.letter_opacity[i + 1]);
        }
        assert!(mid.letter_opacity[0] > mid.letter_opacity[LETTERS - 1]);
    }

    #[test]
    fn growing_covers_the_window_with_solid_ground_and_clears_the_stage() {
        // Until the window is drawn underneath, nothing of the card may let the desktop through.
        let mut g = 0.0;
        while g <= GROW_MS + 1000.0 {
            assert!(near(at(4000.0 + g, Some(g), None).fade, 1.0));
            g += 25.0;
        }

        assert!(near(at(4000.0, Some(0.0), None).grow, 0.0));
        let grown = at(4000.0 + GROW_MS, Some(GROW_MS), None);
        assert!(near(grown.grow, 1.0));
        assert!(near(grown.square_opacity, 0.0));
        assert!(near(grown.text_opacity, 0.0));
        assert!(grown.blades.iter().all(|b| near(b.opacity, 0.0)));
        assert!(grown.letter_opacity.iter().all(|o| near(*o, 0.0)));
    }

    #[test]
    fn the_reveal_fades_the_grown_card_away_without_moving_it() {
        let grown = GROW_MS + 200.0;

        assert!(near(at(4000.0, Some(grown), Some(0.0)).fade, 1.0));
        // Slow to start: the window's first frame may reach the screen a moment after it was drawn.
        assert!(at(4016.0, Some(grown + 16.0), Some(16.0)).fade > 0.99);

        let mid = at(4000.0 + REVEAL_MS / 2.0, Some(grown), Some(REVEAL_MS / 2.0));
        assert!((0.01..=0.99).contains(&mid.fade));
        assert!(near(mid.grow, 1.0));

        assert!(near(at(4000.0 + REVEAL_MS, Some(grown), Some(REVEAL_MS)).fade, 0.0));
    }

    #[test]
    fn the_beats_end_exactly_where_the_surface_looks_for_their_end() {
        // The surface calls a beat over once a frame drawn shows grow >= 1 or fade <= 0. An end
        // that only came within rounding of those would keep the window waiting for the full
        // patience, and leave the splash open over it for good.
        for after in [0.0, 16.0, 1000.0] {
            let grown = GROW_MS + after;
            assert!(at(4000.0, Some(grown), None).grow >= 1.0);
            assert!(at(4000.0, Some(grown), Some(REVEAL_MS + after)).fade <= 0.0);
        }
    }
}
