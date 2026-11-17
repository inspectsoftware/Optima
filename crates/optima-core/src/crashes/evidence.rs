//! What the logcat tail says about how the game ended (CrashEvidence.cs): a pure extraction of the
//! crash-relevant lines.

use crate::text;

const FATAL_MARKERS: [&str; 5] = ["FATAL EXCEPTION", "Fatal signal", "ANR in", "tombstone", "beginning of crash"];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CrashEvidence {
    pub fatal_seen: bool,
    pub force_stop_seen: bool,
    pub excerpt_lines: Vec<String>,
}

impl CrashEvidence {
    /// The game's own lines and every fatal marker, the newest `max_excerpt_lines` of them (the C#
    /// default is 120).
    pub fn extract(lines: &[String], game_package_id: &str, max_excerpt_lines: usize) -> Self {
        let mut evidence = Self::default();
        for line in lines {
            let is_game_line = text::contains_ignore_case(line, game_package_id);
            let is_fatal = FATAL_MARKERS.iter().any(|m| text::contains_ignore_case(line, m));
            evidence.fatal_seen |= is_fatal;
            if is_game_line && text::contains_ignore_case(line, "Force stopping") {
                evidence.force_stop_seen = true;
            }
            if is_game_line || is_fatal {
                evidence.excerpt_lines.push(line.clone());
            }
        }
        let excess = evidence.excerpt_lines.len().saturating_sub(max_excerpt_lines);
        evidence.excerpt_lines.drain(..excess);
        evidence
    }

    /// A game exit is captured only when a real failure marker is present.
    pub fn should_capture(&self) -> bool {
        self.fatal_seen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PACKAGE: &str = "com.criticalforceentertainment.criticalops";

    #[test]
    fn a_fatal_exception_is_detected_and_excerpted() {
        let tail = vec![
            format!("08-30 01:00:00.000  427  467 I ActivityManager: Start proc 1944:{PACKAGE}/u0a52"),
            "08-30 01:05:00.000 1944 1944 E AndroidRuntime: FATAL EXCEPTION: main".into(),
            "08-30 01:05:00.001 1944 1944 E AndroidRuntime: java.lang.OutOfMemoryError".into(),
            format!("08-30 01:05:00.100  427  467 I ActivityManager: Process {PACKAGE} has died"),
            "08-30 01:05:01.000  123  456 I SomethingElse: unrelated noise".into(),
        ];

        let evidence = CrashEvidence::extract(&tail, PACKAGE, 120);

        assert!(evidence.fatal_seen);
        assert!(evidence.should_capture());
        assert!(evidence.excerpt_lines.iter().any(|l| l.contains("FATAL EXCEPTION")));
        assert!(evidence.excerpt_lines.iter().any(|l| l.contains("has died")));
        assert!(!evidence.excerpt_lines.iter().any(|l| l.contains("unrelated noise")));
    }

    #[test]
    fn a_quiet_exit_produces_no_capture() {
        let tail = vec![
            format!("08-30 01:00:00.000  427  467 I ActivityManager: Start proc 1944:{PACKAGE}/u0a52"),
            format!("08-30 01:20:00.000 1026 1180 I LaunchGamePcsHandler: Force stopping {PACKAGE}"),
            format!("08-30 01:20:00.100  427 1123 I ActivityManager: Force stopping {PACKAGE} appid=10052"),
        ];

        let evidence = CrashEvidence::extract(&tail, PACKAGE, 120);

        assert!(!evidence.fatal_seen);
        assert!(evidence.force_stop_seen);
        assert!(!evidence.should_capture());
    }

    #[test]
    fn an_empty_tail_is_harmless() {
        let evidence = CrashEvidence::extract(&[], PACKAGE, 120);
        assert_eq!(evidence, CrashEvidence::default());
        assert!(!evidence.should_capture());
    }

    #[test]
    fn the_excerpt_is_capped() {
        let tail: Vec<String> = (0..500).map(|i| format!("08-30 01:00:{:02}.000 1944 1944 I {PACKAGE}: line {i}", i % 60)).collect();

        let evidence = CrashEvidence::extract(&tail, PACKAGE, 100);

        assert_eq!(evidence.excerpt_lines.len(), 100);
        assert!(evidence.excerpt_lines.last().unwrap().ends_with("line 499"));
    }
}
