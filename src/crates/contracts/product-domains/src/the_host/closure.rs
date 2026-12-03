//! Green case-closure policy (关案归档).
//!
//! A case is opened by a failing trigger (red main CI) and earns its closure
//! only from evidence: every declared work item must already be host-verified.
//! "Green" here is a pure predicate on the ledger state, so the attribution
//! bridge, the repair loop, and the workboard read model can share one answer.
//!
//! Runs that finished without a proven success (`success` absent) or that
//! failed never close a case: the policy prefers a case left open over a case
//! closed on a guess.

use super::{WorkCase, WorkCaseState, WorkItem, WorkItemState};

/// The first work item that still needs work or host verification.
///
/// `Pending`, `InProgress`, `NeedsVerification`, and `Failed` are all
/// unresolved: only the host verifier may retire an item.
pub fn first_unresolved_work_item(case: &WorkCase) -> Option<&WorkItem> {
    case.work_items
        .iter()
        .find(|item| item.state != WorkItemState::Verified)
}

/// Whether the case is green under the closure policy: it has no unresolved
/// work items.
///
/// Vacuously true for a case that declares no work items (a monitoring case
/// whose whole job was the run itself). Contrast with
/// [`WorkCase::all_items_verified`], which additionally requires at least one
/// item and backs read-model "all verified" badges.
pub fn case_is_green(case: &WorkCase) -> bool {
    first_unresolved_work_item(case).is_none()
}

/// States the closure walk visits from `state` until `Archived`, in order.
///
/// `None` means the case can never be closed green from here: `Archived` is
/// already settled and `Cancelled` is a deliberate early exit. `Closed` is
/// still allowed one hop, so a closed-but-not-archived case can finish the
/// books once the trigger condition is confirmed resolved.
pub fn green_closure_targets(state: WorkCaseState) -> Option<&'static [WorkCaseState]> {
    match state {
        WorkCaseState::Proposed => Some(&[
            WorkCaseState::Active,
            WorkCaseState::Review,
            WorkCaseState::Closed,
            WorkCaseState::Archived,
        ]),
        WorkCaseState::Active => Some(&[
            WorkCaseState::Review,
            WorkCaseState::Closed,
            WorkCaseState::Archived,
        ]),
        WorkCaseState::Blocked => Some(&[
            WorkCaseState::Active,
            WorkCaseState::Review,
            WorkCaseState::Closed,
            WorkCaseState::Archived,
        ]),
        WorkCaseState::Review => Some(&[WorkCaseState::Closed, WorkCaseState::Archived]),
        WorkCaseState::Closed => Some(&[WorkCaseState::Archived]),
        WorkCaseState::Cancelled | WorkCaseState::Archived => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn case_with_items(states: &[WorkItemState]) -> WorkCase {
        WorkCase {
            id: "case_1".to_string(),
            title: "t".to_string(),
            state: WorkCaseState::Active,
            outcome: None,
            next_action: None,
            work_items: states
                .iter()
                .enumerate()
                .map(|(index, state)| WorkItem {
                    id: format!("item_{index}"),
                    title: format!("item {index}"),
                    state: *state,
                    acceptance: None,
                    verified_at_ms: None,
                })
                .collect(),
            run_ids: Vec::new(),
            standing_order_id: None,
            budget: None,
            created_at_ms: 1,
            updated_at_ms: 2,
            revision: 0,
        }
    }

    #[test]
    fn the_host_closure_any_unresolved_item_keeps_the_case_open() {
        assert!(case_is_green(&case_with_items(&[])));
        assert!(case_is_green(&case_with_items(&[
            WorkItemState::Verified,
            WorkItemState::Verified
        ])));
        for state in [
            WorkItemState::Pending,
            WorkItemState::InProgress,
            WorkItemState::NeedsVerification,
            WorkItemState::Failed,
        ] {
            let case = case_with_items(&[WorkItemState::Verified, state]);
            assert!(!case_is_green(&case), "{state:?} must keep the case open");
            let unresolved = first_unresolved_work_item(&case).expect("unresolved item");
            assert_eq!(unresolved.state, state);
        }
    }

    #[test]
    fn the_host_closure_plan_uses_only_declared_transitions_to_archived() {
        for state in [
            WorkCaseState::Proposed,
            WorkCaseState::Active,
            WorkCaseState::Blocked,
            WorkCaseState::Review,
            WorkCaseState::Closed,
        ] {
            let targets = green_closure_targets(state).expect("closable state");
            assert_eq!(targets.last(), Some(&WorkCaseState::Archived));
            let mut current = state;
            for target in targets {
                assert!(
                    current.can_transition_to(*target),
                    "{current:?} -> {target:?} must be a declared transition"
                );
                current = *target;
            }
            assert_eq!(current, WorkCaseState::Archived);
        }

        assert_eq!(green_closure_targets(WorkCaseState::Archived), None);
        assert_eq!(green_closure_targets(WorkCaseState::Cancelled), None);
    }

    #[test]
    fn the_host_closure_closed_case_only_needs_archiving() {
        assert_eq!(
            green_closure_targets(WorkCaseState::Closed),
            Some(&[WorkCaseState::Archived][..])
        );
    }
}
