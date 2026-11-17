//! Whether this PC offers the power plan the selected profile asks for (PowerPlanCheck.cs). A
//! launch finds this out too, and carries on without the plan; the check says it before the
//! launch, so the notice after a session is not the first the player hears of it.

use std::sync::Arc;

use crate::abstractions::{DiagnosticCheck, PowerProfileService, check_scope};
use crate::error::{Cancel, Guid, Result};
use crate::models::{DiagnosticResult, DiagnosticStatus, LaunchProfile, PowerPlanKind, PowerScheme};
use crate::text;

/// The selected profile, as `ProfileService.GetProfileAsync(settings.SelectedProfileName)` gives it.
pub type SelectedProfile = Box<dyn Fn() -> Result<LaunchProfile> + Send + Sync>;

pub struct PowerPlanCheck {
    selected_profile: SelectedProfile,
    power: Arc<dyn PowerProfileService>,
}

impl PowerPlanCheck {
    pub fn new(selected_profile: SelectedProfile, power: Arc<dyn PowerProfileService>) -> Self {
        Self { selected_profile, power }
    }

    fn describe(kind: PowerPlanKind) -> &'static str {
        match kind {
            PowerPlanKind::HighPerformance => "High performance",
            PowerPlanKind::UltimatePerformance => "Ultimate Performance",
            other => other.name(),
        }
    }

    fn result(&self, status: DiagnosticStatus, reason: String) -> DiagnosticResult {
        DiagnosticResult { reason, issue_code: Some("POWER_PLAN_UNAVAILABLE".into()), ..DiagnosticResult::new(self.name(), status) }
    }
}

impl DiagnosticCheck for PowerPlanCheck {
    fn name(&self) -> &str {
        "Power Plan"
    }
    fn order(&self) -> i32 {
        45
    }
    fn scope(&self) -> u8 {
        check_scope::STARTUP | check_scope::PREFLIGHT
    }

    fn run(&self, _cancel: &Cancel) -> Result<DiagnosticResult> {
        let profile = (self.selected_profile)()?;
        let kind = profile.performance.power_plan;
        if kind == PowerPlanKind::Unchanged {
            return Ok(self.result(DiagnosticStatus::Pass, format!("The profile {} leaves the power plan as it is.", profile.name)));
        }

        let listed = self.power.list_schemes()?;
        if let Some(plan) = resolve_nearest(kind, &listed) {
            let name = listed.iter().find(|s| s.id == plan).map_or("", |s| s.name.as_str());
            return Ok(self.result(DiagnosticStatus::Pass, format!("The profile {} asks for {}; this PC offers {name}.", profile.name, Self::describe(kind))));
        }

        if kind == PowerPlanKind::UltimatePerformance {
            // Only trying tells whether Windows will accept and list a copy of the plan, and trying
            // changes the power settings. That belongs to a launch, not to a background check.
            return Ok(DiagnosticResult {
                reason: "Ultimate Performance is not listed yet. Optima adds its own copy at launch where Windows allows one.".into(),
                ..DiagnosticResult::new(self.name(), DiagnosticStatus::Pass)
            });
        }

        let names = if listed.is_empty() { "none".to_string() } else { listed.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", ") };
        Ok(DiagnosticResult {
            recommended_fix: "Nothing needs repairing: the game starts on the plan that is already active. A profile whose power plan is Unchanged stops the notice.".into(),
            ..self.result(
                DiagnosticStatus::Warning,
                format!("The profile {} asks for the {} power plan, which this PC does not offer. It lists: {names}.", profile.name, Self::describe(kind)),
            )
        })
    }
}

/// PowerPlanPolicy.ResolveNearest (Launch/PowerPlanPolicy.cs), which belongs to the launch module:
/// the listed plan for the choice, or where Ultimate Performance cannot be had, High performance.
/// Only a plan Windows lists can be the answer.
pub fn resolve_nearest(kind: PowerPlanKind, listed: &[PowerScheme]) -> Option<Guid> {
    resolve(kind, listed).or_else(|| (kind == PowerPlanKind::UltimatePerformance).then(|| resolve(PowerPlanKind::HighPerformance, listed)).flatten())
}

pub fn resolve(kind: PowerPlanKind, listed: &[PowerScheme]) -> Option<Guid> {
    let guid = |text| Guid::parse(text).expect("well-known power plan GUID");
    let by_id = |id: Guid| listed.iter().any(|s| s.id == id).then_some(id);
    match kind {
        PowerPlanKind::Balanced => by_id(guid("381b4222-f694-41f0-9685-ff5bb260df2e")),
        // A vendor's own high performance plan carries another GUID; its name is all there is to go on.
        PowerPlanKind::HighPerformance => by_id(guid("8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c"))
            .or_else(|| listed.iter().find(|s| text::contains_ignore_case(&s.name, "high performance")).map(|s| s.id)),
        PowerPlanKind::UltimatePerformance => {
            by_id(guid("e9a42b02-d5df-448d-aa00-03f14749eb61")).or_else(|| by_id(guid("0b71a3c5-6d2e-4f0a-9c1b-5e8f2a7d4c10")))
        }
        PowerPlanKind::Unchanged => None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::configuration::store::tests::TempDir;
    use crate::configuration::{AppPaths, JsonStore, ProfileService, SettingsService};
    use crate::models::AppSettings;

    struct FakePower {
        listed: Mutex<Vec<PowerScheme>>,
    }

    impl PowerProfileService for FakePower {
        fn active_scheme(&self) -> Result<Guid> {
            Ok(Guid::parse("381b4222-f694-41f0-9685-ff5bb260df2e").unwrap())
        }
        fn scheme_name(&self, _scheme: Guid) -> Result<String> {
            Ok("Balanced".into())
        }
        fn list_schemes(&self) -> Result<Vec<PowerScheme>> {
            Ok(self.listed.lock().unwrap().clone())
        }
        fn apply(&self, _kind: PowerPlanKind) -> Result<Guid> {
            unreachable!("a check never changes the plan")
        }
        fn restore(&self, _previous_scheme: Guid) -> Result<()> {
            unreachable!("a check never changes the plan")
        }
    }

    /// Balanced is all the fake lists, as a Modern Standby PC without vendor plans would.
    fn balanced_only() -> Arc<FakePower> {
        Arc::new(FakePower {
            listed: Mutex::new(vec![PowerScheme { id: Guid::parse("381b4222-f694-41f0-9685-ff5bb260df2e").unwrap(), name: "Balanced".into() }]),
        })
    }

    fn power_plan_for(dir: &TempDir, profile_name: &str, power: Arc<FakePower>) -> DiagnosticResult {
        let paths = AppPaths::new(&dir.0);
        paths.ensure_created().unwrap();
        let store = JsonStore::new();
        SettingsService::new(&paths, &store).save(AppSettings { selected_profile_name: profile_name.into(), ..Default::default() }).unwrap();
        let root = dir.0.clone();
        let selected: SelectedProfile = Box::new(move || {
            let (paths, store) = (AppPaths::new(&root), JsonStore::new());
            let settings = SettingsService::new(&paths, &store).get()?;
            Ok(ProfileService::new(&paths, &store).profile(&settings.selected_profile_name)?)
        });
        PowerPlanCheck::new(selected, power).run(&Cancel::new()).unwrap()
    }

    #[test]
    fn a_pc_without_the_plan_a_profile_asks_for_is_told_before_the_launch() {
        let dir = TempDir::new("checks");

        let result = power_plan_for(&dir, "Competitive", balanced_only());

        assert_eq!(result.status, DiagnosticStatus::Warning);
        assert_eq!(result.issue_code.as_deref(), Some("POWER_PLAN_UNAVAILABLE"));
        assert!(result.reason.contains("Competitive"));
        assert!(result.reason.contains("High performance"));
        assert!(result.reason.contains("It lists: Balanced"));
    }

    #[test]
    fn a_plan_the_pc_offers_passes_and_closes_the_issue() {
        let dir = TempDir::new("checks");
        let power = balanced_only();
        power.listed.lock().unwrap().push(PowerScheme { id: Guid::parse("8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c").unwrap(), name: "High performance".into() });

        let result = power_plan_for(&dir, "Competitive", power);

        assert_eq!(result.status, DiagnosticStatus::Pass);
        assert_eq!(result.issue_code.as_deref(), Some("POWER_PLAN_UNAVAILABLE"));
    }

    #[test]
    fn a_profile_that_leaves_the_plan_alone_passes() {
        let dir = TempDir::new("checks");

        let result = power_plan_for(&dir, "Default", balanced_only());

        assert_eq!(result.status, DiagnosticStatus::Pass);
        assert_eq!(result.issue_code.as_deref(), Some("POWER_PLAN_UNAVAILABLE"));
    }

    #[test]
    fn a_vendor_plan_named_high_performance_stands_in_and_ultimate_falls_back_to_it() {
        let vendor = PowerScheme { id: Guid(7), name: "ACME High Performance".into() };
        assert_eq!(resolve_nearest(PowerPlanKind::HighPerformance, std::slice::from_ref(&vendor)), Some(Guid(7)));
        assert_eq!(resolve_nearest(PowerPlanKind::UltimatePerformance, std::slice::from_ref(&vendor)), Some(Guid(7)));
        assert_eq!(resolve_nearest(PowerPlanKind::Balanced, &[vendor]), None);
    }
}
