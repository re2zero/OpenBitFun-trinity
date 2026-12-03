//! Automated repair loop (R0-10): the
//! `red -> open case -> workspace repair turn -> host verification -> draft PR
//! -> close` state machine.
//!
//! The loop keeps no private phase state between ticks. Every decision is
//! derived from the durable ledger — case state, work items, attributed runs,
//! and append-only events — plus one fresh CI observation, and every effect is
//! idempotent: opening a case dedupes on the configured title, repair requests
//! are recorded as ledger notes with an attempt number, run links dedupe on the
//! session id, verification and closure are no-ops when already applied. A
//! crash therefore resumes from the same ledger facts instead of a lost
//! in-memory phase.
//!
//! The loop reaches the outside world through three narrow ports:
//!
//! - [`RepairRunStarter`]: starts a repair turn in the workspace (production:
//!   a managed standing-order cron job triggered immediately);
//! - [`RepairItemVerifier`]: the host verifier (T4) that stamps a work item
//!   from an acceptance command exit code;
//! - [`RepairPrPublisher`]: creates the draft pull request (T11 seam).
//!
//! Facts the loop cannot prove stay visible: an unknown CI state never opens,
//! verifies, or closes anything, and a case whose repair attempts are exhausted
//! moves to `blocked` instead of retrying forever.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{SecondsFormat, Utc};
use log::{info, warn};
use tokio::sync::Mutex;

use openbitfun_product_domains::the_host::{
    first_unresolved_work_item, CaseBudgetStatus, MainCiCheck, MainCiSignal, MainCiState,
    SubjectIdentity, TheHostQuietWindow, WorkCase, WorkCaseActor, WorkCaseEvent, WorkCaseEventKind,
    WorkCaseState, WorkItem, WorkItemState,
};

use crate::service::cron::{CronSchedule, CronWorkspaceRef};
use crate::util::errors::{OpenBitFunError, OpenBitFunResult};

use super::ci::{MainCiAlert, MainCiAlertSink, MainCiPoller, MainCiPollerConfig, MainCiProbe};
use super::service::{now_ms, CaseActionActor, NewWorkItem, TheHostService};
use super::standing::StandingOrderScheduler;
use super::verifier::{TheHostVerificationOutcome, TheHostVerifier};

/// Prefix of the deterministic repair branch a case works on.
pub const REPAIR_HEAD_BRANCH_PREFIX: &str = "the-host/";

/// Ledger note prefix of one recorded repair request. The suffix carries the
/// attempt number; the loop replays these notes to deduplicate triggers and to
/// count attempts after a restart.
pub const REPAIR_REQUESTED_DETAIL_PREFIX: &str = "repair requested: attempt=";

/// Ledger note prefix of a repair request that failed before a turn started.
/// Such a failure is retried on the next tick without waiting for the request
/// grace period.
pub const REPAIR_REQUEST_FAILED_DETAIL_PREFIX: &str = "repair request failed: ";

/// Default number of repair attempts per case before the loop blocks for a
/// human.
pub const DEFAULT_REPAIR_MAX_ATTEMPTS: u32 = 3;

/// Default age after which a recorded repair request without any attributed run
/// is treated as lost (the trigger or the host died before the turn started).
pub const DEFAULT_REPAIR_REQUEST_GRACE: Duration = Duration::from_secs(10 * 60);

/// Configuration of one repair loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairLoopConfig {
    /// Watched branch (the standing order's main branch).
    pub branch: String,
    /// Branch a draft PR is opened against.
    pub base_branch: String,
    /// Exact title that identifies the loop's open case. One open loop case per
    /// branch keeps the R0 loop single-writer.
    pub case_title: String,
    /// Title of the verifiable work item created with the case.
    pub work_item_title: String,
    /// Acceptance command the host verifier runs for the work item. `None`
    /// means the green main-CI signal is the verification evidence instead.
    pub acceptance_command: Option<String>,
    /// Instructions prepended to every repair turn prompt.
    pub repair_prompt: String,
    /// Workspace root the host verifier executes acceptance commands in.
    pub workspace_root: PathBuf,
    /// Repair attempts before the case moves to `blocked`.
    pub max_repair_attempts: u32,
    /// Grace window before a request without an attributed run is retried.
    pub repair_request_grace: Duration,
}

impl RepairLoopConfig {
    /// Default loop configuration for one watched branch and workspace.
    pub fn new(branch: impl Into<String>, workspace_root: PathBuf) -> Self {
        let branch = {
            let branch = branch.into();
            let branch = branch.trim();
            if branch.is_empty() {
                openbitfun_product_domains::the_host::MAIN_CI_DEFAULT_BRANCH.to_string()
            } else {
                branch.to_string()
            }
        };
        Self {
            case_title: format!("Keep {branch} CI green"),
            work_item_title: format!("fix {branch} CI failure"),
            base_branch: branch.clone(),
            branch: branch.clone(),
            acceptance_command: None,
            repair_prompt: format!(
                "The {branch} branch CI is red. Investigate the failing checks, fix the root cause in this workspace, run the relevant tests, commit the fix, and push the repair branch."
            ),
            workspace_root,
            max_repair_attempts: DEFAULT_REPAIR_MAX_ATTEMPTS,
            repair_request_grace: DEFAULT_REPAIR_REQUEST_GRACE,
        }
    }

    /// Rejects configurations that could only produce silent nonsense.
    pub fn validate(&self) -> OpenBitFunResult<()> {
        let require = |value: &str, field: &str| -> OpenBitFunResult<()> {
            if value.trim().is_empty() {
                Err(OpenBitFunError::validation(format!(
                    "TheHost repair loop {field} must not be empty"
                )))
            } else {
                Ok(())
            }
        };
        require(&self.branch, "branch")?;
        require(&self.base_branch, "base branch")?;
        require(&self.case_title, "case title")?;
        require(&self.work_item_title, "work item title")?;
        require(&self.repair_prompt, "repair prompt")?;
        if let Some(command) = &self.acceptance_command {
            require(command, "acceptance command")?;
        }
        if self.max_repair_attempts == 0 {
            return Err(OpenBitFunError::validation(
                "TheHost repair loop max_repair_attempts must be at least 1".to_string(),
            ));
        }
        Ok(())
    }
}

/// One request to start a repair turn for a case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairRunRequest {
    pub case_id: String,
    /// 1-based repair attempt number.
    pub attempt: u32,
    pub branch: String,
    pub revision: Option<String>,
    pub failing_checks: Vec<MainCiCheck>,
    /// Full prompt for the repair turn, including the case context.
    pub prompt: String,
    /// Deterministic branch the repair turn commits and pushes.
    pub head_branch: String,
}

/// Starts a repair turn in the workspace.
///
/// Production implementations trigger the case's managed standing-order cron
/// job. The loop calls this only after its own deduplication, so a starter may
/// assume at most one request per attempt.
#[async_trait]
pub trait RepairRunStarter: Send + Sync {
    async fn start_repair_run(&self, request: RepairRunRequest) -> OpenBitFunResult<()>;

    /// Whether a previously requested repair turn is still pending or running.
    /// `false` means the next tick may advance the case again.
    async fn repair_run_in_flight(&self, case_id: &str) -> bool;
}

/// Host verification of one work item (T4 seam). Implementations must apply
/// the ledger outcome themselves: exit 0 promotes the item through
/// [`TheHostService::verify_work_item`], a failure reports
/// [`WorkItemState::Failed`].
#[async_trait]
pub trait RepairItemVerifier: Send + Sync {
    async fn verify_item(
        &self,
        case_id: &str,
        item_id: &str,
        workspace_root: &Path,
    ) -> OpenBitFunResult<TheHostVerificationOutcome>;
}

#[async_trait]
impl RepairItemVerifier for TheHostVerifier {
    async fn verify_item(
        &self,
        case_id: &str,
        item_id: &str,
        workspace_root: &Path,
    ) -> OpenBitFunResult<TheHostVerificationOutcome> {
        TheHostVerifier::verify_item(self, case_id, item_id, workspace_root).await
    }
}

/// Draft pull request creation (T11 seam).
///
/// Implementations must be idempotent for one case: a retry after a crash or a
/// partial write returns the same pull request instead of creating a second
/// one.
#[async_trait]
pub trait RepairPrPublisher: Send + Sync {
    async fn publish_draft_pr(&self, request: RepairPrRequest) -> OpenBitFunResult<RepairPrRef>;
}

/// What a draft PR needs to know about the repair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairPrRequest {
    pub case_id: String,
    pub title: String,
    pub body: String,
    pub head_branch: String,
    pub base_branch: String,
}

/// The pull request a publisher created or found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairPrRef {
    pub number: Option<u64>,
    pub url: String,
}

/// One observable step a tick performed. Every variant maps to a ledger fact
/// (state change, note, run link, pull-request link); waiting is a report, not
/// a state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepairLoopAction {
    CaseOpened {
        case_id: String,
    },
    CaseActivated {
        case_id: String,
    },
    RepairRequested {
        case_id: String,
        attempt: u32,
    },
    RepairRequestFailed {
        case_id: String,
        error: String,
    },
    VerificationPassed {
        case_id: String,
        item_id: String,
    },
    VerificationFailed {
        case_id: String,
        item_id: String,
    },
    VerificationError {
        case_id: String,
        error: String,
    },
    PullRequestLinked {
        case_id: String,
        url: String,
    },
    PullRequestFailed {
        case_id: String,
        error: String,
    },
    CaseClosed {
        case_id: String,
    },
    CaseBlocked {
        case_id: String,
        reason: String,
    },
    CaseCancelled {
        case_id: String,
        reason: String,
    },
    StandingOrderRemoved {
        case_id: String,
    },
    /// The quiet window held this tick's repair dispatch; the run waits
    /// until the window ends (R4 F batch). Read-only pulses continue.
    QuietHold {
        case_id: String,
        reason: String,
    },
    Waiting {
        case_id: Option<String>,
        reason: String,
    },
}

/// Result of one loop tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairLoopTick {
    pub signal: MainCiSignal,
    pub alerts: Vec<MainCiAlert>,
    pub actions: Vec<RepairLoopAction>,
}

/// Alert sink that lands CI transition alerts on the open loop case (T8's
/// "production ledger sink"), so perception facts survive restarts with the
/// rest of the ledger. Without an open case the alert only reaches the host
/// log; the loop records the red observation itself when it opens a case.
pub struct TheHostLedgerAlertSink {
    service: Arc<TheHostService>,
    case_id: Option<String>,
    identity: SubjectIdentity,
}

impl TheHostLedgerAlertSink {
    pub fn new(service: Arc<TheHostService>, case_id: Option<String>) -> Self {
        Self {
            service,
            case_id,
            identity: SubjectIdentity::current_unhashed(),
        }
    }

    /// Stamps the alert facts with `identity` instead of the explicit
    /// unhashed runtime identity.
    pub fn with_subject_identity(mut self, identity: SubjectIdentity) -> Self {
        self.identity = identity;
        self
    }
}

#[async_trait]
impl MainCiAlertSink for TheHostLedgerAlertSink {
    async fn deliver(&self, alert: &MainCiAlert) {
        match &self.case_id {
            Some(case_id) => {
                if let Err(error) = self
                    .service
                    .append_case_event_with_identity(
                        case_id,
                        WorkCaseEventKind::Note,
                        None,
                        Some(format!("main CI alert: {}", alert.describe())),
                        Some(self.identity.clone()),
                    )
                    .await
                {
                    warn!(
                        "TheHost main CI alert could not reach the ledger: case={} error={}",
                        case_id, error
                    );
                }
            }
            None => match alert {
                MainCiAlert::Red { .. } | MainCiAlert::ProbeFailed { .. } => {
                    warn!("{}", alert.describe())
                }
                MainCiAlert::Recovered { .. } => info!("{}", alert.describe()),
            },
        }
    }
}

/// Ledger facts the loop replays on every tick.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct RepairFacts {
    /// Number of repair requests recorded in the ledger (one per attempt).
    attempts: u32,
    last_requested_at_ms: Option<i64>,
    /// The latest request/failure note is a failure: retry immediately.
    last_request_failed: bool,
    /// Position in the append-only event log of the latest run link. Positions
    /// order facts exactly; timestamps share milliseconds and cannot.
    last_run_linked_seq: Option<usize>,
    last_item_failed_seq: Option<usize>,
}

/// Rebuilds [`RepairFacts`] from the case's append-only event log.
fn repair_facts(events: &[WorkCaseEvent], case_id: &str) -> RepairFacts {
    let mut facts = RepairFacts::default();
    for (seq, event) in events.iter().enumerate() {
        if event.case_id != case_id {
            continue;
        }
        match event.kind {
            WorkCaseEventKind::Note => {
                let Some(detail) = event.detail.as_deref() else {
                    continue;
                };
                if detail.starts_with(REPAIR_REQUESTED_DETAIL_PREFIX) {
                    facts.attempts = facts.attempts.saturating_add(1);
                    facts.last_requested_at_ms = Some(event.at_ms);
                    facts.last_request_failed = false;
                } else if detail.starts_with(REPAIR_REQUEST_FAILED_DETAIL_PREFIX) {
                    facts.last_request_failed = true;
                }
            }
            WorkCaseEventKind::RunLinked => {
                facts.last_run_linked_seq = Some(seq);
            }
            WorkCaseEventKind::ItemFailed => {
                facts.last_item_failed_seq = Some(seq);
            }
            _ => {}
        }
    }
    facts
}

/// One step the ledger state calls for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum LoopDecision {
    Wait {
        reason: String,
    },
    Activate,
    RequestRepair {
        reason: String,
    },
    /// The quiet window holds deep-work dispatch (R4 F batch): read-only
    /// pulses keep running, the repair turn waits until the window ends.
    QuietHold {
        reason: String,
    },
    Verify {
        item_id: String,
        by_command: bool,
    },
    PublishPullRequest,
    CloseBooks,
    Block {
        reason: String,
    },
    Cancel {
        reason: String,
    },
    Cleanup,
}

/// Whether a repair run landed after the last failed verification, so the item
/// deserves another verification instead of another repair request.
fn run_landed_after_failure(facts: &RepairFacts, has_run: bool) -> bool {
    if !has_run {
        return false;
    }
    match (facts.last_run_linked_seq, facts.last_item_failed_seq) {
        (Some(linked_seq), Some(failed_seq)) => linked_seq > failed_seq,
        (Some(_), None) => true,
        (None, _) => false,
    }
}

fn verification_decision(item: &WorkItem, signal: &MainCiSignal) -> LoopDecision {
    if item.acceptance.is_some() {
        return LoopDecision::Verify {
            item_id: item.id.clone(),
            by_command: true,
        };
    }
    if signal.state == MainCiState::Green {
        return LoopDecision::Verify {
            item_id: item.id.clone(),
            by_command: false,
        };
    }
    LoopDecision::Wait {
        reason: "repair run finished; waiting for green main CI evidence".to_string(),
    }
}

/// Minutes since local midnight for a tick timestamp. `None` when the local
/// conversion fails; the quiet gate then fails open.
#[cfg(any(test, all(feature = "scheduled-jobs", feature = "agent-runtime")))]
pub(super) fn local_minute_of_day(now_ms: i64) -> Option<u32> {
    use chrono::{TimeZone, Timelike};
    let local = chrono::Local.timestamp_millis_opt(now_ms).single()?;
    let time = local.time();
    Some(time.hour() * 60 + time.minute())
}

/// Whether the quiet gate holds deep work at `now_ms`: a present window whose
/// local minute sits inside. Fail-open on every degenerate input — an absent
/// window, an unconvertible clock, a malformed shape — so the loop can never
/// wedge itself quiet.
fn quiet_holds(quiet_window: Option<&TheHostQuietWindow>, now_ms: i64) -> bool {
    let Some(window) = quiet_window else {
        return false;
    };
    if !window.enabled {
        return false;
    }
    let Some(minute) = local_minute_of_day(now_ms) else {
        return false;
    };
    window.contains_minute(minute)
}

/// "23:00" for minute 1380; the exclusive end 1440 renders as "24:00".
fn hhmm(minute: u32) -> String {
    format!("{:02}:{:02}", minute / 60, minute % 60)
}

/// Pure transition policy of the repair loop.
///
/// The policy only reads durable facts plus one CI observation: it never
/// assumes a run is alive beyond what the starter reports as in flight, and it
/// never closes on an unknown signal.
fn decide(
    case: &WorkCase,
    facts: &RepairFacts,
    signal: &MainCiSignal,
    in_flight: bool,
    has_pull_request: bool,
    config: &RepairLoopConfig,
    quiet_window: Option<&TheHostQuietWindow>,
    now_ms: i64,
) -> LoopDecision {
    // R4 G batch: an enforced, exceeded budget hard-stops an Active case
    // before any other step. Warn-only budgets (the default) never reach
    // this: exceeding without `enforce` stays advisory everywhere.
    if case.state == WorkCaseState::Active {
        if let Some(budget) = case.budget.as_ref().filter(|budget| budget.enforce) {
            let used = case.run_ids.len() as u32;
            if budget.status(used) == CaseBudgetStatus::Exceeded {
                return LoopDecision::Block {
                    reason: format!(
                        "budget exceeded: {used}/{} turns with enforcement on",
                        budget.max_turns
                    ),
                };
            }
        }
    }
    let decision = match case.state {
        WorkCaseState::Archived => {
            // A case can be archived by the attribution bridge on a green turn
            // before this loop linked the draft PR. The books are only closed
            // once the PR is on the ledger; otherwise finish that step.
            if !has_pull_request && case.all_items_verified() {
                LoopDecision::PublishPullRequest
            } else {
                LoopDecision::Cleanup
            }
        }
        WorkCaseState::Cancelled => LoopDecision::Cleanup,
        WorkCaseState::Closed => {
            // A crash may leave a case closed but not archived. The books are
            // only settled once the draft PR is on the ledger and the closure
            // walk reached `archived`.
            if !has_pull_request && case.all_items_verified() {
                LoopDecision::PublishPullRequest
            } else {
                LoopDecision::CloseBooks
            }
        }
        WorkCaseState::Blocked => LoopDecision::Wait {
            reason: "case is blocked; owner intervention required".to_string(),
        },
        WorkCaseState::Proposed => LoopDecision::Activate,
        WorkCaseState::Active | WorkCaseState::Review => {
            if in_flight {
                return LoopDecision::Wait {
                    reason: "repair turn in flight".to_string(),
                };
            }
            let Some(item) = first_unresolved_work_item(case) else {
                return if has_pull_request {
                    LoopDecision::CloseBooks
                } else {
                    LoopDecision::PublishPullRequest
                };
            };
            let has_run = !case.run_ids.is_empty();
            let grace_ms =
                i64::try_from(config.repair_request_grace.as_millis()).unwrap_or(i64::MAX);
            let requested_recently = !facts.last_request_failed
                && facts
                    .last_requested_at_ms
                    .is_some_and(|requested_at| now_ms.saturating_sub(requested_at) < grace_ms);
            match item.state {
                WorkItemState::Verified => LoopDecision::Wait {
                    reason: "work item state changed concurrently; re-reading the ledger"
                        .to_string(),
                },
                WorkItemState::Failed => {
                    if run_landed_after_failure(facts, has_run) {
                        verification_decision(item, signal)
                    } else if facts.attempts >= config.max_repair_attempts {
                        LoopDecision::Block {
                            reason: format!(
                                "verification failed {} time(s) and repair attempts are exhausted",
                                facts.attempts
                            ),
                        }
                    } else {
                        LoopDecision::RequestRepair {
                            reason: "repair verification failed".to_string(),
                        }
                    }
                }
                WorkItemState::Pending
                | WorkItemState::InProgress
                | WorkItemState::NeedsVerification => {
                    if has_run {
                        verification_decision(item, signal)
                    } else if signal.is_red() {
                        if facts.attempts >= config.max_repair_attempts {
                            LoopDecision::Block {
                                reason: "main CI stayed red and repair attempts are exhausted"
                                    .to_string(),
                            }
                        } else if requested_recently {
                            LoopDecision::Wait {
                                reason: "repair run requested; waiting for it to start".to_string(),
                            }
                        } else {
                            LoopDecision::RequestRepair {
                                reason: "main CI is red".to_string(),
                            }
                        }
                    } else if signal.state == MainCiState::Green {
                        if requested_recently {
                            LoopDecision::Wait {
                                reason: "repair run requested; waiting for it to start".to_string(),
                            }
                        } else {
                            LoopDecision::Cancel {
                                reason: "main CI recovered before a repair run started".to_string(),
                            }
                        }
                    } else {
                        LoopDecision::Wait {
                            reason: "main CI state unknown".to_string(),
                        }
                    }
                }
            }
        }
    };
    // The quiet gate holds only deep-work dispatch: bookkeeping,
    // verification, and closing the books are local or read-only and
    // keep running through the night (只读脉冲照常).
    if quiet_holds(quiet_window, now_ms) {
        if let LoopDecision::RequestRepair { reason } = decision {
            return LoopDecision::QuietHold { reason };
        }
    }
    decision
}

/// The `red -> case -> repair run -> verify -> draft PR -> close` loop.
pub struct RepairLoop {
    service: Arc<TheHostService>,
    probe: Arc<dyn MainCiProbe>,
    starter: Arc<dyn RepairRunStarter>,
    verifier: Option<Arc<dyn RepairItemVerifier>>,
    publisher: Arc<dyn RepairPrPublisher>,
    config: RepairLoopConfig,
    previous_signal: StdMutex<Option<MainCiSignal>>,
    tick_lock: Mutex<()>,
    /// Subject identity stamped on every ledger event this loop writes. R1 has
    /// no focus-pack pipeline, so it defaults to the explicit unhashed runtime
    /// identity; a future pipeline hands the real one in.
    subject_identity: SubjectIdentity,
}

impl RepairLoop {
    /// Builds a loop. A configured acceptance command requires a verifier: a
    /// case whose fix cannot be checked must fail loudly at assembly time, not
    /// silently verify on the model's word.
    pub fn new(
        service: Arc<TheHostService>,
        probe: Arc<dyn MainCiProbe>,
        starter: Arc<dyn RepairRunStarter>,
        verifier: Option<Arc<dyn RepairItemVerifier>>,
        publisher: Arc<dyn RepairPrPublisher>,
        config: RepairLoopConfig,
    ) -> OpenBitFunResult<Self> {
        config.validate()?;
        if config.acceptance_command.is_some() && verifier.is_none() {
            return Err(OpenBitFunError::validation(
                "TheHost repair loop needs a host verifier when an acceptance command is configured"
                    .to_string(),
            ));
        }
        Ok(Self {
            service,
            probe,
            starter,
            verifier,
            publisher,
            config,
            previous_signal: StdMutex::new(None),
            tick_lock: Mutex::new(()),
            subject_identity: SubjectIdentity::current_unhashed(),
        })
    }

    /// Stamps the loop's events with `identity` instead of the explicit
    /// unhashed runtime identity.
    pub fn with_subject_identity(mut self, identity: SubjectIdentity) -> Self {
        self.subject_identity = identity;
        self
    }

    /// The identity every event this loop writes carries.
    pub fn subject_identity(&self) -> &SubjectIdentity {
        &self.subject_identity
    }

    pub fn config(&self) -> &RepairLoopConfig {
        &self.config
    }

    /// Polls the watched branch and advances the ledger by at most one phase.
    ///
    /// Callers may run ticks from a timer; concurrent ticks are serialized.
    /// Every tick is safe to repeat after a crash: it re-reads the ledger and
    /// only acts on facts that are still missing.
    pub async fn tick(&self) -> OpenBitFunResult<RepairLoopTick> {
        let _guard = self.tick_lock.lock().await;
        let existing = self.find_open_case().await;

        let sink: Arc<dyn MainCiAlertSink> = Arc::new(
            TheHostLedgerAlertSink::new(
                self.service.clone(),
                existing.as_ref().map(|case| case.id.clone()),
            )
            .with_subject_identity(self.subject_identity.clone()),
        );
        let poller = MainCiPoller::with_alert_sink(
            self.probe.clone(),
            MainCiPollerConfig::for_branch(&self.config.branch),
            sink,
        );
        let previous = {
            self.previous_signal
                .lock()
                .expect("repair loop signal lock")
                .clone()
        };
        let outcome = poller.poll_once(previous.as_ref()).await;
        {
            let mut previous = self
                .previous_signal
                .lock()
                .expect("repair loop signal lock");
            *previous = Some(outcome.signal.clone());
        }

        let mut actions = Vec::new();
        match existing {
            Some(case) => {
                self.advance_case(case, &outcome.signal, &mut actions)
                    .await?
            }
            None if outcome.signal.is_red() => {
                let title = self.incident_title(outcome.signal.revision.as_deref());
                let handled = self
                    .service
                    .list_cases()
                    .await
                    .into_iter()
                    .find(|case| case.title == title);
                match handled {
                    // The attribution bridge may archive a case on a green
                    // turn before the loop links its draft PR; a crash may
                    // also leave a case closed but not archived. Finish the
                    // books instead of leaving a loop case half settled.
                    Some(case)
                        if matches!(
                            case.state,
                            WorkCaseState::Archived | WorkCaseState::Closed
                        ) && case.all_items_verified() =>
                    {
                        self.advance_case(case, &outcome.signal, &mut actions)
                            .await?
                    }
                    Some(_) => actions.push(RepairLoopAction::Waiting {
                        case_id: None,
                        reason: format!(
                            "red revision {} was already handled; waiting for {} to move on",
                            outcome.signal.revision.as_deref().unwrap_or("unknown"),
                            self.config.branch
                        ),
                    }),
                    None => {
                        self.open_case(&outcome.signal, &mut actions).await?;
                    }
                }
            }
            None => actions.push(RepairLoopAction::Waiting {
                case_id: None,
                reason: "no open repair case".to_string(),
            }),
        }
        info!(
            "TheHost repair loop tick: branch={} signal={} actions={:?}",
            self.config.branch,
            outcome.signal.state.as_str(),
            actions
        );
        Ok(RepairLoopTick {
            signal: outcome.signal,
            alerts: outcome.alerts,
            actions,
        })
    }

    /// Title prefix shared by every case this loop opens.
    fn case_title_prefix(&self) -> String {
        format!("{}: ", self.config.case_title.trim())
    }

    /// Durable incident identity: one red revision is handled by at most one
    /// case, so a still-red main branch with an already closed case does not
    /// reopen work on every tick.
    fn incident_title(&self, revision: Option<&str>) -> String {
        let revision = revision
            .map(str::trim)
            .filter(|revision| !revision.is_empty())
            .unwrap_or("unknown");
        format!(
            "{}{}@{}",
            self.case_title_prefix(),
            self.config.branch,
            revision
        )
    }

    /// Guarantees the loop's invariants for a case that predates this tick:
    /// the case opened by the loop always carries its verifiable work item.
    /// A crash between `create_case` and `add_work_item` is repaired here
    /// instead of silently closing a case with nothing to prove.
    async fn ensure_work_item(&self, case: &WorkCase) -> OpenBitFunResult<WorkCase> {
        if !case.work_items.is_empty() || case.state.is_terminal() {
            return Ok(case.clone());
        }
        self.service
            .add_work_item(
                &case.id,
                self.config.work_item_title.clone(),
                self.config.acceptance_command.clone(),
                Some(self.subject_identity.clone()),
            )
            .await?;
        Ok(self
            .service
            .get_case(&case.id)
            .await
            .unwrap_or_else(|| case.clone()))
    }

    async fn find_open_case(&self) -> Option<WorkCase> {
        let prefix = self.case_title_prefix();
        self.service.list_cases().await.into_iter().find(|case| {
            case.title.starts_with(&prefix)
                && match case.state {
                    // Closed but not archived: the closure walk was
                    // interrupted and the loop still owns the books.
                    WorkCaseState::Closed => true,
                    state => !state.is_terminal(),
                }
        })
    }

    async fn open_case(
        &self,
        signal: &MainCiSignal,
        actions: &mut Vec<RepairLoopAction>,
    ) -> OpenBitFunResult<()> {
        let case = self
            .service
            .open_case_with_identity(
                self.incident_title(signal.revision.as_deref()),
                Some(format!(
                    "A draft pull request with a host-verified fix for the {} CI failure",
                    self.config.branch
                )),
                Some("start a repair run".to_string()),
                vec![NewWorkItem {
                    title: self.config.work_item_title.clone(),
                    acceptance: self.config.acceptance_command.clone(),
                }],
                WorkCaseActor::Host,
                Some(self.subject_identity.clone()),
                None,
            )
            .await?;
        self.service
            .append_case_event_with_identity(
                &case.id,
                WorkCaseEventKind::Note,
                None,
                Some(self.describe_red_signal(signal)),
                Some(self.subject_identity.clone()),
            )
            .await?;
        info!(
            "TheHost repair case opened: case={} branch={} revision={}",
            case.id,
            signal.branch,
            signal.revision.as_deref().unwrap_or("unknown")
        );
        actions.push(RepairLoopAction::CaseOpened { case_id: case.id });
        Ok(())
    }

    async fn advance_case(
        &self,
        case: WorkCase,
        signal: &MainCiSignal,
        actions: &mut Vec<RepairLoopAction>,
    ) -> OpenBitFunResult<()> {
        // The snapshot predates the poll; the attribution bridge may have
        // advanced the case while CI was being observed. Decisions always run
        // on the freshest ledger facts.
        let case_id = case.id.clone();
        let Some(case) = self.service.get_case(&case_id).await else {
            warn!(
                "TheHost repair loop skipped a case that disappeared: case={}",
                case_id
            );
            return Ok(());
        };
        let case = self.ensure_work_item(&case).await?;
        let events = self.service.case_events(&case.id).await;
        let facts = repair_facts(&events, &case.id);
        let has_pull_request = events
            .iter()
            .any(|event| event.kind == WorkCaseEventKind::PullRequestLinked);
        let in_flight = self.starter.repair_run_in_flight(&case.id).await;
        // The window is read fresh every tick: a setter change lands on the
        // next 60s tick without any cache invalidation.
        let quiet_window = self.service.quiet_window().await;
        let decision = decide(
            &case,
            &facts,
            signal,
            in_flight,
            has_pull_request,
            &self.config,
            Some(&quiet_window),
            now_ms(),
        );
        self.execute(case, decision, signal, &facts, actions).await
    }

    async fn execute(
        &self,
        case: WorkCase,
        decision: LoopDecision,
        signal: &MainCiSignal,
        facts: &RepairFacts,
        actions: &mut Vec<RepairLoopAction>,
    ) -> OpenBitFunResult<()> {
        match decision {
            LoopDecision::Wait { reason } => {
                self.set_next_action(&case.id, Some(reason.clone())).await;
                actions.push(RepairLoopAction::Waiting {
                    case_id: Some(case.id),
                    reason,
                });
            }
            LoopDecision::Activate => {
                self.service
                    .transition_case_with_identity(
                        &case.id,
                        WorkCaseState::Active,
                        Some(self.subject_identity.clone()),
                    )
                    .await?;
                actions.push(RepairLoopAction::CaseActivated { case_id: case.id });
            }
            LoopDecision::RequestRepair { reason } => {
                self.request_repair(&case, signal, facts, &reason, actions)
                    .await?;
            }
            LoopDecision::QuietHold { reason } => {
                // The hold is traced through the audited next-action channel:
                // the value changes only on entry (per window night, dated),
                // so the E-batch note path lands exactly one fact per hold
                // and re-ticks stay silent.
                let window = self.service.quiet_window().await;
                let date = chrono::Local::now().format("%Y-%m-%d").to_string();
                self.set_next_action(
                    &case.id,
                    Some(format!(
                        "quiet window: repair deferred until {} (window {}-{}, {date}); {reason}",
                        hhmm(window.end_minute),
                        hhmm(window.start_minute),
                        hhmm(window.end_minute),
                    )),
                )
                .await;
                actions.push(RepairLoopAction::QuietHold {
                    case_id: case.id,
                    reason,
                });
            }
            LoopDecision::Verify {
                item_id,
                by_command,
            } => {
                self.verify_item(&case, &item_id, by_command, signal, actions)
                    .await?;
            }
            LoopDecision::PublishPullRequest => {
                self.publish_pull_request(&case, signal, actions).await?;
            }
            LoopDecision::CloseBooks => {
                self.close_books(&case, actions).await?;
            }
            LoopDecision::Block { reason } => {
                self.block_case(&case, &reason, actions).await?;
            }
            LoopDecision::Cancel { reason } => {
                self.cancel_case(&case, &reason, actions).await?;
            }
            LoopDecision::Cleanup => {
                self.cleanup_standing_order(&case.id, actions).await;
            }
        }
        Ok(())
    }

    async fn request_repair(
        &self,
        case: &WorkCase,
        signal: &MainCiSignal,
        facts: &RepairFacts,
        reason: &str,
        actions: &mut Vec<RepairLoopAction>,
    ) -> OpenBitFunResult<()> {
        // Defense in depth: decide blocks an enforced, exceeded budget, so
        // this refusal only fires on the race between the two reads.
        if let Some(budget) = case.budget.as_ref().filter(|budget| budget.enforce) {
            let used = case.run_ids.len() as u32;
            if budget.status(used) == CaseBudgetStatus::Exceeded {
                warn!(
                    "TheHost repair dispatch refused: case={} budget exceeded with enforcement on",
                    case.id
                );
                actions.push(RepairLoopAction::Waiting {
                    case_id: Some(case.id.clone()),
                    reason: "budget exceeded with enforcement on; dispatch refused".to_string(),
                });
                return Ok(());
            }
        }
        let attempt = facts.attempts.saturating_add(1);
        let request = RepairRunRequest {
            case_id: case.id.clone(),
            attempt,
            branch: self.config.branch.clone(),
            revision: signal.revision.clone(),
            failing_checks: signal.failing_checks.clone(),
            prompt: self.compose_repair_prompt(case, signal, attempt),
            head_branch: repair_head_branch(&case.id),
        };
        match self.starter.start_repair_run(request).await {
            Ok(()) => {
                self.service
                    .append_case_event_with_identity(
                        &case.id,
                        WorkCaseEventKind::Note,
                        None,
                        Some(format!(
                            "{REPAIR_REQUESTED_DETAIL_PREFIX}{attempt} ({reason})"
                        )),
                        Some(self.subject_identity.clone()),
                    )
                    .await?;
                self.set_next_action(
                    &case.id,
                    Some(format!("waiting for repair run attempt {attempt}")),
                )
                .await;
                info!(
                    "TheHost repair run requested: case={} attempt={} reason={}",
                    case.id, attempt, reason
                );
                actions.push(RepairLoopAction::RepairRequested {
                    case_id: case.id.clone(),
                    attempt,
                });
            }
            Err(error) => {
                self.service
                    .append_case_event_with_identity(
                        &case.id,
                        WorkCaseEventKind::Note,
                        None,
                        Some(format!("{REPAIR_REQUEST_FAILED_DETAIL_PREFIX}{error}")),
                        Some(self.subject_identity.clone()),
                    )
                    .await?;
                self.set_next_action(&case.id, Some("retry the repair run request".to_string()))
                    .await;
                warn!(
                    "TheHost repair run request failed: case={} attempt={} error={}",
                    case.id, attempt, error
                );
                actions.push(RepairLoopAction::RepairRequestFailed {
                    case_id: case.id.clone(),
                    error: error.to_string(),
                });
            }
        }
        Ok(())
    }

    async fn verify_item(
        &self,
        case: &WorkCase,
        item_id: &str,
        by_command: bool,
        signal: &MainCiSignal,
        actions: &mut Vec<RepairLoopAction>,
    ) -> OpenBitFunResult<()> {
        if by_command {
            let Some(verifier) = &self.verifier else {
                return Err(OpenBitFunError::service(
                    "TheHost repair loop verifier is not installed".to_string(),
                ));
            };
            match verifier
                .verify_item(&case.id, item_id, &self.config.workspace_root)
                .await
            {
                Ok(outcome) if outcome.passed => {
                    self.set_next_action(&case.id, Some("await draft PR".to_string()))
                        .await;
                    actions.push(RepairLoopAction::VerificationPassed {
                        case_id: case.id.clone(),
                        item_id: item_id.to_string(),
                    });
                }
                Ok(_) => {
                    self.set_next_action(
                        &case.id,
                        Some("repair verification failed; retrying".to_string()),
                    )
                    .await;
                    actions.push(RepairLoopAction::VerificationFailed {
                        case_id: case.id.clone(),
                        item_id: item_id.to_string(),
                    });
                }
                Err(error) => {
                    self.service
                        .append_case_event_with_identity(
                            &case.id,
                            WorkCaseEventKind::Note,
                            None,
                            Some(format!("repair verification could not run: {error}")),
                            Some(self.subject_identity.clone()),
                        )
                        .await?;
                    self.set_next_action(
                        &case.id,
                        Some("repair verification could not run; retrying".to_string()),
                    )
                    .await;
                    actions.push(RepairLoopAction::VerificationError {
                        case_id: case.id.clone(),
                        error: error.to_string(),
                    });
                }
            }
            return Ok(());
        }

        self.service
            .verify_work_item_with_identity(&case.id, item_id, Some(self.subject_identity.clone()))
            .await?;
        self.service
            .append_case_event_with_identity(
                &case.id,
                WorkCaseEventKind::Note,
                None,
                Some(format!(
                    "main CI green on branch {}: host verified work item {}",
                    signal.branch, item_id
                )),
                Some(self.subject_identity.clone()),
            )
            .await?;
        self.set_next_action(&case.id, Some("await draft PR".to_string()))
            .await;
        actions.push(RepairLoopAction::VerificationPassed {
            case_id: case.id.clone(),
            item_id: item_id.to_string(),
        });
        Ok(())
    }

    async fn publish_pull_request(
        &self,
        case: &WorkCase,
        signal: &MainCiSignal,
        actions: &mut Vec<RepairLoopAction>,
    ) -> OpenBitFunResult<()> {
        let request = RepairPrRequest {
            case_id: case.id.clone(),
            title: case.title.clone(),
            body: self.compose_pr_body(case, signal),
            head_branch: repair_head_branch(&case.id),
            base_branch: self.config.base_branch.clone(),
        };
        match self.publisher.publish_draft_pr(request).await {
            Ok(pull_request) => {
                self.service
                    .append_case_event_with_identity(
                        &case.id,
                        WorkCaseEventKind::PullRequestLinked,
                        None,
                        Some(pull_request.url.clone()),
                        Some(self.subject_identity.clone()),
                    )
                    .await?;
                self.set_next_action(&case.id, Some("draft PR linked; closing case".to_string()))
                    .await;
                let closure = self
                    .service
                    .close_green_case_with_identity(&case.id, self.subject_identity.clone())
                    .await?;
                info!(
                    "TheHost repair draft PR linked: case={} url={} closed={}",
                    case.id,
                    pull_request.url,
                    !closure.transitions.is_empty()
                );
                actions.push(RepairLoopAction::PullRequestLinked {
                    case_id: case.id.clone(),
                    url: pull_request.url,
                });
                if !closure.transitions.is_empty() {
                    actions.push(RepairLoopAction::CaseClosed {
                        case_id: case.id.clone(),
                    });
                }
                self.cleanup_standing_order(&case.id, actions).await;
            }
            Err(error) => {
                self.service
                    .append_case_event_with_identity(
                        &case.id,
                        WorkCaseEventKind::Note,
                        None,
                        Some(format!("draft PR creation failed: {error}")),
                        Some(self.subject_identity.clone()),
                    )
                    .await?;
                self.set_next_action(&case.id, Some("retry draft PR creation".to_string()))
                    .await;
                warn!(
                    "TheHost repair draft PR creation failed: case={} error={}",
                    case.id, error
                );
                actions.push(RepairLoopAction::PullRequestFailed {
                    case_id: case.id.clone(),
                    error: error.to_string(),
                });
            }
        }
        Ok(())
    }

    async fn close_books(
        &self,
        case: &WorkCase,
        actions: &mut Vec<RepairLoopAction>,
    ) -> OpenBitFunResult<()> {
        let closure = self
            .service
            .close_green_case_with_identity(&case.id, self.subject_identity.clone())
            .await?;
        actions.push(RepairLoopAction::CaseClosed {
            case_id: case.id.clone(),
        });
        if !closure.transitions.is_empty() {
            info!(
                "TheHost repair case closed: case={} transitions={:?}",
                case.id, closure.transitions
            );
        }
        self.cleanup_standing_order(&case.id, actions).await;
        Ok(())
    }

    async fn block_case(
        &self,
        case: &WorkCase,
        reason: &str,
        actions: &mut Vec<RepairLoopAction>,
    ) -> OpenBitFunResult<()> {
        self.service
            .transition_case_with_identity(
                &case.id,
                WorkCaseState::Blocked,
                Some(self.subject_identity.clone()),
            )
            .await?;
        self.service
            .append_case_event_with_identity(
                &case.id,
                WorkCaseEventKind::Note,
                None,
                Some(format!("repair loop blocked: {reason}")),
                Some(self.subject_identity.clone()),
            )
            .await?;
        self.set_next_action(
            &case.id,
            Some("repair loop blocked; owner intervention required".to_string()),
        )
        .await;
        warn!(
            "TheHost repair loop blocked: case={} reason={}",
            case.id, reason
        );
        actions.push(RepairLoopAction::CaseBlocked {
            case_id: case.id.clone(),
            reason: reason.to_string(),
        });
        Ok(())
    }

    async fn cancel_case(
        &self,
        case: &WorkCase,
        reason: &str,
        actions: &mut Vec<RepairLoopAction>,
    ) -> OpenBitFunResult<()> {
        self.service
            .transition_case_with_identity(
                &case.id,
                WorkCaseState::Cancelled,
                Some(self.subject_identity.clone()),
            )
            .await?;
        self.service
            .append_case_event_with_identity(
                &case.id,
                WorkCaseEventKind::Note,
                None,
                Some(format!("repair case cancelled: {reason}")),
                Some(self.subject_identity.clone()),
            )
            .await?;
        info!(
            "TheHost repair case cancelled: case={} reason={}",
            case.id, reason
        );
        actions.push(RepairLoopAction::CaseCancelled {
            case_id: case.id.clone(),
            reason: reason.to_string(),
        });
        Ok(())
    }

    async fn cleanup_standing_order(&self, case_id: &str, actions: &mut Vec<RepairLoopAction>) {
        match self.service.delete_standing_order(case_id).await {
            Ok(true) => {
                info!("TheHost repair standing order removed: case={}", case_id);
                actions.push(RepairLoopAction::StandingOrderRemoved {
                    case_id: case_id.to_string(),
                });
            }
            Ok(false) => {}
            Err(error) => warn!(
                "TheHost repair standing-order cleanup failed: case={} error={}",
                case_id, error
            ),
        }
    }

    async fn set_next_action(&self, case_id: &str, next_action: Option<String>) {
        if let Err(error) = self
            .service
            .set_next_action(
                case_id,
                next_action,
                CaseActionActor::Host,
                Some(self.subject_identity.clone()),
            )
            .await
        {
            warn!(
                "TheHost repair next-action write failed: case={} error={}",
                case_id, error
            );
        }
    }

    fn describe_red_signal(&self, signal: &MainCiSignal) -> String {
        let failing = signal
            .failing_checks
            .iter()
            .map(|check| check.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let failing = if failing.is_empty() {
            String::new()
        } else {
            format!("; failing checks: {failing}")
        };
        format!(
            "main CI red on branch {} at {}: {} of {} checks failed{}",
            signal.branch,
            signal.revision.as_deref().unwrap_or("unknown revision"),
            signal.checks.failed,
            signal.checks.total,
            failing
        )
    }

    fn compose_repair_prompt(
        &self,
        case: &WorkCase,
        signal: &MainCiSignal,
        attempt: u32,
    ) -> String {
        let failing = signal
            .failing_checks
            .iter()
            .map(|check| check.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let failing = if failing.is_empty() {
            "unknown".to_string()
        } else {
            failing
        };
        format!(
            "{}\n\nHost repair context:\n- Work case: {}\n- Watched branch: {} (red revision: {})\n- Failing checks: {} ({} of {} failed)\n- Repair attempt: {} of {}\n- Work in this workspace on branch `{}`, commit the fix, and push that branch.\n- Do not open a pull request; the host creates the draft PR only after its acceptance command passes.",
            self.config.repair_prompt.trim(),
            case.id,
            self.config.branch,
            signal.revision.as_deref().unwrap_or("unknown"),
            failing,
            signal.checks.failed,
            signal.checks.total,
            attempt,
            self.config.max_repair_attempts,
            repair_head_branch(&case.id)
        )
    }

    fn compose_pr_body(&self, case: &WorkCase, signal: &MainCiSignal) -> String {
        let runs = if case.run_ids.is_empty() {
            "none".to_string()
        } else {
            case.run_ids.join(", ")
        };
        let verified = case
            .work_items
            .iter()
            .map(|item| item.title.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "Automated repair opened by the_host for work case {}.\n\n- Red main CI: branch {} at {} ({} of {} checks failed)\n- Host-verified work items: {}\n- Repair runs: {}\n",
            case.id,
            signal.branch,
            signal.revision.as_deref().unwrap_or("unknown"),
            signal.checks.failed,
            signal.checks.total,
            if verified.is_empty() {
                "none"
            } else {
                verified.as_str()
            },
            runs
        )
    }
}

/// Deterministic repair branch of one case.
pub fn repair_head_branch(case_id: &str) -> String {
    format!("{REPAIR_HEAD_BRANCH_PREFIX}{case_id}")
}

/// Horizon of the fallback schedule of a freshly created managed repair job.
///
/// Repair attempts are triggered explicitly by the loop through
/// [`StandingOrderScheduler::run_managed_job_now`]; the fallback schedule only
/// exists because a cron job needs one. It must never be due on creation: an
/// `At { now }` fallback fires on the first cron tick alongside the explicit
/// trigger and produces a second turn for the same attempt (T14 finding 1).
const REPAIR_FALLBACK_SCHEDULE_HORIZON_DAYS: i64 = 365;

/// Production [`RepairRunStarter`]: one managed standing order per case whose
/// cron job is triggered immediately for every repair attempt.
///
/// The cron job is a workspace-target job, so each attempt becomes a fresh
/// session in the workspace; T9's attribution bridge resolves its `cronjob_`
/// turn id back to the standing order's case. The schedule is only the
/// fallback first fire — attempts are triggered explicitly through
/// [`StandingOrderScheduler::run_managed_job_now`].
///
/// The host assembly must also install the same scheduler on the service
/// (`set_standing_order_scheduler`) so the loop's closure cleanup can delete
/// the managed job.
pub struct StandingOrderRepairStarter {
    service: Arc<TheHostService>,
    scheduler: Arc<dyn StandingOrderScheduler>,
    workspace: CronWorkspaceRef,
    schedule: Option<CronSchedule>,
}

impl StandingOrderRepairStarter {
    pub fn new(
        service: Arc<TheHostService>,
        scheduler: Arc<dyn StandingOrderScheduler>,
        workspace: CronWorkspaceRef,
    ) -> Self {
        Self {
            service,
            scheduler,
            workspace,
            schedule: None,
        }
    }

    /// Overrides the fallback schedule of a freshly created managed job.
    pub fn with_schedule(mut self, schedule: CronSchedule) -> Self {
        self.schedule = Some(schedule);
        self
    }

    fn schedule_for_creation(&self) -> CronSchedule {
        self.schedule.clone().unwrap_or_else(|| CronSchedule::At {
            at: (Utc::now() + chrono::Duration::days(REPAIR_FALLBACK_SCHEDULE_HORIZON_DAYS))
                .to_rfc3339_opts(SecondsFormat::Millis, true),
        })
    }
}

#[async_trait]
impl RepairRunStarter for StandingOrderRepairStarter {
    async fn start_repair_run(&self, request: RepairRunRequest) -> OpenBitFunResult<()> {
        let order = match self.service.standing_order_for_case(&request.case_id).await {
            Some(order) => {
                self.scheduler
                    .update_managed_job_prompt(&order.cron_job_id, request.prompt.clone())
                    .await
                    .map_err(|error| {
                        OpenBitFunError::service(format!(
                            "TheHost repair prompt update failed for job {}: {error}",
                            order.cron_job_id
                        ))
                    })?;
                order
            }
            None => {
                self.service
                    .create_standing_order(
                        &request.case_id,
                        request.prompt.clone(),
                        self.schedule_for_creation(),
                        self.workspace.clone(),
                    )
                    .await?
            }
        };
        self.scheduler
            .run_managed_job_now(&order.cron_job_id)
            .await
            .map_err(|error| {
                OpenBitFunError::service(format!(
                    "TheHost repair run trigger failed for job {}: {error}",
                    order.cron_job_id
                ))
            })?;
        info!(
            "TheHost repair run started: case={} attempt={} order={} job={} head={}",
            request.case_id, request.attempt, order.id, order.cron_job_id, request.head_branch
        );
        Ok(())
    }

    async fn repair_run_in_flight(&self, case_id: &str) -> bool {
        let Some(order) = self.service.standing_order_for_case(case_id).await else {
            return false;
        };
        let Some(job) = self.scheduler.managed_job(&order.cron_job_id).await else {
            return false;
        };
        job.state.active_turn_id.is_some()
            || job.state.pending_trigger_at_ms.is_some()
            || job.state.retry_at_ms.is_some()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use openbitfun_product_domains::the_host::{
        classify_main_ci, MainCiCheckSummary, WorkCaseEvent, WorkCaseEventKind,
        SUBJECT_CONTRACT_VERSION, SUBJECT_FOCUS_HASH_UNHASHED,
    };

    use super::super::ci::{MainCiObservation, MainCiProbeError};
    use super::super::test_support::FakeScheduler;
    use crate::infrastructure::PathManager;
    use crate::service::cron::CronWorkspaceRef;

    use super::*;

    fn temp_root(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "openbitfun_the_host_loop_{label}_{}",
            uuid::Uuid::new_v4().simple()
        ))
    }

    fn failing_check(name: &str) -> MainCiCheck {
        MainCiCheck {
            name: name.to_string(),
            status: "completed".to_string(),
            conclusion: Some("failure".to_string()),
            detail: None,
            web_url: None,
        }
    }

    fn red_observation(revision: &str) -> MainCiObservation {
        MainCiObservation {
            branch: "main".to_string(),
            revision: Some(revision.to_string()),
            checks: MainCiCheckSummary {
                total: 2,
                passed: 1,
                failed: 1,
                pending: 0,
            },
            failing_checks: vec![failing_check("build")],
            message: None,
        }
    }

    fn green_observation() -> MainCiObservation {
        MainCiObservation {
            branch: "main".to_string(),
            revision: Some("rev-green".to_string()),
            checks: MainCiCheckSummary {
                total: 3,
                passed: 3,
                failed: 0,
                pending: 0,
            },
            failing_checks: Vec::new(),
            message: None,
        }
    }

    fn pending_observation() -> MainCiObservation {
        MainCiObservation {
            branch: "main".to_string(),
            revision: Some("rev-pending".to_string()),
            checks: MainCiCheckSummary {
                total: 2,
                passed: 1,
                failed: 0,
                pending: 1,
            },
            failing_checks: Vec::new(),
            message: None,
        }
    }

    struct ScriptedProbe {
        queue: StdMutex<VecDeque<Result<MainCiObservation, MainCiProbeError>>>,
        last: StdMutex<Option<Result<MainCiObservation, MainCiProbeError>>>,
    }

    impl ScriptedProbe {
        fn new() -> Self {
            Self {
                queue: StdMutex::new(VecDeque::new()),
                last: StdMutex::new(None),
            }
        }

        fn push(&self, result: Result<MainCiObservation, MainCiProbeError>) {
            self.queue.lock().expect("probe queue").push_back(result);
        }
    }

    #[async_trait]
    impl MainCiProbe for ScriptedProbe {
        async fn fetch_main_ci(
            &self,
            _branch: &str,
        ) -> Result<MainCiObservation, MainCiProbeError> {
            let mut queue = self.queue.lock().expect("probe queue");
            let result = match queue.pop_front() {
                Some(result) => result,
                None => self
                    .last
                    .lock()
                    .expect("probe last")
                    .clone()
                    .expect("scripted probe needs at least one result"),
            };
            *self.last.lock().expect("probe last") = Some(result.clone());
            result
        }
    }

    struct FakeStarter {
        in_flight: AtomicBool,
        fail_next: AtomicBool,
        requests: StdMutex<Vec<RepairRunRequest>>,
    }

    impl FakeStarter {
        fn new() -> Self {
            Self {
                in_flight: AtomicBool::new(false),
                fail_next: AtomicBool::new(false),
                requests: StdMutex::new(Vec::new()),
            }
        }

        fn set_in_flight(&self, in_flight: bool) {
            self.in_flight.store(in_flight, Ordering::SeqCst);
        }

        fn fail_next(&self) {
            self.fail_next.store(true, Ordering::SeqCst);
        }

        fn requests(&self) -> Vec<RepairRunRequest> {
            self.requests.lock().expect("starter requests").clone()
        }
    }

    #[async_trait]
    impl RepairRunStarter for FakeStarter {
        async fn start_repair_run(&self, request: RepairRunRequest) -> OpenBitFunResult<()> {
            if self.fail_next.swap(false, Ordering::SeqCst) {
                return Err(OpenBitFunError::service(
                    "fake repair starter failure".to_string(),
                ));
            }
            self.requests
                .lock()
                .expect("starter requests")
                .push(request);
            self.in_flight.store(true, Ordering::SeqCst);
            Ok(())
        }

        async fn repair_run_in_flight(&self, _case_id: &str) -> bool {
            self.in_flight.load(Ordering::SeqCst)
        }
    }

    struct CountingVerifier {
        service: Arc<TheHostService>,
        pass: AtomicBool,
        calls: AtomicUsize,
    }

    impl CountingVerifier {
        fn new(service: Arc<TheHostService>, pass: bool) -> Self {
            Self {
                service,
                pass: AtomicBool::new(pass),
                calls: AtomicUsize::new(0),
            }
        }

        fn set_pass(&self, pass: bool) {
            self.pass.store(pass, Ordering::SeqCst);
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl RepairItemVerifier for CountingVerifier {
        async fn verify_item(
            &self,
            case_id: &str,
            item_id: &str,
            _workspace_root: &Path,
        ) -> OpenBitFunResult<TheHostVerificationOutcome> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let passed = self.pass.load(Ordering::SeqCst);
            if passed {
                self.service.verify_work_item(case_id, item_id).await?;
            } else {
                self.service
                    .report_work_item_state(case_id, item_id, WorkItemState::Failed)
                    .await?;
            }
            Ok(TheHostVerificationOutcome {
                passed,
                exit_code: Some(if passed { 0 } else { 1 }),
                timed_out: false,
                output_tail: "fake verifier".to_string(),
            })
        }
    }

    struct FakePublisher {
        fail_next: AtomicBool,
        requests: StdMutex<Vec<RepairPrRequest>>,
    }

    impl FakePublisher {
        fn new() -> Self {
            Self {
                fail_next: AtomicBool::new(false),
                requests: StdMutex::new(Vec::new()),
            }
        }

        fn fail_next(&self) {
            self.fail_next.store(true, Ordering::SeqCst);
        }

        fn requests(&self) -> Vec<RepairPrRequest> {
            self.requests.lock().expect("publisher requests").clone()
        }
    }

    #[async_trait]
    impl RepairPrPublisher for FakePublisher {
        async fn publish_draft_pr(
            &self,
            request: RepairPrRequest,
        ) -> OpenBitFunResult<RepairPrRef> {
            if self.fail_next.swap(false, Ordering::SeqCst) {
                return Err(OpenBitFunError::service(
                    "fake pull request publisher failure".to_string(),
                ));
            }
            self.requests
                .lock()
                .expect("publisher requests")
                .push(request);
            Ok(RepairPrRef {
                number: Some(7),
                url: "https://example.invalid/the-host/pull/7".to_string(),
            })
        }
    }

    struct LoopFixture {
        service: Arc<TheHostService>,
        user_root: PathBuf,
        workspace: PathBuf,
        probe: Arc<ScriptedProbe>,
        starter: Arc<FakeStarter>,
        verifier: Arc<CountingVerifier>,
        publisher: Arc<FakePublisher>,
        config: RepairLoopConfig,
    }

    impl LoopFixture {
        async fn new(acceptance: Option<&str>) -> Self {
            let user_root = temp_root("ledger");
            std::fs::create_dir_all(&user_root).expect("user root");
            let workspace = temp_root("workspace");
            std::fs::create_dir_all(&workspace).expect("workspace");
            let service = Arc::new(
                TheHostService::new(Arc::new(PathManager::with_user_root_for_tests(
                    user_root.clone(),
                )))
                .await
                .expect("the_host service"),
            );
            let probe = Arc::new(ScriptedProbe::new());
            let starter = Arc::new(FakeStarter::new());
            let verifier = Arc::new(CountingVerifier::new(service.clone(), true));
            let publisher = Arc::new(FakePublisher::new());
            let mut config = RepairLoopConfig::new("main", workspace.clone());
            config.acceptance_command = acceptance.map(str::to_string);
            // The behavioral default window follows the real clock (D3: on,
            // 23:00-07:30 local), which would make dispatch tests flaky by
            // wall-clock. The fixture baseline is deterministic: gate off,
            // and quiet tests opt in explicitly.
            service
                .set_quiet_window(Some(TheHostQuietWindow {
                    enabled: false,
                    start_minute: 0,
                    end_minute: 1440,
                }))
                .await
                .expect("fixture quiet window");
            Self {
                service,
                user_root,
                workspace,
                probe,
                starter,
                verifier,
                publisher,
                config,
            }
        }

        fn loop_for(&self, service: Arc<TheHostService>) -> RepairLoop {
            let verifier = self
                .config
                .acceptance_command
                .as_ref()
                .map(|_| self.verifier.clone() as Arc<dyn RepairItemVerifier>);
            RepairLoop::new(
                service,
                self.probe.clone(),
                self.starter.clone(),
                verifier,
                self.publisher.clone(),
                self.config.clone(),
            )
            .expect("repair loop")
        }

        fn build(&self) -> RepairLoop {
            self.loop_for(self.service.clone())
        }

        async fn reload_service(&self) -> Arc<TheHostService> {
            Arc::new(
                TheHostService::new(Arc::new(PathManager::with_user_root_for_tests(
                    self.user_root.clone(),
                )))
                .await
                .expect("reloaded the_host service"),
            )
        }

        async fn only_case(&self) -> WorkCase {
            let cases = self.service.list_cases().await;
            assert_eq!(cases.len(), 1, "expected exactly one loop case");
            cases.into_iter().next().expect("case")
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

    fn repair_request(case_id: &str, prompt: &str) -> RepairRunRequest {
        RepairRunRequest {
            case_id: case_id.to_string(),
            attempt: 1,
            branch: "main".to_string(),
            revision: Some("rev-red".to_string()),
            failing_checks: vec![failing_check("build")],
            prompt: prompt.to_string(),
            head_branch: repair_head_branch(case_id),
        }
    }

    #[tokio::test]
    async fn the_host_loop_opens_a_case_and_requests_one_repair_run() {
        let fixture = LoopFixture::new(Some("cargo test -p demo")).await;
        fixture.probe.push(Ok(red_observation("rev-red")));
        let loop_ = fixture.build();

        let first = loop_.tick().await.expect("first tick");
        assert_eq!(first.actions.len(), 1);
        assert!(matches!(
            first.actions[0],
            RepairLoopAction::CaseOpened { .. }
        ));
        let case = fixture.only_case().await;
        assert_eq!(case.state, WorkCaseState::Active);
        assert_eq!(case.work_items.len(), 1);
        assert_eq!(case.work_items[0].state, WorkItemState::Pending);
        assert_eq!(
            case.work_items[0].acceptance.as_deref(),
            Some("cargo test -p demo")
        );
        assert!(fixture.starter.requests().is_empty());

        let second = loop_.tick().await.expect("second tick");
        assert!(second.actions.contains(&RepairLoopAction::RepairRequested {
            case_id: case.id.clone(),
            attempt: 1,
        }));
        let requests = fixture.starter.requests();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].prompt.contains("rev-red"));
        assert!(requests[0].prompt.contains(&case.id));
        assert_eq!(requests[0].head_branch, format!("the-host/{}", case.id));

        let third = loop_.tick().await.expect("third tick");
        assert!(third
            .actions
            .iter()
            .any(|action| matches!(action, RepairLoopAction::Waiting { .. })));
        assert_eq!(fixture.starter.requests().len(), 1);

        let events = fixture.service.case_events(&case.id).await;
        let kinds: Vec<&str> = events.iter().map(|event| event.kind.as_str()).collect();
        assert!(kinds.contains(&"created"));
        assert!(kinds.contains(&"state_changed"));
        assert!(events.iter().any(|event| {
            event
                .detail
                .as_deref()
                .is_some_and(|detail| detail.starts_with(REPAIR_REQUESTED_DETAIL_PREFIX))
        }));
        // Every ledger event this loop wrote carries the explicit runtime
        // identity: the current subject contract version with the unhashed
        // marker. R1 has no focus-pack pipeline, so a hash would be a lie.
        for event in &events {
            let identity = event
                .identity
                .as_ref()
                .unwrap_or_else(|| panic!("loop event {} carries identity", event.kind.as_str()));
            assert_eq!(identity.version, SUBJECT_CONTRACT_VERSION);
            assert_eq!(identity.focus_hash, SUBJECT_FOCUS_HASH_UNHASHED);
            assert!(!identity.has_focus_hash());
        }
    }

    #[tokio::test]
    async fn the_host_loop_does_nothing_on_green_or_unknown_without_a_case() {
        let fixture = LoopFixture::new(None).await;
        let loop_ = fixture.build();

        fixture.probe.push(Ok(green_observation()));
        let green = loop_.tick().await.expect("green tick");
        assert!(green
            .actions
            .iter()
            .all(|action| matches!(action, RepairLoopAction::Waiting { case_id: None, .. })));
        assert!(fixture.service.list_cases().await.is_empty());

        fixture.probe.push(Ok(pending_observation()));
        let unknown = loop_.tick().await.expect("unknown tick");
        assert!(unknown
            .actions
            .iter()
            .all(|action| matches!(action, RepairLoopAction::Waiting { case_id: None, .. })));
        assert!(fixture.service.list_cases().await.is_empty());
    }

    #[tokio::test]
    async fn the_host_loop_verifies_then_links_the_draft_pr_and_closes() {
        let fixture = LoopFixture::new(Some("cargo test -p demo")).await;
        fixture.probe.push(Ok(red_observation("rev-red")));
        let loop_ = fixture.build();
        loop_.tick().await.expect("open");
        loop_.tick().await.expect("request");
        let case = fixture.only_case().await;

        fixture
            .service
            .link_run(&case.id, "session_repair_1")
            .await
            .expect("run link");
        fixture.starter.set_in_flight(false);
        let verified = loop_.tick().await.expect("verify tick");
        assert!(verified
            .actions
            .contains(&RepairLoopAction::VerificationPassed {
                case_id: case.id.clone(),
                item_id: case.work_items[0].id.clone(),
            }));
        assert_eq!(fixture.verifier.calls(), 1);
        let case = fixture.service.get_case(&case.id).await.expect("case");
        assert_eq!(case.work_items[0].state, WorkItemState::Verified);

        let published = loop_.tick().await.expect("publish tick");
        assert!(published
            .actions
            .iter()
            .any(|action| matches!(action, RepairLoopAction::PullRequestLinked { .. })));
        assert!(published.actions.contains(&RepairLoopAction::CaseClosed {
            case_id: case.id.clone(),
        }));
        assert_eq!(fixture.publisher.requests().len(), 1);
        let case = fixture.service.get_case(&case.id).await.expect("case");
        assert_eq!(case.state, WorkCaseState::Archived);
        let events = fixture.service.case_events(&case.id).await;
        assert!(events
            .iter()
            .any(|event| event.kind == WorkCaseEventKind::PullRequestLinked));
        assert_eq!(
            events
                .iter()
                .filter(|event| event.kind == WorkCaseEventKind::StateChanged)
                .count(),
            4,
            "proposed->active, active->review, review->closed, closed->archived"
        );

        let idle = loop_.tick().await.expect("idle tick");
        assert!(idle.actions.is_empty());
        assert_eq!(fixture.publisher.requests().len(), 1);
    }

    #[tokio::test]
    async fn the_host_loop_retries_a_failed_verification_with_a_new_attempt() {
        let fixture = LoopFixture::new(Some("false")).await;
        fixture.probe.push(Ok(red_observation("rev-red")));
        let loop_ = fixture.build();
        loop_.tick().await.expect("open");
        loop_.tick().await.expect("request attempt 1");
        let case = fixture.only_case().await;

        fixture
            .service
            .link_run(&case.id, "session_repair_1")
            .await
            .expect("run link");
        fixture.starter.set_in_flight(false);
        fixture.verifier.set_pass(false);
        let failed = loop_.tick().await.expect("verify tick");
        assert!(failed
            .actions
            .contains(&RepairLoopAction::VerificationFailed {
                case_id: case.id.clone(),
                item_id: case.work_items[0].id.clone(),
            }));
        let case = fixture.service.get_case(&case.id).await.expect("case");
        assert_eq!(case.work_items[0].state, WorkItemState::Failed);

        let retried = loop_.tick().await.expect("retry tick");
        assert!(retried
            .actions
            .contains(&RepairLoopAction::RepairRequested {
                case_id: case.id.clone(),
                attempt: 2,
            }));
        assert_eq!(fixture.starter.requests().len(), 2);

        fixture
            .service
            .link_run(&case.id, "session_repair_2")
            .await
            .expect("second run link");
        fixture.starter.set_in_flight(false);
        fixture.verifier.set_pass(true);
        let verified = loop_.tick().await.expect("verify second run");
        assert!(verified
            .actions
            .contains(&RepairLoopAction::VerificationPassed {
                case_id: case.id.clone(),
                item_id: case.work_items[0].id.clone(),
            }));
        let case = fixture.service.get_case(&case.id).await.expect("case");
        assert_eq!(case.work_items[0].state, WorkItemState::Verified);
    }

    #[tokio::test]
    async fn the_host_loop_blocks_after_exhausting_repair_attempts() {
        let mut fixture = LoopFixture::new(Some("false")).await;
        fixture.config.max_repair_attempts = 1;
        fixture.config.repair_request_grace = Duration::ZERO;
        fixture.probe.push(Ok(red_observation("rev-red")));
        let loop_ = fixture.build();
        loop_.tick().await.expect("open");
        loop_.tick().await.expect("request");
        let case = fixture.only_case().await;
        fixture.starter.set_in_flight(false);

        let blocked = loop_.tick().await.expect("block tick");
        assert!(blocked.actions.contains(&RepairLoopAction::CaseBlocked {
            case_id: case.id.clone(),
            reason: "main CI stayed red and repair attempts are exhausted".to_string(),
        }));
        let case = fixture.service.get_case(&case.id).await.expect("case");
        assert_eq!(case.state, WorkCaseState::Blocked);
        assert!(case
            .next_action
            .as_deref()
            .is_some_and(|action| action.contains("owner intervention")));

        let waiting = loop_.tick().await.expect("blocked tick");
        assert!(waiting
            .actions
            .iter()
            .any(|action| matches!(action, RepairLoopAction::Waiting { .. })));
        assert_eq!(fixture.starter.requests().len(), 1);
    }

    #[tokio::test]
    async fn the_host_loop_uses_green_main_ci_as_evidence_without_acceptance_command() {
        let fixture = LoopFixture::new(None).await;
        fixture.probe.push(Ok(red_observation("rev-red")));
        let loop_ = fixture.build();
        loop_.tick().await.expect("open");
        loop_.tick().await.expect("request");
        let case = fixture.only_case().await;
        fixture
            .service
            .link_run(&case.id, "session_repair_1")
            .await
            .expect("run link");
        fixture.starter.set_in_flight(false);

        let waiting = loop_.tick().await.expect("red tick");
        assert!(waiting.actions.iter().any(|action| matches!(
            action,
            RepairLoopAction::Waiting { reason, .. } if reason.contains("green main CI")
        )));
        let case = fixture.service.get_case(&case.id).await.expect("case");
        assert_eq!(case.work_items[0].state, WorkItemState::Pending);

        fixture.probe.push(Ok(green_observation()));
        let verified = loop_.tick().await.expect("green tick");
        assert!(verified
            .actions
            .contains(&RepairLoopAction::VerificationPassed {
                case_id: case.id.clone(),
                item_id: case.work_items[0].id.clone(),
            }));
        let case = fixture.service.get_case(&case.id).await.expect("case");
        assert_eq!(case.work_items[0].state, WorkItemState::Verified);

        let published = loop_.tick().await.expect("publish tick");
        assert!(published
            .actions
            .iter()
            .any(|action| matches!(action, RepairLoopAction::PullRequestLinked { .. })));
    }

    #[tokio::test]
    async fn the_host_loop_cancels_when_main_recovers_before_a_repair_run() {
        let mut fixture = LoopFixture::new(Some("cargo test -p demo")).await;
        fixture.config.repair_request_grace = Duration::ZERO;
        fixture.probe.push(Ok(red_observation("rev-red")));
        let loop_ = fixture.build();
        loop_.tick().await.expect("open");
        loop_.tick().await.expect("request");
        let case = fixture.only_case().await;
        fixture.starter.set_in_flight(false);

        fixture.probe.push(Ok(green_observation()));
        let cancelled = loop_.tick().await.expect("green tick");
        assert!(cancelled
            .actions
            .contains(&RepairLoopAction::CaseCancelled {
                case_id: case.id.clone(),
                reason: "main CI recovered before a repair run started".to_string(),
            }));
        let case = fixture.service.get_case(&case.id).await.expect("case");
        assert_eq!(case.state, WorkCaseState::Cancelled);
        assert_eq!(fixture.starter.requests().len(), 1);
    }

    #[tokio::test]
    async fn the_host_loop_restart_before_request_resumes_with_one_request() {
        let fixture = LoopFixture::new(Some("cargo test -p demo")).await;
        fixture.probe.push(Ok(red_observation("rev-red")));
        fixture.build().tick().await.expect("open tick");
        assert!(fixture.starter.requests().is_empty());

        let restarted = fixture.loop_for(fixture.reload_service().await);
        fixture.probe.push(Ok(red_observation("rev-red")));
        let first_after_restart = restarted.tick().await.expect("restart tick");
        assert!(first_after_restart
            .actions
            .contains(&RepairLoopAction::RepairRequested {
                case_id: fixture.only_case().await.id,
                attempt: 1,
            }));
        assert_eq!(fixture.starter.requests().len(), 1);
        assert_eq!(fixture.service.list_cases().await.len(), 1);
    }

    #[tokio::test]
    async fn the_host_loop_restart_after_request_does_not_duplicate_the_trigger() {
        let fixture = LoopFixture::new(Some("cargo test -p demo")).await;
        fixture.probe.push(Ok(red_observation("rev-red")));
        fixture.build().tick().await.expect("open tick");
        fixture.build().tick().await.expect("request tick");
        let case = fixture.only_case().await;
        assert_eq!(fixture.starter.requests().len(), 1);
        fixture.starter.set_in_flight(false);

        let restarted = fixture.loop_for(fixture.reload_service().await);
        fixture.probe.push(Ok(red_observation("rev-red")));
        let waiting = restarted.tick().await.expect("restart tick");
        assert!(waiting.actions.iter().any(|action| matches!(
            action,
            RepairLoopAction::Waiting { reason, .. } if reason.contains("waiting for it to start")
        )));
        assert_eq!(fixture.starter.requests().len(), 1);
        assert_eq!(
            fixture
                .service
                .get_case(&case.id)
                .await
                .expect("case")
                .state,
            WorkCaseState::Active
        );
    }

    #[tokio::test]
    async fn the_host_loop_retries_a_failed_publisher_without_reopening_work() {
        let fixture = LoopFixture::new(None).await;
        let case = fixture
            .service
            .create_case(format!("{}: main@rev-red", fixture.config.case_title), None)
            .await
            .expect("case");
        let item = fixture
            .service
            .add_work_item(&case.id, "fix".to_string(), None, None)
            .await
            .expect("item");
        fixture
            .service
            .transition_case(&case.id, WorkCaseState::Active)
            .await
            .expect("activate");
        fixture
            .service
            .verify_work_item(&case.id, &item.id)
            .await
            .expect("verify");
        fixture.publisher.fail_next();
        fixture.probe.push(Ok(red_observation("rev-red")));
        let loop_ = fixture.build();

        let failed = loop_.tick().await.expect("publish tick");
        assert!(failed
            .actions
            .iter()
            .any(|action| matches!(action, RepairLoopAction::PullRequestFailed { .. })));
        let case_now = fixture.service.get_case(&case.id).await.expect("case");
        assert_eq!(case_now.state, WorkCaseState::Active);

        let published = loop_.tick().await.expect("second publish tick");
        assert!(published
            .actions
            .iter()
            .any(|action| matches!(action, RepairLoopAction::PullRequestLinked { .. })));
        let case_now = fixture.service.get_case(&case.id).await.expect("case");
        assert_eq!(case_now.state, WorkCaseState::Archived);
    }

    #[tokio::test]
    async fn the_host_loop_standing_order_starter_manages_one_job_per_case() {
        let fixture = LoopFixture::new(None).await;
        let scheduler = Arc::new(FakeScheduler::new());
        fixture
            .service
            .set_standing_order_scheduler(scheduler.clone())
            .await;
        let starter = StandingOrderRepairStarter::new(
            fixture.service.clone(),
            scheduler.clone(),
            workspace_ref(),
        );
        let case = fixture
            .service
            .create_case("repair".to_string(), None)
            .await
            .expect("case");

        starter
            .start_repair_run(repair_request(&case.id, "fix it"))
            .await
            .expect("first repair run");
        assert!(starter.repair_run_in_flight(&case.id).await);
        assert_eq!(scheduler.run_now_calls(), 1);
        let order = fixture
            .service
            .standing_order_for_case(&case.id)
            .await
            .expect("standing order");
        let job = scheduler
            .managed_job(&order.cron_job_id)
            .await
            .expect("managed job");
        assert_eq!(job.payload.text, "fix it");
        // The fallback schedule must never be due at creation: an `At { now }`
        // fallback fires on the first cron tick next to the explicit trigger
        // and starts a second turn for the same attempt.
        let CronSchedule::At { at } = &job.schedule else {
            panic!("a fresh managed repair job must carry a one-shot fallback schedule");
        };
        let fallback_at_ms = chrono::DateTime::parse_from_rfc3339(at)
            .expect("fallback schedule timestamp")
            .timestamp_millis();
        assert!(
            fallback_at_ms
                > Utc::now().timestamp_millis()
                    + chrono::Duration::days(REPAIR_FALLBACK_SCHEDULE_HORIZON_DAYS - 30)
                        .num_milliseconds(),
            "fallback schedule must be far in the future, not due at creation: {at}"
        );

        starter
            .start_repair_run(repair_request(&case.id, "fix it again"))
            .await
            .expect("second repair run");
        assert_eq!(fixture.service.list_standing_orders().await.len(), 1);
        assert_eq!(scheduler.run_now_calls(), 2);
        let job = scheduler
            .managed_job(&order.cron_job_id)
            .await
            .expect("managed job");
        assert_eq!(job.payload.text, "fix it again");

        scheduler.finish_turn(&order.cron_job_id);
        assert!(!starter.repair_run_in_flight(&case.id).await);
    }

    #[tokio::test]
    async fn the_host_loop_finishes_an_archived_case_without_pull_request() {
        let fixture = LoopFixture::new(None).await;
        let case = fixture
            .service
            .create_case(format!("{}: main@rev-red", fixture.config.case_title), None)
            .await
            .expect("case");
        let item = fixture
            .service
            .add_work_item(&case.id, "fix".to_string(), None, None)
            .await
            .expect("item");
        fixture
            .service
            .transition_case(&case.id, WorkCaseState::Active)
            .await
            .expect("activate");
        fixture
            .service
            .verify_work_item(&case.id, &item.id)
            .await
            .expect("verify");
        // The attribution bridge closed the books on a success-colored turn
        // before the loop linked the draft PR.
        fixture
            .service
            .close_green_case(&case.id)
            .await
            .expect("green closure");
        assert_eq!(
            fixture
                .service
                .get_case(&case.id)
                .await
                .expect("case")
                .state,
            WorkCaseState::Archived
        );

        fixture.probe.push(Ok(red_observation("rev-red")));
        let loop_ = fixture.build();
        let recovered = loop_.tick().await.expect("recovery tick");
        assert!(recovered
            .actions
            .iter()
            .any(|action| matches!(action, RepairLoopAction::PullRequestLinked { .. })));
        assert_eq!(fixture.publisher.requests().len(), 1);
        let case = fixture.service.get_case(&case.id).await.expect("case");
        assert_eq!(case.state, WorkCaseState::Archived);
        assert!(fixture
            .service
            .case_events(&case.id)
            .await
            .iter()
            .any(|event| event.kind == WorkCaseEventKind::PullRequestLinked));
    }

    #[tokio::test]
    async fn the_host_loop_recovers_a_closed_case_without_books() {
        let fixture = LoopFixture::new(None).await;
        let case = fixture
            .service
            .create_case(format!("{}: main@rev-red", fixture.config.case_title), None)
            .await
            .expect("case");
        let item = fixture
            .service
            .add_work_item(&case.id, "fix".to_string(), None, None)
            .await
            .expect("item");
        fixture
            .service
            .transition_case(&case.id, WorkCaseState::Active)
            .await
            .expect("activate");
        fixture
            .service
            .verify_work_item(&case.id, &item.id)
            .await
            .expect("verify");
        fixture
            .service
            .transition_case(&case.id, WorkCaseState::Review)
            .await
            .expect("review");
        fixture
            .service
            .transition_case(&case.id, WorkCaseState::Closed)
            .await
            .expect("closed");

        fixture.probe.push(Ok(green_observation()));
        let loop_ = fixture.build();
        let recovered = loop_.tick().await.expect("recovery tick");
        assert!(recovered
            .actions
            .iter()
            .any(|action| matches!(action, RepairLoopAction::PullRequestLinked { .. })));
        assert!(recovered.actions.contains(&RepairLoopAction::CaseClosed {
            case_id: case.id.clone(),
        }));
        let case = fixture.service.get_case(&case.id).await.expect("case");
        assert_eq!(case.state, WorkCaseState::Archived);
        assert!(fixture
            .service
            .case_events(&case.id)
            .await
            .iter()
            .any(|event| event.kind == WorkCaseEventKind::PullRequestLinked));
    }

    #[tokio::test]
    async fn the_host_loop_restores_a_case_missing_its_work_item() {
        let fixture = LoopFixture::new(Some("cargo test -p demo")).await;
        let case = fixture
            .service
            .create_case(format!("{}: main@rev-red", fixture.config.case_title), None)
            .await
            .expect("case");
        fixture.probe.push(Ok(red_observation("rev-red")));
        let loop_ = fixture.build();

        let activated = loop_.tick().await.expect("recovery tick");
        assert!(activated
            .actions
            .contains(&RepairLoopAction::CaseActivated {
                case_id: case.id.clone(),
            }));
        let case = fixture.service.get_case(&case.id).await.expect("case");
        assert_eq!(case.state, WorkCaseState::Active);
        assert_eq!(case.work_items.len(), 1);
        assert_eq!(case.work_items[0].state, WorkItemState::Pending);

        let requested = loop_.tick().await.expect("request tick");
        assert!(requested
            .actions
            .contains(&RepairLoopAction::RepairRequested {
                case_id: case.id.clone(),
                attempt: 1,
            }));
    }

    #[test]
    fn the_host_loop_repair_facts_replay_requests_runs_and_failures() {
        let events = vec![
            WorkCaseEvent {
                id: "evt_1".to_string(),
                case_id: "case_1".to_string(),
                kind: WorkCaseEventKind::Note,
                at_ms: 10,
                run_id: None,
                detail: Some(format!(
                    "{REPAIR_REQUESTED_DETAIL_PREFIX}1 (main CI is red)"
                )),
                identity: None,
            },
            WorkCaseEvent {
                id: "evt_2".to_string(),
                case_id: "case_1".to_string(),
                kind: WorkCaseEventKind::RunLinked,
                at_ms: 20,
                run_id: Some("session_1".to_string()),
                detail: None,
                identity: None,
            },
            WorkCaseEvent {
                id: "evt_3".to_string(),
                case_id: "case_1".to_string(),
                kind: WorkCaseEventKind::ItemFailed,
                at_ms: 30,
                run_id: None,
                detail: None,
                identity: None,
            },
            WorkCaseEvent {
                id: "evt_4".to_string(),
                case_id: "case_1".to_string(),
                kind: WorkCaseEventKind::Note,
                at_ms: 40,
                run_id: None,
                detail: Some(format!("{REPAIR_REQUEST_FAILED_DETAIL_PREFIX}boom")),
                identity: None,
            },
            WorkCaseEvent {
                id: "evt_5".to_string(),
                case_id: "case_other".to_string(),
                kind: WorkCaseEventKind::RunLinked,
                at_ms: 50,
                run_id: Some("session_2".to_string()),
                detail: None,
                identity: None,
            },
        ];

        let facts_before = repair_facts(&events, "case_1");
        assert_eq!(facts_before.attempts, 1);
        assert_eq!(facts_before.last_requested_at_ms, Some(10));
        assert!(facts_before.last_request_failed);
        assert_eq!(facts_before.last_run_linked_seq, Some(1));
        assert_eq!(facts_before.last_item_failed_seq, Some(2));
        assert!(!run_landed_after_failure(&facts_before, true));
        assert!(!run_landed_after_failure(&facts_before, false));

        let mut events_after_retry = events;
        events_after_retry.push(WorkCaseEvent {
            id: "evt_6".to_string(),
            case_id: "case_1".to_string(),
            kind: WorkCaseEventKind::RunLinked,
            at_ms: 60,
            run_id: Some("session_3".to_string()),
            detail: None,
            identity: None,
        });
        let facts_after = repair_facts(&events_after_retry, "case_1");
        assert_eq!(facts_after.last_run_linked_seq, Some(5));
        assert!(run_landed_after_failure(&facts_after, true));
    }

    /// Builds a quiet window around the current local minute so the gate is
    /// timezone-independent: `[minute, minute+1)` always holds right now.
    fn quiet_window_holding_now() -> TheHostQuietWindow {
        let minute = local_minute_of_day(now_ms()).expect("local clock converts");
        TheHostQuietWindow {
            enabled: true,
            start_minute: minute,
            end_minute: (minute + 1).clamp(1, 1440),
        }
    }

    #[test]
    fn the_host_quiet_gate_downgrades_only_repair_requests() {
        // A red main branch with an unstarted repair inside the window is
        // held; with the window disabled it dispatches normally.
        let case = WorkCase {
            id: "case_quiet1".to_string(),
            title: "main: quiet case@rev-red".to_string(),
            state: WorkCaseState::Active,
            outcome: None,
            next_action: None,
            work_items: vec![WorkItem {
                id: "w1".to_string(),
                title: "locate and repair".to_string(),
                state: WorkItemState::Pending,
                acceptance: None,
                verified_at_ms: None,
            }],
            run_ids: Vec::new(),
            standing_order_id: None,
            budget: None,
            created_at_ms: 0,
            updated_at_ms: 0,
            revision: 0,
        };
        let facts = RepairFacts::default();
        let observation = red_observation("rev-red");
        let signal = classify_main_ci(
            &observation.branch,
            observation.revision.clone(),
            observation.checks,
            observation.failing_checks,
            now_ms(),
        );
        let config = RepairLoopConfig::new("main", std::env::temp_dir());
        let now = now_ms();

        let holding = quiet_window_holding_now();
        assert!(matches!(
            decide(
                &case,
                &facts,
                &signal,
                false,
                false,
                &config,
                Some(&holding),
                now
            ),
            LoopDecision::QuietHold { .. }
        ));
        let disabled = TheHostQuietWindow {
            enabled: false,
            ..holding
        };
        assert!(matches!(
            decide(
                &case,
                &facts,
                &signal,
                false,
                false,
                &config,
                Some(&disabled),
                now
            ),
            LoopDecision::RequestRepair { .. }
        ));
        // An invalid shape fails open: no dispatch hold.
        let invalid = TheHostQuietWindow {
            enabled: true,
            start_minute: 720,
            end_minute: 720,
        };
        assert!(matches!(
            decide(
                &case,
                &facts,
                &signal,
                false,
                false,
                &config,
                Some(&invalid),
                now
            ),
            LoopDecision::RequestRepair { .. }
        ));
        // Verification is local work and never holds: a finished run with a
        // command acceptance verifies inside the window.
        let mut verified_case = case.clone();
        verified_case.run_ids.push("session_1".to_string());
        let mut item = first_unresolved_work_item(&verified_case)
            .expect("item")
            .clone();
        item.acceptance = Some("cargo test".to_string());
        verified_case.work_items = vec![item];
        assert!(matches!(
            decide(
                &verified_case,
                &facts,
                &signal,
                false,
                false,
                &config,
                Some(&holding),
                now
            ),
            LoopDecision::Verify { .. }
        ));
    }

    /// An Active case with an exhausted enforced budget.
    fn enforced_exceeded_case(enforce: bool) -> WorkCase {
        WorkCase {
            id: "case_budget1".to_string(),
            title: "Keep main CI green: main@rev-red".to_string(),
            state: WorkCaseState::Active,
            outcome: None,
            next_action: None,
            work_items: vec![WorkItem {
                id: "w1".to_string(),
                title: "fix main CI failure".to_string(),
                state: WorkItemState::Pending,
                acceptance: None,
                verified_at_ms: None,
            }],
            run_ids: vec!["session_1".to_string(), "session_2".to_string()],
            standing_order_id: None,
            budget: Some(openbitfun_product_domains::the_host::CaseBudget {
                max_turns: 2,
                warn_at_pct: 80,
                enforce,
            }),
            created_at_ms: 0,
            updated_at_ms: 0,
            revision: 0,
        }
    }

    #[test]
    fn the_host_enforced_budget_blocks_only_when_enforce_is_set() {
        let facts = RepairFacts::default();
        let observation = red_observation("rev-red");
        let signal = classify_main_ci(
            &observation.branch,
            observation.revision.clone(),
            observation.checks,
            observation.failing_checks,
            now_ms(),
        );
        let config = RepairLoopConfig::new("main", std::env::temp_dir());
        let window = TheHostQuietWindow {
            enabled: false,
            start_minute: 0,
            end_minute: 1440,
        };

        // Warn-only (the default): exceeding stays advisory — whatever the
        // ledger facts call for, it is never a block.
        assert!(!matches!(
            decide(
                &enforced_exceeded_case(false),
                &RepairFacts::default(),
                &signal,
                false,
                false,
                &config,
                Some(&window),
                now_ms()
            ),
            LoopDecision::Block { .. }
        ));
        // Enforcement on: the case hard-stops before any dispatch.
        assert!(matches!(
            decide(
                &enforced_exceeded_case(true),
                &facts,
                &signal,
                false,
                false,
                &config,
                Some(&window),
                now_ms()
            ),
            LoopDecision::Block { reason } if reason.contains("budget exceeded")
        ));
    }

    #[tokio::test]
    async fn the_host_enforced_budget_blocks_the_loop_case() {
        let fixture = LoopFixture::new(None).await;
        fixture.probe.push(Ok(red_observation("rev-red")));
        // A case the owner opened inside the loop's title scope, with an
        // exhausted enforced budget (two runs attributed, allowance two).
        let case = fixture
            .service
            .open_case(
                "Keep main CI green: main@rev-red".to_string(),
                None,
                None,
                Vec::new(),
                WorkCaseActor::Owner,
                Some(openbitfun_product_domains::the_host::CaseBudget {
                    max_turns: 2,
                    warn_at_pct: 80,
                    enforce: true,
                }),
            )
            .await
            .expect("open budgeted case");
        fixture
            .service
            .link_run(&case.id, "session_1")
            .await
            .expect("link 1");
        fixture
            .service
            .link_run(&case.id, "session_2")
            .await
            .expect("link 2");
        let loop_ = fixture.build();

        // First tick activates the proposal; second tick sees Active plus an
        // enforced, exceeded budget and hard-stops with the owner report.
        loop_.tick().await.expect("first tick");
        let second = loop_.tick().await.expect("second tick");
        assert!(second.actions.contains(&RepairLoopAction::CaseBlocked {
            case_id: case.id.clone(),
            reason: "budget exceeded: 2/2 turns with enforcement on".to_string(),
        }));
        let blocked = fixture.service.get_case(&case.id).await.expect("case");
        assert_eq!(blocked.state, WorkCaseState::Blocked);
        let events = fixture.service.case_events(&case.id).await;
        assert!(events.iter().any(|event| {
            event
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("blocked: budget exceeded"))
        }));
        // Warn-only budgets never reach the block path: the same shape
        // without `enforce` dispatches a repair request instead.
        fixture
            .service
            .set_case_budget(
                &case.id,
                Some(openbitfun_product_domains::the_host::CaseBudget {
                    max_turns: 99,
                    warn_at_pct: 80,
                    enforce: false,
                }),
            )
            .await
            .expect("relax budget");
        // The relaxation releases the case (Blocked -> Active); the released
        // case keeps moving without a new block. Its item already carries
        // runs, so the loop verifies instead of dispatching again.
        assert_eq!(
            fixture
                .service
                .get_case(&case.id)
                .await
                .expect("case")
                .state,
            WorkCaseState::Active,
            "raising the allowance releases the budget-blocked case"
        );
        let third = loop_.tick().await.expect("third tick");
        assert!(
            !third
                .actions
                .iter()
                .any(|action| matches!(action, RepairLoopAction::CaseBlocked { .. })),
            "the released case is never re-blocked: {:?}",
            third.actions
        );
        assert_eq!(
            fixture
                .service
                .get_case(&case.id)
                .await
                .expect("case")
                .state,
            WorkCaseState::Active
        );
    }

    #[tokio::test]
    async fn the_host_quiet_window_holds_dispatch_until_disabled() {
        let fixture = LoopFixture::new(Some("cargo test -p demo")).await;
        fixture.probe.push(Ok(red_observation("rev-red")));
        fixture
            .service
            .set_quiet_window(Some(quiet_window_holding_now()))
            .await
            .expect("enable the quiet window");
        let loop_ = fixture.build();

        // Bookkeeping proceeds inside the window: the case opens and gains
        // its verifiable work item.
        let first = loop_.tick().await.expect("first tick");
        assert!(matches!(
            first.actions[0],
            RepairLoopAction::CaseOpened { .. }
        ));
        let case = fixture.only_case().await;

        // The dispatch itself is held, and the hold is traced through the
        // audited next-action channel.
        let second = loop_.tick().await.expect("second tick");
        assert!(
            second
                .actions
                .iter()
                .any(|action| matches!(action, RepairLoopAction::QuietHold { .. })),
            "the quiet window holds the repair request: {:?}",
            second.actions
        );
        assert!(fixture.starter.requests().is_empty());
        let held = fixture.service.get_case(&case.id).await.expect("case");
        assert!(
            held.next_action
                .as_deref()
                .is_some_and(|action| action.starts_with("quiet window: repair deferred")),
            "the hold names itself on the case: {:?}",
            held.next_action
        );
        let events = fixture.service.case_events(&case.id).await;
        assert!(events.iter().any(|event| {
            event.kind == WorkCaseEventKind::Note
                && event
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail.contains("next action set: quiet window"))
        }));

        // Disabling the window releases the dispatch on the next tick.
        fixture
            .service
            .set_quiet_window(Some(TheHostQuietWindow {
                enabled: false,
                ..quiet_window_holding_now()
            }))
            .await
            .expect("disable the quiet window");
        let third = loop_.tick().await.expect("third tick");
        assert!(third
            .actions
            .iter()
            .any(|action| matches!(action, RepairLoopAction::RepairRequested { .. })));
        assert_eq!(fixture.starter.requests().len(), 1);
    }
}
