//! Microsoft Defender's state as Windows Security reports it (MSFT_MpComputerStatus).

use serde::Deserialize;
use wmi::WMIConnection;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct MpComputerStatus {
    real_time_protection_enabled: Option<bool>,
    #[serde(rename = "AMRunningMode")]
    am_running_mode: Option<String>,
}

impl MpComputerStatus {
    /// Another antivirus puts Defender in a passive mode, where it scans nothing as files run.
    fn scanning(&self) -> Option<bool> {
        Some(self.real_time_protection_enabled? && self.am_running_mode.as_deref().is_none_or(|mode| mode == "Normal"))
    }
}

/// Defender is the antivirus in charge and real-time protection is on. None when Windows does not say.
pub fn real_time_protection_on() -> Option<bool> {
    WMIConnection::with_namespace_path(r"root\Microsoft\Windows\Defender")
        .and_then(|c| c.raw_query::<MpComputerStatus>("SELECT RealTimeProtectionEnabled, AMRunningMode FROM MSFT_MpComputerStatus"))
        .ok()?
        .first()?
        .scanning()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(enabled: Option<bool>, mode: Option<&str>) -> MpComputerStatus {
        MpComputerStatus { real_time_protection_enabled: enabled, am_running_mode: mode.map(String::from) }
    }

    #[test]
    fn only_an_active_defender_with_real_time_protection_counts() {
        assert_eq!(status(Some(true), Some("Normal")).scanning(), Some(true));
        assert_eq!(status(Some(true), None).scanning(), Some(true));
        assert_eq!(status(Some(false), Some("Normal")).scanning(), Some(false));
        assert_eq!(status(Some(true), Some("Passive Mode")).scanning(), Some(false));
        assert_eq!(status(None, Some("Normal")).scanning(), None);
    }

    #[test]
    fn this_pc_answers_without_failing() {
        let _ = real_time_protection_on();
    }
}
