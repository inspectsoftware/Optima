//! What C# threw: one error type for the core and the traits the platform implements, a
//! user-facing error record (UserFriendlyError / OptimaException), and cancellation.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

/// An error a user can be shown: a stable code, a title, an explanation and what to try.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserFriendlyError {
    pub code: String,
    pub title: String,
    pub explanation: String,
    pub suggested_fixes: Vec<String>,
    pub developer_details: String,
}

impl UserFriendlyError {
    pub fn new(code: &str, title: &str, explanation: &str, fixes: &[&str]) -> Self {
        Self {
            code: code.into(),
            title: title.into(),
            explanation: explanation.into(),
            suggested_fixes: fixes.iter().map(|f| f.to_string()).collect(),
            developer_details: String::new(),
        }
    }
}

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    /// The caller's `Cancel` was set.
    Cancelled,
    /// OptimaException: a failure with words for the user.
    Optima(Box<UserFriendlyError>),
    /// Anything else, with its message (an OS error, a parse failure).
    Other(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn other(message: impl Into<String>) -> Self {
        Self::Other(message.into())
    }

    pub fn optima(error: UserFriendlyError) -> Self {
        Self::Optima(Box::new(error))
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Io(e) => e.fmt(f),
            Self::Cancelled => f.write_str("The operation was cancelled."),
            Self::Optima(e) => f.write_str(&e.title),
            Self::Other(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

/// CancellationToken: cheap to clone, set once, checked by whoever waits.
#[derive(Debug, Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    /// `ThrowIfCancellationRequested`.
    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() { Err(Error::Cancelled) } else { Ok(()) }
    }

    /// Sleeps for `duration` in short steps; false when cancelled meanwhile.
    pub fn sleep(&self, duration: std::time::Duration) -> bool {
        let end = std::time::Instant::now() + duration;
        while !self.is_cancelled() {
            let now = std::time::Instant::now();
            if now >= end {
                return true;
            }
            std::thread::sleep((end - now).min(std::time::Duration::from_millis(50)));
        }
        false
    }
}

/// A System.Guid, written and read in its "D" form (lowercase, hyphenated) as .NET does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Guid(pub u128);

impl Guid {
    pub fn parse(text: &str) -> Option<Self> {
        let hex: String = text.trim().trim_matches(['{', '}']).chars().filter(|c| *c != '-').collect();
        let well_formed = hex.len() == 32 && text.trim().trim_matches(['{', '}']).len() == 36;
        if !well_formed {
            return None;
        }
        u128::from_str_radix(&hex, 16).ok().map(Self)
    }

    /// From the GUID struct Windows hands out (Data1..Data4).
    pub fn from_fields(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> Self {
        Self(((d1 as u128) << 96) | ((d2 as u128) << 80) | ((d3 as u128) << 64) | u64::from_be_bytes(d4) as u128)
    }

    pub fn fields(&self) -> (u32, u16, u16, [u8; 8]) {
        ((self.0 >> 96) as u32, (self.0 >> 80) as u16, (self.0 >> 64) as u16, (self.0 as u64).to_be_bytes())
    }
}

impl std::fmt::Display for Guid {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let h = format!("{:032x}", self.0);
        write!(f, "{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
    }
}

impl Serialize for Guid {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Guid {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        Guid::parse(&text).ok_or_else(|| serde::de::Error::custom(format!("not a GUID: {text}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guids_round_trip_in_their_d_form() {
        let g = Guid::parse("8C5E7FDA-E8BF-4A96-9A85-A6E23A8C635C").unwrap();
        assert_eq!(g.to_string(), "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c");
        let (a, b, c, d) = g.fields();
        assert_eq!(Guid::from_fields(a, b, c, d), g);
        assert_eq!((a, b, c), (0x8c5e7fda, 0xe8bf, 0x4a96));
        assert_eq!(Guid::parse("not-a-guid"), None);
        assert_eq!(Guid::parse("8c5e7fdae8bf4a969a85a6e23a8c635c"), None);
    }

    #[test]
    fn cancel_wakes_a_sleeper() {
        let c = Cancel::new();
        assert!(c.check().is_ok());
        let c2 = c.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(30));
            c2.cancel();
        });
        assert!(!c.sleep(std::time::Duration::from_secs(5)));
        assert!(matches!(c.check(), Err(Error::Cancelled)));
    }
}
