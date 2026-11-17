//! AmbientField.cs without the drawing: which arrangement the backdrop's three pools are pouring
//! to, and where they are at a moment. The owner redraws on a 30 Hz timer while `moving` holds and
//! not at all in between (`AmbientField` in ui/components/ambient.slint draws the pools).
use optima_core::theming::pools::{self, Pool};

/// The shell's mood, driven by the launch state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AmbientState {
    #[default]
    Rest,
    Session,
    Attention,
}

#[derive(Debug, Clone)]
pub struct Ambient {
    from: [Pool; 3],
    to: [Pool; 3],
    page: String,
    state: AmbientState,
    started: f64,
    seconds: f64,
}

impl Default for Ambient {
    fn default() -> Self {
        Self::new()
    }
}

impl Ambient {
    pub fn new() -> Self {
        let rest = pools::for_key("");
        Self { from: rest, to: rest, page: String::new(), state: AmbientState::Rest, started: 0.0, seconds: 0.0 }
    }

    /// Pours to the arrangement of `page` (any stable key, C# used the view model's type name).
    /// `now` is in seconds on any monotonic clock; `seconds` is the pour's length, zero to jump
    /// (motion off, or the window not up yet).
    pub fn pour(&mut self, page: &str, now: f64, seconds: f64) {
        if self.page != page {
            self.page = page.to_string();
            self.send(now, seconds);
        }
    }

    pub fn set_state(&mut self, state: AmbientState, now: f64, seconds: f64) {
        if self.state != state {
            self.state = state;
            self.send(now, seconds);
        }
    }

    /// Where the pools are at `now`: what a redirected pour sets off from.
    pub fn at(&self, now: f64) -> [Pool; 3] {
        let t = if self.seconds <= 0.0 { 1.0 } else { ((now - self.started) / self.seconds).clamp(0.0, 1.0) };
        std::array::from_fn(|i| pools::at(self.from[i], self.to[i], t, i))
    }

    /// True while a pour is under way: keep redrawing until it is false once.
    pub fn moving(&self, now: f64) -> bool {
        self.seconds > 0.0 && now - self.started < self.seconds
    }

    fn send(&mut self, now: f64, seconds: f64) {
        let rest = pools::for_key(&self.page);
        self.from = self.at(now);
        self.to = match self.state {
            AmbientState::Session => pools::warm(rest),
            AmbientState::Attention => pools::alarmed(rest),
            AmbientState::Rest => rest,
        };
        self.started = now;
        self.seconds = seconds;
    }
}

/// A pool's colour (alpha included) for this accent and the theme's cool colour, both ARGB.
pub fn pool_color(pool: Pool, accent: u32, cool: u32) -> slint::Color {
    slint::Color::from_argb_encoded(pools::colour(pool, accent, cool))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pour_travels_then_rests_and_jumps_when_motion_is_off() {
        let mut a = Ambient::new();
        a.pour("HomeViewModel", 10.0, 1.6);
        assert!(a.moving(10.5));
        assert_eq!(a.at(10.0), pools::for_key(""));
        assert_eq!(a.at(12.0), pools::for_key("HomeViewModel"));
        assert!(!a.moving(12.0));

        a.set_state(AmbientState::Attention, 20.0, 0.0);
        assert!(!a.moving(20.0));
        assert_eq!(a.at(20.0), pools::alarmed(pools::for_key("HomeViewModel")));
    }

    #[test]
    fn the_same_page_again_does_not_pour() {
        let mut a = Ambient::new();
        a.pour("PlayViewModel", 0.0, 1.6);
        a.pour("PlayViewModel", 0.5, 1.6);
        assert!(!a.moving(1.7));
    }
}
