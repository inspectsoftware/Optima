//! The one-time move of the display choice out of the profiles and into the settings
//! (DisplayChoice.cs). The first launch after 0.8.0 does what the last one before it did.

use crate::models::{AppSettings, DisplayMode, LaunchProfile};
use crate::text;

/// The built-in the two resolution-named ones became.
pub const COMPETITIVE: &str = "Competitive";

const RETIRED_BUILT_INS: [(&str, DisplayMode); 2] = [
    ("Competitive 1080p240", DisplayMode::new(1920, 1080, 240)),
    ("Competitive 1440p165", DisplayMode::new(2560, 1440, 165)),
];

fn with(settings: AppSettings, enabled: bool, mode: DisplayMode) -> AppSettings {
    AppSettings {
        virtual_display_enabled: Some(enabled),
        virtual_display_width: mode.width,
        virtual_display_height: mode.height,
        virtual_display_refresh_rate: mode.refresh_rate,
        ..settings
    }
}

/// The settings with the display choice filled in, or the same settings when it already is.
/// `profiles` are the profiles as they are now; `fresh_install` is a PC Optima has not been set up
/// on before this start; `driver_installed` says whether the virtual display driver is there.
pub fn migrate(settings: AppSettings, profiles: &[LaunchProfile], fresh_install: bool, driver_installed: bool) -> AppSettings {
    if settings.virtual_display_enabled.is_some() {
        // Off on a new PC only because the driver was not there yet: the first start that finds it
        // gives the display the new PC would have had.
        return if settings.virtual_display_awaits_driver && driver_installed {
            AppSettings { virtual_display_enabled: Some(true), virtual_display_awaits_driver: false, ..settings }
        } else {
            settings
        };
    }

    if let Some((_, mode)) = RETIRED_BUILT_INS.iter().find(|(name, _)| text::eq_ignore_case(name, &settings.selected_profile_name)) {
        return AppSettings { selected_profile_name: COMPETITIVE.into(), ..with(settings, true, *mode) };
    }

    let selected = profiles.iter().find(|p| text::eq_ignore_case(&p.name, &settings.selected_profile_name));
    if let Some(p) = selected.filter(|p| !p.is_built_in && p.display.virtual_display) {
        let mode = p.display.mode();
        return with(settings, true, mode);
    }

    // Someone who has been using Optima keeps their own screen. A PC only now being set up gets
    // the display when its driver is there: a launch must never fail for a driver nobody installed.
    let mode = DisplayMode::new(settings.virtual_display_width, settings.virtual_display_height, settings.virtual_display_refresh_rate);
    AppSettings {
        virtual_display_awaits_driver: fresh_install && !driver_installed,
        ..with(settings, fresh_install && driver_installed, mode)
    }
}

impl AppSettings {
    /// True when the driver install asked for a restart and Windows has not been restarted since:
    /// the PC has been up since before the moment it was asked. `now` in unix ticks (100 ns).
    pub fn driver_restart_pending(&self, now: i64, up_time: std::time::Duration) -> bool {
        let up_ticks = (up_time.as_nanos() / 100) as i64;
        self.driver_restart_asked_at
            .as_ref()
            .and_then(|s| s.unix_ticks())
            .is_some_and(|asked| now - up_ticks < asked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::configuration::profiles::built_in_profiles;
    use crate::json::Stamp;
    use crate::models::DisplayProfile;
    use std::time::Duration;

    fn profiles() -> Vec<LaunchProfile> {
        let mut all = built_in_profiles();
        all.push(LaunchProfile {
            display: DisplayProfile { virtual_display: true, width: 2560, height: 1440, refresh_rate: 144, make_primary: false },
            ..LaunchProfile::named("My 1440p")
        });
        all
    }

    fn run(settings: AppSettings, fresh: bool, driver: bool) -> AppSettings {
        migrate(settings, &profiles(), fresh, driver)
    }

    fn selected(name: &str) -> AppSettings {
        AppSettings { selected_profile_name: name.into(), first_run_completed: true, ..Default::default() }
    }

    #[test]
    fn a_retired_built_in_becomes_competitive_with_its_mode_as_the_choice() {
        for (name, mode) in [("Competitive 1080p240", (1920, 1080, 240)), ("Competitive 1440p165", (2560, 1440, 165))] {
            let moved = run(selected(name), false, true);
            assert_eq!(moved.selected_profile_name, "Competitive");
            assert_eq!(moved.virtual_display_enabled, Some(true));
            assert_eq!(moved.effective_display().mode(), DisplayMode::new(mode.0, mode.1, mode.2));
            assert!(built_in_profiles().iter().any(|p| p.name == moved.selected_profile_name));
        }
    }

    #[test]
    fn a_profile_of_the_players_own_hands_its_display_over() {
        let moved = run(selected("My 1440p"), false, true);
        assert_eq!(moved.selected_profile_name, "My 1440p");
        assert_eq!(moved.virtual_display_enabled, Some(true));
        assert_eq!(moved.effective_display().mode(), DisplayMode::new(2560, 1440, 144));
    }

    #[test]
    fn someone_who_played_on_their_own_screen_still_does() {
        let moved = run(selected("Balanced"), false, true);
        assert_eq!(moved.virtual_display_enabled, Some(false));
        assert_eq!(moved.selected_profile_name, "Balanced");
    }

    #[test]
    fn a_fresh_install_gets_the_virtual_display_only_when_its_driver_is_there() {
        for (driver, expected) in [(true, true), (false, false)] {
            let moved = run(AppSettings::default(), true, driver);
            assert_eq!(moved.virtual_display_enabled, Some(expected));
            assert_eq!(moved.effective_display().mode(), DisplayMode::new(1920, 1080, 240));
            assert!(!moved.effective_display().make_primary);
        }
    }

    #[test]
    fn a_new_pc_without_the_driver_gets_the_display_once_the_driver_is_there() {
        let first = run(AppSettings::default(), true, false);
        assert_eq!(first.virtual_display_enabled, Some(false));

        let later = run(AppSettings { first_run_completed: true, ..first.clone() }, false, true);
        assert_eq!(later.virtual_display_enabled, Some(true));
        assert!(!later.virtual_display_awaits_driver);

        assert_eq!(run(first.clone(), false, false), first);
    }

    #[test]
    fn an_off_the_player_chose_stays_off_and_a_made_choice_is_never_moved_again() {
        let chosen = AppSettings { virtual_display_enabled: Some(false), ..Default::default() };
        assert_eq!(run(chosen.clone(), false, true), chosen);
        let chosen = AppSettings { selected_profile_name: "Competitive 1080p240".into(), ..chosen };
        assert_eq!(run(chosen.clone(), false, true), chosen);
    }

    #[test]
    fn the_built_ins_no_longer_say_anything_about_the_display() {
        let names: Vec<String> = built_in_profiles().into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["Default", "Balanced", "Competitive"]);
        assert!(built_in_profiles().iter().all(|p| !p.display.virtual_display));
    }

    #[test]
    fn a_restart_is_owed_until_the_pc_has_been_restarted_since_it_was_asked_for() {
        let now = Stamp("2026-10-09T12:00:00+00:00".into()).unix_ticks().unwrap();
        let settings = AppSettings { driver_restart_asked_at: Some(Stamp("2026-10-09T11:00:00+00:00".into())), ..Default::default() };

        assert!(settings.driver_restart_pending(now, Duration::from_secs(2 * 3600)));
        assert!(!settings.driver_restart_pending(now, Duration::from_secs(600)));
        assert!(!AppSettings::default().driver_restart_pending(now, Duration::from_secs(2 * 3600)));
    }
}
