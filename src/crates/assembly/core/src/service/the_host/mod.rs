//! TheHost subject service: host-local work-case ledger (V1 mainline).
//!
//! The the_host subject lives inside the host process: one subject per host
//! machine. This module owns only the durable ledger — work cases, their
//! verifiable items, run attribution, and standing-order links. It does not
//! schedule turns, execute tools, or inject prompts; those stay with their
//! existing owners (cron, tool pipeline, prompt scaffold).

#[cfg(all(feature = "scheduled-jobs", feature = "agent-runtime"))]
mod attribution;
mod audit;
mod blacklist;
mod capability;
mod ci;
mod knowledge;
#[cfg(all(
    feature = "review-platform",
    feature = "scheduled-jobs",
    feature = "agent-runtime"
))]
mod pr;
#[cfg(all(feature = "scheduled-jobs", feature = "agent-runtime"))]
mod repair_loop;
mod service;
#[cfg(all(feature = "scheduled-jobs", feature = "agent-runtime"))]
mod standing;
mod store;
#[cfg(all(test, feature = "scheduled-jobs", feature = "agent-runtime"))]
mod test_support;
mod verifier;

#[cfg(all(feature = "scheduled-jobs", feature = "agent-runtime"))]
pub use attribution::{
    parse_cron_turn_id, CronTurnAttribution, CronTurnAttributionReport, CronTurnTrigger,
    GreenClosure, TheHostAttributionSubscriber, CRON_TURN_ID_PREFIX,
};
pub use audit::{audit_blacklist_hit, audit_permission_cancelled, audit_permission_denied};
pub use blacklist::enforced_deny_rules;
pub use capability::builtin_skill_slots;
#[cfg(feature = "review-platform")]
pub use ci::{observation_from_branch_ci, ReviewPlatformMainCiProbe};
pub use ci::{
    LoggingMainCiAlertSink, MainCiAlert, MainCiAlertSink, MainCiObservation, MainCiPollOutcome,
    MainCiPoller, MainCiPollerConfig, MainCiProbe, MainCiProbeError, DEFAULT_MAIN_CI_MAX_ATTEMPTS,
};
pub use knowledge::{KnowledgeDistillOutcome, NewKnowledgeClaim};
#[cfg(all(
    feature = "review-platform",
    feature = "scheduled-jobs",
    feature = "agent-runtime"
))]
pub use pr::{
    RepairPrDraft, RepairPrExisting, RepairPrPlatform, RepairPrPlatformSnapshot,
    ReviewPlatformRepairPrPublisher, DEFAULT_REPAIR_PR_MAX_PAGES, DEFAULT_REPAIR_PR_PAGE_SIZE,
};
#[cfg(all(feature = "scheduled-jobs", feature = "agent-runtime"))]
pub use repair_loop::{
    repair_head_branch, RepairItemVerifier, RepairLoop, RepairLoopAction, RepairLoopConfig,
    RepairLoopTick, RepairPrPublisher, RepairPrRef, RepairPrRequest, RepairRunRequest,
    RepairRunStarter, StandingOrderRepairStarter, TheHostLedgerAlertSink,
    DEFAULT_REPAIR_MAX_ATTEMPTS, DEFAULT_REPAIR_REQUEST_GRACE, REPAIR_HEAD_BRANCH_PREFIX,
    REPAIR_REQUESTED_DETAIL_PREFIX, REPAIR_REQUEST_FAILED_DETAIL_PREFIX,
};
pub use service::{
    get_global_the_host_service, set_global_the_host_service, NewWorkItem, TheHostService,
};
#[cfg(all(feature = "scheduled-jobs", feature = "agent-runtime"))]
pub use standing::{StandingOrderScheduler, StandingOrderSyncState};
pub use verifier::{
    TheHostVerificationOutcome, TheHostVerifier, TheHostVerifierConfig,
    DEFAULT_VERIFIER_OUTPUT_TAIL_BYTES, DEFAULT_VERIFIER_TIMEOUT_MS,
};
