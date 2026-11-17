//! WindowsPowerProfileService: the active power plan through powrprof.dll (no elevation required).

use optima_core::abstractions::PowerProfileService;
use optima_core::error::{Guid, Result};
use optima_core::health::checks::power_plan::{resolve, resolve_nearest};
use optima_core::models::{PowerPlanKind, PowerScheme};
use tracing::{info, warn};

use crate::native::{friendly, power};

#[derive(Default)]
pub struct WindowsPowerProfileService;

impl WindowsPowerProfileService {
    pub fn new() -> Self {
        Self
    }
}

fn describe(kind: PowerPlanKind) -> String {
    match kind {
        PowerPlanKind::HighPerformance => "High performance".into(),
        PowerPlanKind::UltimatePerformance => "Ultimate Performance".into(),
        other => format!("{other:?}"),
    }
}

/// The plan to activate for the choice, taken from what Windows lists. A choice this PC does not
/// offer is a typed error with the listed plans in it, never a guess at a well-known GUID.
fn resolve_listed(kind: PowerPlanKind) -> Result<Guid> {
    let listed = power::list_schemes();
    if let Some(exact) = resolve(kind, &listed) {
        return Ok(exact);
    }
    if kind == PowerPlanKind::UltimatePerformance {
        if power::try_create_ultimate_performance() {
            return Ok(power::OPTIMA_ULTIMATE_PERFORMANCE);
        }
        if let Some(nearest) = resolve_nearest(kind, &listed) {
            info!(plan = power::friendly_name(nearest), "Ultimate Performance is not offered on this PC; using another plan instead");
            return Ok(nearest);
        }
    }
    let names = if listed.is_empty() { "none".into() } else { listed.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", ") };
    Err(friendly(
        "POWER_PLAN_UNAVAILABLE",
        "This PC does not offer that power plan",
        &format!(
            "The profile asks for the {} power plan and Windows does not list it on this PC. The plans it lists are: {names}. The plan that was active before is still active.",
            describe(kind)
        ),
        "",
        &[
            "Nothing needs repairing: the session runs on the plan that is already active",
            "To stop the notice, use a profile whose power plan is Unchanged; the Performance page can save a copy of this one",
            "A PC with Modern Standby only offers Balanced and its vendor's own plans; that is Windows, not a fault",
        ],
    ))
}

impl PowerProfileService for WindowsPowerProfileService {
    fn active_scheme(&self) -> Result<Guid> {
        power::active_scheme()
    }

    fn scheme_name(&self, scheme: Guid) -> Result<String> {
        Ok(power::friendly_name(scheme))
    }

    fn list_schemes(&self) -> Result<Vec<PowerScheme>> {
        Ok(power::list_schemes())
    }

    fn apply(&self, kind: PowerPlanKind) -> Result<Guid> {
        let previous = power::active_scheme()?;
        if kind == PowerPlanKind::Unchanged {
            return Ok(previous);
        }
        let target = resolve_listed(kind)?;
        if target == previous {
            return Ok(previous);
        }
        if let Err(e) = power::set_active_scheme(target) {
            return Err(friendly(
                "POWER_PLAN_REFUSED",
                "Windows refused the power plan change",
                &format!(
                    "Windows lists the {} plan on this PC but would not make it active. The plan that was active before is still active.",
                    power::friendly_name(target)
                ),
                e.to_string(),
                &[
                    "Check whether a company policy or a vendor power tool manages the power plan on this PC",
                    "Switch to the plan once in Windows' own power settings to see whether Windows allows it at all",
                    "To stop the notice, use a profile whose power plan is Unchanged; the Performance page can save a copy of this one",
                ],
            ));
        }
        // Not an error: the switch was asked for, so the caller must still get the previous plan
        // to put back, whatever Windows made of the request.
        let active = power::active_scheme()?;
        if active != target {
            warn!(plan = power::friendly_name(target), %target, active = power::friendly_name(active), "Windows accepted the plan switch and kept another plan active");
        } else {
            info!(plan = power::friendly_name(target), %target, %previous, "Power plan switched");
        }
        Ok(previous)
    }

    fn restore(&self, previous_scheme: Guid) -> Result<()> {
        power::set_active_scheme(previous_scheme)?;
        info!(plan = power::friendly_name(previous_scheme), "Power plan restored");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unchanged_hands_back_the_active_plan_and_touches_nothing() {
        let service = WindowsPowerProfileService::new();
        let active = service.active_scheme().unwrap();
        assert_eq!(service.apply(PowerPlanKind::Unchanged).unwrap(), active);
        assert!(service.list_schemes().unwrap().iter().any(|s| s.id == active));
        assert!(!service.scheme_name(active).unwrap().is_empty());
    }

    #[test]
    #[ignore = "switches this PC's power plan to High performance and back"]
    fn a_plan_switch_is_put_back_as_found() {
        let service = WindowsPowerProfileService::new();
        let before = service.active_scheme().unwrap();
        let previous = service.apply(PowerPlanKind::HighPerformance).unwrap();
        service.restore(previous).unwrap();
        assert_eq!(previous, before);
        assert_eq!(service.active_scheme().unwrap(), before);
    }
}
