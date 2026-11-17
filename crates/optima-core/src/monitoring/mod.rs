//! Optima.Core.Monitoring: game presence, the match line from GPG's logcat, and the Discord card.

pub mod composer;
pub mod match_log;
pub mod presence;

pub use composer::{PlayerSeasonBadge, PresenceCard, compose};
pub use match_log::{MatchLogTailer, MatchMode, MatchPhase, MatchState};
pub use presence::{GameExit, GamePresence, GamePresenceService, PresenceChange};
