//! WindowsPlatformControl: Google Play Games' processes, found by name and by the folder they run from.

use std::sync::Arc;

use optima_core::abstractions::{GameDetector, PlatformControl};
use optima_core::detection::{RulesProvider, matches_any, rule_patterns};
use optima_core::error::Result;
use optima_core::models::DetectionRules;
use optima_core::text;
use regex::Regex;
use tracing::debug;

use crate::launchers::shell_execute;
use crate::native::{expand_environment, process};

pub struct WindowsPlatformControl {
    detector: Arc<dyn GameDetector>,
    rules: RulesProvider,
}

impl WindowsPlatformControl {
    pub fn new(detector: Arc<dyn GameDetector>, rules: RulesProvider) -> Self {
        Self { detector, rules }
    }

    /// The folders Google Play Games can run from: the known ones, the manual one, the detected one.
    fn platform_roots(&self, rules: &DetectionRules) -> Result<Vec<String>> {
        let mut roots: Vec<String> = rules.known_install_folders.iter().map(|f| expand_environment(f)).collect();
        if let Some(manual) = rules.manual_install_path.as_deref().filter(|m| !m.trim().is_empty()) {
            roots.push(expand_environment(manual));
        }
        if let Some(platform) = self.detector.detect_platform()?
            && let Some((dir, _)) = platform.bootstrapper_path.rsplit_once('\\')
            && !dir.is_empty()
        {
            roots.push(dir.to_string());
        }
        Ok(roots)
    }

    /// The ids of the platform's processes running now.
    fn platform_processes(&self) -> Result<Vec<i32>> {
        let rules = (self.rules)()?;
        let roots = self.platform_roots(&rules)?;
        let defaults = DetectionRules::default();
        let platform = rule_patterns(&rules.platform_process_patterns, &defaults.platform_process_patterns);
        let emulator = rule_patterns(&rules.emulator_process_patterns, &defaults.emulator_process_patterns);
        Ok(process::running().into_iter().filter(|(id, name)| is_platform_process(*id, name, &platform, &emulator, &roots)).map(|(id, _)| id).collect())
    }
}

/// The patterns include names as common as "client" and "Service", so a name match alone is not
/// enough: the executable also has to live under a Google Play Games folder. A process whose path
/// cannot be read is left alone.
fn is_platform_process(id: i32, name: &str, platform: &[Regex], emulator: &[Regex], roots: &[String]) -> bool {
    if !matches_any(name, platform) && !matches_any(name, emulator) {
        return false;
    }
    let Some(path) = process::open_query(id).and_then(|h| process::image_path(*h)) else { return false };
    under_any(&path, roots)
}

fn under_any(path: &str, roots: &[String]) -> bool {
    roots.iter().any(|root| {
        let prefix = format!("{}\\", root.trim_end_matches('\\'));
        path.len() >= prefix.len() && path.is_char_boundary(prefix.len()) && text::eq_ignore_case(&path[..prefix.len()], &prefix)
    })
}

impl PlatformControl for WindowsPlatformControl {
    fn count_running(&self) -> Result<i32> {
        Ok(self.platform_processes()?.len() as i32)
    }

    fn start(&self) -> Result<bool> {
        match self.detector.detect_platform()? {
            Some(p) if !p.bootstrapper_path.is_empty() => Ok(shell_execute(&p.bootstrapper_path, None).is_ok()),
            _ => Ok(false),
        }
    }

    fn stop(&self) -> Result<i32> {
        let mut killed = 0;
        for id in self.platform_processes()? {
            match process::kill_tree(id) {
                Ok(_) => killed += 1,
                Err(e) => debug!(pid = id, error = %e, "Could not kill a platform process"),
            }
        }
        Ok(killed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_path_under_a_platform_folder_counts() {
        let roots = vec![r"C:\Program Files\Google\Play Games\".to_string()];
        assert!(under_any(r"c:\program files\google\play games\current\client\client.exe", &roots));
        assert!(!under_any(r"C:\Program Files\Google\Play Games Extra\client.exe", &roots));
        assert!(!under_any(r"C:\Other\client.exe", &roots));
    }
}
