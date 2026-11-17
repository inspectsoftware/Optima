//! What an error has to say (ExceptionDetail.cs), taken once where it is caught. For a failed
//! Windows call the useful part is the code Windows returned and its own text for it, so both are
//! kept: Rust's `io::Error` writes the code as "(os error N)", and that is where it is read from,
//! whichever error type carried the text.

use crate::error::Error;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExceptionDetail {
    /// The kind of error: "IoError", "OptimaError", "Cancelled", "Error", "panic"; empty for an
    /// error read back from the log, which only kept its text.
    pub type_name: String,
    pub message: String,
    /// The Win32 error code, when a failed Windows call is in the text.
    pub native_error_code: Option<i32>,
    /// Windows' own description of `native_error_code`.
    pub native_error_text: String,
    /// The Optima error code (UPPER_SNAKE) of an `Error::Optima`.
    pub error_code: String,
    /// Where it came from without the build's paths ("src/x.rs:12" for a panic): the part of a
    /// failure that says "this is that one again". Empty when unknown.
    pub top_frame: String,
    /// The native error line, then everything the error said.
    pub full_text: String,
}

/// Splits "text (os error N)" into the text before it and N.
fn split_os_error(text: &str) -> (String, Option<i32>) {
    let Some(at) = text.rfind("(os error ") else { return (text.to_string(), None) };
    let rest = &text[at + "(os error ".len()..];
    let Some(end) = rest.find(')') else { return (text.to_string(), None) };
    match rest[..end].trim().parse::<i32>() {
        Ok(code) => {
            let message = format!("{}{}", text[..at].trim_end(), &rest[end + 1..]);
            (message, Some(code))
        }
        Err(_) => (text.to_string(), None),
    }
}

/// The text Windows has for a code (through std, which asks `FormatMessageW`).
pub fn describe_native(code: i32) -> String {
    let text = std::io::Error::from_raw_os_error(code).to_string();
    split_os_error(&text).0.trim().trim_end_matches('.').to_string()
}

impl ExceptionDetail {
    pub fn capture(error: &Error) -> Self {
        let text = error.to_string();
        let (mut message, mut native) = split_os_error(&text);
        let (type_name, error_code, body) = match error {
            Error::Io(e) => {
                native = e.raw_os_error().or(native);
                ("IoError", String::new(), text.clone())
            }
            Error::Cancelled => ("Cancelled", String::new(), text.clone()),
            Error::Optima(e) => {
                message = e.title.clone();
                let parts = [e.title.as_str(), e.explanation.as_str(), e.developer_details.as_str()];
                let body = parts.iter().filter(|p| !p.is_empty()).copied().collect::<Vec<_>>().join("\n");
                ("OptimaError", e.code.clone(), body)
            }
            Error::Other(_) => ("Error", String::new(), text.clone()),
        };
        Self::assemble(type_name, message.trim().to_string(), native, error_code, String::new(), body)
    }

    /// The `error` field of a log line, with its `error_code` and `location` fields when it had them.
    pub fn from_log(error: &str, error_code: &str, location: &str) -> Self {
        let first = error.lines().next().unwrap_or_default();
        let (message, native) = split_os_error(first);
        Self::assemble("", message.trim().to_string(), native, error_code.into(), location.into(), error.into())
    }

    /// A panic, as the hook that writes fatal.json sees it.
    pub fn from_panic(message: &str, location: &str) -> Self {
        Self::assemble("panic", message.into(), None, String::new(), location.into(), format!("panicked at {location}:\n{message}"))
    }

    fn assemble(type_name: &str, message: String, native: Option<i32>, error_code: String, top_frame: String, body: String) -> Self {
        let native_error_text = native.map(describe_native).unwrap_or_default();
        let full_text = match native {
            Some(code) => format!("Win32 {code}: {native_error_text}\n{body}"),
            None => body,
        };
        Self { type_name: type_name.into(), message, native_error_code: native, native_error_text, error_code, top_frame, full_text }
    }

    /// One line for a log row: type, message, and the native error when there is one.
    pub fn summary(&self) -> String {
        let head = if self.type_name.is_empty() { self.message.clone() } else { format!("{}: {}", self.type_name, self.message) };
        match self.native_error_code {
            None => head,
            // A message that is already Windows' own text does not need it said twice.
            Some(code) if self.native_error_text.is_empty() || crate::text::contains_ignore_case(&self.message, &self.native_error_text) => {
                format!("{head} (Win32 {code})")
            }
            Some(code) => format!("{head} (Win32 {code}: {})", self.native_error_text),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::error::UserFriendlyError;

    /// A failed Windows call as the platform crate reports one: its own words, then the code as
    /// `io::Error` writes it.
    pub fn win32(code: i32, message: &str) -> Error {
        Error::other(format!("{message} (os error {code})"))
    }

    /// Windows' text for a code is localized, so the tests ask Windows rather than quote it.
    fn windows_text_for(code: i32) -> String {
        describe_native(code)
    }

    #[test]
    fn a_failed_windows_call_keeps_its_code_and_windows_own_text() {
        let detail = ExceptionDetail::capture(&win32(2, "PowerSetActiveScheme(8c5e7fda) failed"));

        assert_eq!(detail.type_name, "Error");
        assert_eq!(detail.native_error_code, Some(2));
        assert_eq!(detail.native_error_text, windows_text_for(2));
        assert_eq!(detail.summary(), format!("Error: PowerSetActiveScheme(8c5e7fda) failed (Win32 2: {})", windows_text_for(2)));
        assert!(detail.full_text.starts_with(&format!("Win32 2: {}", windows_text_for(2))));
        assert!(detail.full_text.contains("PowerSetActiveScheme(8c5e7fda) failed"));
    }

    #[test]
    fn a_message_that_is_already_windows_own_text_is_not_said_twice() {
        let error = std::io::Error::from_raw_os_error(5);
        let message = split_os_error(&error.to_string()).0.trim().to_string();

        let detail = ExceptionDetail::capture(&Error::Io(error));

        assert_eq!(detail.summary(), format!("IoError: {message} (Win32 5)"));
    }

    #[test]
    fn the_native_code_is_found_behind_a_wrapper() {
        let inner = std::io::Error::from_raw_os_error(5);
        let detail = ExceptionDetail::capture(&Error::other(format!("Could not switch the plan: {inner}")));

        // The row names what was reported; the code comes from the call underneath it.
        assert_eq!(detail.type_name, "Error");
        assert_eq!(detail.native_error_code, Some(5));
        assert!(detail.summary().starts_with("Error: Could not switch the plan"));
        assert!(detail.summary().contains("(Win32 5"));
    }

    #[test]
    fn an_optima_error_keeps_its_code() {
        let detail = ExceptionDetail::capture(&Error::optima(UserFriendlyError::new(
            "VDD_NO_DISPLAY",
            "The virtual display did not appear",
            "It never attached.",
            &[],
        )));

        assert_eq!(detail.error_code, "VDD_NO_DISPLAY");
        assert_eq!(detail.message, "The virtual display did not appear");
        assert_eq!(detail.native_error_code, None);
    }

    #[test]
    fn an_ordinary_error_has_no_native_part() {
        let detail = ExceptionDetail::capture(&Error::other("boom"));

        assert_eq!(detail.native_error_code, None);
        assert_eq!(detail.native_error_text, "");
        assert_eq!(detail.summary(), "Error: boom");
        assert!(detail.full_text.starts_with("boom"));
    }

    #[test]
    fn an_error_read_back_from_the_log_keeps_its_code_and_where_it_came_from() {
        let detail = ExceptionDetail::from_log("the table is locked (os error 33)\nsecond line", "SESSION_NOT_SAVED", "src/store.rs:12");

        assert_eq!(detail.message, "the table is locked");
        assert_eq!(detail.native_error_code, Some(33));
        assert_eq!((detail.error_code.as_str(), detail.top_frame.as_str()), ("SESSION_NOT_SAVED", "src/store.rs:12"));
        assert!(detail.summary().starts_with("the table is locked (Win32 33"));
        assert!(detail.full_text.ends_with("second line"));
    }
}
