//! TheHost work-case ledger service.
//!
//! Owns the in-memory ledger and its persisted read/write cycle. The service
//! records responsibility state; it never schedules turns, executes tools, or
//! selects prompts. Standing orders stay ordinary cron jobs and are linked by
//! id, and runs (= sessions) are attributed through `link_run`.

use super::builtin_skill_slots;
use super::knowledge::{KnowledgeDistillOutcome, NewKnowledgeClaim};
use super::store::{
    generate_case_id, generate_event_id, generate_work_item_id, touch_case, TheHostCaseStore,
};
use crate::infrastructure::PathManager;
use crate::util::errors::{OpenBitFunError, OpenBitFunResult};
use chrono::Utc;
use log::info;
use openbitfun_product_domains::the_host::{
    case_opened_detail, state_change_detail, workboard_snapshot, CaseBudget, CaseBudgetStatus,
    KnowledgeClaim, KnowledgeSource, SkillSlot, SubjectIdentity, TheHostQuietWindow,
    TheHostSettingsFile, WorkCase, WorkCaseActor, WorkCaseEvent, WorkCaseEventKind, WorkCaseState,
    WorkItem, WorkItemState, WorkboardSnapshot, WORKBOARD_RECENT_EVENT_LIMIT,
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
    /// Governance settings (`settings.json`); absent fields read as the
    /// behavioral defaults through the read models, not as stored "off".
    settings: Arc<RwLock<TheHostSettingsFile>>,
    pub(super) knowledge: super::knowledge::TheHostKnowledge,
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
        let settings = store.load_settings().await?;
        let knowledge = super::knowledge::TheHostKnowledge::load(&store).await?;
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
            settings: Arc::new(RwLock::new(settings)),
            knowledge,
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
    /// The optional `budget` is advisory and never blocks the case; usage is
    /// derived from the runs attributed later.
    pub async fn open_case(
        &self,
        title: String,
        outcome: Option<String>,
        next_action: Option<String>,
        items: Vec<NewWorkItem>,
        opened_by: WorkCaseActor,
        budget: Option<CaseBudget>,
    ) -> OpenBitFunResult<WorkCase> {
        self.open_case_with_identity(title, outcome, next_action, items, opened_by, None, budget)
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
        budget: Option<CaseBudget>,
    ) -> OpenBitFunResult<WorkCase> {
        let title = title.trim().to_string();
        if title.is_empty() {
            return Err(OpenBitFunError::validation(
                "TheHost work case title must not be empty".to_string(),
            ));
        }
        if let Some(budget) = budget.as_ref() {
            validate_case_budget(budget)?;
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
                budget,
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
        self.record_budget_note_if_needed(&case.id).await;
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

    /// Sets (or clears) the single next action of a case. The change lands an
    /// audit note attributed to `actor`, so the ledger answers who moved the
    /// case forward. `identity` follows the writer context: the repair loop
    /// stamps its runtime identity, interactive callers pass `None`.
    pub async fn set_next_action(
        &self,
        case_id: &str,
        next_action: Option<String>,
        actor: CaseActionActor,
        identity: Option<SubjectIdentity>,
    ) -> OpenBitFunResult<WorkCase> {
        let (snapshot, changed) = self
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
        if changed {
            let detail = match snapshot.next_action.as_deref() {
                Some(action) => format!(
                    "{NEXT_ACTION_SET_NOTE_PREFIX}{action} (by {})",
                    actor.as_str()
                ),
                None => format!(
                    "{NEXT_ACTION_SET_NOTE_PREFIX}cleared (by {})",
                    actor.as_str()
                ),
            };
            self.record_event(
                case_id,
                WorkCaseEventKind::Note,
                None,
                Some(detail),
                identity,
            )
            .await;
        }
        Ok(snapshot)
    }

    /// Links (or unlinks) the standing-order cron job that keeps producing
    /// runs for this case. A link change lands an audit note (`created` when
    /// a job is linked, `removed` when it is cleared); re-linking the same
    /// job is a no-op so repair attempts never re-trace the fact. `identity`
    /// follows the writer context, same contract as [`Self::set_next_action`].
    pub async fn set_standing_order(
        &self,
        case_id: &str,
        cron_job_id: Option<String>,
        identity: Option<SubjectIdentity>,
    ) -> OpenBitFunResult<WorkCase> {
        let mut previous_job_id = None;
        let (snapshot, changed) = self
            .mutate(case_id, |case| {
                let cron_job_id = cron_job_id.filter(|value| !value.trim().is_empty());
                if case.standing_order_id == cron_job_id {
                    return Ok(false);
                }
                previous_job_id = case.standing_order_id.clone();
                case.standing_order_id = cron_job_id;
                Ok(true)
            })
            .await?;
        if changed {
            let detail = match snapshot.standing_order_id.as_deref() {
                Some(job_id) => format!("{STANDING_ORDER_CREATED_NOTE_PREFIX}{job_id}"),
                None => format!(
                    "{STANDING_ORDER_REMOVED_NOTE_PREFIX}{}",
                    previous_job_id.unwrap_or_default()
                ),
            };
            self.record_event(
                case_id,
                WorkCaseEventKind::Note,
                None,
                Some(detail),
                identity,
            )
            .await;
        }
        Ok(snapshot)
    }

    /// Sets (or clears) the advisory run budget of a case. The budget never
    /// blocks: when usage is already past the threshold the new budget lands
    /// an advisory note, never a `Blocked` state. A zero allowance and a
    /// threshold above 100% are rejected so no degenerate budget is persisted.
    pub async fn set_case_budget(
        &self,
        case_id: &str,
        budget: Option<CaseBudget>,
    ) -> OpenBitFunResult<WorkCase> {
        if let Some(budget) = budget.as_ref() {
            validate_case_budget(budget)?;
        }
        let requested = budget;
        let mut previous_budget = None;
        let (snapshot, changed) = self
            .mutate(case_id, |case| {
                ensure_case_mutable(case)?;
                if case.budget == requested {
                    return Ok(false);
                }
                previous_budget = case.budget.clone();
                case.budget = requested;
                Ok(true)
            })
            .await?;
        if changed {
            let used = snapshot.run_ids.len() as u32;
            let detail = match snapshot.budget.as_ref() {
                Some(budget) => format!(
                    "{BUDGET_SET_NOTE_PREFIX}{used}/{} turns, warn at {}%",
                    budget.max_turns, budget.warn_at_pct
                ),
                None => format!("{BUDGET_SET_NOTE_PREFIX}cleared"),
            };
            self.record_event(case_id, WorkCaseEventKind::Note, None, Some(detail), None)
                .await;
        }
        // R4 G batch: a raise that leaves an enforced, previously-exceeded
        // budget releases a blocked case automatically (Blocked -> Active is
        // a legal transition), so the owner fix needs no second manual step.
        // The rule reads the *previous* budget, not the ledger history: a
        // case blocked for any other reason (or blocked while warn-only)
        // never auto-releases.
        if snapshot.state == WorkCaseState::Blocked {
            if let Some(previous) = previous_budget.as_ref().filter(|budget| budget.enforce) {
                let used = snapshot.run_ids.len() as u32;
                if previous.status(used) == CaseBudgetStatus::Exceeded {
                    self.transition_case_with_identity(case_id, WorkCaseState::Active, None)
                        .await?;
                    if let Some(budget) = snapshot.budget.as_ref() {
                        self.record_event(
                            case_id,
                            WorkCaseEventKind::Note,
                            None,
                            Some(format!(
                                "{BUDGET_RAISED_NOTE_PREFIX}case released at {used}/{} turns",
                                budget.max_turns
                            )),
                            None,
                        )
                        .await;
                    }
                }
            }
        }
        // Runs may predate the budget: recompute now so a migration warns
        // immediately. A repeated set heals a crash between persist and note
        // without duplicating an existing fact.
        self.record_budget_note_if_needed(case_id).await;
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
            self.record_budget_note_if_needed(case_id).await;
        }
        Ok(snapshot)
    }

    /// Adds a verifiable work item to a case. The addition lands an audit
    /// note; `identity` follows the writer context, same contract as
    /// [`Self::set_next_action`].
    pub async fn add_work_item(
        &self,
        case_id: &str,
        title: String,
        acceptance: Option<String>,
        identity: Option<SubjectIdentity>,
    ) -> OpenBitFunResult<WorkItem> {
        let title = title.trim().to_string();
        if title.is_empty() {
            return Err(OpenBitFunError::validation(
                "TheHost work item title must not be empty".to_string(),
            ));
        }

        let now = now_ms();
        // The audit note goes through the public event API, which takes the
        // mutation lock itself: the lock is scoped to the mutation below so
        // the record call never runs while it is held.
        let (case_snapshot, item) = {
            let _guard = self.mutation_lock.lock().await;
            let mut cases = self.cases.write().await;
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
            let case_snapshot = case.clone();
            self.persist_locked(&cases).await?;
            info!(
                "TheHost work item added: case={} item={} at={}",
                case_snapshot.id, item.id, now
            );
            (case_snapshot, item)
        };
        self.record_event(
            case_id,
            WorkCaseEventKind::Note,
            None,
            Some(format!("{WORK_ITEM_ADDED_NOTE_PREFIX}{}", item.title)),
            identity,
        )
        .await;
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
        let _guard = self.mutation_lock.lock().await;
        if !self.cases.read().await.contains_key(case_id) {
            return Err(unknown_case_error(case_id));
        }
        self.append_event_locked(case_id, kind, run_id, detail, identity)
            .await
    }

    /// Appends one fact while the caller holds `mutation_lock`. Automatic
    /// writers that already hold the lock (for example the advisory budget
    /// check) use this instead of re-entering the public API.
    async fn append_event_locked(
        &self,
        case_id: &str,
        kind: WorkCaseEventKind,
        run_id: Option<String>,
        detail: Option<String>,
        identity: Option<SubjectIdentity>,
    ) -> OpenBitFunResult<WorkCaseEvent> {
        let run_id = run_id.filter(|value| !value.trim().is_empty());
        let detail = detail.filter(|value| !value.trim().is_empty());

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
        let mut snapshot = workboard_snapshot(&case_values, &events, WORKBOARD_RECENT_EVENT_LIMIT);
        // The wire carries the stored window verbatim: `None` is unwritten
        // storage, and surfaces resolve the behavioral default themselves.
        snapshot.quiet_window = self.settings.read().await.quiet_window.clone();
        snapshot
    }

    /// Snapshot of the distilled knowledge claims, in claim order.
    pub async fn list_knowledge_claims(&self) -> Vec<KnowledgeClaim> {
        self.knowledge.list_claims().await
    }

    /// Snapshot of the skill slots projected on the capability page.
    ///
    /// V1 enumerates the real built-in closures (a pure product fact, no IO),
    /// so the read never fails; the UI keeps its defensive empty state only
    /// for contract drift.
    pub async fn list_skill_slots(&self) -> Vec<SkillSlot> {
        builtin_skill_slots()
    }

    /// Distills one candidate claim from a statement and its provenance.
    ///
    /// The rules are fixed and pinned by tests: the statement is trimmed and
    /// whitespace-normalized, at least one non-blank source is required ("no
    /// source, no claim"), a matching statement merges provenance into the
    /// existing claim instead of creating a duplicate, and confidence follows
    /// the documented fixed rule.
    pub async fn distill_knowledge_claim(
        &self,
        statement: String,
        sources: Vec<KnowledgeSource>,
    ) -> OpenBitFunResult<KnowledgeDistillOutcome> {
        self.knowledge
            .distill(&self.store, NewKnowledgeClaim::new(statement, sources))
            .await
    }

    /// The full event ledger in append order, for exports. The snapshot's
    /// `recent_events` is a capped projection (newest first); an audit export
    /// needs every fact, so this hands out the uncapped append-order tail.
    pub async fn all_events(&self) -> Vec<WorkCaseEvent> {
        self.events.read().await.clone()
    }

    /// The effective quiet window (R4 F batch): the stored value when one has
    /// been written, otherwise the behavioral default (enabled, 23:00–07:30
    /// local time). Absent storage is *unwritten storage*, not a stored
    /// "off" — the D3 decision — so upgrades and fresh installs observe the
    /// same default.
    pub async fn quiet_window(&self) -> TheHostQuietWindow {
        let stored = self.settings.read().await.quiet_window.clone();
        stored.unwrap_or_else(TheHostQuietWindow::default_window)
    }

    /// The *stored* quiet window verbatim (`None` = unwritten storage), for
    /// snapshots and surfaces that must show what is on disk instead of the
    /// resolved default.
    pub async fn stored_quiet_window(&self) -> Option<TheHostQuietWindow> {
        self.settings.read().await.quiet_window.clone()
    }

    /// Writes the quiet window. `None` clears back to unwritten storage,
    /// which reads as the behavioral default. A degenerate window (edges
    /// outside one day, empty span) is rejected: the gate must fail open on
    /// absent config, never on a value that cannot be interpreted.
    pub async fn set_quiet_window(
        &self,
        window: Option<TheHostQuietWindow>,
    ) -> OpenBitFunResult<()> {
        if let Some(window) = window.as_ref() {
            if !window.is_valid() {
                return Err(OpenBitFunError::validation(
                    "TheHost quiet window edges must be minutes of one day and the span must not be empty"
                        .to_string(),
                ));
            }
        }
        {
            let mut settings = self.settings.write().await;
            settings.quiet_window = window;
        }
        let snapshot = self.settings.read().await.clone();
        self.store.save_settings(&snapshot).await
    }

    /// Distills the current append-only ledger log into the knowledge base.
    ///
    /// Idempotent: structural bookkeeping and advisory budget notes are
    /// skipped, and re-running only merges provenance that is not cited yet.
    pub async fn distill_ledger_knowledge(&self) -> OpenBitFunResult<Vec<KnowledgeDistillOutcome>> {
        let events = self.events.read().await.clone();
        let candidates: Vec<NewKnowledgeClaim> = events
            .iter()
            .filter_map(NewKnowledgeClaim::from_ledger_event)
            .collect();
        self.knowledge.distill_all(&self.store, candidates).await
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

    /// Recomputes the advisory budget of a case from its attributed runs and
    /// lands a `note` fact when usage reaches the warning threshold or the
    /// allowance. Warn-only: the case state is never touched. The latest
    /// budget note is compared first, so recomputing at the same usage does
    /// not duplicate a fact, and no private marker is persisted for dedupe.
    async fn record_budget_note_if_needed(&self, case_id: &str) {
        let _guard = self.mutation_lock.lock().await;
        let case = match self.cases.read().await.get(case_id).cloned() {
            Some(case) => case,
            None => return,
        };
        let Some(budget) = case.budget.as_ref() else {
            return;
        };
        let used = case.run_ids.len() as u32;
        let Some(detail) = budget_note_detail(budget, used) else {
            return;
        };
        let latest_budget_note = {
            let events = self.events.read().await;
            events
                .iter()
                .rev()
                .find(|event| {
                    event.case_id == case_id
                        && event.kind == WorkCaseEventKind::Note
                        && event.detail.as_deref().is_some_and(is_budget_fact_note)
                })
                .and_then(|event| event.detail.clone())
        };
        if latest_budget_note.as_deref() == Some(detail.as_str()) {
            return;
        }
        if let Err(error) = self
            .append_event_locked(case_id, WorkCaseEventKind::Note, None, Some(detail), None)
            .await
        {
            log::warn!(
                "TheHost budget note append failed: case={} error={}",
                case_id,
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

/// Stable prefix shared by every advisory budget note, used to find the most
/// recent budget fact without adding a dedicated event kind or marker.
pub(super) const BUDGET_NOTE_PREFIX: &str = "budget ";

/// Stable prefixes of the audit notes landed by the case-domain mutation
/// APIs (R4 E batch). Every new audit trace must be added here so the
/// knowledge distillation keeps excluding audit facts from claims. The
/// eight event kinds stay unchanged; audit traces are plain notes.
pub(super) const BUDGET_SET_NOTE_PREFIX: &str = "budget set: ";
pub(super) const BUDGET_HELD_NOTE_PREFIX: &str = "budget held: ";
pub(super) const BUDGET_RAISED_NOTE_PREFIX: &str = "budget raised: ";
pub(super) const STANDING_ORDER_CREATED_NOTE_PREFIX: &str = "standing order created: job ";
pub(super) const STANDING_ORDER_REMOVED_NOTE_PREFIX: &str = "standing order removed: job ";
pub(super) const NEXT_ACTION_SET_NOTE_PREFIX: &str = "next action set: ";
pub(super) const WORK_ITEM_ADDED_NOTE_PREFIX: &str = "work item added: ";
/// Permission decisions that denied a tool call (R5). The source of the deny
/// is encoded in the detail; blacklist-covered denies keep their dedicated
/// `blacklist_hit` event and never land this note.
pub(super) const PERMISSION_DENIED_NOTE_PREFIX: &str = "permission denied: ";
pub(super) const PERMISSION_CANCELLED_NOTE_PREFIX: &str = "permission cancelled: ";

/// Whether a ledger note detail is an audit/advisory fact rather than
/// distillable knowledge. Producers and the distillation rule share this
/// list so a new audit note can never silently become a knowledge claim.
pub(super) fn is_audit_note_detail(detail: &str) -> bool {
    detail.starts_with(BUDGET_NOTE_PREFIX)
        || detail.starts_with(STANDING_ORDER_CREATED_NOTE_PREFIX)
        || detail.starts_with(STANDING_ORDER_REMOVED_NOTE_PREFIX)
        || detail.starts_with(NEXT_ACTION_SET_NOTE_PREFIX)
        || detail.starts_with(WORK_ITEM_ADDED_NOTE_PREFIX)
        || detail.starts_with(PERMISSION_DENIED_NOTE_PREFIX)
        || detail.starts_with(PERMISSION_CANCELLED_NOTE_PREFIX)
}

/// Budget fact notes whose latest instance is the dedupe anchor for
/// [`TheHostService::record_budget_note_if_needed`]. Setting or raising a
/// budget lands `budget set:` audit notes that share the `budget ` prefix
/// but are not usage facts, so they must not anchor the dedupe.
fn is_budget_fact_note(detail: &str) -> bool {
    detail.starts_with(BUDGET_NOTE_PREFIX)
        && !detail.starts_with(BUDGET_SET_NOTE_PREFIX)
        && !detail.starts_with(BUDGET_HELD_NOTE_PREFIX)
        && !detail.starts_with(BUDGET_RAISED_NOTE_PREFIX)
}

/// Actor of an owner-visible case mutation, attributed in audit notes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CaseActionActor {
    /// Reserved for the owner-facing case editing UI; production callers
    /// are the repair loop (`Host`) and the attribution paths today.
    #[allow(dead_code)]
    Owner,
    Host,
}

impl CaseActionActor {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            CaseActionActor::Owner => "owner",
            CaseActionActor::Host => "host",
        }
    }
}

fn validate_case_budget(budget: &CaseBudget) -> OpenBitFunResult<()> {
    if budget.max_turns == 0 {
        return Err(OpenBitFunError::validation(
            "TheHost case budget max turns must be greater than zero".to_string(),
        ));
    }
    if budget.warn_at_pct > 100 {
        return Err(OpenBitFunError::validation(
            "TheHost case budget warn threshold must be between 0 and 100".to_string(),
        ));
    }
    Ok(())
}

/// Stable ledger detail of an advisory budget fact. `None` means usage is
/// still below the warning threshold and no fact should land.
fn budget_note_detail(budget: &CaseBudget, used: u32) -> Option<String> {
    let pct = budget.used_pct(used);
    match budget.status(used) {
        CaseBudgetStatus::Within => None,
        CaseBudgetStatus::Warning => Some(format!(
            "budget warning: {used}/{} turns ({pct}%, threshold {}%)",
            budget.max_turns, budget.warn_at_pct
        )),
        CaseBudgetStatus::Exceeded => Some(format!(
            "budget exceeded: {used}/{} turns ({pct}%)",
            budget.max_turns
        )),
    }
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

    fn budget(max_turns: u32, warn_at_pct: u8) -> CaseBudget {
        CaseBudget {
            max_turns,
            warn_at_pct,
            enforce: false,
        }
    }

    fn budget_notes(events: &[WorkCaseEvent]) -> Vec<&str> {
        events
            .iter()
            .filter(|event| {
                event.kind == WorkCaseEventKind::Note
                    && event
                        .detail
                        .as_deref()
                        .is_some_and(|detail| detail.starts_with(BUDGET_NOTE_PREFIX))
            })
            .filter_map(|event| event.detail.as_deref())
            .collect()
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
            .add_work_item(
                &case.id,
                "step".to_string(),
                Some("cargo test".into()),
                None,
            )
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
                .set_standing_order(&case.id, Some("cron_9f8e7d6c".into()), None)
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
            .add_work_item(
                &kept.id,
                "step".to_string(),
                Some("cargo test".into()),
                None,
            )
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

        // Automatic events: two created, one state_changed, one run_linked,
        // plus the work-item audit note (E batch). Self-reports to
        // NeedsVerification deliberately do not add events.
        let mut kinds: Vec<&str> = snapshot
            .recent_events
            .iter()
            .map(|event| event.kind.as_str())
            .collect();
        kinds.sort_unstable();
        assert_eq!(
            kinds,
            vec!["created", "created", "note", "run_linked", "state_changed"]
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
                None,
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
                None,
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
                None,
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
                None,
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
                None,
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
                None,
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
                None,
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
                None,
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
                None,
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
                None,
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
                None,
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
                    None,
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

    #[tokio::test]
    async fn the_host_budget_warns_from_linked_runs_without_blocking() {
        let user_root = temp_user_root();
        let service = new_service(user_root).await;
        let case = service
            .open_case(
                "budgeted".to_string(),
                None,
                None,
                Vec::new(),
                WorkCaseActor::Host,
                Some(budget(3, 50)),
            )
            .await
            .expect("host open with budget");
        assert_eq!(case.state, WorkCaseState::Active);
        assert_eq!(case.budget, Some(budget(3, 50)));
        assert!(
            budget_notes(&service.case_events(&case.id).await).is_empty(),
            "an empty case is below the warning threshold"
        );

        // 1/3 = 33% stays within; 2/3 = 66% crosses the 50% threshold.
        service
            .link_run(&case.id, "session_1")
            .await
            .expect("link 1");
        assert!(budget_notes(&service.case_events(&case.id).await).is_empty());
        let warned = service
            .link_run(&case.id, "session_2")
            .await
            .expect("link 2");
        assert_eq!(
            warned.state,
            WorkCaseState::Active,
            "budget warnings never block the case"
        );
        assert_eq!(
            budget_notes(&service.case_events(&case.id).await),
            vec!["budget warning: 2/3 turns (66%, threshold 50%)"]
        );

        // 3/3 uses the allowance up: exceeded, still advisory.
        let exceeded = service
            .link_run(&case.id, "session_3")
            .await
            .expect("link 3");
        assert_eq!(exceeded.state, WorkCaseState::Active);
        assert_eq!(
            budget_notes(&service.case_events(&case.id).await),
            vec![
                "budget warning: 2/3 turns (66%, threshold 50%)",
                "budget exceeded: 3/3 turns (100%)",
            ]
        );

        // A replayed attribution is a no-op: no fourth run, no duplicate note.
        service
            .link_run(&case.id, "session_3")
            .await
            .expect("replay link");
        assert_eq!(budget_notes(&service.case_events(&case.id).await).len(), 2);
        assert_eq!(
            service
                .get_case(&case.id)
                .await
                .expect("case")
                .run_ids
                .len(),
            3
        );
    }

    #[tokio::test]
    async fn the_host_budget_zero_threshold_warns_from_the_first_run() {
        let service = new_service(temp_user_root()).await;
        let case = service
            .open_case(
                "eager".to_string(),
                None,
                None,
                Vec::new(),
                WorkCaseActor::Host,
                Some(budget(5, 0)),
            )
            .await
            .expect("open with zero threshold");
        assert!(
            budget_notes(&service.case_events(&case.id).await).is_empty(),
            "zero usage never warns even with a zero threshold"
        );
        service.link_run(&case.id, "session_1").await.expect("link");
        assert_eq!(
            budget_notes(&service.case_events(&case.id).await),
            vec!["budget warning: 1/5 turns (20%, threshold 0%)"]
        );
    }

    #[tokio::test]
    async fn the_host_set_case_budget_tracks_existing_runs_and_persists() {
        let user_root = temp_user_root();
        let case_id;
        {
            let service = new_service(user_root.clone()).await;
            let case = service
                .open_case(
                    "legacy".to_string(),
                    None,
                    None,
                    Vec::new(),
                    WorkCaseActor::Host,
                    None,
                )
                .await
                .expect("open without budget");
            case_id = case.id.clone();
            service.link_run(&case_id, "session_1").await.expect("link");
            service.link_run(&case_id, "session_2").await.expect("link");
            assert!(
                budget_notes(&service.case_events(&case_id).await).is_empty(),
                "runs without a budget never warn"
            );

            // A budget set below the derived usage warns immediately. The
            // set action itself is an audit fact (E batch), so the ledger
            // carries both the action note and the derived usage fact.
            let updated = service
                .set_case_budget(&case_id, Some(budget(2, 80)))
                .await
                .expect("set budget");
            assert_eq!(updated.budget, Some(budget(2, 80)));
            assert_eq!(
                budget_notes(&service.case_events(&case_id).await),
                vec![
                    "budget set: 2/2 turns, warn at 80%",
                    "budget exceeded: 2/2 turns (100%)",
                ]
            );

            // Repeating the same budget duplicates no fact.
            service
                .set_case_budget(&case_id, Some(budget(2, 80)))
                .await
                .expect("set same budget");
            assert_eq!(budget_notes(&service.case_events(&case_id).await).len(), 2);
        }

        let reloaded = new_service(user_root.clone()).await;
        let case = reloaded.get_case(&case_id).await.expect("case reloaded");
        assert_eq!(case.budget, Some(budget(2, 80)));
        assert_eq!(budget_notes(&reloaded.case_events(&case_id).await).len(), 2);

        // Clearing the budget stops advisory tracking without changing runs.
        reloaded
            .set_case_budget(&case_id, None)
            .await
            .expect("clear budget");
        reloaded
            .link_run(&case_id, "session_3")
            .await
            .expect("link after clear");
        assert_eq!(budget_notes(&reloaded.case_events(&case_id).await).len(), 3);
        let cleared = reloaded.get_case(&case_id).await.expect("case");
        assert_eq!(cleared.budget, None);
        assert_eq!(cleared.run_ids.len(), 3);
    }

    /// Collects the note details of one case, in ledger order.
    async fn note_details(service: &TheHostService, case_id: &str) -> Vec<String> {
        service
            .case_events(case_id)
            .await
            .iter()
            .filter(|event| event.kind == WorkCaseEventKind::Note)
            .filter_map(|event| event.detail.clone())
            .collect()
    }

    #[tokio::test]
    async fn the_host_audit_notes_trace_case_domain_actions() {
        let service = new_service(temp_user_root()).await;
        let case = service
            .create_case("audited".to_string(), None)
            .await
            .expect("create");

        service
            .set_case_budget(&case.id, Some(budget(4, 50)))
            .await
            .expect("set budget");
        service
            .set_standing_order(&case.id, Some("cron_audit_1".into()), None)
            .await
            .expect("link standing order");
        service
            .set_next_action(
                &case.id,
                Some("await draft PR".into()),
                CaseActionActor::Owner,
                None,
            )
            .await
            .expect("set next action");
        service
            .add_work_item(&case.id, "repair the build".to_string(), None, None)
            .await
            .expect("add work item");

        assert_eq!(
            note_details(&service, &case.id).await,
            vec![
                "budget set: 0/4 turns, warn at 50%",
                "standing order created: job cron_audit_1",
                "next action set: await draft PR (by owner)",
                "work item added: repair the build",
            ]
        );

        // Unlinking and clearing are traced facts, too.
        service
            .set_standing_order(&case.id, None, None)
            .await
            .expect("unlink standing order");
        service
            .set_case_budget(&case.id, None)
            .await
            .expect("clear budget");
        let details = note_details(&service, &case.id).await;
        let tail = &details[details.len() - 2..];
        assert_eq!(
            tail,
            vec![
                "standing order removed: job cron_audit_1",
                "budget set: cleared",
            ]
        );
    }

    #[tokio::test]
    async fn the_host_audit_notes_stay_silent_without_a_change() {
        let service = new_service(temp_user_root()).await;
        let case = service
            .create_case("idempotent".to_string(), None)
            .await
            .expect("create");

        service
            .set_case_budget(&case.id, Some(budget(4, 50)))
            .await
            .expect("set budget");
        service
            .set_standing_order(&case.id, Some("cron_audit_1".into()), None)
            .await
            .expect("link standing order");
        service
            .set_next_action(
                &case.id,
                Some("await draft PR".into()),
                CaseActionActor::Host,
                None,
            )
            .await
            .expect("set next action");
        assert_eq!(note_details(&service, &case.id).await.len(), 3);

        // Repeating the same values is a no-op on the ledger: repair
        // attempts re-link the same standing order every tick and must not
        // re-trace the fact.
        service
            .set_case_budget(&case.id, Some(budget(4, 50)))
            .await
            .expect("set same budget");
        service
            .set_standing_order(&case.id, Some("cron_audit_1".into()), None)
            .await
            .expect("re-link same standing order");
        service
            .set_next_action(
                &case.id,
                Some("await draft PR".into()),
                CaseActionActor::Host,
                None,
            )
            .await
            .expect("set same next action");
        assert_eq!(
            note_details(&service, &case.id).await.len(),
            3,
            "same-value sets never land a second audit note"
        );
    }

    #[tokio::test]
    async fn the_host_audit_next_action_actor_is_attributed() {
        let service = new_service(temp_user_root()).await;
        let case = service
            .create_case("actors".to_string(), None)
            .await
            .expect("create");

        service
            .set_next_action(
                &case.id,
                Some("await review".into()),
                CaseActionActor::Owner,
                None,
            )
            .await
            .expect("owner set");
        service
            .set_next_action(
                &case.id,
                Some("retry the repair run".into()),
                CaseActionActor::Host,
                None,
            )
            .await
            .expect("host set");
        service
            .set_next_action(&case.id, None, CaseActionActor::Host, None)
            .await
            .expect("host clear");

        assert_eq!(
            note_details(&service, &case.id).await,
            vec![
                "next action set: await review (by owner)",
                "next action set: retry the repair run (by host)",
                "next action set: cleared (by host)",
            ]
        );
    }

    #[tokio::test]
    async fn the_host_quiet_window_read_model_defaults_on_and_persists_writes() {
        let user_root = temp_user_root();
        let service = new_service(user_root.clone()).await;

        // Unwritten storage reads as the behavioral default (D3: enabled,
        // 23:00-07:30 local), never as a stored "off".
        assert_eq!(
            service.quiet_window().await,
            TheHostQuietWindow::default_window()
        );
        assert_eq!(service.stored_quiet_window().await, None);

        // An explicit write lands verbatim and survives a reload.
        let window = TheHostQuietWindow {
            enabled: false,
            start_minute: 0,
            end_minute: 1440,
        };
        service
            .set_quiet_window(Some(window.clone()))
            .await
            .expect("write window");
        assert_eq!(service.stored_quiet_window().await, Some(window.clone()));
        let reloaded = new_service(user_root).await;
        assert_eq!(reloaded.stored_quiet_window().await, Some(window.clone()));
        assert_eq!(reloaded.quiet_window().await, window);

        // Clearing returns to unwritten storage, which reads as the default.
        reloaded.set_quiet_window(None).await.expect("clear window");
        assert_eq!(reloaded.stored_quiet_window().await, None);
        assert_eq!(
            reloaded.quiet_window().await,
            TheHostQuietWindow::default_window()
        );
    }

    #[tokio::test]
    async fn the_host_quiet_window_setter_rejects_degenerate_shapes() {
        let service = new_service(temp_user_root()).await;
        for (start, end) in [(720, 720), (1440, 500), (500, 1441), (1441, 0)] {
            let error = service
                .set_quiet_window(Some(TheHostQuietWindow {
                    enabled: true,
                    start_minute: start,
                    end_minute: end,
                }))
                .await
                .expect_err("a degenerate window must be rejected");
            assert!(
                format!("{error}").contains("quiet window"),
                "rejection names the setting: {error}"
            );
        }
        assert_eq!(service.stored_quiet_window().await, None);
    }

    #[tokio::test]
    async fn the_host_quiet_window_rides_the_workboard_snapshot() {
        let user_root = temp_user_root();
        let service = new_service(user_root).await;

        // Unwritten storage rides the wire as None: surfaces resolve the
        // behavioral default themselves.
        let snapshot = service.workboard_snapshot().await;
        assert_eq!(snapshot.quiet_window, None);

        let window = TheHostQuietWindow {
            enabled: false,
            start_minute: 0,
            end_minute: 1440,
        };
        service
            .set_quiet_window(Some(window.clone()))
            .await
            .expect("write window");
        let snapshot = service.workboard_snapshot().await;
        assert_eq!(snapshot.quiet_window, Some(window));
    }

    #[tokio::test]
    async fn the_host_raising_enforced_budget_releases_only_budget_blocks() {
        let service = new_service(temp_user_root()).await;
        let case = service
            .open_case(
                "budgeted".to_string(),
                None,
                None,
                Vec::new(),
                WorkCaseActor::Owner,
                Some(CaseBudget {
                    max_turns: 2,
                    warn_at_pct: 80,
                    enforce: true,
                }),
            )
            .await
            .expect("open with enforced budget");
        service
            .transition_case(&case.id, WorkCaseState::Active)
            .await
            .expect("activate");
        service
            .link_run(&case.id, "session_1")
            .await
            .expect("link 1");
        service
            .link_run(&case.id, "session_2")
            .await
            .expect("link 2");
        service
            .transition_case(&case.id, WorkCaseState::Blocked)
            .await
            .expect("block while exceeded");

        // Raising the enforced allowance past the usage releases the case.
        service
            .set_case_budget(&case.id, Some(budget(4, 80)))
            .await
            .expect("raise budget");
        let released = service.get_case(&case.id).await.expect("case");
        assert_eq!(
            released.state,
            WorkCaseState::Active,
            "raising the allowance releases the budget-blocked case"
        );
        assert!(service.case_events(&case.id).await.iter().any(|event| {
            event
                .detail
                .as_deref()
                .is_some_and(|detail| detail.starts_with("budget raised: case released"))
        }));

        // A blocked case whose previous budget was within its allowance
        // never auto-releases: the rule reads the previous budget, not the
        // ledger history.
        service
            .transition_case(&case.id, WorkCaseState::Blocked)
            .await
            .expect("re-block");
        service
            .set_case_budget(&case.id, Some(budget(6, 80)))
            .await
            .expect("raise again");
        assert_eq!(
            service.get_case(&case.id).await.expect("case").state,
            WorkCaseState::Blocked,
            "a non-budget block never auto-releases"
        );
    }

    #[tokio::test]
    async fn the_host_budget_set_note_never_anchors_budget_dedupe() {
        let service = new_service(temp_user_root()).await;
        let case = service
            .create_case("anchored".to_string(), None)
            .await
            .expect("create");
        service
            .link_run(&case.id, "session_1")
            .await
            .expect("link run");

        // 1/2 = 50% crosses the 50% threshold: the set action lands its
        // audit note and the derived warning fact follows.
        service
            .set_case_budget(&case.id, Some(budget(2, 50)))
            .await
            .expect("set budget");
        let facts: Vec<String> = note_details(&service, &case.id)
            .await
            .into_iter()
            .filter(|detail| detail.starts_with("budget warning: "))
            .collect();
        assert_eq!(facts.len(), 1, "the warning fact landed once");

        // A replayed link recomputes at the same usage. The latest
        // `budget `-prefixed note is the `budget set:` action, not the
        // warning fact, so the dedupe anchor must skip it.
        service
            .link_run(&case.id, "session_1")
            .await
            .expect("replay link");
        let facts: Vec<String> = note_details(&service, &case.id)
            .await
            .into_iter()
            .filter(|detail| detail.starts_with("budget warning: "))
            .collect();
        assert_eq!(
            facts.len(),
            1,
            "the set note must not anchor the budget dedupe"
        );
    }

    #[tokio::test]
    async fn the_host_budget_rejects_degenerate_allowance_and_threshold() {
        let service = new_service(temp_user_root()).await;
        service
            .open_case(
                "zero allowance".to_string(),
                None,
                None,
                Vec::new(),
                WorkCaseActor::Host,
                Some(budget(0, 80)),
            )
            .await
            .expect_err("zero allowance must be rejected");
        service
            .open_case(
                "threshold over 100".to_string(),
                None,
                None,
                Vec::new(),
                WorkCaseActor::Host,
                Some(budget(3, 101)),
            )
            .await
            .expect_err("threshold above 100 must be rejected");
        assert!(
            service.list_cases().await.is_empty(),
            "a rejected budget must not leave a case behind"
        );

        let case = service
            .open_case(
                "valid".to_string(),
                None,
                None,
                Vec::new(),
                WorkCaseActor::Host,
                Some(budget(3, 50)),
            )
            .await
            .expect("open with valid budget");
        service
            .set_case_budget(&case.id, Some(budget(0, 50)))
            .await
            .expect_err("zero allowance must be rejected on update");
        service
            .set_case_budget(&case.id, Some(budget(3, 101)))
            .await
            .expect_err("threshold above 100 must be rejected on update");
        let unchanged = service.get_case(&case.id).await.expect("case");
        assert_eq!(unchanged.budget, Some(budget(3, 50)));

        // Settled cases keep their books frozen.
        for state in [WorkCaseState::Review, WorkCaseState::Closed] {
            service
                .transition_case(&case.id, state)
                .await
                .expect("settle");
        }
        service
            .set_case_budget(&case.id, Some(budget(5, 80)))
            .await
            .expect_err("closed cases reject budget changes");
    }

    #[tokio::test]
    async fn the_host_legacy_cases_without_budget_never_warn() {
        let service = new_service(temp_user_root()).await;
        let case = service
            .create_case("legacy".to_string(), None)
            .await
            .expect("create");
        for index in 0..10 {
            service
                .link_run(&case.id, &format!("session_{index}"))
                .await
                .expect("link");
        }
        assert!(
            budget_notes(&service.case_events(&case.id).await).is_empty(),
            "a case without budget never lands budget facts"
        );
        let stored = service.get_case(&case.id).await.expect("case");
        assert_eq!(stored.budget, None);
        assert_eq!(stored.run_ids.len(), 10);
    }
}
