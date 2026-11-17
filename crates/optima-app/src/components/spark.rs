//! Sparkline.cs as path data: one line over a soft fill, scaled to the series' min and max (or to
//! the given bounds), 2 px in from the edges, in the element's own pixels.
use std::fmt::Write;

use optima_core::statistics::series_envelope;

#[derive(Debug, Default, Clone, PartialEq)]
pub struct SparkGeometry {
    pub line: String,
    /// The line closed down to the bottom edge.
    pub area: String,
    /// Where the last sample is drawn (its dot).
    pub last: (f32, f32),
}

/// Fewer than two finite samples, or a box too small to draw in, gives empty paths.
pub fn geometry(values: &[f64], w: f64, h: f64, minimum: Option<f64>, maximum: Option<f64>) -> SparkGeometry {
    let values: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    if values.len() < 2 || w <= 4.0 || h <= 4.0 {
        return SparkGeometry::default();
    }
    let min = minimum.unwrap_or_else(|| values.iter().copied().fold(f64::MAX, f64::min));
    let mut max = maximum.unwrap_or_else(|| values.iter().copied().fold(f64::MIN, f64::max));
    if max - min < 1e-6 {
        max = min + 1.0;
    }
    let pad = 2.0;
    let step = (w - 2.0 * pad) / (values.len() - 1) as f64;
    let at = |i: usize| (pad + i as f64 * step, pad + (h - 2.0 * pad) * (1.0 - (values[i] - min) / (max - min)));

    // Past two samples per pixel only each column's extremes are drawn (SeriesEnvelope).
    let mut drawn = Vec::new();
    series_envelope(&values, (w - 2.0 * pad) as usize, &mut drawn);

    let mut line = String::with_capacity(drawn.len() * 16);
    let mut area = String::with_capacity(drawn.len() * 16 + 32);
    let _ = write!(area, "M{pad:.1} {h:.1} ");
    for (n, &i) in drawn.iter().enumerate() {
        let (x, y) = at(i);
        let _ = write!(line, "{}{x:.1} {y:.1} ", if n == 0 { 'M' } else { 'L' });
        let _ = write!(area, "L{x:.1} {y:.1} ");
    }
    let _ = write!(area, "L{:.1} {h:.1} Z", pad + (values.len() - 1) as f64 * step);
    let (x, y) = at(values.len() - 1);
    SparkGeometry { line, area, last: (x as f32, y as f32) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_spans_the_box() {
        let g = geometry(&[1.0, 3.0, 2.0], 100.0, 50.0, None, None);
        assert_eq!(g.line, "M2.0 48.0 L50.0 2.0 L98.0 25.0 ");
        assert!(g.area.starts_with("M2.0 50.0 L2.0 48.0") && g.area.ends_with("L98.0 50.0 Z"));
        assert_eq!(g.last, (98.0, 25.0));
    }

    #[test]
    fn a_fixed_minimum_keeps_the_floor() {
        let g = geometry(&[5.0, 10.0], 100.0, 50.0, Some(0.0), None);
        // 5 of 0..10 sits half way up.
        assert_eq!(g.line, "M2.0 25.0 L98.0 2.0 ");
    }

    #[test]
    fn too_little_to_draw_is_empty() {
        assert_eq!(geometry(&[1.0], 100.0, 50.0, None, None), SparkGeometry::default());
        assert_eq!(geometry(&[1.0, f64::NAN], 100.0, 50.0, None, None), SparkGeometry::default());
        assert_eq!(geometry(&[1.0, 2.0], 3.0, 50.0, None, None), SparkGeometry::default());
    }

    #[test]
    fn a_long_series_is_thinned_to_the_columns() {
        let values: Vec<f64> = (0..3600).map(|i| (i % 7) as f64).collect();
        let g = geometry(&values, 104.0, 40.0, None, None);
        assert!(g.line.matches('L').count() <= 2 * 100 + 2);
    }
}
