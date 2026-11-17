//! Optima.Core.Configuration.

pub mod changelog;
pub mod display_choice;
pub mod driver_settings;
pub mod paths;
pub mod profiles;
pub mod settings;
pub mod store;
pub mod vdd_settings;

pub use paths::AppPaths;
pub use profiles::{ProfileError, ProfileService, built_in_profiles, profile_hash};
pub use settings::SettingsService;
pub use store::JsonStore;

/// The find box on the SETTINGS page: every word of the query is in one of the row's texts, in any
/// case and order. An empty query keeps every row.
pub fn settings_search_matches(query: &str, texts: &[Option<&str>]) -> bool {
    let text = texts.iter().map(|t| t.unwrap_or("")).collect::<Vec<_>>().join(" ");
    query.split_whitespace().all(|word| crate::text::contains_ignore_case(&text, word))
}

#[cfg(test)]
mod tests {
    use super::settings_search_matches as matches;

    #[test]
    fn every_word_has_to_be_in_one_of_the_texts() {
        let row = [Some("Start with Windows"), Some("Start minimised to the tray at sign-in.")];
        for (query, expected) in [
            ("", true),
            ("   ", true),
            ("start", true),
            ("WINDOWS start", true),
            ("sign-in", true),
            ("start linux", false),
            ("tray minimised", true),
        ] {
            assert_eq!(matches(query, &row), expected, "{query:?}");
        }
        assert!(matches("saved", &[Some("Saved in Optima"), None]));
        let presence = [Some("Application ID"), Some("Optima's own app."), Some("PRESENCE"), Some("Discord")];
        assert!(matches("discord presence", &presence));
        assert!(!matches("watchdog", &presence));
    }
}
