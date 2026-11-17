//! The look's pure math (Optima.Core.Theming): accent colours, the motion vocabulary, and the
//! timelines of the BOOST dial, the backdrop pools and the splash, as functions of time so the
//! UI only draws.

pub mod accent;
pub mod boost_dial;
pub mod motion;
pub mod motion_policy;
pub mod pools;
pub mod splash;

/// C#'s `Math.Round`: halves go to the even neighbour.
fn round(x: f64) -> f64 {
    x.round_ties_even()
}
