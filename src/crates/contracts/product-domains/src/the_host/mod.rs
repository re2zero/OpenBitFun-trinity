//! TheHost subject work-case ledger contracts.
//!
//! Pure product-domain state and policies for the host-local the_host subject
//! (V1 mainline: one subject per host, running inside the desktop host
//! process). This module owns only types, the work-case state machine, and the
//! tolerant ledger storage-shape parser. Persistence IO, scheduling, prompt
//! injection, and tool execution belong to the owning host service.

use serde::{Deserialize, Serialize};

mod blacklist;
mod capability;
mod ci;
mod closure;
mod knowledge;
mod settings;
mod workboard;
pub use blacklist::{
    blacklist_deny_rules, default_blacklist_entries, enforced_blacklist_rules,
    matching_blacklist_entry, BLACKLIST_MUTATE_SHELL_ACTION, BLACKLIST_SHELL_ACTION,
};
pub use capability::{SkillEnvelope, SkillEval, SkillKind, SkillSlot, SkillTrust};
pub use ci::{
    classify_main_ci, MainCiCheck, MainCiCheckSummary, MainCiSignal, MainCiState,
    MAIN_CI_DEFAULT_BRANCH, MAIN_CI_MAX_FAILING_CHECKS,
};
pub use closure::{case_is_green, first_unresolved_work_item, green_closure_targets};
pub use knowledge::{
    parse_knowledge_file_content, KnowledgeClaim, KnowledgeReviewState, KnowledgeSource,
    KnowledgeSourceKind, TheHostKnowledgeFile, KNOWLEDGE_CONFIDENCE_MAX,
    THE_HOST_KNOWLEDGE_VERSION,
};
pub use settings::{
    parse_settings_file_content, TheHostQuietWindow, TheHostSettingsFile, THE_HOST_SETTINGS_VERSION,
};
pub use workboard::{
    workboard_snapshot, WorkboardCounts, WorkboardSnapshot, WORKBOARD_RECENT_EVENT_LIMIT,
};

/// Storage format version of the the_host work-case ledger file.
pub const THE_HOST_CASES_VERSION: u32 = 1;

/// Lifecycle state of a work case (工作案).
///
/// V1 machine: `Proposed -> Active -> Review -> Closed -> Archived`, with
/// `Blocked` as an `Active` pause and `Cancelled` as an early exit. Terminal
/// states never transition again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkCaseState {
    Proposed,
    Active,
    Blocked,
    Review,
    Closed,
    Cancelled,
    Archived,
}

impl WorkCaseState {
    /// Whether the direct transition `self -> next` is allowed.
    pub fn can_transition_to(self, next: WorkCaseState) -> bool {
        matches!(
            (self, next),
            (WorkCaseState::Proposed, WorkCaseState::Active)
                | (WorkCaseState::Proposed, WorkCaseState::Cancelled)
                | (WorkCaseState::Active, WorkCaseState::Review)
                | (WorkCaseState::Active, WorkCaseState::Blocked)
                | (WorkCaseState::Active, WorkCaseState::Cancelled)
                | (WorkCaseState::Blocked, WorkCaseState::Active)
                | (WorkCaseState::Blocked, WorkCaseState::Cancelled)
                | (WorkCaseState::Review, WorkCaseState::Active)
                | (WorkCaseState::Review, WorkCaseState::Closed)
                | (WorkCaseState::Closed, WorkCaseState::Archived)
        )
    }

    /// True once the case can no longer change state.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            WorkCaseState::Closed | WorkCaseState::Cancelled | WorkCaseState::Archived
        )
    }

    /// Stable wire name used by logs and read models.
    pub fn as_str(self) -> &'static str {
        match self {
            WorkCaseState::Proposed => "proposed",
            WorkCaseState::Active => "active",
            WorkCaseState::Blocked => "blocked",
            WorkCaseState::Review => "review",
            WorkCaseState::Closed => "closed",
            WorkCaseState::Cancelled => "cancelled",
            WorkCaseState::Archived => "archived",
        }
    }
}

/// Progress state of one work item inside a work case.
///
/// The host verifier boundary is explicit: `NeedsVerification` is the only
/// state a model self-report may promote a finished item to. `Verified` is
/// reserved for the host verifier (for example, an acceptance command that
/// exited successfully).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkItemState {
    Pending,
    InProgress,
    NeedsVerification,
    Verified,
    Failed,
}

impl WorkItemState {
    /// Whether a model self-report may move an item into `state`.
    pub fn is_model_reportable(self) -> bool {
        matches!(
            self,
            WorkItemState::Pending
                | WorkItemState::InProgress
                | WorkItemState::NeedsVerification
                | WorkItemState::Failed
        )
    }

    /// Stable wire name used by logs and read models.
    pub fn as_str(self) -> &'static str {
        match self {
            WorkItemState::Pending => "pending",
            WorkItemState::InProgress => "in_progress",
            WorkItemState::NeedsVerification => "needs_verification",
            WorkItemState::Verified => "verified",
            WorkItemState::Failed => "failed",
        }
    }
}

/// One verifiable step inside a work case.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkItem {
    pub id: String,
    pub title: String,
    pub state: WorkItemState,
    /// Acceptance description. V1 verifier: a runnable command whose success
    /// promotes the item from `NeedsVerification` to `Verified`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_at_ms: Option<i64>,
}

/// Default warning threshold (percent of `max_turns`) of a case budget.
///
/// Used when a [`CaseBudget`] object omits `warnAtPct`, and by the settings
/// projection as the initial configurable threshold.
pub const CASE_BUDGET_DEFAULT_WARN_AT_PCT: u8 = 80;

fn default_warn_at_pct() -> u8 {
    CASE_BUDGET_DEFAULT_WARN_AT_PCT
}

/// Run budget of one work case.
///
/// Default semantics stay warn-only by owner decision (2026-12-03): reaching
/// the warning threshold or the limit records advisory events and never moves
/// the case. With `enforce` set (R4, owner decision 2026-12-03: opt-in per
/// case), `Exceeded` additionally hard-stops the case: the repair loop blocks
/// it, refuses new dispatch, and the attribution bridge stops reviving it —
/// raising the allowance releases the case again. Usage is derived from the
/// runs attributed to the case, not stored here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaseBudget {
    /// Turn (= run) allowance. A zero allowance is degenerate; writers should
    /// reject it instead of persisting it.
    pub max_turns: u32,
    /// Warning threshold as a percentage of `max_turns`. Defaults to
    /// [`CASE_BUDGET_DEFAULT_WARN_AT_PCT`] when absent.
    #[serde(default = "default_warn_at_pct")]
    pub warn_at_pct: u8,
    /// Whether exceeding the allowance hard-stops the case. Absent reads as
    /// `false`, so every pre-R4 payload keeps the warn-only semantics.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub enforce: bool,
}

/// Advisory status of a case budget at a given turn count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseBudgetStatus {
    /// Usage is below the warning threshold.
    Within,
    /// Usage reached the warning threshold but the budget is not used up.
    Warning,
    /// Usage reached the whole allowance. Advisory unless `enforce` is set,
    /// in which case the loop hard-stops the case.
    Exceeded,
}

impl CaseBudget {
    /// Percent of the allowance consumed by `turns_used`, rounded down. A
    /// zero allowance reports 100 so a degenerate budget reads as used up.
    pub fn used_pct(&self, turns_used: u32) -> u32 {
        if self.max_turns == 0 {
            return 100;
        }
        let pct = (u64::from(turns_used) * 100) / u64::from(self.max_turns);
        pct.min(u64::from(u32::MAX)) as u32
    }

    /// Budget status at `turns_used`.
    ///
    /// `Exceeded` means the allowance is used up (`turns_used >= max_turns`);
    /// it blocks only when `enforce` is set, otherwise it stays advisory. A
    /// zero allowance is degenerate and reports `Exceeded` from the start.
    pub fn status(&self, turns_used: u32) -> CaseBudgetStatus {
        if self.max_turns == 0 || turns_used >= self.max_turns {
            CaseBudgetStatus::Exceeded
        } else if turns_used > 0 && self.used_pct(turns_used) >= u32::from(self.warn_at_pct) {
            CaseBudgetStatus::Warning
        } else {
            CaseBudgetStatus::Within
        }
    }
}

/// A durable unit of responsibility owned by the the_host subject.
///
/// A case outlives sessions: runs (= sessions) come and go, while the case
/// keeps its outcome, next action, and verifiable work items on the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkCase {
    pub id: String,
    pub title: String,
    pub state: WorkCaseState,
    /// Expected, user-visible outcome of the case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    /// Single next action. Absent means the case is waiting on its owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_action: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub work_items: Vec<WorkItem>,
    /// Runs (= sessions) attributed to this case, most recent last.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub run_ids: Vec<String>,
    /// Standing-order cron job id that keeps producing runs for this case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standing_order_id: Option<String>,
    /// Advisory run budget. This field postdates the first ledger format:
    /// old cases read back as `None`, and `None` is not serialized, so old
    /// readers that do not know the key keep parsing untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<CaseBudget>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    /// Monotonic per-case revision for optimistic read models.
    #[serde(default)]
    pub revision: u64,
}

impl WorkCase {
    /// Whether every work item has been host-verified.
    pub fn all_items_verified(&self) -> bool {
        !self.work_items.is_empty()
            && self
                .work_items
                .iter()
                .all(|item| item.state == WorkItemState::Verified)
    }
}

fn default_cases_version() -> u32 {
    THE_HOST_CASES_VERSION
}

/// Ledger file shape: `~/.config/openbitfun/data/the_host/cases.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TheHostCasesFile {
    #[serde(default = "default_cases_version")]
    pub version: u32,
    #[serde(default)]
    pub cases: Vec<WorkCase>,
}

impl Default for TheHostCasesFile {
    fn default() -> Self {
        Self {
            version: THE_HOST_CASES_VERSION,
            cases: Vec::new(),
        }
    }
}

/// Tolerant ledger parser.
///
/// - Absent optional fields fall back to defaults, so older writers stay
///   readable.
/// - Unknown fields are ignored, so newer writers never break this reader.
/// - A missing numeric `version` is treated as the current version; a file
///   written by a newer format is rejected with the file left unchanged
///   (explicit migration required), matching the cron ledger contract.
pub fn parse_cases_file_content(content: &str) -> Result<TheHostCasesFile, String> {
    let value: serde_json::Value = serde_json::from_str(content)
        .map_err(|error| format!("invalid the-host cases JSON: {error}"))?;

    let version = match value.get("version") {
        None => u64::from(THE_HOST_CASES_VERSION),
        Some(value) => value
            .as_u64()
            .ok_or_else(|| "missing numeric version field".to_string())?,
    };
    if version > u64::from(THE_HOST_CASES_VERSION) {
        return Err(format!(
            "unsupported the-host cases version {version}; expected {THE_HOST_CASES_VERSION}. The file was left unchanged; explicit data migration is required"
        ));
    }

    serde_json::from_value(value).map_err(|error| {
        format!("failed to deserialize the-host cases version {THE_HOST_CASES_VERSION}: {error}")
    })
}

/// Storage format version of the the_host event log file.
pub const THE_HOST_EVENTS_VERSION: u32 = 1;

/// A standing order (常设指令): the host-managed registration that keeps one
/// cron job producing runs for one work case.
///
/// The cron job stays the scheduling source of truth (the cron service owns
/// schedule and enable/disable state); this record only carries the managed
/// linkage, the injected prompt, and a displayable schedule reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandingOrder {
    pub id: String,
    /// Managed cron job id that owns scheduling and enable/disable state.
    pub cron_job_id: String,
    /// Work case that runs triggered by this order are attributed to.
    pub case_id: String,
    /// Prompt injected into every run produced by this order.
    pub prompt: String,
    /// Displayable schedule reference (cron expression or interval) used for
    /// sync reconciliation and read models.
    pub schedule_ref: String,
}

/// Category of a blacklist entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlacklistKind {
    /// Filesystem path pattern (workspace or absolute path glob).
    Path,
    /// Shell command pattern (command-line glob).
    Command,
    /// External action pattern (for example an external provider call).
    ExternalAction,
}

impl BlacklistKind {
    /// Stable wire name used by logs, deny rules, and read models.
    pub fn as_str(self) -> &'static str {
        match self {
            BlacklistKind::Path => "path",
            BlacklistKind::Command => "command",
            BlacklistKind::ExternalAction => "external_action",
        }
    }
}

/// Access an entry guards.
///
/// Credential and publication entries protect the value itself, so reading it
/// is already the risk. System-path entries protect the files from damage; a
/// read-only inspection (`ls /usr/lib`, `cat /etc/os-release`) stays normal
/// work, while any command that may modify the path is still hard-blocked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BlacklistAccess {
    /// Block any command that mentions the target, read or write.
    #[default]
    Any,
    /// Block only commands that may modify the target.
    Mutate,
}

impl BlacklistAccess {
    /// Stable wire name used by logs, deny rules, and read models.
    pub fn as_str(self) -> &'static str {
        match self {
            BlacklistAccess::Any => "any",
            BlacklistAccess::Mutate => "mutate",
        }
    }
}

/// One hard-denied danger-zone entry (危险操作黑名单).
///
/// Blacklisted operations are hard-blocked; everything outside the blacklist
/// stays autonomous and is only audited after the fact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlacklistEntry {
    pub kind: BlacklistKind,
    /// Glob pattern matched against the path or command line.
    pub pattern: String,
    /// Human-readable reason shown in audits and read models.
    pub reason: String,
    /// Access this entry guards. Absent in older records means `Any`, which
    /// keeps their original read-and-write blocking behavior.
    #[serde(default)]
    pub access: BlacklistAccess,
}

/// Kind of an append-only work-case event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkCaseEventKind {
    /// The case was opened.
    Created,
    /// The case moved along the declared state machine.
    StateChanged,
    /// A run (= session) was attributed to the case.
    RunLinked,
    /// The host verifier promoted a work item to `Verified`.
    ItemVerified,
    /// A work item landed in `Failed`.
    ItemFailed,
    /// A blacklisted operation was attempted and blocked.
    BlacklistHit,
    /// A draft pull request was linked back to the case.
    PullRequestLinked,
    /// Free-form host note (sync warnings, operator remarks).
    Note,
}

impl WorkCaseEventKind {
    /// Stable wire name used by logs and read models.
    pub fn as_str(self) -> &'static str {
        match self {
            WorkCaseEventKind::Created => "created",
            WorkCaseEventKind::StateChanged => "state_changed",
            WorkCaseEventKind::RunLinked => "run_linked",
            WorkCaseEventKind::ItemVerified => "item_verified",
            WorkCaseEventKind::ItemFailed => "item_failed",
            WorkCaseEventKind::BlacklistHit => "blacklist_hit",
            WorkCaseEventKind::PullRequestLinked => "pull_request_linked",
            WorkCaseEventKind::Note => "note",
        }
    }
}

/// Wire marker for a run that has no focus hash yet.
///
/// The runtime never fabricates a hash: a run without one lands this explicit
/// value so surfaces can render an honest "not injected" identity.
pub const SUBJECT_FOCUS_HASH_UNHASHED: &str = "unhashed";

/// Version of the subject contract runtime events are stamped with.
///
/// R1 has one subject contract: the event identity shape and the actor-detail
/// conventions are versioned together. Changing what `identity` means bumps
/// this value; old events keep the version they recorded when written.
pub const SUBJECT_CONTRACT_VERSION: u32 = 1;

/// Subject identity attached to ledger events produced by a run.
///
/// The subject is the host-local agent persona. `version` is the subject
/// contract version the run executed under, and `focus_hash` identifies the
/// focus pack the run was scoped to. Old events predate this field and stay
/// readable through the optional `identity` on [`WorkCaseEvent`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubjectIdentity {
    pub version: u32,
    /// Focus-pack hash, or [`SUBJECT_FOCUS_HASH_UNHASHED`] when the run has no
    /// hash. Never invented.
    pub focus_hash: String,
}

impl SubjectIdentity {
    /// Explicit placeholder identity for a run without a focus hash.
    pub fn unhashed(version: u32) -> Self {
        Self {
            version,
            focus_hash: SUBJECT_FOCUS_HASH_UNHASHED.to_string(),
        }
    }

    /// Identity stamped by runtime chains that have not been handed a focus
    /// pack yet: the current subject contract version with the explicit
    /// unhashed marker. Never a fabricated hash.
    pub fn current_unhashed() -> Self {
        Self::unhashed(SUBJECT_CONTRACT_VERSION)
    }

    /// Whether this identity carries a real focus hash (not the explicit
    /// unhashed marker).
    pub fn has_focus_hash(&self) -> bool {
        self.focus_hash != SUBJECT_FOCUS_HASH_UNHASHED
    }
}

/// Who drove a work-case mutation.
///
/// `Host` is the subject acting on its own (self-opened cases), and `Owner`
/// is the human. Actor provenance is encoded as a detail suffix, so the wire
/// eight event kinds stay unchanged and old readers keep parsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkCaseActor {
    Host,
    Owner,
}

impl WorkCaseActor {
    /// Stable wire name used inside event details and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            WorkCaseActor::Host => "host",
            WorkCaseActor::Owner => "owner",
        }
    }
}

/// Wire detail of the `created` event that opened a case:
/// `"opened by host"` / `"opened by owner"`.
pub fn case_opened_detail(actor: WorkCaseActor) -> String {
    format!("opened by {}", actor.as_str())
}

/// Wire detail of an actor-attributed `state_changed` event:
/// `"{from} -> {to} (by host)"` / `"{from} -> {to} (by owner)"`.
///
/// Generic transitions that carry no actor keep the plain `"{from} -> {to}"`
/// shape; only case opening, proposal approval, and cancellation use this
/// suffix convention.
pub fn state_change_detail(from: WorkCaseState, to: WorkCaseState, actor: WorkCaseActor) -> String {
    format!(
        "{} -> {} (by {})",
        from.as_str(),
        to.as_str(),
        actor.as_str()
    )
}

/// One append-only ledger event of a work case.
///
/// Events are facts that happened; they are never rewritten or deleted, so
/// read models can always replay them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkCaseEvent {
    pub id: String,
    pub case_id: String,
    pub kind: WorkCaseEventKind,
    pub at_ms: i64,
    /// Run (= session) attribution when a run produced the event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// Human-readable payload (command, output summary, PR url, reason).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Subject identity of the run that produced the event. Old events (and
    /// events not produced by a run) predate this field: absent reads as
    /// `None` and `None` is not serialized, so old readers stay compatible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<SubjectIdentity>,
}

fn default_events_version() -> u32 {
    THE_HOST_EVENTS_VERSION
}

/// Event log file shape: `~/.config/openbitfun/data/the_host/events.json`.
///
/// Append-only companion of [`TheHostCasesFile`]: events are only ever added,
/// never rewritten or removed, so the host can replay a case's history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TheHostEventsFile {
    #[serde(default = "default_events_version")]
    pub version: u32,
    #[serde(default)]
    pub events: Vec<WorkCaseEvent>,
}

impl Default for TheHostEventsFile {
    fn default() -> Self {
        Self {
            version: THE_HOST_EVENTS_VERSION,
            events: Vec::new(),
        }
    }
}

/// Tolerant event-log parser, same contract as [`parse_cases_file_content`].
pub fn parse_events_file_content(content: &str) -> Result<TheHostEventsFile, String> {
    let value: serde_json::Value = serde_json::from_str(content)
        .map_err(|error| format!("invalid the-host events JSON: {error}"))?;

    let version = match value.get("version") {
        None => u64::from(THE_HOST_EVENTS_VERSION),
        Some(value) => value
            .as_u64()
            .ok_or_else(|| "missing numeric version field".to_string())?,
    };
    if version > u64::from(THE_HOST_EVENTS_VERSION) {
        return Err(format!(
            "unsupported the-host events version {version}; expected {THE_HOST_EVENTS_VERSION}. The file was left unchanged; explicit data migration is required"
        ));
    }

    serde_json::from_value(value).map_err(|error| {
        format!("failed to deserialize the-host events version {THE_HOST_EVENTS_VERSION}: {error}")
    })
}

/// Storage format version of the the_host standing-order registry file.
pub const THE_HOST_STANDING_ORDERS_VERSION: u32 = 1;

fn default_standing_orders_version() -> u32 {
    THE_HOST_STANDING_ORDERS_VERSION
}

/// Standing-order registry file shape:
/// `~/.config/openbitfun/data/the_host/standing_orders.json`.
///
/// Managed linkage companion of [`TheHostCasesFile`]: one record per standing
/// order, each pointing at the ordinary cron job that owns scheduling and
/// enable state. Records are replaced only by the managed create/delete sync;
/// the cron job itself stays the scheduling source of truth.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TheHostStandingOrdersFile {
    #[serde(default = "default_standing_orders_version")]
    pub version: u32,
    #[serde(default)]
    pub standing_orders: Vec<StandingOrder>,
}

impl Default for TheHostStandingOrdersFile {
    fn default() -> Self {
        Self {
            version: THE_HOST_STANDING_ORDERS_VERSION,
            standing_orders: Vec::new(),
        }
    }
}

/// Tolerant standing-order registry parser, same contract as
/// [`parse_cases_file_content`].
pub fn parse_standing_orders_file_content(
    content: &str,
) -> Result<TheHostStandingOrdersFile, String> {
    let value: serde_json::Value = serde_json::from_str(content)
        .map_err(|error| format!("invalid the-host standing orders JSON: {error}"))?;

    let version = match value.get("version") {
        None => u64::from(THE_HOST_STANDING_ORDERS_VERSION),
        Some(value) => value
            .as_u64()
            .ok_or_else(|| "missing numeric version field".to_string())?,
    };
    if version > u64::from(THE_HOST_STANDING_ORDERS_VERSION) {
        return Err(format!(
            "unsupported the-host standing orders version {version}; expected {THE_HOST_STANDING_ORDERS_VERSION}. The file was left unchanged; explicit data migration is required"
        ));
    }

    serde_json::from_value(value).map_err(|error| {
        format!(
            "failed to deserialize the-host standing orders version {THE_HOST_STANDING_ORDERS_VERSION}: {error}"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CURRENT_CASE_JSON: &str = r#"{
        "id": "case_ab12cd34",
        "title": "fix flaky search tests",
        "state": "active",
        "outcome": "search suite green on main",
        "nextAction": "re-run suite after retry fix",
        "workItems": [
            {
                "id": "item_11223344",
                "title": "stabilize retry window",
                "state": "needs_verification",
                "acceptance": "cargo test -p openbitfun-core --lib search"
            }
        ],
        "runIds": ["session_1", "session_2"],
        "standingOrderId": "cron_9f8e7d6c",
        "createdAtMs": 100,
        "updatedAtMs": 200,
        "revision": 3
    }"#;

    #[test]
    fn parse_current_format_round_trips() {
        let file = parse_cases_file_content(&format!(
            r#"{{"version": {THE_HOST_CASES_VERSION}, "cases": [{CURRENT_CASE_JSON}]}}"#
        ))
        .expect("current format must parse");

        assert_eq!(file.version, THE_HOST_CASES_VERSION);
        assert_eq!(file.cases.len(), 1);
        let case = &file.cases[0];
        assert_eq!(case.id, "case_ab12cd34");
        assert_eq!(case.state, WorkCaseState::Active);
        assert_eq!(case.work_items[0].state, WorkItemState::NeedsVerification);
        assert_eq!(
            case.run_ids,
            vec!["session_1".to_string(), "session_2".to_string()]
        );
        assert_eq!(case.standing_order_id.as_deref(), Some("cron_9f8e7d6c"));

        let encoded = serde_json::to_string(&file).expect("serialize");
        let reparsed = parse_cases_file_content(&encoded).expect("reparse");
        assert_eq!(file, reparsed);
    }

    #[test]
    fn parse_missing_optional_fields_falls_back_to_defaults() {
        let file = parse_cases_file_content(
            r#"{"version": 1, "cases": [{"id": "case_1", "title": "t", "state": "proposed", "createdAtMs": 1, "updatedAtMs": 2}]}"#,
        )
        .expect("minimal case must parse with defaults");

        let case = &file.cases[0];
        assert_eq!(case.outcome, None);
        assert_eq!(case.next_action, None);
        assert!(case.work_items.is_empty());
        assert!(case.run_ids.is_empty());
        assert_eq!(case.standing_order_id, None);
        assert_eq!(case.budget, None);
        assert_eq!(case.revision, 0);
    }

    #[test]
    fn the_host_case_budget_round_trips_camel_case_json() {
        let budget = CaseBudget {
            max_turns: 12,
            warn_at_pct: 75,
            enforce: false,
        };
        let json = serde_json::to_value(&budget).expect("serialize");
        assert_eq!(json["maxTurns"], 12);
        assert_eq!(json["warnAtPct"], 75);
        let parsed: CaseBudget = serde_json::from_value(json).expect("round trip");
        assert_eq!(parsed, budget);

        // A budget object without warnAtPct falls back to the default
        // threshold instead of breaking old or partial writers.
        let partial: CaseBudget =
            serde_json::from_str(r#"{"maxTurns": 8}"#).expect("partial budget must parse");
        assert_eq!(partial.max_turns, 8);
        assert_eq!(partial.warn_at_pct, CASE_BUDGET_DEFAULT_WARN_AT_PCT);
        assert_eq!(CASE_BUDGET_DEFAULT_WARN_AT_PCT, 80);
    }

    #[test]
    fn the_host_legacy_case_without_budget_still_parses_and_none_is_not_serialized() {
        let file = parse_cases_file_content(&format!(
            r#"{{"version": {THE_HOST_CASES_VERSION}, "cases": [{CURRENT_CASE_JSON}]}}"#
        ))
        .expect("legacy case without budget must stay readable");
        assert_eq!(file.cases[0].budget, None);

        let json = serde_json::to_value(&file).expect("serialize");
        assert!(
            json["cases"][0].get("budget").is_none(),
            "None must not serialize a budget key, so old readers stay compatible"
        );

        // A case with a budget round trips the optional field.
        let mut case = file.cases[0].clone();
        case.budget = Some(CaseBudget {
            max_turns: 6,
            warn_at_pct: 60,
            enforce: false,
        });
        let json = serde_json::to_value(&case).expect("serialize");
        assert_eq!(json["budget"]["maxTurns"], 6);
        assert_eq!(json["budget"]["warnAtPct"], 60);
        let parsed: WorkCase = serde_json::from_value(json).expect("round trip");
        assert_eq!(parsed, case);
    }

    #[test]
    fn the_host_case_budget_enforce_defaults_false_and_round_trips() {
        // A pre-R4 payload carries no enforce key: it reads as warn-only,
        // and serializing back keeps the key off the wire.
        let legacy: CaseBudget = serde_json::from_value(serde_json::json!({
            "maxTurns": 6,
            "warnAtPct": 60
        }))
        .expect("legacy budget must parse");
        assert!(!legacy.enforce, "absent enforce reads as warn-only");
        let encoded = serde_json::to_value(&legacy).expect("serialize");
        assert!(
            encoded.get("enforce").is_none(),
            "warn-only stays off the wire so old readers never see the key"
        );

        // An explicit opt-in survives the round trip.
        let enforced = CaseBudget {
            max_turns: 3,
            warn_at_pct: 80,
            enforce: true,
        };
        let json = serde_json::to_value(&enforced).expect("serialize");
        assert_eq!(json["enforce"], true);
        let parsed: CaseBudget = serde_json::from_value(json).expect("round trip");
        assert_eq!(parsed, enforced);
    }

    #[test]
    fn the_host_case_budget_status_covers_thresholds_without_blocking() {
        let budget = CaseBudget {
            max_turns: 10,
            warn_at_pct: 80,
            enforce: false,
        };
        assert_eq!(budget.used_pct(0), 0);
        assert_eq!(budget.used_pct(8), 80);
        assert_eq!(budget.used_pct(12), 120);
        assert_eq!(budget.status(0), CaseBudgetStatus::Within);
        assert_eq!(budget.status(7), CaseBudgetStatus::Within);
        assert_eq!(budget.status(8), CaseBudgetStatus::Warning);
        assert_eq!(budget.status(9), CaseBudgetStatus::Warning);
        assert_eq!(budget.status(10), CaseBudgetStatus::Exceeded);
        assert_eq!(budget.status(11), CaseBudgetStatus::Exceeded);

        // The status is advisory: no blocked variant exists on the wire.
        assert_eq!(
            serde_json::to_value(CaseBudgetStatus::Within).expect("serialize"),
            serde_json::json!("within")
        );
        assert_eq!(
            serde_json::to_value(CaseBudgetStatus::Warning).expect("serialize"),
            serde_json::json!("warning")
        );
        assert_eq!(
            serde_json::to_value(CaseBudgetStatus::Exceeded).expect("serialize"),
            serde_json::json!("exceeded")
        );

        // A zero threshold warns from the first attributed run, not from an
        // empty case.
        let first_turn_warns = CaseBudget {
            max_turns: 5,
            warn_at_pct: 0,
            enforce: false,
        };
        assert_eq!(first_turn_warns.status(0), CaseBudgetStatus::Within);
        assert_eq!(first_turn_warns.status(1), CaseBudgetStatus::Warning);

        // A degenerate zero allowance reads as used up from the start.
        let zero_allowance = CaseBudget {
            max_turns: 0,
            warn_at_pct: 80,
            enforce: false,
        };
        assert_eq!(zero_allowance.used_pct(0), 100);
        assert_eq!(zero_allowance.status(0), CaseBudgetStatus::Exceeded);
    }

    #[test]
    fn parse_ignores_unknown_fields_and_missing_version() {
        let file = parse_cases_file_content(
            r#"{"cases": [{"id": "case_1", "title": "t", "state": "proposed", "createdAtMs": 1, "updatedAtMs": 2, "futureField": {"a": 1}}], "futureTopField": true}"#,
        )
        .expect("unknown fields must be ignored and missing version defaults to current");

        assert_eq!(file.version, THE_HOST_CASES_VERSION);
        assert_eq!(file.cases.len(), 1);
    }

    #[test]
    fn parse_rejects_newer_version_and_leaves_content_untouched() {
        let error = parse_cases_file_content(r#"{"version": 99, "cases": []}"#)
            .expect_err("newer versions must be rejected");
        assert!(error.contains("unsupported the-host cases version 99"));
        assert!(error.contains("left unchanged"));

        let error = parse_cases_file_content(r#"{"version": "1", "cases": []}"#)
            .expect_err("non-numeric version must be rejected");
        assert!(error.contains("missing numeric version field"));
    }

    #[test]
    fn case_state_machine_allows_only_declared_transitions() {
        assert!(WorkCaseState::Proposed.can_transition_to(WorkCaseState::Active));
        assert!(WorkCaseState::Proposed.can_transition_to(WorkCaseState::Cancelled));
        assert!(WorkCaseState::Active.can_transition_to(WorkCaseState::Review));
        assert!(WorkCaseState::Active.can_transition_to(WorkCaseState::Blocked));
        assert!(WorkCaseState::Blocked.can_transition_to(WorkCaseState::Active));
        assert!(WorkCaseState::Review.can_transition_to(WorkCaseState::Closed));
        assert!(WorkCaseState::Review.can_transition_to(WorkCaseState::Active));
        assert!(WorkCaseState::Closed.can_transition_to(WorkCaseState::Archived));

        assert!(!WorkCaseState::Proposed.can_transition_to(WorkCaseState::Closed));
        assert!(!WorkCaseState::Active.can_transition_to(WorkCaseState::Proposed));
        assert!(!WorkCaseState::Blocked.can_transition_to(WorkCaseState::Review));
        assert!(!WorkCaseState::Closed.can_transition_to(WorkCaseState::Active));

        for state in [
            WorkCaseState::Closed,
            WorkCaseState::Cancelled,
            WorkCaseState::Archived,
        ] {
            assert!(state.is_terminal());
            assert!(!state.can_transition_to(WorkCaseState::Active));
        }
        assert!(!WorkCaseState::Active.is_terminal());
    }

    #[test]
    fn state_wire_names_are_stable() {
        assert_eq!(WorkCaseState::Proposed.as_str(), "proposed");
        assert_eq!(WorkCaseState::Archived.as_str(), "archived");
        assert_eq!(WorkItemState::Pending.as_str(), "pending");
        assert_eq!(WorkItemState::InProgress.as_str(), "in_progress");
        assert_eq!(
            WorkItemState::NeedsVerification.as_str(),
            "needs_verification"
        );
        assert_eq!(WorkItemState::Verified.as_str(), "verified");
        assert_eq!(WorkItemState::Failed.as_str(), "failed");
    }

    #[test]
    fn model_self_reports_cannot_claim_verified() {
        assert!(WorkItemState::NeedsVerification.is_model_reportable());
        assert!(WorkItemState::InProgress.is_model_reportable());
        assert!(WorkItemState::Pending.is_model_reportable());
        assert!(WorkItemState::Failed.is_model_reportable());
        assert!(!WorkItemState::Verified.is_model_reportable());
    }

    #[test]
    fn all_items_verified_requires_nonempty_verified_items() {
        let item = |state: WorkItemState| WorkItem {
            id: "item_1".to_string(),
            title: "t".to_string(),
            state,
            acceptance: None,
            verified_at_ms: None,
        };
        let case = |items: Vec<WorkItem>| WorkCase {
            id: "case_1".to_string(),
            title: "t".to_string(),
            state: WorkCaseState::Active,
            outcome: None,
            next_action: None,
            work_items: items,
            run_ids: Vec::new(),
            standing_order_id: None,
            budget: None,
            created_at_ms: 1,
            updated_at_ms: 2,
            revision: 0,
        };

        assert!(!case(Vec::new()).all_items_verified());
        assert!(!case(vec![item(WorkItemState::NeedsVerification)]).all_items_verified());
        assert!(case(vec![item(WorkItemState::Verified)]).all_items_verified());
        assert!(case(vec![
            item(WorkItemState::Verified),
            item(WorkItemState::Verified)
        ])
        .all_items_verified());
    }

    #[test]
    fn standing_order_round_trips_camel_case_json() {
        let order = StandingOrder {
            id: "so_11223344".to_string(),
            cron_job_id: "cron_9f8e7d6c".to_string(),
            case_id: "case_ab12cd34".to_string(),
            prompt: "check main CI and fix red builds".to_string(),
            schedule_ref: "*/30 * * * *".to_string(),
        };

        let json = serde_json::to_value(&order).expect("serialize");
        assert_eq!(json["cronJobId"], "cron_9f8e7d6c");
        assert_eq!(json["caseId"], "case_ab12cd34");
        assert_eq!(json["scheduleRef"], "*/30 * * * *");

        let parsed: StandingOrder =
            serde_json::from_value(json).expect("camelCase JSON must round trip");
        assert_eq!(parsed, order);
    }

    #[test]
    fn blacklist_wire_names_are_stable_and_entries_round_trip() {
        assert_eq!(BlacklistKind::Path.as_str(), "path");
        assert_eq!(BlacklistKind::Command.as_str(), "command");
        assert_eq!(BlacklistKind::ExternalAction.as_str(), "external_action");

        assert_eq!(BlacklistAccess::Any.as_str(), "any");
        assert_eq!(BlacklistAccess::Mutate.as_str(), "mutate");

        let entries = vec![
            BlacklistEntry {
                kind: BlacklistKind::Command,
                pattern: "rm -rf *".to_string(),
                reason: "destructive recursive delete".to_string(),
                access: BlacklistAccess::Any,
            },
            BlacklistEntry {
                kind: BlacklistKind::Path,
                pattern: "~/.ssh/**".to_string(),
                reason: "credential material".to_string(),
                access: BlacklistAccess::Any,
            },
            BlacklistEntry {
                kind: BlacklistKind::Path,
                pattern: "/usr/*".to_string(),
                reason: "system files".to_string(),
                access: BlacklistAccess::Mutate,
            },
            BlacklistEntry {
                kind: BlacklistKind::ExternalAction,
                pattern: "publish/*".to_string(),
                reason: "outward-facing publication needs a human".to_string(),
                access: BlacklistAccess::Any,
            },
        ];

        let json = serde_json::to_value(&entries).expect("serialize");
        assert_eq!(json[0]["kind"], "command");
        assert_eq!(json[1]["kind"], "path");
        assert_eq!(json[2]["access"], "mutate");
        assert_eq!(json[3]["kind"], "external_action");
        let parsed: Vec<BlacklistEntry> =
            serde_json::from_value(json).expect("snake_case kinds must round trip");
        assert_eq!(parsed, entries);

        // A record written before `access` existed keeps blocking any access.
        let legacy: BlacklistEntry = serde_json::from_value(serde_json::json!({
            "kind": "path",
            "pattern": "/usr/*",
            "reason": "system files",
        }))
        .expect("legacy entries without access must still parse");
        assert_eq!(legacy.access, BlacklistAccess::Any);
    }

    #[test]
    fn work_case_event_wire_names_are_stable_and_events_round_trip() {
        assert_eq!(WorkCaseEventKind::Created.as_str(), "created");
        assert_eq!(WorkCaseEventKind::StateChanged.as_str(), "state_changed");
        assert_eq!(WorkCaseEventKind::RunLinked.as_str(), "run_linked");
        assert_eq!(WorkCaseEventKind::ItemVerified.as_str(), "item_verified");
        assert_eq!(WorkCaseEventKind::ItemFailed.as_str(), "item_failed");
        assert_eq!(WorkCaseEventKind::BlacklistHit.as_str(), "blacklist_hit");
        assert_eq!(
            WorkCaseEventKind::PullRequestLinked.as_str(),
            "pull_request_linked"
        );
        assert_eq!(WorkCaseEventKind::Note.as_str(), "note");

        let full = WorkCaseEvent {
            id: "evt_aaaa1111".to_string(),
            case_id: "case_ab12cd34".to_string(),
            kind: WorkCaseEventKind::ItemVerified,
            at_ms: 300,
            run_id: Some("session_2".to_string()),
            detail: Some("cargo test -p openbitfun-core --lib search".to_string()),
            identity: Some(SubjectIdentity {
                version: 1,
                focus_hash: "focus_0123456789abcdef".to_string(),
            }),
        };
        let json = serde_json::to_value(&full).expect("serialize");
        assert_eq!(json["caseId"], "case_ab12cd34");
        assert_eq!(json["atMs"], 300);
        assert_eq!(json["runId"], "session_2");
        assert_eq!(json["identity"]["version"], 1);
        assert_eq!(json["identity"]["focusHash"], "focus_0123456789abcdef");
        let parsed: WorkCaseEvent =
            serde_json::from_value(json).expect("full event must round trip");
        assert_eq!(parsed, full);

        // Absent optional fields stay readable and skip serializing when None.
        let minimal = WorkCaseEvent {
            id: "evt_bbbb2222".to_string(),
            case_id: "case_ab12cd34".to_string(),
            kind: WorkCaseEventKind::StateChanged,
            at_ms: 400,
            run_id: None,
            detail: None,
            identity: None,
        };
        let json = serde_json::to_value(&minimal).expect("serialize");
        assert!(json.get("runId").is_none());
        assert!(json.get("detail").is_none());
        assert!(json.get("identity").is_none());
        let parsed: WorkCaseEvent = serde_json::from_value(json).expect("minimal event");
        assert_eq!(parsed, minimal);
    }

    #[test]
    fn legacy_event_without_identity_still_parses() {
        // Event written before subject identity existed: no `identity` key.
        let legacy: WorkCaseEvent = serde_json::from_str(CURRENT_EVENT_JSON)
            .expect("legacy event without identity must stay readable");
        assert_eq!(legacy.identity, None);
        assert_eq!(legacy.kind, WorkCaseEventKind::BlacklistHit);
    }

    #[test]
    fn subject_identity_round_trips_camel_case_and_marks_unhashed() {
        let identity = SubjectIdentity {
            version: 3,
            focus_hash: "focus_abcdef".to_string(),
        };
        let json = serde_json::to_value(&identity).expect("serialize");
        assert_eq!(json["version"], 3);
        assert_eq!(json["focusHash"], "focus_abcdef");
        let parsed: SubjectIdentity = serde_json::from_value(json).expect("round trip");
        assert_eq!(parsed, identity);

        let unhashed = SubjectIdentity::unhashed(3);
        assert_eq!(unhashed.focus_hash, SUBJECT_FOCUS_HASH_UNHASHED);
        assert!(!unhashed.has_focus_hash());
        assert!(identity.has_focus_hash());
    }

    #[test]
    fn current_runtime_identity_is_explicitly_unhashed() {
        let current = SubjectIdentity::current_unhashed();
        assert_eq!(current.version, SUBJECT_CONTRACT_VERSION);
        assert_eq!(current.focus_hash, SUBJECT_FOCUS_HASH_UNHASHED);
        assert!(
            !current.has_focus_hash(),
            "the runtime must never fabricate a focus hash"
        );
    }

    #[test]
    fn actor_detail_convention_is_stable() {
        assert_eq!(case_opened_detail(WorkCaseActor::Host), "opened by host");
        assert_eq!(case_opened_detail(WorkCaseActor::Owner), "opened by owner");
        assert_eq!(
            state_change_detail(
                WorkCaseState::Proposed,
                WorkCaseState::Active,
                WorkCaseActor::Host
            ),
            "proposed -> active (by host)"
        );
        assert_eq!(
            state_change_detail(
                WorkCaseState::Proposed,
                WorkCaseState::Active,
                WorkCaseActor::Owner
            ),
            "proposed -> active (by owner)"
        );
        assert_eq!(
            state_change_detail(
                WorkCaseState::Active,
                WorkCaseState::Cancelled,
                WorkCaseActor::Owner
            ),
            "active -> cancelled (by owner)"
        );
    }

    const CURRENT_EVENT_JSON: &str = r#"{
        "id": "evt_cccc3333",
        "caseId": "case_ab12cd34",
        "kind": "blacklist_hit",
        "atMs": 500,
        "runId": "session_3",
        "detail": "blocked rm -rf /"
    }"#;

    #[test]
    fn events_file_current_format_round_trips() {
        let file = parse_events_file_content(&format!(
            r#"{{"version": {THE_HOST_EVENTS_VERSION}, "events": [{CURRENT_EVENT_JSON}]}}"#
        ))
        .expect("current events format must parse");

        assert_eq!(file.version, THE_HOST_EVENTS_VERSION);
        assert_eq!(file.events.len(), 1);
        assert_eq!(file.events[0].kind, WorkCaseEventKind::BlacklistHit);
        assert_eq!(file.events[0].run_id.as_deref(), Some("session_3"));

        let encoded = serde_json::to_string(&file).expect("serialize");
        let reparsed = parse_events_file_content(&encoded).expect("reparse");
        assert_eq!(file, reparsed);
    }

    #[test]
    fn events_file_defaults_and_unknown_fields_are_tolerated() {
        let file = parse_events_file_content(
            r#"{"events": [{"id": "evt_1", "caseId": "case_1", "kind": "note", "atMs": 9, "futureField": true}], "futureTopField": 1}"#,
        )
        .expect("missing version defaults to current and unknown fields are ignored");

        assert_eq!(file.version, THE_HOST_EVENTS_VERSION);
        assert_eq!(file.events.len(), 1);
        assert_eq!(file.events[0].kind, WorkCaseEventKind::Note);
        assert_eq!(file.events[0].run_id, None);
        assert_eq!(file.events[0].detail, None);
    }

    #[test]
    fn events_file_rejects_newer_version_and_non_numeric_version() {
        let error = parse_events_file_content(r#"{"version": 99, "events": []}"#)
            .expect_err("newer versions must be rejected");
        assert!(error.contains("unsupported the-host events version 99"));
        assert!(error.contains("left unchanged"));

        let error = parse_events_file_content(r#"{"version": "1", "events": []}"#)
            .expect_err("non-numeric version must be rejected");
        assert!(error.contains("missing numeric version field"));
    }

    #[test]
    fn standing_orders_file_round_trips_and_stays_tolerant() {
        let file = parse_standing_orders_file_content(
            r#"{"standingOrders": [{"id": "so_aaaa1111", "cronJobId": "cron_1", "caseId": "case_1", "prompt": "keep main green", "scheduleRef": "every 3600000ms", "futureField": 1}]}"#,
        )
        .expect("missing version defaults to current and unknown fields are ignored");
        assert_eq!(file.version, THE_HOST_STANDING_ORDERS_VERSION);
        assert_eq!(file.standing_orders.len(), 1);
        assert_eq!(file.standing_orders[0].id, "so_aaaa1111");
        assert_eq!(file.standing_orders[0].cron_job_id, "cron_1");
        assert_eq!(file.standing_orders[0].case_id, "case_1");

        let encoded = serde_json::to_string(&file).expect("encode");
        assert!(encoded.contains("\"cronJobId\""), "wire stays camelCase");
        let reparsed = parse_standing_orders_file_content(&encoded).expect("reparse");
        assert_eq!(file, reparsed);

        let error = parse_standing_orders_file_content(r#"{"version": 99}"#)
            .expect_err("newer versions must be rejected");
        assert!(error.contains("unsupported the-host standing orders version 99"));
        assert!(error.contains("left unchanged"));
    }
}
