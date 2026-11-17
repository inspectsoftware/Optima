//! Optima.Core.Detection: finding Google Play Games, the game and the bundled driver package.

pub mod driver_package;
pub mod engine;
pub mod inf;
pub mod vdd_root_nodes;

use std::sync::Arc;

use crate::error::Result;
use crate::models::DetectionRules;

pub use engine::{GameDetectionEngine, matches_any, rule_pattern, rule_patterns};
pub use inf::{Architecture, InfInfo};

/// detection.json as SettingsService reads it (the C# `Func<CancellationToken, Task<DetectionRules>>`).
pub type RulesProvider = Arc<dyn Fn() -> Result<DetectionRules> + Send + Sync>;
