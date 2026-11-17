//! What an install does with the virtual display's existing root device nodes (VddRootNodes.cs).
//! Kept apart from the SetupAPI code in the elevated helper so the decision is testable without a
//! device.

/// Device Manager's "disabled" code: a choice, not a fault, and the state a fresh install leaves.
pub const PROBLEM_DISABLED: i32 = 22;

/// CM_PROB_NEED_RESTART: the driver is in place and Windows only waits for a restart to start it.
/// Not a fault, so a node in this state is neither rebuilt nor reported as a failed install.
pub const PROBLEM_NEED_RESTART: i32 = 14;

/// One root node carrying the driver's hardware id. `problem_code` is 0 when it works.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub instance_id: String,
    pub problem_code: i32,
    pub has_driver: bool,
}

impl Node {
    pub fn new(instance_id: &str, problem_code: i32, has_driver: bool) -> Self {
        Self { instance_id: instance_id.into(), problem_code, has_driver }
    }

    fn is_usable(&self) -> bool {
        self.has_driver && matches!(self.problem_code, 0 | PROBLEM_DISABLED)
    }

    fn is_waiting_for_restart(&self) -> bool {
        self.problem_code == PROBLEM_NEED_RESTART
    }
}

/// True only for exactly one node that has a driver and is working, merely disabled, or waiting for
/// a restart, and only when no rebuild was asked for. Anything else is rebuilt: a node without a
/// driver or with a fault never recovers by updating the package, and a second node would put a
/// second virtual display on the desktop. `rebuild` is set when the user pressed Install driver:
/// Optima's own restore disables a faulty node again, and code 22 then hides the fault (43, 52, ...)
/// the reinstall was meant to clear, so keeping a "disabled" node would repeat the failure forever.
pub fn can_keep(nodes: &[Node], rebuild: bool) -> bool {
    !rebuild && nodes.len() == 1 && (nodes[0].is_usable() || nodes[0].is_waiting_for_restart())
}

/// None when a freshly created node is usable, else a sentence naming what is wrong. A node waiting
/// for a restart (code 14) is usable, and so is a node with no driver bound yet when the install
/// itself asked for a restart: Windows finishes the binding at the restart, so the answer the user
/// needs is "restart", not "install failed".
pub fn check_fresh(nodes: &[Node], restart_pending: bool) -> Option<String> {
    let node = match nodes {
        [] => return Some("Windows did not keep the virtual display device after creating it.".into()),
        [node] => node,
        _ => return Some(format!("Windows now lists {} virtual display devices instead of one.", nodes.len())),
    };
    if node.is_waiting_for_restart() || (restart_pending && !node.has_driver) {
        return None;
    }
    if !node.has_driver {
        return Some(format!(
            "Windows created the virtual display device but did not bind the driver to it (problem code {}).",
            node.problem_code
        ));
    }
    (!node.is_usable())
        .then(|| format!("The virtual display device was created but Windows reports problem code {}.", node.problem_code))
}

/// True when any node is waiting for a restart, so the install reports one as owed.
pub fn needs_restart(nodes: &[Node]) -> bool {
    nodes.iter().any(Node::is_waiting_for_restart)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(code: i32, has_driver: bool) -> Node {
        Node::new("a", code, has_driver)
    }

    #[test]
    fn one_working_or_disabled_node_with_a_driver_is_kept() {
        assert!(can_keep(&[n(0, true)], false));
        assert!(can_keep(&[n(PROBLEM_DISABLED, true)], false));
    }

    #[test]
    fn driverless_faulty_or_duplicate_nodes_are_rebuilt() {
        assert!(!can_keep(&[], false));
        assert!(!can_keep(&[n(28, false)], false));
        assert!(!can_keep(&[n(0, false)], false));
        assert!(!can_keep(&[n(43, true)], false));
        assert!(!can_keep(&[n(-1, true)], false));
        assert!(!can_keep(&[n(0, true), Node::new("b", PROBLEM_DISABLED, true)], false));
    }

    #[test]
    fn a_fresh_node_must_have_a_driver_and_no_fault() {
        assert_eq!(check_fresh(&[n(0, true)], false), None);
        assert!(check_fresh(&[n(28, false)], false).unwrap().contains("28"));
        assert!(check_fresh(&[n(52, true)], false).unwrap().contains("52"));
        assert!(check_fresh(&[], false).is_some());
        assert!(check_fresh(&[n(0, true), Node::new("b", 0, true)], false).is_some());
    }

    #[test]
    fn a_requested_rebuild_never_keeps_a_node() {
        // Code 22 can hide a fault Optima's own restore disabled again, so the user's reinstall rebuilds.
        assert!(!can_keep(&[n(PROBLEM_DISABLED, true)], true));
        assert!(!can_keep(&[n(0, true)], true));
    }

    #[test]
    fn a_node_waiting_for_a_restart_is_kept_and_not_a_failed_install() {
        assert!(can_keep(&[n(PROBLEM_NEED_RESTART, true)], false));
        assert_eq!(check_fresh(&[n(PROBLEM_NEED_RESTART, true)], false), None);
        assert_eq!(check_fresh(&[n(PROBLEM_NEED_RESTART, false)], false), None);
        assert!(needs_restart(&[n(PROBLEM_NEED_RESTART, true)]));
        assert!(!needs_restart(&[n(0, true)]));
    }

    #[test]
    fn a_fresh_node_without_a_driver_is_fine_only_while_a_restart_is_pending() {
        assert_eq!(check_fresh(&[n(28, false)], true), None);
        assert!(check_fresh(&[n(28, false)], false).is_some());
        assert!(check_fresh(&[n(43, true)], true).unwrap().contains("43"));
    }
}
