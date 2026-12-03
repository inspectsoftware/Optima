//! Optima's Windows side: the platform traits of `optima_core::abstractions` implemented on Win32
//! (ports of Optima.Platform.Windows, Optima.Driver and the Windows parts of Optima.Monitoring).
//!
//! Tests that would change this PC (display modes, power plans, the registry, devices) are
//! `#[ignore]`: run them only on purpose.
#![cfg(windows)]

pub mod defender;
pub mod driver;
pub mod elevation;
pub mod launchers;
pub mod monitoring;
pub mod native;
pub mod pnp;
pub mod probes;
pub mod services;
#[cfg(test)]
mod test_fakes;
