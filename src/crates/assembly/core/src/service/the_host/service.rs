//! TheHost work-case ledger service.
//!
//! Owns the in-memory ledger and its persisted read/write cycle. The service
//! records responsibility state; it never schedules turns, executes tools, or
//! selects prompts. Standing orders stay ordinary cron jobs and are linked by
//! id, and runs (= sessions) are attributed through `link_run`.

use super::store::{
    generate_case_id, generate_event_id, generate_work_item_id, touch_case, TheHostCaseStore,
};
use crate::infrastructure::PathManager;
use crate::util::errors::{OpenBitFunError, OpenBitFunResult};
use chrono::Utc;
use log::info;
use openbitfun_product_domains::the_host::{
    case_opened_detail, state_change_detail, workboard_snapshot, SubjectIdentity, WorkCase,
    WorkCaseActor, WorkCaseEvent, WorkCaseEventKind, WorkCaseState, WorkItem, WorkItemState,
    WorkboardSnapshot, WORKBOARD_RECENT_EVENT_LIMIT,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use tokio::sync::{Mutex, RwLock};

static GLOBAL_THE_HOST_SERVICE: OnceLock<Arc<TheHostService>> = OnceLock::new();

/// Returns the process-wide the_host service, if one has been installed.
pub fn get_global_the_host_service() -> Option<Arc<TheHostService>> {
    GLOBAL_THE_HOST_SERVICE.get().cloned()
}

/// Installs the process-wide the_host service. The first installation wins.
pub fn set_global_the_host_service(service: Arc<TheHostService>) {
    let _ = GLOBAL_THE_HOST_SERVICE.set(service);
}

/// One work item requested when a case is opened.
///
/// Titles and acceptance commands are trimmed; blank values are dropped by
/// [`TheHostService::open_case`], matching `add_work_item`'s treatment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWorkItem {
    pub title: String,
    pub acceptance: Option<String>,
}

/// Host-local ledger of the the_host subject's work cases.
pub struct TheHostService {
    pub(super) store: TheHostCaseStore,
    cases: Arc<RwLock<HashMap<String, WorkCase>>>,
    events: Arc<RwLock<Vec<WorkCaseEvent>>>,
    pub(super) mutation_lock: Arc<Mutex<()>>,
    #[cfg(all(feature = "scheduled-jobs", feature = "agent-runtime"))]
    pub(super) standing: super::standing::StandingOrders,
}

impl TheHostService {
    pub async fn new(path_manager: Arc<PathManager>) -> OpenBitFunResult<Self> {
        let store = TheHostCaseStore::new(path_manager).await?;
        let loaded = store.load().await?;
        let cases: HashMap<String, WorkCase> = loaded
            .cases
            .into_iter()
            .map(|case| (case.id.clone(), case))
            .collect();
        let events = store.load_events().await?;
        #[cfg(all(feature = "scheduled-jobs", feature = "agent-runtime"))]
        let standing = super::standing::StandingOrders::load(&store).await?;
        info!(
            "TheHost ledger loaded: cases={} events={}",
            cases.len(),
            events.len()
        );

        Ok(Self {
            store,
            cases: Arc::new(RwLock::new(cases)),
            events: Arc::new(RwLock::new(events)),
            mutation_lock: Arc::new(Mutex::new(())),
            #[cfg(all(feature = "scheduled-jobs", feature = "agent-runtime"))]
            standing,
        })
    }

    /// Snapshot of all cases, most recently updated first.
    pub async fn list_cases(&self) -> Vec<WorkCase> {
        let cases = self.cases.read().await;
        let mut snapshot: Vec<WorkCase> = cases.values().cloned().collect();
        snapshot.sort_by(|left, right| {
            right
                .updated_at_ms
                .cmp(&left.updated_at_ms)
                .then_with(|| left.id.cmp(&right.id))
        });
        snapshot
    }

    pub async fn get_case(&self, case_id: &str) -> Option<WorkCase> {
        self.cases.read().await.get(case_id).cloned()
    }

    /// Creates a case in the `Proposed` state.
    pub async fn create_case(
        &self,
        title: String,
        outcome: Option<String>,
    ) -> OpenBitFunResult<WorkCase> {
        let title = title.trim().to_string();
        if title.is_empty() {
            return Err(OpenBitFunError::validation(
                "TheHost work case title must not be empty".to_string(),
            ));
        }

        let case = {
            let _guard = self.mutation_lock.lock().await;
            let mut cases = self.cases.write().await;
            let now = now_ms();
            let id = generate_case_id(&cases);
            let case = WorkCase {
                id: id.clone(),
                title,
                state: WorkCaseState::Proposed,
                outcome: outcome.filter(|value| !value.trim().is_empty()),
                next_action: None,
                work_items: Vec::new(),
                run_ids: Vec::new(),
                standing_order_id: None,
                budget: None,
                created_at_ms: now,
                updated_at_ms: now,
                revision: 0,
            };
            cases.insert(id, case.clone());
            self.persist_locked(&cases).await?;
            info!("TheHost work case created: id={}", case.id);
            case
        };
        self.record_event(&case.id, WorkCaseEventKind::Created, None, None, None)
            .await;
        Ok(case)
    }

    /// Opens a work case on behalf of `opened_by` and records who opened it.
    ///
    /// `Host` self-opens: the case lands `Active` in one step, and the ledger
    /// keeps both the `created` fact and the `proposed -> active (by host)`
    /// transition. `Owner` opens a `Proposed` case that waits for
    /// [`Self::approve_proposal`]. Work items are attached atomically with the
    /// case, so a crash cannot leave the case without its verifiable item.
    pub async fn open_case(
        &self,
        title: String,
        outcome: Option<String>,
        next_action: Option<String>,
        items: Vec<NewWorkItem>,
        opened_by: WorkCaseActor,
    ) -> OpenBitFunResult<WorkCase> {
        self.open_case_with_identity(title, outcome, next_action, items, opened_by, None)
            .await
    }

    /// [`Self::open_case`] for a runtime chain that knows the subject identity
    /// of the producing run. The `created` and opening `state_changed` events
    /// carry `identity`; owner-driven opens stay unstamped.
    pub async fn open_case_with_identity(
        &self,
        title: String,
        outcome: Option<String>,
        next_action: Option<String>,
        items: Vec<NewWorkItem>,
        opened_by: WorkCaseActor,
        identity: Option<SubjectIdentity>,
    ) -> OpenBitFunResult<WorkCase> {
        let title = title.trim().to_string();
        if title.is_empty() {
            return Err(OpenBitFunError::validation(
                "TheHost work case title must not be empty".to_string(),
            ));
        }
        let outcome = trim_optional(outcome);
        let next_action = trim_optional(next_action);
        let mut requested_items = Vec::with_capacity(items.len());
        for item in items {
            let item_title = item.title.trim().to_string();
            if item_title.is_empty() {
                return Err(OpenBitFunError::validation(
                    "TheHost work item title must not be empty".to_string(),
                ));
            }
            requested_items.push((item_title, trim_optional(item.acceptance)));
        }

        let target_state = match opened_by {
            WorkCaseActor::Host => WorkCaseState::Active,
            WorkCaseActor::Owner => WorkCaseState::Proposed,
        };

        let case = {
            let _guard = self.mutation_lock.lock().await;
            let mut cases = self.cases.write().await;
            let now = now_ms();
            let id = generate_case_id(&cases);
            let mut case = WorkCase {
                id: id.clone(),
                title,
                state: target_state,
                outcome,
                next_action,
                work_items: Vec::new(),
                run_ids: Vec::new(),
                standing_order_id: None,
                budget: None,
                created_at_ms: now,
                updated_at_ms: now,
                revision: 0,
            };
            for (item_title, acceptance) in requested_items {
                let item_id = generate_work_item_id(&case);
                case.work_items.push(WorkItem {
                    id: item_id,
                    title: item_title,
                    state: WorkItemState::Pending,
                    acceptance,
                    verified_at_ms: None,
                });
            }
            cases.insert(id, case.clone());
            self.persist_locked(&cases).await?;
            info!(
                "TheHost work case opened: id={} by={} state={}",
                case.id,
                opened_by.as_str(),
                case.state.as_str()
            );
            case
        };

        self.record_event(
            &case.id,
            WorkCaseEventKind::Created,
            None,
            Some(case_opened_detail(opened_by)),
            identity.clone(),
        )
        .await;
        if target_state == WorkCaseState::Active {
            self.record_event(
                &case.id,
                WorkCaseEventKind::StateChanged,
                None,
                Some(state_change_detail(
                    WorkCaseState::Proposed,
                    WorkCaseState::Active,
                    opened_by,
                )),
                identity,
            )
            .await;
        }
        Ok(case)
    }

    /// Moves a case along the declared state machine. Same-state transitions
    /// are idempotent no-ops. Every real transition lands a `StateChanged`
    /// event in the ledger.
    pub async fn transition_case(
        &self,
        case_id: &str,
        next: WorkCaseState,
    ) -> OpenBitFunResult<WorkCase> {
        self.transition_case_with_identity(case_id, next, None)
            .await
    }

    /// [`Self::transition_case`] for a runtime chain that knows the subject
    /// identity of the producing run.
    pub async fn transition_case_with_identity(
        &self,
        case_id: &str,
        next: WorkCaseState,
        identity: Option<SubjectIdentity>,
    ) -> OpenBitFunResult<WorkCase> {
        let mut previous_state = None;
        let (snapshot, changed) = self
            .mutate(case_id, |case| {
                if case.state == next {
                    return Ok(false);
                }
                if !case.state.can_transition_to(next) {
                    return Err(OpenBitFunError::validation(format!(
                        "TheHost work case {} cannot transition from {} to {}",
                        case.id,
                        case.state.as_str(),
                        next.as_str()
                    )));
                }
                info!(
                    "TheHost work case transitioned: id={} from={} to={}",
                    case.id,
                    case.state.as_str(),
                    next.as_str()
                );
                previous_state = Some(case.state);
                case.state = next;
                Ok(true)
            })
            .await?;
        if changed {
            if let Some(previous) = previous_state {
                self.record_event(
                    case_id,
                    WorkCaseEventKind::StateChanged,
                    None,
                    Some(format!("{} -> {}", previous.as_str(), next.as_str())),
                    identity,
                )
                .await;
            }
        }
        Ok(snapshot)
    }

    /// Approves an owner-facing proposal: `Proposed -> Active` recorded as
    /// `proposed -> active (by owner)`. Approving an already active case is an
    /// idempotent no-op; any other state is rejected.
    pub async fn approve_proposal(&self, case_id: &str) -> OpenBitFunResult<WorkCase> {
        let mut approved_from = None;
        let (snapshot, changed) = self
            .mutate(case_id, |case| match case.state {
                WorkCaseState::Proposed => {
                    approved_from = Some(case.state);
                    case.state = WorkCaseState::Active;
                    Ok(true)
                }
                // Double-click or replay: already approved, no second event.
                WorkCaseState::Active => Ok(false),
                state => Err(OpenBitFunError::validation(format!(
                    "TheHost work case {} cannot approve a proposal from {}",
                    case.id,
                    state.as_str()
                ))),
            })
            .await?;
        if changed {
            if let Some(previous) = approved_from {
                self.record_event(
                    case_id,
                    WorkCaseEventKind::StateChanged,
                    None,
                    Some(state_change_detail(
                        previous,
                        WorkCaseState::Active,
                        WorkCaseActor::Owner,
                    )),
                    None,
                )
                .await;
            }
        }
        Ok(snapshot)
    }

    /// Cancels a case on the owner's behalf: `Proposed -> Cancelled`,
    /// `Active -> Cancelled`, or `Blocked -> Cancelled` as declared by the
    /// state machine, recorded as `{from} -> cancelled (by owner)` with the
    /// optional reason appended. Cancelling an already cancelled case is an
    /// idempotent no-op; terminal or review states are rejected.
    pub async fn cancel_case(
        &self,
        case_id: &str,
        reason: Option<String>,
    ) -> OpenBitFunResult<WorkCase> {
        let reason = trim_optional(reason);
        let mut cancelled_from = None;
        let (snapshot, changed) = self
            .mutate(case_id, |case| {
                if case.state == WorkCaseState::Cancelled {
                    return Ok(false);
                }
                if !case.state.can_transition_to(WorkCaseState::Cancelled) {
                    return Err(OpenBitFunError::validation(format!(
                        "TheHost work case {} cannot cancel from {}",
                        case.id,
                        case.state.as_str()
                    )));
                }
                cancelled_from = Some(case.state);
                case.state = WorkCaseState::Cancelled;
                Ok(true)
            })
            .await?;
        if changed {
            if let Some(previous) = cancelled_from {
                let mut detail =
                    state_change_detail(previous, WorkCaseState::Cancelled, WorkCaseActor::Owner);
                if let Some(reason) = reason {
                    detail.push_str("; reason: ");
                    detail.push_str(&reason);
                }
                self.record_event(
                    case_id,
                    WorkCaseEventKind::StateChanged,
                    None,
                    Some(detail),
                    None,
                )
                .await;
            }
        }
        Ok(snapshot)
    }

    /// Sets (or clears) the single next action of a case.
    pub async fn set_next_action(
        &self,
        case_id: &str,
        next_action: Option<String>,
    ) -> OpenBitFunResult<WorkCase> {
        let (snapshot, _) = self
            .mutate(case_id, |case| {
                ensure_case_mutable(case)?;
                let next_action = next_action.filter(|value| !value.trim().is_empty());
                if case.next_action == next_action {
                    return Ok(false);
                }
                case.next_action = next_action;
                Ok(true)
            })
            .await?;
        Ok(snapshot)
    }

    /// Links (or unlinks) the standing-order cron job that keeps producing
    /// runs for this case.
    pub async fn set_standing_order(
        &self,
        case_id: &str,
        cron_job_id: Option<String>,
    ) -> OpenBitFunResult<WorkCase> {
        let (snapshot, _) = self
            .mutate(case_id, |case| {
                let cron_job_id = cron_job_id.filter(|value| !value.trim().is_empty());
                if case.standing_order_id == cron_job_id {
                    return Ok(false);
                }
                case.standing_order_id = cron_job_id;
                Ok(true)
            })
            .await?;
        Ok(snapshot)
    }

    /// Case ids attributed to a run (= session), most recently updated first.
    /// Audit paths use this to land facts on every case the run serves.
    pub async fn case_ids_for_run(&self, session_id: &str) -> Vec<String> {
        let cases = self.cases.read().await;
        let mut linked: Vec<&WorkCase> = cases
            .values()
            .filter(|case| case.run_ids.iter().any(|run_id| run_id == session_id))
            .collect();
        linked.sort_by(|left, right| {
            right
                .updated_at_ms
                .cmp(&left.updated_at_ms)
                .then_with(|| left.id.cmp(&right.id))
        });
        linked.into_iter().map(|case| case.id.clone()).collect()
    }

    /// Attributes a run (= session) to a case. Duplicate links are no-ops.
    /// Every new link lands a `RunLinked` event attributed to the run.
    pub async fn link_run(&self, case_id: &str, session_id: &str) -> OpenBitFunResult<WorkCase> {
        self.link_run_with_identity(case_id, session_id, None).await
    }

    /// [`Self::link_run`] for a runtime chain that knows the subject identity
    /// of the linked run: the `RunLinked` event carries it.
    pub async fn link_run_with_identity(
        &self,
        case_id: &str,
        session_id: &str,
        identity: Option<SubjectIdentity>,
    ) -> OpenBitFunResult<WorkCase> {
        let session_id = session_id.trim().to_string();
        if session_id.is_empty() {
            return Err(OpenBitFunError::validation(
                "TheHost run attribution requires a session id".to_string(),
            ));
        }
        let (snapshot, changed) = self
            .mutate(case_id, |case| {
                if case.run_ids.iter().any(|run_id| run_id == &session_id) {
                    return Ok(false);
                }
                case.run_ids.push(session_id.clone());
                Ok(true)
            })
            .await?;
        if changed {
            self.record_event(
                case_id,
                WorkCaseEventKind::RunLinked,
                Some(session_id),
                None,
                identity,
            )
            .await;
        }
        Ok(snapshot)
    }

    /// Adds a verifiable work item to a case.
    pub async fn add_work_item(
        &self,
        case_id: &str,
        title: String,
        acceptance: Option<String>,
    ) -> OpenBitFunResult<WorkItem> {
        let title = title.trim().to_string();
        if title.is_empty() {
            return Err(OpenBitFunError::validation(
                "TheHost work item title must not be empty".to_string(),
            ));
        }

        let _guard = self.mutation_lock.lock().await;
        let mut cases = self.cases.write().await;
        let now = now_ms();
        let (case_snapshot, item) = {
            let case = cases
                .get_mut(case_id)
                .ok_or_else(|| unknown_case_error(case_id))?;
            ensure_case_mutable(case)?;
            let item = WorkItem {
                id: generate_work_item_id(case),
                title,
                state: WorkItemState::Pending,
                acceptance: acceptance.filter(|value| !value.trim().is_empty()),
                verified_at_ms: None,
            };
            case.work_items.push(item.clone());
            touch_case(case);
            (case.clone(), item)
        };
        self.persist_locked(&cases).await?;
        info!(
            "TheHost work item added: case={} item={} at={}",
            case_snapshot.id, item.id, now
        );
        Ok(item)
    }

    /// Applies a model self-reported item state. `Verified` is rejected: only
    /// the host verifier may promote an item through `verify_work_item`.
    /// Landing in `Failed` is recorded as an `ItemFailed` ledger event.
    pub async fn report_work_item_state(
        &self,
        case_id: &str,
        item_id: &str,
        state: WorkItemState,
    ) -> OpenBitFunResult<WorkCase> {
        self.report_work_item_state_with_identity(case_id, item_id, state, None)
            .await
    }

    /// [`Self::report_work_item_state`] for a runtime chain that knows the
    /// subject identity of the producing run.
    pub async fn report_work_item_state_with_identity(
        &self,
        case_id: &str,
        item_id: &str,
        state: WorkItemState,
        identity: Option<SubjectIdentity>,
    ) -> OpenBitFunResult<WorkCase> {
        if !state.is_model_reportable() {
            return Err(OpenBitFunError::validation(
                "Work item state verified can only be set by the host verifier".to_string(),
            ));
        }
        let mut landed_failed = false;
        let (snapshot, changed) = self
            .mutate(case_id, |case| {
                ensure_case_mutable(case)?;
                let item = case
                    .work_items
                    .iter_mut()
                    .find(|item| item.id == item_id)
                    .ok_or_else(|| unknown_work_item_error(case_id, item_id))?;
                if item.state == state {
                    return Ok(false);
                }
                item.state = state;
                landed_failed = state == WorkItemState::Failed;
                Ok(true)
            })
            .await?;
        if changed && landed_failed {
            self.record_event(
                case_id,
                WorkCaseEventKind::ItemFailed,
                None,
                Some(format!("work item {item_id} reported failed")),
                identity,
            )
            .await;
        }
        Ok(snapshot)
    }

    /// Host verification: promotes an item to `Verified` and stamps when.
    /// Refuses when the case has already reached a terminal state. Already
    /// verified items are idempotent no-ops. Every real verification lands an
    /// `ItemVerified` ledger event.
    pub async fn verify_work_item(
        &self,
        case_id: &str,
        item_id: &str,
    ) -> OpenBitFunResult<WorkCase> {
        self.verify_work_item_with_identity(case_id, item_id, None)
            .await
    }

    /// [`Self::verify_work_item`] for a runtime chain that knows the subject
    /// identity of the producing run.
    pub async fn verify_work_item_with_identity(
        &self,
        case_id: &str,
        item_id: &str,
        identity: Option<SubjectIdentity>,
    ) -> OpenBitFunResult<WorkCase> {
        let mut verified_title = None;
        let (snapshot, changed) = self
            .mutate(case_id, |case| {
                ensure_case_mutable(case)?;
                let item = case
                    .work_items
                    .iter_mut()
                    .find(|item| item.id == item_id)
                    .ok_or_else(|| unknown_work_item_error(case_id, item_id))?;
                if item.state == WorkItemState::Verified {
                    return Ok(false);
                }
                item.state = WorkItemState::Verified;
                item.verified_at_ms = Some(now_ms());
                verified_title = Some(item.title.clone());
                Ok(true)
            })
            .await?;
        if changed {
            self.record_event(
                case_id,
                WorkCaseEventKind::ItemVerified,
                None,
                verified_title,
                identity,
            )
            .await;
        }
        Ok(snapshot)
    }

    /// Appends one fact to the case's event log. Events are append-only: they
    /// are never rewritten or removed. The case must exist; terminal cases
    /// still accept events because facts can follow closure.
    pub async fn append_case_event(
        &self,
        case_id: &str,
        kind: WorkCaseEventKind,
        run_id: Option<String>,
        detail: Option<String>,
    ) -> OpenBitFunResult<WorkCaseEvent> {
        self.append_case_event_with_identity(case_id, kind, run_id, detail, None)
            .await
    }

    /// [`Self::append_case_event`] for a runtime chain that knows the subject
    /// identity of the producing run: the new event carries it.
    pub async fn append_case_event_with_identity(
        &self,
        case_id: &str,
        kind: WorkCaseEventKind,
        run_id: Option<String>,
        detail: Option<String>,
        identity: Option<SubjectIdentity>,
    ) -> OpenBitFunResult<WorkCaseEvent> {
        let run_id = run_id.filter(|value| !value.trim().is_empty());
        let detail = detail.filter(|value| !value.trim().is_empty());

        let _guard = self.mutation_lock.lock().await;
        if !self.cases.read().await.contains_key(case_id) {
            return Err(unknown_case_error(case_id));
        }
        let mut events = self.events.write().await;
        let event = WorkCaseEvent {
            id: generate_event_id(&events),
            case_id: case_id.to_string(),
            kind,
            at_ms: now_ms(),
            run_id,
            detail,
            identity,
        };
        events.push(event.clone());
        self.store.save_events(&events).await?;
        info!(
            "TheHost event appended: case={} kind={} id={}",
            case_id,
            kind.as_str(),
            event.id
        );
        Ok(event)
    }

    /// Read-only view of one case's append-only event log, oldest first.
    /// The repair loop replays these facts (for example how often a repair run
    /// was already requested) instead of keeping private in-memory state, so a
    /// restarted host resumes from the same facts.
    pub async fn case_events(&self, case_id: &str) -> Vec<WorkCaseEvent> {
        self.events
            .read()
            .await
            .iter()
            .filter(|event| event.case_id == case_id)
            .cloned()
            .collect()
    }

    /// Workboard read model: the UI-facing projection of the ledger, derived
    /// by the pure contract function from the in-memory ledger state.
    pub async fn workboard_snapshot(&self) -> WorkboardSnapshot {
        let cases = self.cases.read().await;
        let events = self.events.read().await;
        let case_values: Vec<WorkCase> = cases.values().cloned().collect();
        workboard_snapshot(&case_values, &events, WORKBOARD_RECENT_EVENT_LIMIT)
    }

    /// Best-effort ledger recording for automatic events: a failed audit
    /// write never fails the case mutation itself, it is logged loudly.
    async fn record_event(
        &self,
        case_id: &str,
        kind: WorkCaseEventKind,
        run_id: Option<String>,
        detail: Option<String>,
        identity: Option<SubjectIdentity>,
    ) {
        if let Err(error) = self
            .append_case_event_with_identity(case_id, kind, run_id, detail, identity)
            .await
        {
            log::warn!(
                "TheHost automatic event append failed: case={} kind={} error={}",
                case_id,
                kind.as_str(),
                error
            );
        }
    }

    /// Single serialized read-modify-write-persist cycle for one case. The
    /// closure returns whether the case actually changed; no-change closures
    /// skip the timestamp bump and the disk write. Returns the snapshot and
    /// the changed flag so callers can record ledger events after persist.
    async fn mutate<F>(&self, case_id: &str, f: F) -> OpenBitFunResult<(WorkCase, bool)>
    where
        F: FnOnce(&mut WorkCase) -> OpenBitFunResult<bool>,
    {
        let _guard = self.mutation_lock.lock().await;
        let mut cases = self.cases.write().await;
        let (snapshot, changed) = {
            let case = cases
                .get_mut(case_id)
                .ok_or_else(|| unknown_case_error(case_id))?;
            let changed = f(case)?;
            if changed {
                touch_case(case);
            }
            (case.clone(), changed)
        };
        if changed {
            self.persist_locked(&cases).await?;
        }
        Ok((snapshot, changed))
    }

    async fn persist_locked(&self, cases: &HashMap<String, WorkCase>) -> OpenBitFunResult<()> {
        self.store
            .save_cases(cases.values().cloned().collect())
            .await
    }
}

pub(super) fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

/// Trims an optional free-form field and drops it when it is blank.
fn trim_optional(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

pub(super) fn unknown_case_error(case_id: &str) -> OpenBitFunError {
    OpenBitFunError::validation(format!("Unknown the_host work case: {case_id}"))
}

fn unknown_work_item_error(case_id: &str, item_id: &str) -> OpenBitFunError {
    OpenBitFunError::validation(format!(
        "Unknown the_host work item {item_id} in case {case_id}"
    ))
}

fn ensure_case_mutable(case: &WorkCase) -> OpenBitFunResult<()> {
    if case.state.is_terminal() {
        return Err(OpenBitFunError::validation(format!(
            "TheHost work case {} is {} and can no longer be modified",
            case.id,
            case.state.as_str()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use openbitfun_product_domains::the_host::WorkItemState;

    fn temp_user_root() -> PathBuf {
        std::env::temp_dir().join(format!(
            "openbitfun_the_host_service_test_{}",
            uuid::Uuid::new_v4().simple()
        ))
    }

    async fn new_service(user_root: PathBuf) -> TheHostService {
        TheHostService::new(Arc::new(PathManager::with_user_root_for_tests(user_root)))
            .await
            .expect("the_host service creation")
    }

    #[tokio::test]
    async fn create_and_transition_follows_declared_state_machine() {
        let user_root = temp_user_root();
        let service = new_service(user_root.clone()).await;

        let case = service
            .create_case(
                "fix flaky search tests".to_string(),
                Some("suite green".into()),
            )
            .await
            .expect("create");
        assert_eq!(case.state, WorkCaseState::Proposed);
        assert_eq!(case.outcome.as_deref(), Some("suite green"));

        service
            .transition_case(&case.id, WorkCaseState::Closed)
            .await
            .expect_err("Proposed -> Closed must be rejected");
        for state in [
            WorkCaseState::Active,
            WorkCaseState::Review,
            WorkCaseState::Closed,
            WorkCaseState::Archived,
        ] {
            let transitioned = service
                .transition_case(&case.id, state)
                .await
                .expect("declared transition");
            assert_eq!(transitioned.state, state);
        }
        service
            .transition_case(&case.id, WorkCaseState::Active)
            .await
            .expect_err("terminal cases never transition again");
    }

    #[tokio::test]
    async fn model_self_report_cannot_verify_only_host_can() {
        let user_root = temp_user_root();
        let service = new_service(user_root.clone()).await;
        let case = service
            .create_case("t".to_string(), None)
            .await
            .expect("create");
        let item = service
            .add_work_item(&case.id, "step".to_string(), Some("cargo test".into()))
            .await
            .expect("add item");

        service
            .report_work_item_state(&case.id, &item.id, WorkItemState::Verified)
            .await
            .expect_err("model self-report must not verify");

        service
            .report_work_item_state(&case.id, &item.id, WorkItemState::NeedsVerification)
            .await
            .expect("self-report needs verification");

        let verified = service
            .verify_work_item(&case.id, &item.id)
            .await
            .expect("host verify");
        let stored = verified
            .work_items
            .iter()
            .find(|stored| stored.id == item.id)
            .expect("item present");
        assert_eq!(stored.state, WorkItemState::Verified);
        assert!(stored.verified_at_ms.is_some());
        assert!(verified.all_items_verified());
    }

    #[tokio::test]
    async fn link_run_dedupes_and_ledger_survives_reload() {
        let user_root = temp_user_root();
        {
            let service = new_service(user_root.clone()).await;
            let case = service
                .create_case("t".to_string(), None)
                .await
                .expect("create");
            service
                .set_standing_order(&case.id, Some("cron_9f8e7d6c".into()))
                .await
                .expect("standing order");
            service.link_run(&case.id, "session_1").await.expect("link");
            service
                .link_run(&case.id, "session_1")
                .await
                .expect("link again");
            let linked = service.link_run(&case.id, "session_2").await.expect("link");
            assert_eq!(
                linked.run_ids,
                vec!["session_1".to_string(), "session_2".to_string()]
            );
        }

        let reloaded = new_service(user_root.clone()).await;
        let cases = reloaded.list_cases().await;
        assert_eq!(cases.len(), 1);
        assert_eq!(cases[0].standing_order_id.as_deref(), Some("cron_9f8e7d6c"));
        assert_eq!(
            cases[0].run_ids,
            vec!["session_1".to_string(), "session_2".to_string()]
        );
    }

    #[tokio::test]
    async fn list_cases_orders_by_most_recent_update() {
        let user_root = temp_user_root();
        let service = new_service(user_root).await;
        let first = service
            .create_case("first".to_string(), None)
            .await
            .expect("create");
        let second = service
            .create_case("second".to_string(), None)
            .await
            .expect("create");

        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        service
            .transition_case(&first.id, WorkCaseState::Active)
            .await
            .expect("transition");

        let listed = service.list_cases().await;
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, first.id);
        assert_eq!(listed[1].id, second.id);
        assert!(listed[0].revision > 0);
    }

    #[tokio::test]
    async fn empty_title_and_unknown_ids_are_rejected() {
        let user_root = temp_user_root();
        let service = new_service(user_root).await;
        service
            .create_case("   ".to_string(), None)
            .await
            .expect_err("empty title rejected");
        service
            .transition_case("case_missing", WorkCaseState::Active)
            .await
            .expect_err("unknown case rejected");
        service
            .link_run("case_missing", "session_1")
            .await
            .expect_err("unknown case rejected");
    }

    #[tokio::test]
    async fn the_host_snapshot_reflects_cases_events_and_counts() {
        let user_root = temp_user_root();
        let service = new_service(user_root).await;

        let kept = service
            .create_case("kept open".to_string(), None)
            .await
            .expect("create");
        let moved = service
            .create_case("moved on".to_string(), None)
            .await
            .expect("create");
        service
            .transition_case(&moved.id, WorkCaseState::Active)
            .await
            .expect("activate");
        let item = service
            .add_work_item(&kept.id, "step".to_string(), Some("cargo test".into()))
            .await
            .expect("item");
        service
            .report_work_item_state(&kept.id, &item.id, WorkItemState::NeedsVerification)
            .await
            .expect("self report");
        service
            .link_run(&moved.id, "session_9")
            .await
            .expect("link run");

        let snapshot = service.workboard_snapshot().await;
        assert_eq!(snapshot.counts.total_cases, 2);
        assert_eq!(snapshot.counts.open_cases, 2);
        assert_eq!(snapshot.counts.active_cases, 1);
        assert_eq!(snapshot.counts.blocked_cases, 0);
        assert_eq!(snapshot.counts.cases_awaiting_verification, 1);
        assert_eq!(snapshot.cases.len(), 2);
        assert!(snapshot.cases.iter().any(|case| case.id == moved.id));

        // Automatic events: two created, one state_changed, one run_linked.
        // Self-reports to NeedsVerification deliberately do not add events.
        let mut kinds: Vec<&str> = snapshot
            .recent_events
            .iter()
            .map(|event| event.kind.as_str())
            .collect();
        kinds.sort_unstable();
        assert_eq!(
            kinds,
            vec!["created", "created", "run_linked", "state_changed"]
        );

        let linked = snapshot
            .recent_events
            .iter()
            .find(|event| event.kind == WorkCaseEventKind::RunLinked)
            .expect("run linked event present");
        assert_eq!(linked.case_id, moved.id);
        assert_eq!(linked.run_id.as_deref(), Some("session_9"));

        let changed = snapshot
            .recent_events
            .iter()
            .find(|event| event.kind == WorkCaseEventKind::StateChanged)
            .expect("state changed event present");
        assert_eq!(changed.detail.as_deref(), Some("proposed -> active"));

        // Verifying lands ItemVerified and clears the awaiting count.
        service
            .verify_work_item(&kept.id, &item.id)
            .await
            .expect("host verify");
        let snapshot = service.workboard_snapshot().await;
        assert_eq!(snapshot.counts.cases_awaiting_verification, 0);
        assert!(
            snapshot
                .recent_events
                .iter()
                .any(|event| event.kind == WorkCaseEventKind::ItemVerified),
            "item verification must land an event"
        );
    }

    #[tokio::test]
    async fn the_host_snapshot_and_events_survive_reload_append_only() {
        let user_root = temp_user_root();
        let revision_before_reload;
        {
            let service = new_service(user_root.clone()).await;
            let case = service
                .create_case("durable".to_string(), None)
                .await
                .expect("create");
            service
                .transition_case(&case.id, WorkCaseState::Active)
                .await
                .expect("activate");
        }
        {
            let reloaded = new_service(user_root.clone()).await;
            let snapshot = reloaded.workboard_snapshot().await;
            assert_eq!(snapshot.counts.total_cases, 1);
            // Only-growth: created + state_changed survive the reload.
            assert_eq!(snapshot.recent_events.len(), 2);
            revision_before_reload = snapshot.ledger_revision;

            let case_id = snapshot.cases[0].id.clone();
            reloaded
                .append_case_event(
                    &case_id,
                    WorkCaseEventKind::Note,
                    None,
                    Some("post-reload fact".into()),
                )
                .await
                .expect("append after reload");
        }
        let final_service = new_service(user_root).await;
        let snapshot = final_service.workboard_snapshot().await;
        assert_eq!(snapshot.recent_events.len(), 3);
        assert!(snapshot.ledger_revision > revision_before_reload);
    }

    #[tokio::test]
    async fn append_case_event_requires_known_case_and_accepts_terminal_cases() {
        let user_root = temp_user_root();
        let service = new_service(user_root).await;
        service
            .append_case_event("case_missing", WorkCaseEventKind::Note, None, None)
            .await
            .expect_err("unknown case must be rejected");

        let case = service
            .create_case("t".to_string(), None)
            .await
            .expect("create");
        service
            .transition_case(&case.id, WorkCaseState::Cancelled)
            .await
            .expect("cancel");

        // Facts can follow closure: terminal cases still accept events, and
        // blank optional fields are dropped.
        let event = service
            .append_case_event(
                &case.id,
                WorkCaseEventKind::Note,
                Some("   ".to_string()),
                Some("  ".to_string()),
            )
            .await
            .expect("terminal case accepts facts");
        assert_eq!(event.case_id, case.id);
        assert_eq!(event.run_id, None);
        assert_eq!(event.detail, None);
        assert!(event.id.starts_with("evt_"));
    }

    #[tokio::test]
    async fn runtime_writes_stamp_subject_identity_and_owner_writes_stay_unstamped() {
        let user_root = temp_user_root();
        let identity = SubjectIdentity::current_unhashed();
        let case_id;
        {
            let service = new_service(user_root.clone()).await;
            let case = service
                .create_case("keep main green".to_string(), None)
                .await
                .expect("create case");
            case_id = case.id.clone();

            let event = service
                .append_case_event_with_identity(
                    &case.id,
                    WorkCaseEventKind::Note,
                    Some("session_identity".to_string()),
                    Some("runtime note".to_string()),
                    Some(identity.clone()),
                )
                .await
                .expect("identity-stamped event");
            assert_eq!(event.identity, Some(identity.clone()));
            assert!(!event.identity.as_ref().expect("identity").has_focus_hash());

            // Owner-driven writes stay unstamped: no event fabricates a
            // subject identity of its own.
            service
                .approve_proposal(&case_id)
                .await
                .expect("approve proposal");
            let events = service.case_events(&case_id).await;
            let created = events
                .iter()
                .find(|event| event.kind == WorkCaseEventKind::Created)
                .expect("created event");
            assert_eq!(created.identity, None);
            let approved = events
                .iter()
                .find(|event| {
                    event.kind == WorkCaseEventKind::StateChanged
                        && event.detail.as_deref() == Some("proposed -> active (by owner)")
                })
                .expect("owner approval event");
            assert_eq!(approved.identity, None);
        }

        // The stamped identity survives the append-only store reload.
        let reloaded = new_service(user_root).await;
        let events = reloaded.case_events(&case_id).await;
        let stamped = events
            .iter()
            .find(|event| event.run_id.as_deref() == Some("session_identity"))
            .expect("stamped event survives reload");
        assert_eq!(stamped.identity, Some(identity));
    }

    #[tokio::test]
    async fn open_case_as_host_activates_and_records_actor_provenance() {
        let user_root = temp_user_root();
        let service = new_service(user_root).await;

        let case = service
            .open_case(
                "keep main green".to_string(),
                Some("main is green again".to_string()),
                Some("start a repair run".to_string()),
                vec![NewWorkItem {
                    title: "repair the red build".to_string(),
                    acceptance: Some("cargo test -p demo".to_string()),
                }],
                WorkCaseActor::Host,
            )
            .await
            .expect("host self-open");

        assert_eq!(case.state, WorkCaseState::Active);
        assert_eq!(case.outcome.as_deref(), Some("main is green again"));
        assert_eq!(case.next_action.as_deref(), Some("start a repair run"));
        assert_eq!(case.work_items.len(), 1);
        assert_eq!(case.work_items[0].state, WorkItemState::Pending);
        assert_eq!(
            case.work_items[0].acceptance.as_deref(),
            Some("cargo test -p demo")
        );

        let events = service.case_events(&case.id).await;
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].kind, WorkCaseEventKind::Created);
        assert_eq!(events[0].detail.as_deref(), Some("opened by host"));
        assert_eq!(events[0].identity, None, "events never fabricate identity");
        assert_eq!(events[1].kind, WorkCaseEventKind::StateChanged);
        assert_eq!(
            events[1].detail.as_deref(),
            Some("proposed -> active (by host)")
        );
    }

    #[tokio::test]
    async fn owner_open_stays_proposed_until_approval() {
        let user_root = temp_user_root();
        let service = new_service(user_root).await;

        let case = service
            .open_case(
                "proposal".to_string(),
                None,
                None,
                Vec::new(),
                WorkCaseActor::Owner,
            )
            .await
            .expect("owner open");

        assert_eq!(case.state, WorkCaseState::Proposed);
        let events = service.case_events(&case.id).await;
        assert_eq!(events.len(), 1, "a proposal does not transition yet");
        assert_eq!(events[0].kind, WorkCaseEventKind::Created);
        assert_eq!(events[0].detail.as_deref(), Some("opened by owner"));

        let approved = service
            .approve_proposal(&case.id)
            .await
            .expect("approve proposal");
        assert_eq!(approved.state, WorkCaseState::Active);

        let events = service.case_events(&case.id).await;
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].kind, WorkCaseEventKind::StateChanged);
        assert_eq!(
            events[1].detail.as_deref(),
            Some("proposed -> active (by owner)")
        );

        // Double-click idempotency: already active, no duplicate event.
        let again = service
            .approve_proposal(&case.id)
            .await
            .expect("approve again");
        assert_eq!(again.state, WorkCaseState::Active);
        assert_eq!(service.case_events(&case.id).await.len(), 2);
    }

    #[tokio::test]
    async fn approve_proposal_rejects_unknown_terminal_and_blocked_cases() {
        let user_root = temp_user_root();
        let service = new_service(user_root).await;

        service
            .approve_proposal("case_missing")
            .await
            .expect_err("unknown case must be rejected");

        let cancelled = service
            .open_case(
                "withdrawn".to_string(),
                None,
                None,
                Vec::new(),
                WorkCaseActor::Owner,
            )
            .await
            .expect("owner open");
        service
            .cancel_case(&cancelled.id, Some("withdrawn".to_string()))
            .await
            .expect("cancel proposal");
        service
            .approve_proposal(&cancelled.id)
            .await
            .expect_err("a cancelled proposal can no longer be approved");

        let blocked = service
            .open_case(
                "blocked".to_string(),
                None,
                None,
                Vec::new(),
                WorkCaseActor::Host,
            )
            .await
            .expect("host open");
        service
            .transition_case(&blocked.id, WorkCaseState::Blocked)
            .await
            .expect("block");
        service
            .approve_proposal(&blocked.id)
            .await
            .expect_err("only a proposed case can be approved");
    }

    #[tokio::test]
    async fn cancel_case_records_actor_suffix_and_optional_reason() {
        let user_root = temp_user_root();
        let service = new_service(user_root).await;

        let proposed = service
            .open_case(
                "duplicate".to_string(),
                None,
                None,
                Vec::new(),
                WorkCaseActor::Owner,
            )
            .await
            .expect("owner open");
        let cancelled = service
            .cancel_case(&proposed.id, Some("  duplicate of #12  ".to_string()))
            .await
            .expect("cancel proposal");
        assert_eq!(cancelled.state, WorkCaseState::Cancelled);
        let events = service.case_events(&proposed.id).await;
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].kind, WorkCaseEventKind::StateChanged);
        assert_eq!(
            events[1].detail.as_deref(),
            Some("proposed -> cancelled (by owner); reason: duplicate of #12")
        );

        // Replay idempotency: a second cancel is a no-op without an event.
        service
            .cancel_case(&proposed.id, None)
            .await
            .expect("cancel again");
        assert_eq!(service.case_events(&proposed.id).await.len(), 2);

        // Active cases cancel too; a blank reason is trimmed away.
        let active = service
            .open_case(
                "cancel mid-flight".to_string(),
                None,
                None,
                Vec::new(),
                WorkCaseActor::Host,
            )
            .await
            .expect("host open");
        service
            .cancel_case(&active.id, Some("   ".to_string()))
            .await
            .expect("cancel active");
        let events = service.case_events(&active.id).await;
        assert_eq!(
            events.last().expect("cancel event").detail.as_deref(),
            Some("active -> cancelled (by owner)")
        );
    }

    #[tokio::test]
    async fn cancel_case_rejects_states_the_machine_cannot_cancel() {
        let user_root = temp_user_root();
        let service = new_service(user_root).await;

        let review = service
            .open_case(
                "in review".to_string(),
                None,
                None,
                Vec::new(),
                WorkCaseActor::Host,
            )
            .await
            .expect("host open");
        service
            .transition_case(&review.id, WorkCaseState::Review)
            .await
            .expect("review");
        service
            .cancel_case(&review.id, None)
            .await
            .expect_err("review -> cancelled is not declared");

        let archived = service
            .open_case(
                "settled".to_string(),
                None,
                None,
                Vec::new(),
                WorkCaseActor::Host,
            )
            .await
            .expect("host open");
        for state in [
            WorkCaseState::Review,
            WorkCaseState::Closed,
            WorkCaseState::Archived,
        ] {
            service
                .transition_case(&archived.id, state)
                .await
                .expect("settle");
        }
        service
            .cancel_case(&archived.id, None)
            .await
            .expect_err("terminal cases never cancel again");
    }

    #[tokio::test]
    async fn open_case_trims_blank_fields_and_rejects_blank_titles() {
        let user_root = temp_user_root();
        let service = new_service(user_root).await;

        let case = service
            .open_case(
                "  trimmed title  ".to_string(),
                Some("   ".to_string()),
                Some("  next step  ".to_string()),
                vec![NewWorkItem {
                    title: "  trimmed step  ".to_string(),
                    acceptance: Some("   ".to_string()),
                }],
                WorkCaseActor::Owner,
            )
            .await
            .expect("open with blank optional fields");

        assert_eq!(case.title, "trimmed title");
        assert_eq!(case.outcome, None);
        assert_eq!(case.next_action.as_deref(), Some("next step"));
        assert_eq!(case.work_items[0].title, "trimmed step");
        assert_eq!(case.work_items[0].acceptance, None);

        service
            .open_case(
                "   ".to_string(),
                None,
                None,
                Vec::new(),
                WorkCaseActor::Owner,
            )
            .await
            .expect_err("blank case title rejected");
        service
            .open_case(
                "case".to_string(),
                None,
                None,
                vec![NewWorkItem {
                    title: "   ".to_string(),
                    acceptance: None,
                }],
                WorkCaseActor::Owner,
            )
            .await
            .expect_err("blank work-item title rejected");
    }

    #[tokio::test]
    async fn opened_case_and_actor_events_survive_reload() {
        let user_root = temp_user_root();
        let case_id;
        {
            let service = new_service(user_root.clone()).await;
            let case = service
                .open_case(
                    "durable host case".to_string(),
                    None,
                    Some("keep going".to_string()),
                    vec![NewWorkItem {
                        title: "step".to_string(),
                        acceptance: Some("cargo test".to_string()),
                    }],
                    WorkCaseActor::Host,
                )
                .await
                .expect("host open");
            case_id = case.id;
        }

        let reloaded = new_service(user_root).await;
        let case = reloaded.get_case(&case_id).await.expect("case reloaded");
        assert_eq!(case.state, WorkCaseState::Active);
        assert_eq!(case.next_action.as_deref(), Some("keep going"));
        assert_eq!(case.work_items.len(), 1);

        let events = reloaded.case_events(&case_id).await;
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].detail.as_deref(), Some("opened by host"));
        assert_eq!(
            events[1].detail.as_deref(),
            Some("proposed -> active (by host)")
        );
    }
}
