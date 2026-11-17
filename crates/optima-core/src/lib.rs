//! Optima's platform-free core: models, configuration and the logic of the 0.8.8 Optima.Core
//! assembly, reading and writing the same files byte for byte.

pub mod abstractions;
pub mod boost;
pub mod configuration;
pub mod crashes;
pub mod detection;
pub mod discord;
pub mod error;
pub mod exports;
pub mod health;
pub mod ipc;
pub mod json;
pub mod launch;
pub mod linking;
pub mod models;
pub mod monitoring;
pub mod net;
pub mod network;
pub mod news;
pub mod protection;
pub mod recovery;
pub mod session_store;
pub mod statistics;
pub mod stats;
pub mod text;
pub mod theming;
pub mod updates;

pub use error::{Cancel, Error, Result};
