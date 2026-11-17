//! Optima.Core.Boost: the arithmetic and the rules behind the BOOST page, kept apart from the
//! services that call Windows so they can be tested on any machine.

pub mod core_placement;
pub mod readout;
mod session_recorder;
pub mod standby_cleaner;
pub mod timer_resolution;

pub use session_recorder::*;
