//! The whole motion vocabulary of the app (MotionSpec.cs): four lengths and one curve. Everything
//! that moves uses these, which is what makes a button, a page and the backdrop feel like one
//! hand made them.

/// Hover, press, a mark appearing: an answer to the pointer.
pub const FAST_MS: i32 = 120;
/// Something moving or opening: a page, a marker, a popup, a panel.
pub const MOVE_MS: i32 = 220;
/// A number or a meter going to its new value.
pub const DATA_MS: i32 = 400;
/// The backdrop only. Long, because it is behind everything and nobody waits for it.
pub const AMBIENT_MS: i32 = 1600;
/// How far apart the sections of a page follow each other in.
pub const STAGGER_MS: i32 = 40;

pub fn clamp(x: f64) -> f64 {
    0f64.max(1f64.min(x))
}

/// The one curve: fast away, soft landing. 1 - (1 - t)^3.
pub fn ease_out(t: f64) -> f64 {
    let left = 1.0 - clamp(t);
    1.0 - left * left * left
}

/// For the two long set pieces (the dial's spin, the splash): slow at both ends.
pub fn ease_in_out(t: f64) -> f64 {
    let t = clamp(t);
    if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0 }
}

/// A value that goes to wherever it is sent along `ease_out`, and can be sent somewhere else on
/// the way: it then sets off again from where it is, never from where it began, so a marker can
/// be redirected mid-glide without a jump. The clock is given, not read.
#[derive(Debug, Clone, Default)]
pub struct Eased {
    from: f64,
    to: f64,
    started_at: f64,
    seconds: f64,
    set: bool,
}

impl Eased {
    pub fn new() -> Self {
        Self::default()
    }

    /// Where it is at `now` (seconds), on its way to `target`. A move takes `seconds`; zero or
    /// less arrives at once, which is "animations off".
    pub fn get(&mut self, target: f64, seconds: f64, now: f64) -> f64 {
        // The first value is where it starts, not something to travel to from zero.
        if !self.set || seconds <= 0.0 {
            self.set = true;
            self.from = target;
            self.to = target;
            self.seconds = 0.0;
            return target;
        }
        if target != self.to {
            self.from = self.at(now);
            self.to = target;
            self.started_at = now;
            self.seconds = seconds;
        }
        self.at(now)
    }

    /// True while it has not arrived: the owner keeps drawing frames for as long as this holds.
    pub fn moving(&self, now: f64) -> bool {
        self.set && self.seconds > 0.0 && now - self.started_at < self.seconds
    }

    fn at(&self, now: f64) -> f64 {
        if self.seconds <= 0.0 {
            self.to
        } else {
            self.from + (self.to - self.from) * ease_out((now - self.started_at) / self.seconds)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: f64, b: f64) -> bool {
        (a - b).abs() < 5e-7
    }

    #[test]
    fn the_curve_starts_fast_and_lands_soft() {
        assert_eq!(ease_out(0.0), 0.0);
        assert_eq!(ease_out(1.0), 1.0);
        // Most of the way there in the first half, and never past the end.
        assert!(ease_out(0.5) > 0.8);
        assert_eq!(ease_out(7.0), 1.0);
        assert_eq!(ease_out(-3.0), 0.0);
    }

    #[test]
    fn an_eased_value_starts_where_it_is_first_sent() {
        let mut value = Eased::new();
        assert_eq!(value.get(40.0, 0.22, 0.0), 40.0);
        assert!(!value.moving(0.0));
    }

    #[test]
    fn an_eased_value_travels_and_arrives() {
        let mut value = Eased::new();
        value.get(0.0, 0.4, 0.0);

        assert_eq!(value.get(100.0, 0.4, 1.0), 0.0);
        assert!(value.moving(1.1));
        let mid = value.get(100.0, 0.4, 1.2);
        assert!((80.0..=99.0).contains(&mid), "{mid}");
        assert!(near(value.get(100.0, 0.4, 1.5), 100.0));
        assert!(!value.moving(1.5));
    }

    #[test]
    fn sent_somewhere_else_on_the_way_it_sets_off_from_where_it_is() {
        let mut value = Eased::new();
        value.get(0.0, 0.4, 0.0);
        value.get(100.0, 0.4, 0.0);
        let reached = value.get(100.0, 0.4, 0.2);

        // Redirected at 0.2 s: no jump at the moment of the turn, and it ends at the new target.
        assert!(near(value.get(20.0, 0.4, 0.2), reached));
        assert!(near(value.get(20.0, 0.4, 0.6), 20.0));
    }

    #[test]
    fn with_animations_off_it_arrives_at_once() {
        let mut value = Eased::new();
        value.get(0.0, 0.4, 0.0);

        assert_eq!(value.get(100.0, 0.0, 0.0), 100.0);
        assert!(!value.moving(0.0));
    }
}
