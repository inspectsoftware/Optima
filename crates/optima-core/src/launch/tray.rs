//! When the main window hides to the tray during a game session and when it comes back
//! (TrayVisibilityPolicy.cs).

use super::LaunchPhase;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayWindowAction {
    None,
    Hide,
    Restore,
}

#[derive(Debug, Default)]
pub struct TrayVisibilityPolicy {
    auto_hidden: bool,
}

impl TrayVisibilityPolicy {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn on_phase(&mut self, phase: LaunchPhase) -> TrayWindowAction {
        if phase == LaunchPhase::Monitoring && !self.auto_hidden {
            self.auto_hidden = true;
            return TrayWindowAction::Hide;
        }
        if matches!(phase, LaunchPhase::Completed | LaunchPhase::Failed) && self.auto_hidden {
            self.auto_hidden = false;
            return TrayWindowAction::Restore;
        }
        TrayWindowAction::None
    }

    pub fn on_manual_show(&mut self) {
        self.auto_hidden = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_when_the_game_starts_running() {
        let mut policy = TrayVisibilityPolicy::new();
        assert_eq!(policy.on_phase(LaunchPhase::Validating), TrayWindowAction::None);
        assert_eq!(policy.on_phase(LaunchPhase::WaitingForGame), TrayWindowAction::None);
        assert_eq!(policy.on_phase(LaunchPhase::Monitoring), TrayWindowAction::Hide);
    }

    #[test]
    fn hides_only_once_per_session() {
        let mut policy = TrayVisibilityPolicy::new();
        assert_eq!(policy.on_phase(LaunchPhase::Monitoring), TrayWindowAction::Hide);
        assert_eq!(policy.on_phase(LaunchPhase::Monitoring), TrayWindowAction::None);
    }

    #[test]
    fn restores_at_session_end_after_an_automatic_hide() {
        for end in [LaunchPhase::Completed, LaunchPhase::Failed] {
            let mut policy = TrayVisibilityPolicy::new();
            policy.on_phase(LaunchPhase::Monitoring);
            assert_eq!(policy.on_phase(end), TrayWindowAction::Restore);
        }
    }

    #[test]
    fn does_not_restore_when_the_window_was_never_hidden() {
        for end in [LaunchPhase::Completed, LaunchPhase::Failed] {
            assert_eq!(TrayVisibilityPolicy::new().on_phase(end), TrayWindowAction::None);
        }
    }

    #[test]
    fn does_not_restore_after_the_user_showed_the_window_themselves() {
        let mut policy = TrayVisibilityPolicy::new();
        policy.on_phase(LaunchPhase::Monitoring);
        policy.on_manual_show();
        assert_eq!(policy.on_phase(LaunchPhase::Completed), TrayWindowAction::None);
    }

    #[test]
    fn a_new_session_hides_again_after_a_manual_show() {
        let mut policy = TrayVisibilityPolicy::new();
        policy.on_phase(LaunchPhase::Monitoring);
        policy.on_manual_show();
        policy.on_phase(LaunchPhase::Completed);
        assert_eq!(policy.on_phase(LaunchPhase::Monitoring), TrayWindowAction::Hide);
    }
}
