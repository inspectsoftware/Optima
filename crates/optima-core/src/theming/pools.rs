//! The backdrop (Pools.cs): three pools of light per page. Going to another page pours them from
//! one arrangement to the next; at rest nothing is computed or drawn again.

use std::f64::consts::PI;

use super::accent;
use super::motion::{clamp, ease_out};

/// One pool of light. Place and size are shares of the window; the colour is said relative to the
/// accent, so that changing the accent recolours every page without a table.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pool {
    pub x: f64,
    pub y: f64,
    pub rx: f64,
    pub ry: f64,
    /// Degrees the accent is turned by.
    pub hue: f64,
    pub alpha: f64,
    /// 0 is the accent, 1 is the theme's cool counter-colour.
    pub cool: f64,
    /// 0 to 1 toward red, for a launch that failed.
    pub alarm: f64,
}

/// The arrangement of a page. The same key always gives the same arrangement.
pub fn for_key(key: &str) -> [Pool; 3] {
    // FNV-1a over the UTF-16 units, then a small generator: the arrangement must not change
    // from run to run.
    let mut seed = key.encode_utf16().fold(2166136261u32, |s, c| (s ^ c as u32).wrapping_mul(16777619));
    let mut next = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        ((seed >> 8) & 0xFFFF) as f64 / 65535.0
    };
    // Fields are drawn in the order written, as the C# constructor arguments were.
    [
        // The accent, wide and shallow, somewhere in the upper half.
        Pool {
            x: 0.25 + 0.5 * next(),
            y: 0.16 + 0.26 * next(),
            rx: 0.6 + 0.2 * next(),
            ry: 0.2 + 0.08 * next(),
            hue: 0.0,
            alpha: 0.20,
            cool: 0.0,
            alarm: 0.0,
        },
        // A neighbour of the accent, lower down.
        Pool {
            x: 0.12 + 0.76 * next(),
            y: 0.55 + 0.3 * next(),
            rx: 0.3 + 0.14 * next(),
            ry: 0.3 + 0.12 * next(),
            hue: (next() - 0.5) * 70.0,
            alpha: 0.11,
            cool: 0.0,
            alarm: 0.0,
        },
        // The cool counterweight, in one of the bottom corners.
        Pool {
            x: if next() < 0.5 { 0.08 } else { 0.92 },
            y: 0.9 + 0.1 * next(),
            rx: 0.3,
            ry: 0.34,
            hue: 0.0,
            alpha: 0.14,
            cool: 1.0,
            alarm: 0.0,
        },
    ]
}

/// A session starting or running: everything warms toward the accent and brightens.
pub fn warm(rest: [Pool; 3]) -> [Pool; 3] {
    rest.map(|p| Pool { alpha: 0.4f64.min(p.alpha * 1.7), cool: 0.0, y: p.y * 0.85, ..p })
}

/// A launch that failed: the same arrangement, in red.
pub fn alarmed(rest: [Pool; 3]) -> [Pool; 3] {
    rest.map(|p| Pool { alarm: 1.0, alpha: 0.4f64.min(p.alpha * 1.4), ..p })
}

/// Where pool number `index` is at `t` (0 to 1) of a pour. Each pool sets off a little after the
/// one before, swings out sideways from the straight line and swells on the way, which is what
/// makes it read as liquid and not as a slide.
pub fn at(from: Pool, to: Pool, t: f64, index: usize) -> Pool {
    let late = index as f64 * 0.12;
    let e = ease_out((t - late) / (1.0 - late));
    let arc = (PI * e).sin();
    let swing = (if index.is_multiple_of(2) { 0.22 } else { -0.22 }) * arc;
    let swell = 1.0 + 0.15 * arc;
    let mix = |a: f64, b: f64| a + (b - a) * e;
    Pool {
        x: mix(from.x, to.x) - (to.y - from.y) * swing,
        y: mix(from.y, to.y) + (to.x - from.x) * swing,
        rx: mix(from.rx, to.rx) * swell,
        ry: mix(from.ry, to.ry) * swell,
        hue: mix(from.hue, to.hue),
        alpha: mix(from.alpha, to.alpha),
        cool: mix(from.cool, to.cool),
        alarm: mix(from.alarm, to.alarm),
    }
}

/// The pool's colour as ARGB, alpha included, for this accent and cool colour.
pub fn colour(pool: Pool, accent: u32, cool: u32) -> u32 {
    const RED: u32 = 0xFFE05A5A;
    let rgb = blend(blend(turn(accent, pool.hue), cool, pool.cool), RED, pool.alarm);
    accent::with_alpha(rgb, super::round(255.0 * clamp(pool.alpha)) as u8)
}

/// Turns a colour's hue, keeping how light it is.
fn turn(argb: u32, degrees: f64) -> u32 {
    if degrees == 0.0 {
        return argb;
    }
    let (c, s) = ((degrees * PI / 180.0).cos(), (degrees * PI / 180.0).sin());
    let (r, g, b) = (((argb >> 16) & 0xFF) as f64, ((argb >> 8) & 0xFF) as f64, (argb & 0xFF) as f64);
    pack(
        r * (0.299 + 0.701 * c + 0.168 * s) + g * (0.587 - 0.587 * c + 0.330 * s) + b * (0.114 - 0.114 * c - 0.497 * s),
        r * (0.299 - 0.299 * c - 0.328 * s) + g * (0.587 + 0.413 * c + 0.035 * s) + b * (0.114 - 0.114 * c + 0.292 * s),
        r * (0.299 - 0.300 * c + 1.25 * s) + g * (0.587 - 0.588 * c - 1.05 * s) + b * (0.114 + 0.886 * c - 0.203 * s),
    )
}

fn blend(a: u32, b: u32, share: f64) -> u32 {
    let mix = |shift: u32| {
        let from = ((a >> shift) & 0xFF) as f64;
        from + (((b >> shift) & 0xFF) as f64 - from) * clamp(share)
    };
    pack(mix(16), mix(8), mix(0))
}

fn pack(r: f64, g: f64, b: f64) -> u32 {
    let byte = |v: f64| super::round(0f64.max(255f64.min(v))) as u32;
    0xFF000000 | (byte(r) << 16) | (byte(g) << 8) | byte(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: f64, b: f64) -> bool {
        (a - b).abs() < 5e-10
    }

    #[test]
    fn a_page_always_has_the_same_arrangement_and_pages_differ() {
        assert_eq!(for_key("HomeViewModel"), for_key("HomeViewModel"));
        assert_ne!(for_key("HomeViewModel"), for_key("PlayViewModel"));
        for pool in for_key("DisplayViewModel") {
            assert!((0.0..=1.0).contains(&pool.x));
            assert!((0.0..=1.0).contains(&pool.y));
            assert!((0.05..=0.4).contains(&pool.alpha));
        }
    }

    #[test]
    fn a_pour_starts_where_it_was_and_ends_where_it_is_sent() {
        let from = for_key("HomeViewModel");
        let to = alarmed(for_key("PlayViewModel"));

        for i in 0..from.len() {
            assert_eq!(at(from[i], to[i], 0.0, i), from[i]);
            let end = at(from[i], to[i], 1.0, i);
            assert!(near(end.x, to[i].x));
            assert!(near(end.y, to[i].y));
            assert!(near(end.rx, to[i].rx));
            assert!(near(end.alarm, 1.0));
        }
    }

    #[test]
    fn the_colour_comes_from_the_accent() {
        let plain = Pool { x: 0.5, y: 0.5, rx: 0.5, ry: 0.5, hue: 0.0, alpha: 1.0, cool: 0.0, alarm: 0.0 };
        let (gold, blue) = (0xFFE8B45A, 0xFF8FA8CC);

        assert_eq!(colour(plain, gold, blue), 0xFFE8B45A);
        assert_eq!(colour(Pool { cool: 1.0, ..plain }, gold, blue), 0xFF8FA8CC);
        assert_eq!(colour(Pool { alarm: 1.0, ..plain }, gold, blue), 0xFFE05A5A);
        assert_eq!(colour(Pool { alpha: 0.5, ..plain }, gold, blue) >> 24, 0x80);
        // Turned, it is another colour of about the same weight, not grey and not black.
        let turned = colour(Pool { hue: 35.0, ..plain }, gold, blue);
        assert_ne!(turned, 0xFFE8B45A);
        assert!((0.6..=1.6).contains(&(accent::luminance(turned) / accent::luminance(0xFFE8B45A))));
    }
}
