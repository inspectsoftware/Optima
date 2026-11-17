//! What a repair is (Repair.cs): how much it asks of the player, how it went, the record kept of
//! it, and which repairs belong to which issue.

use serde::{Deserialize, Serialize};

use super::Issue;
use crate::error::Cancel;
use crate::json::{Stamp, stj_enum};
use crate::text;

stj_enum! {
    /// How much a repair asks of the player, which is what decides whether it may run unasked.
    pub enum RepairTier {
        /// Reversible, needs no administrator rights, interrupts nothing.
        Safe,
        /// Stops or restarts something the player can see, such as Google Play Games.
        Disruptive,
        /// Needs the elevated helper, so it can put an administrator prompt on the screen.
        Elevated,
    }
}

stj_enum! {
    pub enum RepairOutcome {
        Fixed,
        /// There turned out to be nothing to do: the thing to repair was already as it should be.
        NotNeeded,
        Failed,
        /// The repair did its part and the rest is the player's: a restart, a prompt that was declined.
        NeedsUser,
    }
}

stj_enum! {
    /// Who asked for a repair. The policy only governs the ones nobody asked for.
    pub enum RepairTrigger {
        Background,
        User,
        /// Run inside a launch the player started, to give a failed step its second try.
        Launch,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairResult {
    pub outcome: RepairOutcome,
    pub summary: String,
}

impl RepairResult {
    pub fn new(outcome: RepairOutcome, summary: impl Into<String>) -> Self {
        Self { outcome, summary: summary.into() }
    }
}

/// One repair that was run, kept across restarts in health\issues.json: the policy counts these,
/// and the page shows them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepairAttempt {
    pub issue_key: String,
    pub repair_id: String,
    pub tier: RepairTier,
    pub trigger: RepairTrigger,
    pub at: Stamp,
    pub outcome: RepairOutcome,
    pub summary: String,
}

/// One thing Optima can do about an issue (IRepairAction). It says what it changes before it
/// changes it, because the same text is the button's tooltip and the line in the history.
pub trait RepairAction: Send + Sync {
    fn id(&self) -> &str;
    /// The button: what pressing it does, in a few words.
    fn title(&self) -> &str;
    /// What it changes on the PC, and what it costs the player.
    fn changes(&self) -> &str;
    fn tier(&self) -> RepairTier;
    fn run(&self, issue: &Issue, cancel: &Cancel) -> crate::error::Result<RepairResult>;
}

/// Which repairs belong to an issue. `ladder` is what Optima may try on its own, in order, each
/// rung only after the one before it did not help. `by_hand_only` are offered as buttons and never
/// run unasked: a repair that makes a choice for the player (restore the backup, or keep the
/// file?) is not Optima's to make.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RepairPlan {
    pub ladder: &'static [&'static str],
    pub by_hand_only: &'static [&'static str],
    /// The check whose pass proves the repair worked.
    pub verify_check: Option<&'static str>,
}

impl RepairPlan {
    pub const NONE: Self = Self { ladder: &[], by_hand_only: &[], verify_check: None };

    /// The ladder, then the by-hand ones.
    pub fn all(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.ladder.iter().chain(self.by_hand_only).copied()
    }
}

pub mod repair_catalog {
    use super::*;

    const PLANS: &[(&str, RepairPlan)] = &[
        // Every launch strategy failed: the platform is usually not running, or is stuck.
        ("LAUNCH_FAILED", RepairPlan { ladder: &["start-platform", "restart-platform"], by_hand_only: &[], verify_check: None }),
        // The platform opened and the game never appeared. It is often sitting on a sign-in or an
        // update, so stopping it is the player's call, never a rung.
        ("GAME_START_TIMEOUT", RepairPlan { ladder: &["start-platform"], by_hand_only: &["restart-platform"], verify_check: None }),
        ("RESTORE_STEP_FAILED", RepairPlan { ladder: &["retry-restore"], by_hand_only: &[], verify_check: None }),
        ("HYPERVISOR_OFF", RepairPlan { ladder: &[], by_hand_only: &["enable-hypervisor"], verify_check: Some("Windows Hypervisor") }),
        ("VDD_RESTORE_PENDING", RepairPlan { ladder: &[], by_hand_only: &["discard-display-restore"], verify_check: Some("Pending Display Restore") }),
    ];

    pub fn plan_for(code: &str) -> RepairPlan {
        PLANS.iter().find(|(c, _)| text::eq_ignore_case(c, code)).map_or(RepairPlan::NONE, |(_, p)| *p)
    }

    /// Every repair id a plan names, for the test that holds the registrations to them.
    pub fn repair_ids() -> Vec<&'static str> {
        let mut ids: Vec<&'static str> = Vec::new();
        for id in PLANS.iter().flat_map(|(_, p)| p.all()) {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        ids
    }

    pub fn codes() -> Vec<&'static str> {
        PLANS.iter().map(|(c, _)| *c).collect()
    }
}
