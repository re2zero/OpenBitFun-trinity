//! Workboard read model: the UI-facing projection of the work-case ledger.
//!
//! Pure derivation from cases and events. No clock and no IO: the same ledger
//! input always yields the same snapshot, so surfaces can diff and replay
//! snapshots. Ordering and counters are derived here; persistence and service
//! access stay in the owning host service.

use serde::{Deserialize, Serialize};

use super::{TheHostQuietWindow, WorkCase, WorkCaseEvent, WorkCaseState, WorkItemState};

/// Default cap for the newest-first event tail of a snapshot.
pub const WORKBOARD_RECENT_EVENT_LIMIT: usize = 50;

/// Aggregated counters of the workboard read model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkboardCounts {
    pub total_cases: usize,
    /// Cases that can still change state (not terminal).
    pub open_cases: usize,
    pub active_cases: usize,
    pub blocked_cases: usize,
    /// Cases holding at least one item in `NeedsVerification`.
    pub cases_awaiting_verification: usize,
}

/// UI-facing projection of the work-case ledger (the workbench card contract).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkboardSnapshot {
    /// Monotonic change indicator: sum of case revisions plus event count.
    /// Any ledger mutation grows it, so surfaces can cheap-detect changes.
    pub ledger_revision: u64,
    /// Cases ordered by most recent update first (id ascending tiebreak).
    pub cases: Vec<WorkCase>,
    /// Newest-first capped tail of ledger events for the timeline. A stable
    /// sort keeps ledger append order for equal timestamps.
    pub recent_events: Vec<WorkCaseEvent>,
    pub counts: WorkboardCounts,
    /// The *stored* quiet window (R4 F batch): `None` is unwritten storage,
    /// which surfaces read as the behavioral default (enabled 23:00–07:30).
    /// Default resolution stays with the service read model so the wire
    /// carries exactly what is on disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_window: Option<TheHostQuietWindow>,
}

/// Derives the workboard snapshot from the ledger. Pure and deterministic.
pub fn workboard_snapshot(
    cases: &[WorkCase],
    events: &[WorkCaseEvent],
    recent_event_limit: usize,
) -> WorkboardSnapshot {
    let mut sorted_cases: Vec<WorkCase> = cases.to_vec();
    sorted_cases.sort_by(|left, right| {
        right
            .updated_at_ms
            .cmp(&left.updated_at_ms)
            .then_with(|| left.id.cmp(&right.id))
    });

    let mut recent_events: Vec<WorkCaseEvent> = events.to_vec();
    recent_events.sort_by(|left, right| right.at_ms.cmp(&left.at_ms));
    recent_events.truncate(recent_event_limit);

    let counts = WorkboardCounts {
        total_cases: cases.len(),
        open_cases: cases
            .iter()
            .filter(|case| !case.state.is_terminal())
            .count(),
        active_cases: cases
            .iter()
            .filter(|case| case.state == WorkCaseState::Active)
            .count(),
        blocked_cases: cases
            .iter()
            .filter(|case| case.state == WorkCaseState::Blocked)
            .count(),
        cases_awaiting_verification: cases
            .iter()
            .filter(|case| {
                case.work_items
                    .iter()
                    .any(|item| item.state == WorkItemState::NeedsVerification)
            })
            .count(),
    };

    let ledger_revision = cases
        .iter()
        .map(|case| case.revision)
        .fold(0u64, u64::saturating_add)
        .saturating_add(u64::try_from(events.len()).unwrap_or(u64::MAX));

    WorkboardSnapshot {
        ledger_revision,
        cases: sorted_cases,
        recent_events,
        counts,
        // Pure derivation carries no settings; the service overrides this
        // from the stored file when projecting for surfaces.
        quiet_window: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::the_host::{WorkCaseEventKind, WorkItem};

    fn sample_case(id: &str, updated_at_ms: i64, revision: u64) -> WorkCase {
        WorkCase {
            id: id.to_string(),
            title: format!("case {id}"),
            state: WorkCaseState::Proposed,
            outcome: None,
            next_action: None,
            work_items: Vec::new(),
            run_ids: Vec::new(),
            standing_order_id: None,
            budget: None,
            created_at_ms: 1,
            updated_at_ms,
            revision,
        }
    }

    fn sample_event(id: &str, at_ms: i64) -> WorkCaseEvent {
        WorkCaseEvent {
            id: id.to_string(),
            case_id: "case_1".to_string(),
            kind: WorkCaseEventKind::Note,
            at_ms,
            run_id: None,
            detail: None,
            identity: None,
        }
    }

    #[test]
    fn snapshot_orders_cases_by_most_recent_update() {
        let cases = [
            sample_case("case_a", 100, 1),
            sample_case("case_c", 300, 1),
            sample_case("case_b", 300, 1),
        ];

        let snapshot = workboard_snapshot(&cases, &[], WORKBOARD_RECENT_EVENT_LIMIT);
        let order: Vec<&str> = snapshot.cases.iter().map(|case| case.id.as_str()).collect();
        assert_eq!(order, vec!["case_b", "case_c", "case_a"]);
    }

    #[test]
    fn snapshot_counts_states_and_awaiting_verification() {
        let mut awaiting = sample_case("case_await", 100, 1);
        awaiting.state = WorkCaseState::Active;
        awaiting.work_items.push(WorkItem {
            id: "item_1".to_string(),
            title: "t".to_string(),
            state: WorkItemState::NeedsVerification,
            acceptance: None,
            verified_at_ms: None,
        });
        let mut active = sample_case("case_active", 200, 2);
        active.state = WorkCaseState::Active;
        let mut blocked = sample_case("case_blocked", 300, 3);
        blocked.state = WorkCaseState::Blocked;
        let mut closed = sample_case("case_closed", 400, 4);
        closed.state = WorkCaseState::Closed;

        let snapshot = workboard_snapshot(
            &[awaiting, active, blocked, closed],
            &[],
            WORKBOARD_RECENT_EVENT_LIMIT,
        );
        assert_eq!(snapshot.counts.total_cases, 4);
        assert_eq!(snapshot.counts.open_cases, 3);
        assert_eq!(snapshot.counts.active_cases, 2);
        assert_eq!(snapshot.counts.blocked_cases, 1);
        assert_eq!(snapshot.counts.cases_awaiting_verification, 1);
        assert_eq!(snapshot.ledger_revision, 10);
    }

    #[test]
    fn snapshot_event_tail_is_newest_first_and_capped() {
        let events: Vec<WorkCaseEvent> = (0..8)
            .map(|index| sample_event(&format!("evt_{index:04}"), index * 10))
            .collect();

        let snapshot = workboard_snapshot(&[], &events, 3);
        assert_eq!(snapshot.recent_events.len(), 3);
        assert_eq!(snapshot.recent_events[0].id, "evt_0007");
        assert_eq!(snapshot.recent_events[2].id, "evt_0005");
    }

    #[test]
    fn snapshot_is_deterministic_and_revision_tracks_changes() {
        let cases = [sample_case("case_1", 100, 2)];
        let events = [sample_event("evt_1", 10)];

        let first = workboard_snapshot(&cases, &events, WORKBOARD_RECENT_EVENT_LIMIT);
        let again = workboard_snapshot(&cases, &events, WORKBOARD_RECENT_EVENT_LIMIT);
        assert_eq!(first, again);

        let with_more = workboard_snapshot(&cases, &events, WORKBOARD_RECENT_EVENT_LIMIT);
        let grown = workboard_snapshot(&cases, &events[..0], WORKBOARD_RECENT_EVENT_LIMIT);
        assert!(with_more.ledger_revision > grown.ledger_revision);
        assert_eq!(with_more.ledger_revision, 3);
    }
}
