//! Trigger → attribution bridge (R0-09): cron turns become work-case runs.
//!
//! A standing order's cron job produces ordinary turns; this bridge is what
//! turns those turns into ledger facts. It reads the cron turn id
//! (`cronjob_{job_id}_{scheduled_at_ms}`), resolves the managed cron job to its
//! standing order through the registry alone (no scheduler round trip), and
//! attributes the run to the order's work case:
//!
//! - start: open the case (`proposed`/`blocked` → `active`) and link the run;
//! - finish: link defensively, and close the books (`review` → `closed` →
//!   `archived`) only when the run is success-colored and the case is green.
//!
//! Colors stay honest: a run that failed, was cancelled, or finished without a
//! proven success never closes a case, and the closure policy refuses while any
//! work item still awaits host verification (see [`green_closure_targets`]).
//! Attribution is idempotent — run links dedupe on the session id and the
//! closure walk is a no-op once archived — so event replays and host restarts
//! cannot double-attribute or double-close a case.

use std::sync::Arc;

use async_trait::async_trait;
use log::{info, warn};
use openbitfun_agent_runtime::event_bus::EventSubscriberResult;
use openbitfun_product_domains::the_host::{
    case_is_green, first_unresolved_work_item, green_closure_targets, CaseBudgetStatus,
    SubjectIdentity, WorkCase, WorkCaseEventKind, WorkCaseState,
};

use crate::agentic::events::{AgenticEvent, EventSubscriber};
use crate::util::errors::{OpenBitFunError, OpenBitFunResult};

use super::service::{unknown_case_error, TheHostService, BUDGET_HELD_NOTE_PREFIX};

/// Prefix of every turn id the cron service mints
/// (`cron/service.rs`: `cronjob_{job_id}_{pending_trigger_at_ms}`).
pub const CRON_TURN_ID_PREFIX: &str = "cronjob_";

/// The trigger a cron turn id encodes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronTurnTrigger {
    pub job_id: String,
    pub scheduled_at_ms: i64,
}

/// Parses a cron turn id into its job and scheduled-trigger timestamp.
///
/// The job id may itself contain underscores, so the timestamp is split off
/// the right. Anything that is not exactly `cronjob_{non-empty job}_[digits]`
/// is not a cron turn id.
pub fn parse_cron_turn_id(turn_id: &str) -> Option<CronTurnTrigger> {
    let rest = turn_id.strip_prefix(CRON_TURN_ID_PREFIX)?;
    let (job_id, scheduled) = rest.rsplit_once('_')?;
    if job_id.is_empty() || scheduled.is_empty() {
        return None;
    }
    if !scheduled.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let scheduled_at_ms = scheduled.parse::<i64>().ok()?;
    Some(CronTurnTrigger {
        job_id: job_id.to_string(),
        scheduled_at_ms,
    })
}

/// What one attribution attempt learned and did.
///
/// Every variant is a settled answer, never an error: malformed or foreign
/// turns are ordinary observations, and only ledger IO failures surface as
/// `Err`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CronTurnAttribution {
    /// Not a cron turn (user turns, subagent turns, manual sessions).
    NotCronTurn,
    /// A cron turn whose job has no managed standing order.
    Unmanaged { job_id: String },
    /// The standing order points at a case that is missing from the ledger.
    CaseMissing { case_id: String },
    /// The case is settled (`archived`/`cancelled`): the run is not attributed.
    CaseSettled {
        case_id: String,
        state: WorkCaseState,
    },
    /// The turn was attributed to a case.
    Attributed(CronTurnAttributionReport),
}

/// What one attributed turn changed in the ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronTurnAttributionReport {
    pub case_id: String,
    /// The case moved from `proposed`/`blocked` to `active`.
    pub opened_case: bool,
    /// The run (= session) was new to the case and is now linked.
    pub linked_run: bool,
    /// The success-colored finish closed and archived the case.
    pub closed_case: bool,
    /// Hops taken by the closure walk, in order (empty unless `closed_case`).
    pub closure_transitions: Vec<(WorkCaseState, WorkCaseState)>,
}

/// Result of one explicit green closure (关案归档).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GreenClosure {
    pub case_id: String,
    /// Hops taken, in order. Empty when the case was already archived.
    pub transitions: Vec<(WorkCaseState, WorkCaseState)>,
}

/// Resolution of a turn id through the standing-order registry.
enum TurnCase {
    NotCron,
    Unmanaged { job_id: String },
    Missing { case_id: String },
    Case(WorkCase),
}

impl TheHostService {
    /// Attributes a started cron turn: opens the case if needed and links the
    /// run. Idempotent for repeated events of the same turn.
    pub async fn attribute_cron_turn_started(
        &self,
        turn_id: &str,
        session_id: &str,
    ) -> OpenBitFunResult<CronTurnAttribution> {
        self.attribute_cron_turn_started_with_identity(turn_id, session_id, None)
            .await
    }

    /// [`Self::attribute_cron_turn_started`] on behalf of a runtime chain that
    /// knows the subject identity of the run: every new event carries it.
    pub async fn attribute_cron_turn_started_with_identity(
        &self,
        turn_id: &str,
        session_id: &str,
        identity: Option<SubjectIdentity>,
    ) -> OpenBitFunResult<CronTurnAttribution> {
        let session_id = session_id.trim();
        if session_id.is_empty() {
            return Err(OpenBitFunError::validation(
                "TheHost run attribution requires a session id".to_string(),
            ));
        }
        match self.resolve_cron_turn_case(turn_id).await {
            TurnCase::NotCron => Ok(CronTurnAttribution::NotCronTurn),
            TurnCase::Unmanaged { job_id } => Ok(CronTurnAttribution::Unmanaged { job_id }),
            TurnCase::Missing { case_id } => Ok(CronTurnAttribution::CaseMissing { case_id }),
            TurnCase::Case(case) => {
                self.attribute_run(case, turn_id, session_id, None, identity)
                    .await
            }
        }
    }

    /// Attributes a finished cron turn. `success` must be a proven success:
    /// only `true` may close the case green, while `false` (failed, cancelled,
    /// or unspecified) still links the run defensively.
    pub async fn attribute_cron_turn_finished(
        &self,
        turn_id: &str,
        session_id: &str,
        success: bool,
    ) -> OpenBitFunResult<CronTurnAttribution> {
        self.attribute_cron_turn_finished_with_identity(turn_id, session_id, success, None)
            .await
    }

    /// [`Self::attribute_cron_turn_finished`] on behalf of a runtime chain that
    /// knows the subject identity of the run: every new event carries it.
    pub async fn attribute_cron_turn_finished_with_identity(
        &self,
        turn_id: &str,
        session_id: &str,
        success: bool,
        identity: Option<SubjectIdentity>,
    ) -> OpenBitFunResult<CronTurnAttribution> {
        let session_id = session_id.trim();
        if session_id.is_empty() {
            return Err(OpenBitFunError::validation(
                "TheHost run attribution requires a session id".to_string(),
            ));
        }
        match self.resolve_cron_turn_case(turn_id).await {
            TurnCase::NotCron => Ok(CronTurnAttribution::NotCronTurn),
            TurnCase::Unmanaged { job_id } => Ok(CronTurnAttribution::Unmanaged { job_id }),
            TurnCase::Missing { case_id } => Ok(CronTurnAttribution::CaseMissing { case_id }),
            TurnCase::Case(case) => {
                self.attribute_run(case, turn_id, session_id, Some(success), identity)
                    .await
            }
        }
    }

    /// Closes and archives a case whose work is fully host-verified.
    ///
    /// Refuses loudly while any work item is still unresolved: a case is never
    /// closed on a guess. Already-archived cases are an idempotent no-op.
    pub async fn close_green_case(&self, case_id: &str) -> OpenBitFunResult<GreenClosure> {
        self.close_green_case_with_detail(case_id, None, None).await
    }

    /// [`Self::close_green_case`] on behalf of a runtime chain that knows the
    /// subject identity of the producing run: the closure events carry it.
    pub async fn close_green_case_with_identity(
        &self,
        case_id: &str,
        identity: SubjectIdentity,
    ) -> OpenBitFunResult<GreenClosure> {
        self.close_green_case_with_detail(case_id, None, Some(identity))
            .await
    }

    async fn close_green_case_with_detail(
        &self,
        case_id: &str,
        detail: Option<String>,
        identity: Option<SubjectIdentity>,
    ) -> OpenBitFunResult<GreenClosure> {
        let case = self
            .get_case(case_id)
            .await
            .ok_or_else(|| unknown_case_error(case_id))?;
        let mut closure = GreenClosure {
            case_id: case_id.to_string(),
            transitions: Vec::new(),
        };
        if case.state == WorkCaseState::Archived {
            return Ok(closure);
        }
        if let Some(item) = first_unresolved_work_item(&case) {
            return Err(OpenBitFunError::validation(format!(
                "TheHost work case {case_id} is not green: work item {} is {}",
                item.id,
                item.state.as_str()
            )));
        }
        let targets = green_closure_targets(case.state).ok_or_else(|| {
            OpenBitFunError::validation(format!(
                "TheHost work case {case_id} is {} and can no longer be closed green",
                case.state.as_str()
            ))
        })?;

        let mut previous = case.state;
        for target in targets {
            let updated = self.transition_case(case_id, *target).await?;
            if updated.state != previous {
                closure.transitions.push((previous, *target));
            }
            previous = updated.state;
        }
        if !closure.transitions.is_empty() {
            let detail =
                detail.unwrap_or_else(|| "green closure: all work items host-verified".to_string());
            self.append_case_event_with_identity(
                case_id,
                WorkCaseEventKind::Note,
                None,
                Some(detail),
                identity.clone(),
            )
            .await?;
            info!(
                "TheHost work case closed green: case={} transitions={:?}",
                case_id, closure.transitions
            );
        }
        Ok(closure)
    }

    async fn resolve_cron_turn_case(&self, turn_id: &str) -> TurnCase {
        let Some(trigger) = parse_cron_turn_id(turn_id) else {
            return TurnCase::NotCron;
        };
        let Some(order) = self.standing_order_for_cron_job(&trigger.job_id).await else {
            return TurnCase::Unmanaged {
                job_id: trigger.job_id,
            };
        };
        match self.get_case(&order.case_id).await {
            Some(case) => TurnCase::Case(case),
            None => {
                warn!(
                    "TheHost standing order points at a missing case: order={} case={} job={}",
                    order.id, order.case_id, order.cron_job_id
                );
                TurnCase::Missing {
                    case_id: order.case_id,
                }
            }
        }
    }

    async fn attribute_run(
        &self,
        case: WorkCase,
        turn_id: &str,
        session_id: &str,
        finished_success: Option<bool>,
        identity: Option<SubjectIdentity>,
    ) -> OpenBitFunResult<CronTurnAttribution> {
        let case_id = case.id.clone();
        if matches!(
            case.state,
            WorkCaseState::Archived | WorkCaseState::Cancelled
        ) {
            warn!(
                "TheHost cron turn attribution skipped: case={} state={} turn={} run={}",
                case_id,
                case.state.as_str(),
                turn_id,
                session_id
            );
            return Ok(CronTurnAttribution::CaseSettled {
                case_id,
                state: case.state,
            });
        }

        let mut report = CronTurnAttributionReport {
            case_id: case_id.clone(),
            opened_case: false,
            linked_run: false,
            closed_case: false,
            closure_transitions: Vec::new(),
        };

        if case.state == WorkCaseState::Closed {
            // A closed case takes no new runs; a success-colored finish only
            // finishes the books.
            if finished_success == Some(true) {
                let closure = self
                    .close_green_case_with_detail(
                        &case_id,
                        Some(format!("green run: turn {turn_id} (run {session_id})")),
                        identity,
                    )
                    .await?;
                report.closed_case = !closure.transitions.is_empty();
                report.closure_transitions = closure.transitions;
            }
            info!(
                "TheHost cron turn attributed to closed case: case={} turn={} run={} archived={}",
                case_id, turn_id, session_id, report.closed_case
            );
            return Ok(CronTurnAttribution::Attributed(report));
        }

        // Open the case on its first attributed run. R4 G batch: an
        // enforced, exceeded budget keeps the case down — a cron turn must
        // not revive what the budget stopped. The run still links below, so
        // the fact lands on the ledger either way.
        let budget_holds = case.budget.as_ref().is_some_and(|budget| {
            budget.enforce && budget.status(case.run_ids.len() as u32) == CaseBudgetStatus::Exceeded
        });
        if matches!(case.state, WorkCaseState::Proposed | WorkCaseState::Blocked) && !budget_holds {
            self.transition_case_with_identity(&case_id, WorkCaseState::Active, identity.clone())
                .await?;
            report.opened_case = true;
        }

        // Link the run unless the ledger already knows it (replay / restart).
        let mut linked_new_run = false;
        if !case.run_ids.iter().any(|run| run == session_id) {
            self.link_run_with_identity(&case_id, session_id, identity.clone())
                .await?;
            report.linked_run = true;
            linked_new_run = true;
        }
        // One interception fact per newly linked run while the enforced
        // budget keeps the case down (replays re-link nothing, so no spam).
        if budget_holds && linked_new_run {
            self.append_case_event_with_identity(
                &case_id,
                WorkCaseEventKind::Note,
                Some(session_id.to_string()),
                Some(format!(
                    "{BUDGET_HELD_NOTE_PREFIX}dispatch refused for run {session_id} (enforcement on)"
                )),
                identity.clone(),
            )
            .await?;
        }

        // Success-colored finish: close and archive when the case is green.
        if finished_success == Some(true) {
            let latest = self
                .get_case(&case_id)
                .await
                .ok_or_else(|| unknown_case_error(&case_id))?;
            if case_is_green(&latest) {
                let closure = self
                    .close_green_case_with_detail(
                        &case_id,
                        Some(format!("green run: turn {turn_id} (run {session_id})")),
                        identity,
                    )
                    .await?;
                report.closed_case = !closure.transitions.is_empty();
                report.closure_transitions = closure.transitions;
            }
        }

        info!(
            "TheHost cron turn attributed: case={} turn={} run={} opened={} linked={} closed={}",
            case_id, turn_id, session_id, report.opened_case, report.linked_run, report.closed_case
        );
        Ok(CronTurnAttribution::Attributed(report))
    }
}

/// Event-bus subscriber that feeds cron turn lifecycle events into the
/// attribution bridge.
///
/// Best-effort by design: a ledger failure is logged loudly and swallowed so
/// attribution can never break the turn lifecycle for other subscribers, the
/// same contract the blacklist audit uses. Production registration belongs to
/// the host assembly seam (alongside [`super::StandingOrderScheduler`]).
///
/// Every event this bridge writes carries the subject identity of the run. R1
/// has no focus-pack pipeline, so the identity is the current contract version
/// with the explicit `unhashed` marker — never a fabricated hash. A future
/// pipeline hands the real identity in through
/// [`Self::with_subject_identity`].
pub struct TheHostAttributionSubscriber {
    service: Arc<TheHostService>,
    identity: SubjectIdentity,
}

impl TheHostAttributionSubscriber {
    pub fn new(service: Arc<TheHostService>) -> Self {
        Self {
            service,
            identity: SubjectIdentity::current_unhashed(),
        }
    }

    /// Stamps the bridge's events with `identity` instead of the explicit
    /// unhashed runtime identity.
    pub fn with_subject_identity(mut self, identity: SubjectIdentity) -> Self {
        self.identity = identity;
        self
    }
}

#[async_trait]
impl EventSubscriber for TheHostAttributionSubscriber {
    async fn on_event(&self, event: &AgenticEvent) -> EventSubscriberResult {
        let identity = Some(self.identity.clone());
        let result = match event {
            AgenticEvent::DialogTurnStarted {
                session_id,
                turn_id,
                ..
            } => self
                .service
                .attribute_cron_turn_started_with_identity(turn_id, session_id, identity)
                .await
                .map(|_| ()),
            AgenticEvent::DialogTurnCompleted {
                session_id,
                turn_id,
                success,
                ..
            } => {
                // Only a proven success is success-colored; an absent flag is
                // not evidence of a green run.
                self.service
                    .attribute_cron_turn_finished_with_identity(
                        turn_id,
                        session_id,
                        *success == Some(true),
                        identity,
                    )
                    .await
                    .map(|_| ())
            }
            AgenticEvent::DialogTurnFailed {
                session_id,
                turn_id,
                ..
            } => self
                .service
                .attribute_cron_turn_finished_with_identity(turn_id, session_id, false, identity)
                .await
                .map(|_| ()),
            AgenticEvent::DialogTurnCancelled {
                session_id,
                turn_id,
            } => self
                .service
                .attribute_cron_turn_finished_with_identity(turn_id, session_id, false, identity)
                .await
                .map(|_| ()),
            _ => Ok(()),
        };
        if let Err(error) = &result {
            warn!("TheHost cron turn attribution failed: {error}");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    use openbitfun_product_domains::the_host::{
        WorkCaseEvent, WorkCaseEventKind, WorkItemState, SUBJECT_CONTRACT_VERSION,
        SUBJECT_FOCUS_HASH_UNHASHED,
    };

    use crate::infrastructure::PathManager;
    use crate::service::cron::{CronSchedule, CronWorkspaceRef};

    use super::super::test_support::FakeScheduler;

    const TURN_STAMP: i64 = 1_700_000_000_000;

    fn temp_user_root(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "openbitfun_the_host_attribution_test_{label}_{}",
            uuid::Uuid::new_v4().simple()
        ))
    }

    async fn new_service_at(user_root: PathBuf) -> Arc<TheHostService> {
        Arc::new(
            TheHostService::new(Arc::new(PathManager::with_user_root_for_tests(user_root)))
                .await
                .expect("the_host service creation"),
        )
    }

    fn hourly_schedule() -> CronSchedule {
        CronSchedule::Every {
            every_ms: 3_600_000,
            anchor_ms: None,
        }
    }

    fn workspace_ref() -> CronWorkspaceRef {
        CronWorkspaceRef {
            workspace_id: None,
            workspace_path: "/repos/demo".to_string(),
            project_workspace_path: None,
            execution_target: None,
            remote_connection_id: None,
            remote_ssh_host: None,
        }
    }

    struct CaseFixture {
        service: Arc<TheHostService>,
        root: PathBuf,
        case_id: String,
        cron_job_id: String,
    }

    async fn case_with_standing_order_at(user_root: PathBuf) -> CaseFixture {
        let service = new_service_at(user_root.clone()).await;
        let case = service
            .create_case("keep main green".to_string(), None)
            .await
            .expect("create case");
        let scheduler = Arc::new(FakeScheduler::new());
        service.set_standing_order_scheduler(scheduler).await;
        let order = service
            .create_standing_order(
                &case.id,
                "check main CI".to_string(),
                hourly_schedule(),
                workspace_ref(),
            )
            .await
            .expect("standing order");
        CaseFixture {
            service,
            root: user_root,
            case_id: case.id,
            cron_job_id: order.cron_job_id,
        }
    }

    async fn case_with_standing_order(label: &str) -> CaseFixture {
        case_with_standing_order_at(temp_user_root(label)).await
    }

    fn cron_turn_id(fixture: &CaseFixture, stamp: i64) -> String {
        format!("cronjob_{}_{}", fixture.cron_job_id, stamp)
    }

    fn turn_started(turn_id: &str, session_id: &str) -> AgenticEvent {
        AgenticEvent::DialogTurnStarted {
            session_id: session_id.to_string(),
            turn_id: turn_id.to_string(),
            turn_index: 1,
            user_input: "check main CI".to_string(),
            original_user_input: None,
            user_message_metadata: None,
            // Older-host shape: the attribution bridge keys on the session
            // id, not on the workspace binding.
            session_binding: None,
        }
    }

    fn turn_completed(turn_id: &str, session_id: &str, success: Option<bool>) -> AgenticEvent {
        AgenticEvent::DialogTurnCompleted {
            session_id: session_id.to_string(),
            turn_id: turn_id.to_string(),
            total_rounds: 1,
            total_tools: 1,
            duration_ms: 1_000,
            partial_recovery_reason: None,
            success,
            finish_reason: None,
            has_final_response: Some(true),
            background_delivery: None,
        }
    }

    fn turn_failed(turn_id: &str, session_id: &str) -> AgenticEvent {
        AgenticEvent::DialogTurnFailed {
            session_id: session_id.to_string(),
            turn_id: turn_id.to_string(),
            error: "probe failed".to_string(),
            error_category: None,
            error_detail: None,
        }
    }

    fn turn_cancelled(turn_id: &str, session_id: &str) -> AgenticEvent {
        AgenticEvent::DialogTurnCancelled {
            session_id: session_id.to_string(),
            turn_id: turn_id.to_string(),
        }
    }

    fn count_events(events: &[WorkCaseEvent], kind: WorkCaseEventKind) -> usize {
        events.iter().filter(|event| event.kind == kind).count()
    }

    async fn case_state(service: &TheHostService, case_id: &str) -> WorkCaseState {
        service.get_case(case_id).await.expect("case present").state
    }

    async fn snapshot_events(service: &TheHostService) -> Vec<WorkCaseEvent> {
        service.workboard_snapshot().await.recent_events
    }

    #[test]
    fn the_host_attribution_parses_cron_turn_ids() {
        assert_eq!(
            parse_cron_turn_id("cronjob_cron_ab12cd34_1700000000000"),
            Some(CronTurnTrigger {
                job_id: "cron_ab12cd34".to_string(),
                scheduled_at_ms: 1_700_000_000_000,
            })
        );
        // Job ids may contain underscores: the timestamp splits off the right.
        assert_eq!(
            parse_cron_turn_id("cronjob_cron_a_b_42").map(|trigger| trigger.job_id),
            Some("cron_a_b".to_string())
        );

        for turn_id in [
            "turn_1",
            "session_turn_9",
            "cronjob_",
            "cronjob_job_",
            "cronjob_job_notdigits",
            "cronjob__123",
            "cronjob_job_-1",
            "prefix_cronjob_job_1",
            "cronjob_job_123_suffix",
        ] {
            assert_eq!(
                parse_cron_turn_id(turn_id),
                None,
                "{turn_id} is not a cron turn"
            );
        }
    }

    #[tokio::test]
    async fn the_host_attribution_turn_started_opens_case_and_links_run() {
        let fixture = case_with_standing_order("opens").await;
        let turn_id = cron_turn_id(&fixture, TURN_STAMP);

        let outcome = fixture
            .service
            .attribute_cron_turn_started(&turn_id, "session_1")
            .await
            .expect("attribute started turn");
        assert_eq!(
            outcome,
            CronTurnAttribution::Attributed(CronTurnAttributionReport {
                case_id: fixture.case_id.clone(),
                opened_case: true,
                linked_run: true,
                closed_case: false,
                closure_transitions: Vec::new(),
            })
        );

        let case = fixture
            .service
            .get_case(&fixture.case_id)
            .await
            .expect("case");
        assert_eq!(
            case.state,
            WorkCaseState::Active,
            "first run opens the case"
        );
        assert_eq!(case.run_ids, vec!["session_1".to_string()]);

        let events = snapshot_events(&fixture.service).await;
        assert_eq!(count_events(&events, WorkCaseEventKind::Created), 1);
        assert_eq!(count_events(&events, WorkCaseEventKind::StateChanged), 1);
        assert_eq!(count_events(&events, WorkCaseEventKind::RunLinked), 1);
        let linked = events
            .iter()
            .find(|event| event.kind == WorkCaseEventKind::RunLinked)
            .expect("run_linked event");
        assert_eq!(linked.case_id, fixture.case_id);
        assert_eq!(linked.run_id.as_deref(), Some("session_1"));
    }

    #[tokio::test]
    async fn the_host_attribution_stamps_unhashed_identity_on_new_events() {
        let fixture = case_with_standing_order("identity").await;
        let subscriber = TheHostAttributionSubscriber::new(fixture.service.clone());
        let turn_id = cron_turn_id(&fixture, TURN_STAMP);

        subscriber
            .on_event(&turn_started(&turn_id, "session_identity"))
            .await
            .expect("started event");

        // Every event the bridge writes for the opening + link carries the
        // explicit runtime identity.
        let events = snapshot_events(&fixture.service).await;
        for event in events.iter().filter(|event| {
            matches!(
                event.kind,
                WorkCaseEventKind::StateChanged | WorkCaseEventKind::RunLinked
            )
        }) {
            let identity = event
                .identity
                .as_ref()
                .unwrap_or_else(|| panic!("{} carries identity", event.kind.as_str()));
            assert_eq!(identity.version, SUBJECT_CONTRACT_VERSION);
            assert_eq!(identity.focus_hash, SUBJECT_FOCUS_HASH_UNHASHED);
            assert!(
                !identity.has_focus_hash(),
                "R1 has no focus-pack pipeline; the runtime never fabricates a hash"
            );
        }

        // The green finish closure walk stamps the same identity.
        subscriber
            .on_event(&turn_completed(&turn_id, "session_identity", Some(true)))
            .await
            .expect("completed event");
        assert_eq!(
            case_state(&fixture.service, &fixture.case_id).await,
            WorkCaseState::Archived
        );
        let closure_note = snapshot_events(&fixture.service)
            .await
            .into_iter()
            .find(|event| event.kind == WorkCaseEventKind::Note)
            .expect("closure note");
        let identity = closure_note
            .identity
            .as_ref()
            .expect("closure note carries identity");
        assert_eq!(identity.version, SUBJECT_CONTRACT_VERSION);
        assert_eq!(identity.focus_hash, SUBJECT_FOCUS_HASH_UNHASHED);
    }

    #[tokio::test]
    async fn the_host_attribution_subscriber_bridges_turn_events() {
        let fixture = case_with_standing_order("subscriber").await;
        let subscriber = TheHostAttributionSubscriber::new(fixture.service.clone());
        let turn_id = cron_turn_id(&fixture, TURN_STAMP);

        subscriber
            .on_event(&turn_started(&turn_id, "session_7"))
            .await
            .expect("started event");
        assert_eq!(
            case_state(&fixture.service, &fixture.case_id).await,
            WorkCaseState::Active
        );

        subscriber
            .on_event(&turn_completed(&turn_id, "session_7", Some(true)))
            .await
            .expect("completed event");
        let case = fixture
            .service
            .get_case(&fixture.case_id)
            .await
            .expect("case");
        assert_eq!(
            case.state,
            WorkCaseState::Archived,
            "a proven green run closes and archives the case"
        );
        assert_eq!(case.run_ids, vec!["session_7".to_string()]);

        // Unrelated events flow through untouched.
        subscriber
            .on_event(&AgenticEvent::ImageAnalysisStarted {
                session_id: "session_7".to_string(),
                image_count: 1,
                user_input: "x".to_string(),
                image_metadata: None,
            })
            .await
            .expect("unrelated event is ignored");
    }

    #[tokio::test]
    async fn the_host_attribution_keeps_enforced_budget_cases_down() {
        let fixture = case_with_standing_order("budget-hold").await;
        let subscriber = TheHostAttributionSubscriber::new(fixture.service.clone());
        // An exhausted enforced budget: one attributed run against an
        // allowance of one.
        fixture
            .service
            .set_case_budget(
                &fixture.case_id,
                Some(openbitfun_product_domains::the_host::CaseBudget {
                    max_turns: 1,
                    warn_at_pct: 80,
                    enforce: true,
                }),
            )
            .await
            .expect("set enforced budget");
        fixture
            .service
            .link_run(&fixture.case_id, "session_0")
            .await
            .expect("seed run");
        assert_eq!(
            fixture
                .service
                .get_case(&fixture.case_id)
                .await
                .expect("case")
                .budget,
            Some(openbitfun_product_domains::the_host::CaseBudget {
                max_turns: 1,
                warn_at_pct: 80,
                enforce: true,
            })
        );

        // A cron turn on top must not revive the case; the run still links
        // and one interception fact lands for it.
        let turn_id = cron_turn_id(&fixture, TURN_STAMP);
        subscriber
            .on_event(&turn_started(&turn_id, "session_1"))
            .await
            .expect("started event");
        let case = fixture
            .service
            .get_case(&fixture.case_id)
            .await
            .expect("case");
        assert_eq!(
            case.state,
            WorkCaseState::Proposed,
            "an enforced, exceeded budget keeps the case from activating"
        );
        assert!(case.run_ids.contains(&"session_1".to_string()));
        let events = snapshot_events(&fixture.service).await;
        assert!(events.iter().any(|event| {
            event
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("budget held: dispatch refused"))
        }));
    }

    async fn the_host_attribution_is_idempotent_across_repeated_events() {
        let fixture = case_with_standing_order("idempotent").await;
        let subscriber = TheHostAttributionSubscriber::new(fixture.service.clone());
        let turn_id = cron_turn_id(&fixture, TURN_STAMP);

        for _ in 0..2 {
            subscriber
                .on_event(&turn_started(&turn_id, "session_1"))
                .await
                .expect("started event");
        }
        let events = snapshot_events(&fixture.service).await;
        assert_eq!(count_events(&events, WorkCaseEventKind::StateChanged), 1);
        assert_eq!(count_events(&events, WorkCaseEventKind::RunLinked), 1);

        for _ in 0..2 {
            subscriber
                .on_event(&turn_completed(&turn_id, "session_1", Some(true)))
                .await
                .expect("completed event");
        }
        let case = fixture
            .service
            .get_case(&fixture.case_id)
            .await
            .expect("case");
        assert_eq!(case.state, WorkCaseState::Archived);
        assert_eq!(case.run_ids, vec!["session_1".to_string()]);

        let events = snapshot_events(&fixture.service).await;
        assert_eq!(count_events(&events, WorkCaseEventKind::Created), 1);
        // proposed -> active, then the three closure hops; no duplicates.
        assert_eq!(count_events(&events, WorkCaseEventKind::StateChanged), 4);
        assert_eq!(count_events(&events, WorkCaseEventKind::RunLinked), 1);
        // The green-closure fact plus the work-item audit note (E batch).
        assert_eq!(count_events(&events, WorkCaseEventKind::Note), 2);

        let snapshot = fixture.service.workboard_snapshot().await;
        assert_eq!(snapshot.counts.total_cases, 1);
        assert_eq!(snapshot.counts.open_cases, 0);
    }

    #[tokio::test]
    async fn the_host_attribution_ignores_user_and_unmanaged_turns() {
        let fixture = case_with_standing_order("ignores").await;

        assert_eq!(
            fixture
                .service
                .attribute_cron_turn_started("turn_1", "session_1")
                .await
                .expect("user turn"),
            CronTurnAttribution::NotCronTurn
        );
        assert_eq!(
            fixture
                .service
                .attribute_cron_turn_started("cronjob_cron_unmanaged_42", "session_1")
                .await
                .expect("unmanaged job"),
            CronTurnAttribution::Unmanaged {
                job_id: "cron_unmanaged".to_string()
            }
        );

        let case = fixture
            .service
            .get_case(&fixture.case_id)
            .await
            .expect("case");
        assert_eq!(case.state, WorkCaseState::Proposed);
        assert!(case.run_ids.is_empty());
        let events = snapshot_events(&fixture.service).await;
        assert_eq!(count_events(&events, WorkCaseEventKind::Created), 1);
    }

    #[tokio::test]
    async fn the_host_attribution_reports_missing_case() {
        let fixture = case_with_standing_order("missing").await;
        let cases_file =
            PathManager::with_user_root_for_tests(fixture.root.clone()).the_host_cases_file();
        std::fs::write(&cases_file, r#"{"version":1,"cases":[]}"#).expect("empty cases ledger");

        let reloaded = new_service_at(fixture.root.clone()).await;
        let turn_id = cron_turn_id(&fixture, TURN_STAMP);
        assert_eq!(
            reloaded
                .attribute_cron_turn_started(&turn_id, "session_1")
                .await
                .expect("missing case"),
            CronTurnAttribution::CaseMissing {
                case_id: fixture.case_id.clone()
            }
        );
    }

    #[tokio::test]
    async fn the_host_attribution_skips_settled_cases() {
        let cancelled = case_with_standing_order("settled_cancelled").await;
        cancelled
            .service
            .transition_case(&cancelled.case_id, WorkCaseState::Cancelled)
            .await
            .expect("cancel");
        let turn_id = cron_turn_id(&cancelled, TURN_STAMP);
        assert_eq!(
            cancelled
                .service
                .attribute_cron_turn_started(&turn_id, "session_1")
                .await
                .expect("cancelled case"),
            CronTurnAttribution::CaseSettled {
                case_id: cancelled.case_id.clone(),
                state: WorkCaseState::Cancelled,
            }
        );
        let case = cancelled
            .service
            .get_case(&cancelled.case_id)
            .await
            .expect("case");
        assert!(case.run_ids.is_empty(), "settled cases take no new runs");

        let archived = case_with_standing_order("settled_archived").await;
        archived
            .service
            .close_green_case(&archived.case_id)
            .await
            .expect("close green");
        let turn_id = cron_turn_id(&archived, TURN_STAMP);
        assert_eq!(
            archived
                .service
                .attribute_cron_turn_started(&turn_id, "session_1")
                .await
                .expect("archived case"),
            CronTurnAttribution::CaseSettled {
                case_id: archived.case_id.clone(),
                state: WorkCaseState::Archived,
            }
        );
    }

    #[tokio::test]
    async fn the_host_attribution_green_completion_closes_and_archives() {
        let fixture = case_with_standing_order("green").await;
        let item = fixture
            .service
            .add_work_item(
                &fixture.case_id,
                "stabilize main".to_string(),
                Some("cargo test".to_string()),
                None,
            )
            .await
            .expect("work item");
        let turn_id = cron_turn_id(&fixture, TURN_STAMP);

        fixture
            .service
            .attribute_cron_turn_started(&turn_id, "session_1")
            .await
            .expect("started");

        // The item still awaits verification: a green finish keeps the case
        // open instead of closing on a model self-report.
        let outcome = fixture
            .service
            .attribute_cron_turn_finished(&turn_id, "session_1", true)
            .await
            .expect("finished before verification");
        match outcome {
            CronTurnAttribution::Attributed(report) => {
                assert!(!report.closed_case);
                assert!(report.closure_transitions.is_empty());
            }
            other => panic!("unexpected attribution outcome: {other:?}"),
        }
        assert_eq!(
            case_state(&fixture.service, &fixture.case_id).await,
            WorkCaseState::Active
        );

        // Only the host verifier retires the item.
        fixture
            .service
            .verify_work_item(&fixture.case_id, &item.id)
            .await
            .expect("host verify");

        let outcome = fixture
            .service
            .attribute_cron_turn_finished(&turn_id, "session_1", true)
            .await
            .expect("green finish");
        match outcome {
            CronTurnAttribution::Attributed(report) => {
                assert!(report.closed_case);
                assert_eq!(
                    report.closure_transitions,
                    vec![
                        (WorkCaseState::Active, WorkCaseState::Review),
                        (WorkCaseState::Review, WorkCaseState::Closed),
                        (WorkCaseState::Closed, WorkCaseState::Archived),
                    ]
                );
            }
            other => panic!("unexpected attribution outcome: {other:?}"),
        }

        let case = fixture
            .service
            .get_case(&fixture.case_id)
            .await
            .expect("case");
        assert_eq!(case.state, WorkCaseState::Archived);
        assert_eq!(case.run_ids, vec!["session_1".to_string()]);

        let events = snapshot_events(&fixture.service).await;
        assert_eq!(count_events(&events, WorkCaseEventKind::ItemVerified), 1);
        let closure_note = events
            .iter()
            .find(|event| event.kind == WorkCaseEventKind::Note)
            .expect("closure note");
        let detail = closure_note.detail.as_deref().expect("note detail");
        assert!(
            detail.contains("green run") && detail.contains("session_1"),
            "closure note carries the run provenance: {detail}"
        );
        assert_eq!(
            fixture.service.workboard_snapshot().await.counts.open_cases,
            0
        );
    }

    #[tokio::test]
    async fn the_host_attribution_pending_items_refuse_closure() {
        let fixture = case_with_standing_order("pending").await;
        let item = fixture
            .service
            .add_work_item(
                &fixture.case_id,
                "stabilize main".to_string(),
                Some("cargo test".to_string()),
                None,
            )
            .await
            .expect("work item");
        fixture
            .service
            .report_work_item_state(&fixture.case_id, &item.id, WorkItemState::Failed)
            .await
            .expect("report failed");

        // Open the case through the normal attribution path first.
        let turn_id = cron_turn_id(&fixture, TURN_STAMP);
        fixture
            .service
            .attribute_cron_turn_started(&turn_id, "session_1")
            .await
            .expect("started");
        assert_eq!(
            case_state(&fixture.service, &fixture.case_id).await,
            WorkCaseState::Active
        );

        let error = fixture
            .service
            .close_green_case(&fixture.case_id)
            .await
            .expect_err("a case with unresolved items cannot close");
        assert!(error.to_string().contains("is not green"), "{error}");
        assert!(error.to_string().contains(&item.id), "{error}");
        assert_eq!(
            case_state(&fixture.service, &fixture.case_id).await,
            WorkCaseState::Active,
            "the refused closure leaves the case untouched"
        );
    }

    #[tokio::test]
    async fn the_host_attribution_unproven_success_never_closes() {
        let fixture = case_with_standing_order("unproven").await;
        let subscriber = TheHostAttributionSubscriber::new(fixture.service.clone());
        let turn_id = cron_turn_id(&fixture, TURN_STAMP);

        subscriber
            .on_event(&turn_started(&turn_id, "session_1"))
            .await
            .expect("started");
        // An absent success flag is not evidence of a green run.
        subscriber
            .on_event(&turn_completed(&turn_id, "session_1", None))
            .await
            .expect("completed without success");
        assert_eq!(
            case_state(&fixture.service, &fixture.case_id).await,
            WorkCaseState::Active
        );
        subscriber
            .on_event(&turn_failed(&turn_id, "session_1"))
            .await
            .expect("failed");
        assert_eq!(
            case_state(&fixture.service, &fixture.case_id).await,
            WorkCaseState::Active
        );
        subscriber
            .on_event(&turn_cancelled(&turn_id, "session_1"))
            .await
            .expect("cancelled");
        assert_eq!(
            case_state(&fixture.service, &fixture.case_id).await,
            WorkCaseState::Active
        );

        // The repair loop can still close explicitly once it has evidence.
        let closure = fixture
            .service
            .close_green_case(&fixture.case_id)
            .await
            .expect("explicit closure");
        assert_eq!(
            closure.transitions,
            vec![
                (WorkCaseState::Active, WorkCaseState::Review),
                (WorkCaseState::Review, WorkCaseState::Closed),
                (WorkCaseState::Closed, WorkCaseState::Archived),
            ]
        );
        let again = fixture
            .service
            .close_green_case(&fixture.case_id)
            .await
            .expect("already archived is idempotent");
        assert!(again.transitions.is_empty());
    }

    #[tokio::test]
    async fn the_host_attribution_survives_reload_and_stays_idempotent() {
        let root = temp_user_root("reload");
        let (case_id, turn_id, run_id) = {
            let fixture = case_with_standing_order_at(root.clone()).await;
            let item = fixture
                .service
                .add_work_item(
                    &fixture.case_id,
                    "stabilize main".to_string(),
                    Some("cargo test".to_string()),
                    None,
                )
                .await
                .expect("work item");
            fixture
                .service
                .verify_work_item(&fixture.case_id, &item.id)
                .await
                .expect("host verify");
            let turn_id = cron_turn_id(&fixture, TURN_STAMP);
            fixture
                .service
                .attribute_cron_turn_started(&turn_id, "session_1")
                .await
                .expect("started");
            (fixture.case_id.clone(), turn_id, "session_1")
        };

        let reloaded = new_service_at(root.clone()).await;
        let outcome = reloaded
            .attribute_cron_turn_started(&turn_id, run_id)
            .await
            .expect("replayed start");
        match outcome {
            CronTurnAttribution::Attributed(report) => {
                assert!(
                    !report.opened_case,
                    "the open already happened before restart"
                );
                assert!(!report.linked_run, "the run link survived the restart");
            }
            other => panic!("unexpected attribution outcome: {other:?}"),
        }

        let outcome = reloaded
            .attribute_cron_turn_finished(&turn_id, run_id, true)
            .await
            .expect("green finish after restart");
        match outcome {
            CronTurnAttribution::Attributed(report) => assert!(report.closed_case),
            other => panic!("unexpected attribution outcome: {other:?}"),
        }
        drop(reloaded);

        let final_service = new_service_at(root).await;
        let case = final_service
            .get_case(&case_id)
            .await
            .expect("case after restart");
        assert_eq!(case.state, WorkCaseState::Archived);
        assert_eq!(case.run_ids, vec!["session_1".to_string()]);
        let events = snapshot_events(&final_service).await;
        assert_eq!(count_events(&events, WorkCaseEventKind::RunLinked), 1);
        assert_eq!(count_events(&events, WorkCaseEventKind::StateChanged), 4);
    }
}
