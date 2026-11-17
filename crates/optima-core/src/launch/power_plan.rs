//! Which listed power plan a profile's choice means on this PC (PowerPlanPolicy.cs). Only a plan
//! Windows lists can be the answer. A PC with Modern Standby lists Balanced and whatever its vendor
//! added, and hides High performance and Ultimate Performance: their well-known GUIDs still exist
//! there, but asking Windows to activate one fails, and that used to take the whole launch down.

use crate::error::Guid;
use crate::models::{PowerPlanKind, PowerScheme};
use crate::text;

pub const BALANCED: Guid = Guid(0x381b4222_f694_41f0_9685_ff5bb260df2e);
pub const HIGH_PERFORMANCE: Guid = Guid(0x8c5e7fda_e8bf_4a96_9a85_a6e23a8c635c);
pub const ULTIMATE_PERFORMANCE: Guid = Guid(0xe9a42b02_d5df_448d_aa00_03f14749eb61);

/// The one copy of Ultimate Performance Optima makes where Windows hides the built-in plan.
pub const OPTIMA_ULTIMATE_PERFORMANCE: Guid = Guid(0x0b71a3c5_6d2e_4f0a_9c1b_5e8f2a7d4c10);

fn by_id(listed: &[PowerScheme], id: Guid) -> Option<Guid> {
    listed.iter().any(|s| s.id == id).then_some(id)
}

/// The listed plan for the choice, or none when this PC does not list one. Unchanged has no plan
/// of its own and is none too.
pub fn resolve(kind: PowerPlanKind, listed: &[PowerScheme]) -> Option<Guid> {
    match kind {
        PowerPlanKind::Balanced => by_id(listed, BALANCED),
        // A vendor's own high performance plan carries another GUID; its name is all there is to go on.
        PowerPlanKind::HighPerformance => by_id(listed, HIGH_PERFORMANCE)
            .or_else(|| listed.iter().find(|s| text::contains_ignore_case(&s.name, "high performance")).map(|s| s.id)),
        PowerPlanKind::UltimatePerformance => by_id(listed, ULTIMATE_PERFORMANCE).or_else(|| by_id(listed, OPTIMA_ULTIMATE_PERFORMANCE)),
        PowerPlanKind::Unchanged => None,
    }
}

/// The choice itself, or the nearest plan this PC lists: where Ultimate Performance cannot be had,
/// High performance is the same intent one step down. Nothing stands in for the others.
pub fn resolve_nearest(kind: PowerPlanKind, listed: &[PowerScheme]) -> Option<Guid> {
    resolve(kind, listed).or_else(|| (kind == PowerPlanKind::UltimatePerformance).then(|| resolve(PowerPlanKind::HighPerformance, listed)).flatten())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scheme(id: Guid, name: &str) -> PowerScheme {
        PowerScheme { id, name: name.into() }
    }

    fn balanced() -> PowerScheme {
        scheme(BALANCED, "Balanced")
    }
    fn high() -> PowerScheme {
        scheme(HIGH_PERFORMANCE, "High performance")
    }
    fn ultimate() -> PowerScheme {
        scheme(ULTIMATE_PERFORMANCE, "Ultimate Performance")
    }
    fn optima_ultimate() -> PowerScheme {
        scheme(OPTIMA_ULTIMATE_PERFORMANCE, "Ultimate Performance")
    }
    fn power_saver() -> PowerScheme {
        scheme(Guid::parse("a1841308-3541-4fab-bc81-f71556f20b4a").unwrap(), "Power saver")
    }

    /// What powercfg /list shows on a Modern Standby PC with AMD's chipset driver: Balanced and the
    /// vendor's plans, and neither performance plan. This is the list the launch failure came from.
    fn modern_standby_pc() -> Vec<PowerScheme> {
        vec![
            balanced(),
            scheme(Guid::parse("b49a7738-deec-4966-bf89-d8a211f55880").unwrap(), "Ryzen Optimized Power Saver"),
            scheme(Guid::parse("bf08f633-2dba-4924-aae5-4a2e5a70bd29").unwrap(), "Ryzen Optimized Balanced"),
        ]
    }

    fn desktop_pc() -> Vec<PowerScheme> {
        vec![balanced(), high(), power_saver()]
    }

    #[test]
    fn the_well_known_ids_are_the_d_forms_0_8_8_has() {
        assert_eq!(BALANCED.to_string(), "381b4222-f694-41f0-9685-ff5bb260df2e");
        assert_eq!(HIGH_PERFORMANCE.to_string(), "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c");
        assert_eq!(ULTIMATE_PERFORMANCE.to_string(), "e9a42b02-d5df-448d-aa00-03f14749eb61");
        assert_eq!(OPTIMA_ULTIMATE_PERFORMANCE.to_string(), "0b71a3c5-6d2e-4f0a-9c1b-5e8f2a7d4c10");
    }

    #[test]
    fn a_modern_standby_pc_has_no_performance_plan_to_offer() {
        for kind in [PowerPlanKind::HighPerformance, PowerPlanKind::UltimatePerformance] {
            assert_eq!(resolve(kind, &modern_standby_pc()), None);
            assert_eq!(resolve_nearest(kind, &modern_standby_pc()), None);
        }
    }

    #[test]
    fn balanced_is_offered_everywhere() {
        assert_eq!(resolve(PowerPlanKind::Balanced, &modern_standby_pc()), Some(BALANCED));
        assert_eq!(resolve(PowerPlanKind::Balanced, &desktop_pc()), Some(BALANCED));
    }

    #[test]
    fn balanced_is_never_a_vendor_plan_that_only_shares_the_word() {
        assert_eq!(resolve(PowerPlanKind::Balanced, &modern_standby_pc()[1..]), None);
    }

    #[test]
    fn the_well_known_plan_is_chosen_where_windows_lists_it() {
        assert_eq!(resolve(PowerPlanKind::HighPerformance, &desktop_pc()), Some(HIGH_PERFORMANCE));
    }

    #[test]
    fn a_vendors_own_high_performance_plan_is_found_by_its_name() {
        let vendor = scheme(Guid(7), "Dell High Performance");
        assert_eq!(resolve(PowerPlanKind::HighPerformance, &[balanced(), vendor]), Some(Guid(7)));
    }

    #[test]
    fn ultimate_performance_is_the_built_in_plan_before_optimas_copy() {
        assert_eq!(resolve(PowerPlanKind::UltimatePerformance, &[balanced(), optima_ultimate(), ultimate()]), Some(ULTIMATE_PERFORMANCE));
        assert_eq!(resolve(PowerPlanKind::UltimatePerformance, &[balanced(), optima_ultimate()]), Some(OPTIMA_ULTIMATE_PERFORMANCE));
    }

    #[test]
    fn where_ultimate_cannot_be_had_high_performance_stands_in() {
        assert_eq!(resolve(PowerPlanKind::UltimatePerformance, &desktop_pc()), None);
        assert_eq!(resolve_nearest(PowerPlanKind::UltimatePerformance, &desktop_pc()), Some(HIGH_PERFORMANCE));
    }

    #[test]
    fn nothing_stands_in_for_high_performance() {
        assert_eq!(resolve_nearest(PowerPlanKind::HighPerformance, &[balanced(), ultimate()]), None);
    }

    #[test]
    fn unchanged_never_names_a_plan() {
        assert_eq!(resolve(PowerPlanKind::Unchanged, &desktop_pc()), None);
        assert_eq!(resolve_nearest(PowerPlanKind::Unchanged, &desktop_pc()), None);
    }

    /// The rule the launch failure broke: a plan Windows does not list is never the answer.
    #[test]
    fn the_answer_is_always_a_plan_windows_lists() {
        let pcs = [modern_standby_pc(), desktop_pc(), vec![balanced(), ultimate()], vec![balanced(), optima_ultimate()], vec![]];
        for &kind in PowerPlanKind::ALL {
            for listed in &pcs {
                for answer in [resolve(kind, listed), resolve_nearest(kind, listed)] {
                    assert!(answer.is_none_or(|a| listed.iter().any(|s| s.id == a)), "{kind:?} resolved to an unlisted plan");
                }
            }
        }
    }
}
