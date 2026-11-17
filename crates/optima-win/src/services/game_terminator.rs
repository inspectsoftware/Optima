//! WindowsGameTerminator, the kill switch: terminates every process matching the emulator patterns
//! (the Android VM hosting the game), tree included, without confirmation or grace.

use optima_core::abstractions::{GameKillResult, GameTerminator};
use optima_core::detection::{RulesProvider, matches_any, rule_patterns};
use optima_core::error::Result;
use optima_core::models::DetectionRules;
use tracing::{info, warn};

use crate::native::process;

pub struct WindowsGameTerminator {
    rules: RulesProvider,
}

impl WindowsGameTerminator {
    pub fn new(rules: RulesProvider) -> Self {
        Self { rules }
    }
}

impl GameTerminator for WindowsGameTerminator {
    fn kill_game(&self) -> Result<GameKillResult> {
        let rules = (self.rules)()?;
        let patterns = rule_patterns(&rules.emulator_process_patterns, &DetectionRules::default().emulator_process_patterns);
        let (mut killed, mut failed) = (Vec::new(), 0);
        for entry in process::entries().into_iter().filter(|e| matches_any(&e.name, &patterns)) {
            let label = format!("{} (pid {})", entry.name, entry.id);
            match process::kill_tree(entry.id) {
                Ok(handle) => {
                    process::wait_for_exit(*handle, 3000);
                    info!(process = label, "Killed game process tree");
                    killed.push(label);
                }
                Err(e) => {
                    failed += 1;
                    warn!(name = entry.name, error = %e, "Could not kill process");
                }
            }
        }
        Ok(if !killed.is_empty() {
            GameKillResult { killed: true, message: format!("killed {}", killed.join(", ")) }
        } else {
            let message = if failed > 0 { "kill failed. See the log on the Debug page." } else { "game not running" };
            GameKillResult { killed: false, message: message.into() }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn nothing_matching_means_the_game_is_not_running() {
        let rules = DetectionRules { emulator_process_patterns: vec!["^optima-no-such-emulator$".into()], ..Default::default() };
        let terminator = WindowsGameTerminator::new(Arc::new(move || Ok(rules.clone())));
        let result = terminator.kill_game().unwrap();
        assert_eq!(result, GameKillResult { killed: false, message: "game not running".into() });
    }
}
