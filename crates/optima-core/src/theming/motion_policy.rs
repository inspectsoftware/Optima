//! Whether the UI may move (MotionPolicy.cs). The setting is one of `MODES`.

use std::time::Duration;

use crate::text;

/// Do what Windows says ("Show animations in Windows"). The default.
pub const SYSTEM: &str = "System";
/// Move regardless of the Windows setting.
pub const ON: &str = "On";
/// Everything arrives at once.
pub const OFF: &str = "Off";

pub const MODES: [&str; 3] = [SYSTEM, ON, OFF];

/// Anything that is not one of `MODES` is read as `SYSTEM`.
pub fn is_enabled(windows_animations_on: bool, mode: Option<&str>) -> bool {
    let is = |m: &str| mode.is_some_and(|mode| text::eq_ignore_case(mode, m));
    is(ON) || (!is(OFF) && windows_animations_on)
}

pub fn duration(designed: Duration, enabled: bool) -> Duration {
    if enabled { designed } else { Duration::ZERO }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::AppSettings;

    #[test]
    fn the_choice_of_three_decides() {
        for (windows, mode, expected) in [
            (true, Some("System"), true),
            (false, Some("System"), false),
            (true, Some("On"), true),
            (false, Some("On"), true),
            (true, Some("Off"), false),
            (false, Some("Off"), false),
            // Anything unreadable is the default, which is to do what Windows says.
            (false, Some("nonsense"), false),
            (true, None, true),
        ] {
            assert_eq!(is_enabled(windows, mode), expected, "{windows} {mode:?}");
        }
    }

    #[test]
    fn duration_is_zero_when_motion_is_off() {
        let designed = Duration::from_millis(220);
        assert_eq!(duration(designed, true), designed);
        assert_eq!(duration(designed, false), Duration::ZERO);
    }

    #[test]
    fn a_configuration_from_before_the_choice_keeps_what_its_checkbox_meant() {
        assert_eq!(AppSettings::default().effective_animations(), "System");
        let ticked = AppSettings { follow_windows_motion: true, ..AppSettings::default() };
        assert_eq!(ticked.effective_animations(), "System");
        // Unticked meant "move even when Windows says not to".
        let unticked = AppSettings { follow_windows_motion: false, ..AppSettings::default() };
        assert_eq!(unticked.effective_animations(), "On");
        let off = AppSettings { follow_windows_motion: false, animations: Some("Off".into()), ..AppSettings::default() };
        assert_eq!(off.effective_animations(), "Off");
    }
}
