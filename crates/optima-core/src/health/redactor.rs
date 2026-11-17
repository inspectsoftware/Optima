//! Makes a text safe to hand to someone else (Redactor.cs): anything token-shaped, user profile
//! paths, the Windows user name and the machine name are masked. Everything that leaves the app as
//! text goes through here (the log export, a copied report, a crash zip, the support archive), so
//! the promise that exports are redacted is kept in one place.

use std::sync::LazyLock;

use regex::{Captures, Regex};

/// Whose name and machine a text is scrubbed of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedactionIdentity {
    pub user_name: String,
    pub machine_name: String,
}

impl RedactionIdentity {
    pub fn new(user_name: &str, machine_name: &str) -> Self {
        Self { user_name: user_name.into(), machine_name: machine_name.into() }
    }

    /// `Environment.UserName` and `Environment.MachineName`.
    pub fn current() -> Self {
        let var = |name| std::env::var(name).unwrap_or_default();
        Self { user_name: var("USERNAME"), machine_name: var("COMPUTERNAME") }
    }
}

static SECRET: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(token|bearer|password|secret|api[_-]?key)\s*[=:]\s*\S+").expect("secret pattern"));

static USER_PROFILE_PATH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)[A-Z]:\\Users\\[^\\/\r\n"]+"#).expect("profile path pattern"));

pub fn redact(text: &str, identity: &RedactionIdentity) -> String {
    let redacted = SECRET.replace_all(text, "${1}=[REDACTED]");
    let redacted = USER_PROFILE_PATH.replace_all(&redacted, |c: &Captures| {
        let found = &c[0];
        let end = found.to_ascii_lowercase().find("users").map_or(found.len(), |i| i + 5);
        format!(r"{}\[user]", &found[..end])
    });
    let redacted = mask(&redacted, &identity.user_name, "[user]");
    mask(&redacted, &identity.machine_name, "[machine]")
}

/// A one-letter name is left alone: masking it would eat that letter out of every word.
fn mask(text: &str, name: &str, mask: &str) -> String {
    if name.trim().is_empty() || name.chars().count() < 2 {
        return text.to_string();
    }
    let pattern = Regex::new(&format!("(?i){}", regex::escape(name))).expect("escaped name");
    pattern.replace_all(text, regex::NoExpand(mask)).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alice() -> RedactionIdentity {
        RedactionIdentity::new("alice", "GAMING-PC")
    }

    #[test]
    fn anything_token_shaped_is_masked() {
        for (text, expected) in [
            ("api_key=abc123 and more", "api_key=[REDACTED] and more"),
            ("Authorization: Bearer: eyJhbGciOi", "Authorization: Bearer=[REDACTED]"),
            ("password = hunter2", "password=[REDACTED]"),
        ] {
            assert_eq!(redact(text, &alice()), expected);
        }
    }

    #[test]
    fn a_stack_frame_loses_the_profile_it_was_built_in() {
        let frame = r"   at Optima.Core.Launch.LaunchOrchestrator.Run() in C:\Users\alice\Documents\Optima\src\Run.cs:line 12";

        assert_eq!(
            redact(frame, &alice()),
            r"   at Optima.Core.Launch.LaunchOrchestrator.Run() in C:\Users\[user]\Documents\Optima\src\Run.cs:line 12"
        );
    }

    #[test]
    fn the_user_and_machine_names_are_masked_wherever_they_appear() {
        let text = "Signed in as Alice on gaming-pc; settings for ALICE loaded";

        assert_eq!(redact(text, &alice()), "Signed in as [user] on [machine]; settings for [user] loaded");
    }

    #[test]
    fn a_one_letter_user_name_is_only_masked_inside_a_profile_path() {
        // Masking the name "n" as a word would eat that letter out of every line.
        let identity = RedactionIdentity::new("n", "PC");

        let redacted = redact(r"nothing unusual in C:\Users\n\AppData\Local\Optima\config.json", &identity);

        assert_eq!(redacted, r"nothing unusual in C:\Users\[user]\AppData\Local\Optima\config.json");
    }

    #[test]
    fn with_no_name_to_mask_the_text_is_left_alone() {
        assert_eq!(redact("an ordinary line", &RedactionIdentity::new("", "")), "an ordinary line");
    }

    #[test]
    fn someone_elses_profile_path_is_masked_too() {
        // The pattern is the path's shape, not the current user's name.
        assert_eq!(redact(r"D:\Users\bob\Desktop\x.log", &alice()), r"D:\Users\[user]\Desktop\x.log");
    }
}
