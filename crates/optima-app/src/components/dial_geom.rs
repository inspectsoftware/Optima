//! The BOOST dial's static geometry as SVG path data (BoostDial.cs Gear, BuildArmour, BuildTicks,
//! BuildGrille), built once and handed to `DialGeom` in ui/components/dial.slint.
use std::f64::consts::PI;
use std::fmt::Write;

const DEG: f64 = PI / 180.0;

fn polar(cx: f64, cy: f64, r: f64, a: f64) -> (f64, f64) {
    (cx + r * a.cos(), cy + r * a.sin())
}

fn poly(points: &[(f64, f64)], closed: bool) -> String {
    let mut s = String::new();
    for (i, (x, y)) in points.iter().enumerate() {
        let _ = write!(s, "{}{:.2} {:.2} ", if i == 0 { "M" } else { "L" }, x, y);
    }
    if closed {
        s.push('Z');
    }
    s
}

fn circle(s: &mut String, cx: f64, cy: f64, r: f64) {
    let _ = write!(
        s,
        " M{:.2} {:.2} A{r:.2} {r:.2} 0 1 0 {:.2} {:.2} A{r:.2} {r:.2} 0 1 0 {:.2} {:.2} Z",
        cx + r,
        cy,
        cx - r,
        cy,
        cx + r,
        cy
    );
}

/// A spur gear round the origin with a hub hole and lightening holes (fill even-odd).
pub fn gear(teeth: usize, root: f64, tip: f64, hub: f64, holes: usize, hole_r: f64, holes_at: f64) -> String {
    let step = 2.0 * PI / teeth as f64;
    let mut outline = Vec::with_capacity(teeth * 5);
    for i in 0..teeth {
        let a = i as f64 * step;
        outline.push(polar(0.0, 0.0, root, a - step * 0.5));
        outline.push(polar(0.0, 0.0, root, a - step * 0.27));
        outline.push(polar(0.0, 0.0, tip, a - step * 0.13));
        outline.push(polar(0.0, 0.0, tip, a + step * 0.13));
        outline.push(polar(0.0, 0.0, root, a + step * 0.27));
    }
    let mut s = poly(&outline, true);
    circle(&mut s, 0.0, 0.0, hub);
    for i in 0..holes {
        let (x, y) = polar(0.0, 0.0, holes_at, (i as f64 + 0.5) * 2.0 * PI / holes as f64);
        circle(&mut s, x, y, hole_r);
    }
    s
}

/// The drive gear: 36 teeth against the small gears' 12, the 3:1 the timeline turns them at.
pub fn drive_gear() -> String {
    gear(36, 85.6, 97.1, 58.0, 8, 7.0, 72.0)
}

pub fn small_gear() -> String {
    gear(12, 24.3, 35.8, 4.0, 4, 4.5, 15.0)
}

pub fn hex_nut() -> String {
    let pts: Vec<_> = (0..6).map(|i| polar(0.0, 0.0, 5.0, i as f64 * 60.0 * DEG)).collect();
    poly(&pts, true)
}

/// Sixty fine ticks round the backplate's edge.
pub fn ticks() -> String {
    let mut s = String::new();
    for i in 0..60 {
        let a = (i as f64 * 6.0 + 0.3) * DEG;
        let (x1, y1) = polar(200.0, 200.0, 150.0, a);
        let (x2, y2) = polar(200.0, 200.0, 156.0, a);
        let _ = write!(s, "M{x1:.2} {y1:.2} L{x2:.2} {y2:.2} ");
    }
    s
}

/// The keyboard focus ring: a dashed circle of radius 161 (a 2 px pen dashed 2 on, 3 off, in pen
/// widths), as separate short arcs because a Slint stroke has no dashes.
pub fn focus_ring() -> String {
    let r = 161.0;
    let (on, period) = (4.0 / r, 10.0 / r);
    let mut s = String::new();
    let mut a = 0.0;
    while a + on < 2.0 * PI {
        let (x1, y1) = polar(200.0, 200.0, r, a);
        let (x2, y2) = polar(200.0, 200.0, r, a + on);
        let _ = write!(s, "M{x1:.2} {y1:.2} L{x2:.2} {y2:.2} ");
        a += period;
    }
    s
}

/// Bars three units thick every ten, cut to the furnace circle (r 43): each bar is the trapezoid
/// between its top and bottom chords.
pub fn grille() -> String {
    let chord = |y: f64| (43.0f64 * 43.0 - (y - 200.0) * (y - 200.0)).max(0.0).sqrt();
    let mut s = String::new();
    let mut y = 243.0;
    while y > 157.0 {
        let (top, bottom) = (y - 3.0, y);
        let (wt, wb) = (chord(top), chord(bottom));
        if wt > 0.0 || wb > 0.0 {
            s += &poly(&[(200.0 - wt, top), (200.0 + wt, top), (200.0 + wb, bottom), (200.0 - wb, bottom)], true);
            s.push(' ');
        }
        y -= 10.0;
    }
    s
}

pub struct Plate {
    pub shape: String,
    pub seam: String,
    pub crack: String,
    /// x, y, width, height in the 400-unit square.
    pub bbox: (f64, f64, f64, f64),
    /// Unit vector out from the hub: the way the plate moves when it comes loose.
    pub out: (f64, f64),
    pub rivet_a: (f64, f64),
    pub rivet_b: (f64, f64),
}

/// Nine jagged plates between radius 164 and about 198.
pub fn armour() -> Vec<Plate> {
    let spans = [44.0, 36.0, 40.0, 38.0, 46.0, 34.0, 42.0, 40.0, 40.0];
    let jag = [0.0, 7.0, 2.0, 10.0, 4.0, 8.0, 1.0, 6.0];
    let mut start = -104.0f64;
    let mut plates = Vec::new();
    for (k, span) in spans.iter().enumerate() {
        let a0 = (start + 2.2) * DEG;
        let a1 = (start + span - 2.2) * DEG;
        start += span;
        let inner: Vec<_> = (0..7).map(|i| polar(200.0, 200.0, 164.0, a0 + (a1 - a0) * i as f64 / 6.0)).collect();
        let outer: Vec<_> = (0..8)
            .rev()
            .map(|i| polar(200.0, 200.0, 198.0 - jag[(i + k) % 8], a0 + (a1 - a0) * i as f64 / 7.0))
            .collect();
        let crack = a0 + (a1 - a0) * ((k * 3 % 5 + 1) as f64) / 7.0;
        let mid = (a0 + a1) / 2.0;
        let all: Vec<_> = inner.iter().chain(outer.iter()).copied().collect();
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for (x, y) in &all {
            x0 = x0.min(*x);
            y0 = y0.min(*y);
            x1 = x1.max(*x);
            y1 = y1.max(*y);
        }
        plates.push(Plate {
            shape: poly(&all, true),
            seam: poly(&inner, false),
            crack: poly(
                &[
                    polar(200.0, 200.0, 196.0, crack),
                    polar(200.0, 200.0, 186.0, crack + 0.03),
                    polar(200.0, 200.0, 180.0, crack - 0.01),
                ],
                false,
            ),
            bbox: (x0, y0, x1 - x0, y1 - y0),
            out: (mid.cos(), mid.sin()),
            rivet_a: polar(200.0, 200.0, 180.0, a0 + 0.07),
            rivet_b: polar(200.0, 200.0, 180.0, a1 - 0.07),
        });
    }
    plates
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plates_sit_on_the_rim() {
        let plates = armour();
        assert_eq!(plates.len(), 9);
        for p in &plates {
            let (x, y, w, h) = p.bbox;
            assert!(w > 0.0 && h > 0.0);
            assert!(x >= 0.0 && y >= 0.0 && x + w <= 400.0 && y + h <= 400.0);
        }
        assert!(plates[0].shape.starts_with('M'));
    }

    #[test]
    fn grille_stays_inside_the_furnace() {
        // bars at y = 243, 233, ... 163, as in the C# loop (y > 157)
        assert_eq!(grille().matches('Z').count(), 9);
    }

    #[test]
    fn focus_ring_is_about_a_hundred_dashes() {
        let dashes = focus_ring().matches('M').count();
        assert!((95..=105).contains(&dashes), "{dashes}");
    }
}
