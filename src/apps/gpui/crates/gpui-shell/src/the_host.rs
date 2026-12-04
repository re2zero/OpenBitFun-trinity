//! The-host page (R0-12/R0-13, T4 overview): the shell-side projection of the
//! work-case ledger plus the subject's standing orders, danger-operation
//! blacklist, on-duty switch, and repair-loop status.
//!
//! T13 wires the page to the live host service: `RuntimeEvent::TheHostSnapshot`
//! carries the real `workboard_snapshot`, the managed standing orders, their
//! cron enable state, and the loop's latest CI observation. Until that first
//! event lands (unit tests, or a degraded bootstrap) the page renders an
//! embedded fixture in the same wire shape and says so out loud; it never
//! passes demo cases off as host history. The debug selectors and the fixture
//! banner's removal point stay stable for the frame pass.
//!
//! T4 splits the scene page-locally into 总览 (overview: status strip, active
//! cases, the human-attention queue, the mandate placeholder, and the rhythm
//! card) and 工作台 (the R0 workbench: case board, case detail, standing
//! orders, blacklist). The M5 nav grouping will lift these into sidebar rows;
//! until then the pair stays an in-page switch like the board ↔ detail one.

use std::collections::BTreeMap;

use gpui_foundation::i18n::ShellText;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme, Disableable, Sizable};
use gpui_kit::InteractiveElement as _;
// `test_support()` registers the plain-div actions (case entry, back) with the
// UI test observation layer; the wrapper exists only in test builds, so the
// production shell links no observation machinery.
use gpui_kit::assets::IconName;
#[cfg(test)]
use gpui_kit::test::TestSupportExt as _;
use gpui_kit::{div, prelude::*, px, App, FontWeight, IntoElement, SharedString, WeakEntity};
use openbitfun_product_domains::the_host::{
    default_blacklist_entries, BlacklistEntry, BlacklistKind, CaseBudgetStatus, KnowledgeClaim,
    KnowledgeReviewState, KnowledgeSourceKind, MainCiSignal, MainCiState, SkillEnvelope, SkillEval,
    SkillKind, SkillSlot, SkillTrust, StandingOrder, WorkCase, WorkCaseActor, WorkCaseEvent,
    WorkCaseEventKind, WorkCaseState, WorkItemState, WorkboardSnapshot,
    CASE_BUDGET_DEFAULT_WARN_AT_PCT,
};

use crate::shell::{scene_card, scene_card_head, scene_card_row, ShellWindow};

/// Fixture snapshot in the T3 `workboard_snapshot` wire shape (`camelCase`).
/// Cases are ordered newest-updated first, like the read model's own sort.
const FIXTURE_SNAPSHOT: &str = r#"{
  "ledgerRevision": 61,
  "cases": [
    {
      "id": "CASE-0007",
      "title": "修复 main 变红：core 回归",
      "state": "active",
      "outcome": "main 恢复绿色，修改以 draft PR 收口",
      "nextAction": "重跑受影响包并定位首个失败用例",
      "workItems": [
        {
          "id": "w1",
          "title": "定位首个失败检查",
          "state": "verified",
          "acceptance": "cargo test -p openbitfun-core --lib the_host_",
          "verifiedAtMs": 1764412800000
        },
        {
          "id": "w2",
          "title": "修复并本地复跑",
          "state": "needs_verification",
          "acceptance": "cargo test -p openbitfun-core --lib the_host_"
        },
        { "id": "w3", "title": "创建 draft PR", "state": "pending" }
      ],
      "runIds": ["run-31"],
      "budget": { "maxTurns": 3, "warnAtPct": 50 },
      "standingOrderId": "so-main-red",
      "createdAtMs": 1764409200000,
      "updatedAtMs": 1764416400000,
      "revision": 9
    },
    {
      "id": "CASE-0008",
      "title": "收口依赖升级的兼容回归",
      "state": "review",
      "outcome": "升级后的兼容回归全绿，修改以 draft PR 收口",
      "nextAction": "等待 PR 复核",
      "workItems": [
        {
          "id": "w1",
          "title": "补兼容回归用例",
          "state": "verified",
          "acceptance": "cargo test -p openbitfun-core --lib compat_",
          "verifiedAtMs": 1764413000000
        },
        {
          "id": "w2",
          "title": "本地全量回归",
          "state": "verified",
          "acceptance": "cargo test -p openbitfun-core --lib",
          "verifiedAtMs": 1764413400000
        }
      ],
      "runIds": ["run-32"],
      "budget": { "maxTurns": 2, "warnAtPct": 50 },
      "createdAtMs": 1764300000000,
      "updatedAtMs": 1764414000000,
      "revision": 6
    },
    {
      "id": "CASE-0004",
      "title": "清理知识库冲突条目（K-51 ↔ K-52）",
      "state": "proposed",
      "nextAction": "等你批准开案（脉冲产出的提案不自动执行）",
      "createdAtMs": 1764411000000,
      "updatedAtMs": 1764412800000,
      "revision": 2
    },
    {
      "id": "CASE-0006",
      "title": "补 the_host 黑名单审计用例",
      "state": "review",
      "outcome": "命中黑名单即落审计事件与案事件",
      "nextAction": "等待 PR 复核",
      "workItems": [
        {
          "id": "w1",
          "title": "补审计事件断言",
          "state": "verified",
          "acceptance": "cargo test -p openbitfun-core --lib the_host_audit_",
          "verifiedAtMs": 1764326400000
        },
        {
          "id": "w2",
          "title": "补案事件断言",
          "state": "verified",
          "acceptance": "cargo test -p openbitfun-core --lib the_host_audit_",
          "verifiedAtMs": 1764327000000
        }
      ],
      "runIds": ["run-29", "run-30"],
      "budget": { "maxTurns": 2, "warnAtPct": 80, "enforce": true },
      "createdAtMs": 1764240000000,
      "updatedAtMs": 1764340200000,
      "revision": 14
    },
    {
      "id": "CASE-0005",
      "title": "恢复 CI 探针凭据",
      "state": "blocked",
      "outcome": "main CI 探针恢复可用",
      "workItems": [
        { "id": "w1", "title": "重新登录 GitHub 凭据", "state": "pending" }
      ],
      "createdAtMs": 1764153600000,
      "updatedAtMs": 1764331200000,
      "revision": 5
    },
    {
      "id": "CASE-0003",
      "title": "CI 缓存优化",
      "state": "closed",
      "outcome": "构建省 4 分钟，验收命令连续通过",
      "workItems": [
        {
          "id": "w1",
          "title": "落缓存键并接 CI",
          "state": "verified",
          "acceptance": "cargo test -p openbitfun-core --lib the_host_",
          "verifiedAtMs": 1764078000000
        },
        {
          "id": "w2",
          "title": "观测三轮构建耗时",
          "state": "verified",
          "acceptance": "cargo build -p openbitfun-app --release",
          "verifiedAtMs": 1764081600000
        }
      ],
      "runIds": ["run-24"],
      "budget": { "maxTurns": 4, "warnAtPct": 80 },
      "createdAtMs": 1764067200000,
      "updatedAtMs": 1764153600000,
      "revision": 21
    }
  ],
  "recentEvents": [
    {
      "id": "e-16",
      "caseId": "CASE-0007",
      "kind": "note",
      "atMs": 1764417600000,
      "runId": "run-31",
      "detail": "permission denied: bash (user-rule)",
      "identity": { "version": 1, "focusHash": "unhashed" }
    },
    {
      "id": "e-15",
      "caseId": "CASE-0007",
      "kind": "note",
      "atMs": 1764417000000,
      "detail": "next action set: 重跑受影响包并定位首个失败用例 (by host)",
      "identity": { "version": 1, "focusHash": "unhashed" }
    },
    {
      "id": "e-5",
      "caseId": "CASE-0007",
      "kind": "state_changed",
      "atMs": 1764416400000,
      "detail": "proposed -> active (by host)"
    },
    {
      "id": "e-4",
      "caseId": "CASE-0007",
      "kind": "blacklist_hit",
      "atMs": 1764414600000,
      "runId": "run-31",
      "detail": "rm -rf build/ denied (forced recursive deletion)",
      "identity": { "version": 1, "focusHash": "unhashed" }
    },
    {
      "id": "e-13",
      "caseId": "CASE-0008",
      "kind": "state_changed",
      "atMs": 1764414000000,
      "detail": "active -> review"
    },
    {
      "id": "e-12",
      "caseId": "CASE-0008",
      "kind": "pull_request_linked",
      "atMs": 1764413600000,
      "runId": "run-32",
      "detail": "https://github.com/example/bitfun/pull/3820",
      "identity": { "version": 1, "focusHash": "unhashed" }
    },
    {
      "id": "e-14",
      "caseId": "CASE-0008",
      "kind": "run_linked",
      "atMs": 1764412800000,
      "runId": "run-32",
      "identity": { "version": 1, "focusHash": "unhashed" }
    },
    {
      "id": "e-3",
      "caseId": "CASE-0007",
      "kind": "item_verified",
      "atMs": 1764412800000,
      "detail": "cargo test -p openbitfun-core --lib the_host_ -> 69 passed"
    },
    {
      "id": "e-11",
      "caseId": "CASE-0007",
      "kind": "item_failed",
      "atMs": 1764411900000,
      "runId": "run-31",
      "detail": "cargo test -p openbitfun-core --lib the_host_ -> runner timeout",
      "identity": { "version": 1, "focusHash": "unhashed" }
    },
    {
      "id": "e-2",
      "caseId": "CASE-0007",
      "kind": "run_linked",
      "atMs": 1764411000000,
      "runId": "run-31",
      "identity": { "version": 1, "focusHash": "unhashed" }
    },
    {
      "id": "e-9",
      "caseId": "CASE-0004",
      "kind": "created",
      "atMs": 1764411000000,
      "detail": "opened by owner"
    },
    {
      "id": "e-1",
      "caseId": "CASE-0007",
      "kind": "created",
      "atMs": 1764409200000,
      "detail": "opened by host"
    },
    {
      "id": "e-7",
      "caseId": "CASE-0006",
      "kind": "state_changed",
      "atMs": 1764340500000,
      "detail": "active -> review"
    },
    {
      "id": "e-6",
      "caseId": "CASE-0006",
      "kind": "pull_request_linked",
      "atMs": 1764340200000,
      "runId": "run-30",
      "detail": "https://github.com/example/bitfun/pull/3811",
      "identity": { "version": 1, "focusHash": "unhashed" }
    },
    {
      "id": "e-8",
      "caseId": "CASE-0005",
      "kind": "note",
      "atMs": 1764331200000,
      "detail": "gh token invalid; CI probe returns Unknown until re-login"
    },
    {
      "id": "e-10",
      "caseId": "CASE-0003",
      "kind": "pull_request_linked",
      "atMs": 1764150000000,
      "runId": "run-24",
      "detail": "https://github.com/example/bitfun/pull/3790",
      "identity": { "version": 1, "focusHash": "unhashed" }
    }
  ],
  "counts": {
    "totalCases": 6,
    "openCases": 5,
    "activeCases": 1,
    "blockedCases": 1,
    "casesAwaitingVerification": 1
  }
}"#;

/// Fixture main-CI observation in the `MainCiSignal` wire shape: the demo
/// ledger's repair case exists because the watched branch is red. The
/// provenance banner above the page marks it as demo data; the tri-state
/// mapping never treats `unknown` as green.
const FIXTURE_MAIN_CI: &str = r#"{
  "branch": "main",
  "revision": "9f3c2a1",
  "state": "red",
  "checks": { "total": 4, "passed": 1, "failed": 1, "pending": 2 },
  "failingChecks": [
    {
      "name": "core-tests",
      "status": "completed",
      "conclusion": "failure",
      "detail": "runner timeout"
    }
  ],
  "message": "1 of 4 checks failed on branch main",
  "observedAtMs": 1764415800000
}"#;

/// The fixture loop clock: the last completed tick, one interval before the
/// newest fixture event. Display-only demo data, like the ledger fixture.
const FIXTURE_LAST_TICK_AT_MS: i64 = 1764415800000;

/// Fixture standing orders in the T2 `StandingOrder` wire shape. Enablement
/// lives on the managed cron job, not on this record, so the fixture keeps it
/// in [`FIXTURE_STANDING_ORDER_ENABLED`] — the same split the host service
/// has (the order only carries the linkage).
const FIXTURE_STANDING_ORDERS: &str = r#"[
  {
    "id": "so-main-red",
    "cronJobId": "job-main-red",
    "caseId": "CASE-0007",
    "prompt": "main 出现红色 CI 时定位首个失败检查，修复后跑验收命令；主 CI 转绿后创建 draft PR。",
    "scheduleRef": "every 15m"
  },
  {
    "id": "so-weekly-summary",
    "cronJobId": "job-weekly-summary",
    "caseId": "CASE-0006",
    "prompt": "每周日汇总本周工作案的校验与 PR 状态，写入账本。",
    "scheduleRef": "cron 0 20 * * 0"
  }
]"#;

const FIXTURE_STANDING_ORDER_ENABLED: [(&str, bool); 2] =
    [("job-main-red", true), ("job-weekly-summary", false)];

/// Fixture knowledge claims in the T11 `KnowledgeClaim` wire shape. The set
/// covers every display branch the page has to prove: two-source and
/// single-source confidence (60/50%), an unscored legacy claim (`confidence`
/// absent), empty provenance (an old record the parser tolerates), and all
/// three review states. The demo gate labels them as fixtures; the page never
/// passes them off as whatever `knowledge.json` holds.
const FIXTURE_KNOWLEDGE_CLAIMS: &str = r#"[
  {
    "id": "claim_7a1f0c2e",
    "statement": "the_host 的验收命令必须带 the-host、process-runtime、scheduled-jobs、agent-runtime 四个 feature，否则模块被 gate 掉、测试假绿",
    "sources": [
      { "kind": "ledger_event", "ref": "evt_4c1a9021" },
      { "kind": "session", "ref": "session_a83f5d20" }
    ],
    "confidence": 60,
    "reviewState": "approved"
  },
  {
    "id": "claim_3b8d5e91",
    "statement": "黑名单命中会同时写入审计事件与案事件，两处留痕才算闭环",
    "sources": [{ "kind": "ledger_event", "ref": "evt_9e2b7f40" }],
    "confidence": 50,
    "reviewState": "proposed"
  },
  {
    "id": "claim_9c4a7d10",
    "statement": "升级依赖后先跑兼容回归，再动界面上限",
    "sources": [{ "kind": "retro", "ref": "retro_51ca8e03" }],
    "reviewState": "proposed"
  },
  {
    "id": "claim_5e2f6a83",
    "statement": "每周重建一次工作区能避免增量缓存漂移",
    "sources": [
      { "kind": "session", "ref": "session_2f7d90b1" },
      { "kind": "retro", "ref": "retro_8d34ac72" }
    ],
    "confidence": 60,
    "reviewState": "rejected"
  },
  {
    "id": "claim_0f9e8d77",
    "statement": "构建缓存偶尔会把旧产物带进新构建",
    "reviewState": "proposed"
  }
]"#;

/// Fixture blacklist: the contract's own default entries, so the fixture and
/// the enforced rules can never drift. Read-only here — enforcement happens in
/// the core service.
fn fixture_blacklist() -> Vec<BlacklistEntry> {
    default_blacklist_entries().to_vec()
}

/// Fixture skill slots in the `SkillSlot` wire shape. The rows mirror the
/// host service's built-in projection one to one (same four closures, same
/// trust/envelope/eval facts), so the fixture mode exercises the same render
/// branches as the live page — under its own demo gate.
const FIXTURE_SKILL_SLOTS: &str = r#"[
  {
    "id": "shell",
    "name": "shell",
    "kind": "builtin",
    "trust": "verified",
    "envelope": "free_zone",
    "eval": "not_built",
    "summary": "Runs workspace commands; the danger blacklist hard-blocks at the command layer."
  },
  {
    "id": "git",
    "name": "git",
    "kind": "builtin",
    "trust": "verified",
    "envelope": "free_zone",
    "eval": "not_built",
    "summary": "Branches, commits, and draft PRs; push-like actions pass the blacklist."
  },
  {
    "id": "test-runner",
    "name": "test-runner",
    "kind": "builtin",
    "trust": "verified",
    "envelope": "free_zone",
    "eval": "not_built",
    "summary": "Runs the host verifier's acceptance commands for work items."
  },
  {
    "id": "ci-read",
    "name": "ci-read",
    "kind": "adapter",
    "trust": "verified",
    "envelope": "read_only",
    "eval": "not_built",
    "summary": "Reads main-CI checks and logs via the review platform; Green/Red/Unknown."
  }
]"#;

/// The case verification badge. `NeedsVerification` must never render like
/// `Verified`: the first is a model self-report, the second a host stamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CaseVerification {
    /// No work item needs verification and not all are host-verified.
    Unverified,
    /// At least one work item is waiting for the host verifier.
    NeedsVerification,
    /// Every work item carries the verifier's `Verified` stamp.
    Verified,
}

impl CaseVerification {
    fn of(case: &WorkCase) -> Self {
        if case
            .work_items
            .iter()
            .any(|item| item.state == WorkItemState::NeedsVerification)
        {
            return Self::NeedsVerification;
        }
        if !case.work_items.is_empty()
            && case
                .work_items
                .iter()
                .all(|item| item.state == WorkItemState::Verified)
        {
            return Self::Verified;
        }
        Self::Unverified
    }
}

/// The verification badge a case projects: label plus tone, so the run rail
/// reuses the same three-way boundary as the workbench board (待验证 ≠ 已验证
/// ≠ 未验证).
pub(crate) fn case_verification(case: &WorkCase, text: &ShellText) -> (String, CaseStateTone) {
    match CaseVerification::of(case) {
        CaseVerification::Verified => (
            text.the_host_verify_verified.clone(),
            CaseStateTone::Success,
        ),
        CaseVerification::NeedsVerification => {
            (text.the_host_verify_needs.clone(), CaseStateTone::Warning)
        }
        CaseVerification::Unverified => {
            (text.the_host_verify_pending.clone(), CaseStateTone::Muted)
        }
    }
}

/// Badge tone class for a case state. The three terminal states share the
/// muted tone: a settled case must never look like it still needs work, and
/// the in-flight states keep one distinct tone each so the seven-state
/// machine reads at a glance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CaseStateTone {
    Success,
    Warning,
    Danger,
    Info,
    Muted,
}

/// The WorkCaseState seven-state badge mapping (proposed/active/blocked/
/// review in flight, closed/cancelled/archived terminal — the contract has no
/// READY/FAILED states to render).
pub(crate) fn case_state_tone(state: WorkCaseState) -> CaseStateTone {
    match state {
        WorkCaseState::Proposed => CaseStateTone::Warning,
        WorkCaseState::Active => CaseStateTone::Success,
        WorkCaseState::Blocked => CaseStateTone::Danger,
        WorkCaseState::Review => CaseStateTone::Info,
        WorkCaseState::Closed | WorkCaseState::Cancelled | WorkCaseState::Archived => {
            CaseStateTone::Muted
        }
    }
}

impl CaseStateTone {
    pub(crate) fn color(self, cx: &App) -> gpui_kit::Hsla {
        let theme = cx.theme();
        match self {
            CaseStateTone::Success => theme.success,
            CaseStateTone::Warning => theme.warning,
            CaseStateTone::Danger => theme.danger,
            CaseStateTone::Info => theme.info,
            CaseStateTone::Muted => theme.muted_foreground,
        }
    }
}

pub(crate) fn case_state_label(state: WorkCaseState, text: &ShellText) -> &str {
    match state {
        WorkCaseState::Proposed => &text.the_host_state_proposed,
        WorkCaseState::Active => &text.the_host_state_active,
        WorkCaseState::Blocked => &text.the_host_state_blocked,
        WorkCaseState::Review => &text.the_host_state_review,
        WorkCaseState::Closed => &text.the_host_state_closed,
        WorkCaseState::Cancelled => &text.the_host_state_cancelled,
        WorkCaseState::Archived => &text.the_host_state_archived,
    }
}

fn blacklist_kind_label(kind: BlacklistKind, text: &ShellText) -> &str {
    match kind {
        BlacklistKind::Path => &text.the_host_blacklist_kind_path,
        BlacklistKind::Command => &text.the_host_blacklist_kind_command,
        BlacklistKind::ExternalAction => &text.the_host_blacklist_kind_external,
    }
}

/// Work-item badge tone. The verification boundary stays visible: a
/// not-yet-verified item is a warning, a failed item is danger, and only the
/// host verifier's stamp earns success.
fn work_item_state_tone(state: WorkItemState) -> CaseStateTone {
    match state {
        WorkItemState::Pending => CaseStateTone::Muted,
        WorkItemState::InProgress => CaseStateTone::Info,
        WorkItemState::NeedsVerification => CaseStateTone::Warning,
        WorkItemState::Verified => CaseStateTone::Success,
        WorkItemState::Failed => CaseStateTone::Danger,
    }
}

fn work_item_state_label(state: WorkItemState, text: &ShellText) -> &str {
    match state {
        WorkItemState::Pending => &text.the_host_item_pending,
        WorkItemState::InProgress => &text.the_host_item_in_progress,
        WorkItemState::NeedsVerification => &text.the_host_verify_needs,
        WorkItemState::Verified => &text.the_host_verify_verified,
        WorkItemState::Failed => &text.the_host_item_failed,
    }
}

/// Event-kind badge label and tone — one row per contract kind, so the eight
/// values a ledger can append never collapse into a generic "event" chip.
fn event_kind_label(kind: WorkCaseEventKind, text: &ShellText) -> &str {
    match kind {
        WorkCaseEventKind::Created => &text.the_host_event_created,
        WorkCaseEventKind::StateChanged => &text.the_host_event_state_changed,
        WorkCaseEventKind::RunLinked => &text.the_host_event_run_linked,
        WorkCaseEventKind::ItemVerified => &text.the_host_event_item_verified,
        WorkCaseEventKind::ItemFailed => &text.the_host_event_item_failed,
        WorkCaseEventKind::BlacklistHit => &text.the_host_event_blacklist_hit,
        WorkCaseEventKind::PullRequestLinked => &text.the_host_event_pull_request_linked,
        WorkCaseEventKind::Note => &text.the_host_event_note,
    }
}

fn event_kind_tone(kind: WorkCaseEventKind) -> CaseStateTone {
    match kind {
        WorkCaseEventKind::Created => CaseStateTone::Info,
        WorkCaseEventKind::StateChanged => CaseStateTone::Info,
        WorkCaseEventKind::RunLinked => CaseStateTone::Muted,
        WorkCaseEventKind::ItemVerified => CaseStateTone::Success,
        WorkCaseEventKind::ItemFailed => CaseStateTone::Danger,
        WorkCaseEventKind::BlacklistHit => CaseStateTone::Danger,
        WorkCaseEventKind::PullRequestLinked => CaseStateTone::Info,
        WorkCaseEventKind::Note => CaseStateTone::Muted,
    }
}

/// How one lifecycle position renders in the state-machine strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LifecycleMark {
    /// The case has already moved through this state.
    Hit,
    /// The case sits here now.
    Current,
    /// The case has not reached this state.
    Future,
}

/// The contract's state machine as a renderable strip: the five-step main
/// path plus the `Blocked` pause and the `Cancelled` early exit on the
/// bypass lane. The contract has no READY/FAILED states, so the strip never
/// draws them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CaseLifecycle {
    /// `[Proposed, Active, Review, Closed, Archived]`.
    pub main: [LifecycleMark; 5],
    pub blocked: LifecycleMark,
    pub cancelled: LifecycleMark,
}

/// Positions the seven-state machine for one current state. `Blocked` is an
/// `Active` pause, so `Active` reads as already hit there; a cancelled case
/// certainly passed `Proposed`, but the ledger state alone does not say
/// whether it was ever `Active` — the later main-path chips stay future.
fn case_lifecycle(state: WorkCaseState) -> CaseLifecycle {
    use LifecycleMark::{Current, Future, Hit};
    match state {
        WorkCaseState::Proposed => CaseLifecycle {
            main: [Current, Future, Future, Future, Future],
            blocked: Future,
            cancelled: Future,
        },
        WorkCaseState::Active => CaseLifecycle {
            main: [Hit, Current, Future, Future, Future],
            blocked: Future,
            cancelled: Future,
        },
        WorkCaseState::Blocked => CaseLifecycle {
            main: [Hit, Hit, Future, Future, Future],
            blocked: Current,
            cancelled: Future,
        },
        WorkCaseState::Review => CaseLifecycle {
            main: [Hit, Hit, Current, Future, Future],
            blocked: Future,
            cancelled: Future,
        },
        WorkCaseState::Closed => CaseLifecycle {
            main: [Hit, Hit, Hit, Current, Future],
            blocked: Future,
            cancelled: Future,
        },
        WorkCaseState::Archived => CaseLifecycle {
            main: [Hit, Hit, Hit, Hit, Current],
            blocked: Future,
            cancelled: Future,
        },
        WorkCaseState::Cancelled => CaseLifecycle {
            main: [Hit, Future, Future, Future, Future],
            blocked: Future,
            cancelled: Current,
        },
    }
}

/// One case's timeline rows, newest first. The snapshot already ships the
/// newest-first tail, but events land here from fixtures and tests too, so
/// the helper sorts defensively; the stable sort keeps the ledger's append
/// order for equal timestamps.
pub(crate) fn case_timeline_events<'a>(
    case_id: &str,
    events: &'a [WorkCaseEvent],
) -> Vec<&'a WorkCaseEvent> {
    let mut timeline: Vec<&WorkCaseEvent> = events
        .iter()
        .filter(|event| event.case_id == case_id)
        .collect();
    timeline.sort_by(|left, right| right.at_ms.cmp(&left.at_ms));
    timeline
}

/// Which the-host section the page shows. The scene keeps one `SceneId`; since
/// M5 the five sections are the sidebar nav rows under the 主理人 THE-HOST
/// group (v2), and the page no longer carries its own section tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum TheHostSection {
    /// 总览: what is happening now and what needs the owner.
    #[default]
    Overview,
    /// 工作台: the case board, case detail, and standing orders.
    Workbench,
    /// 知识: the R2 knowledge page — distilled claims with provenance,
    /// confidence, and review state, projected from the live host service.
    Knowledge,
    /// 能力: the live capability projection — the built-in skill slots with
    /// their trust, envelope, and eval facts, the V1 config template, and the
    /// registration-gate state line. The skill behavior itself exists (R0
    /// tool closure); the page projects the contract, it does not gate.
    Capability,
    /// 边界: the three-zone boundary, the danger-operation blacklist, the
    /// blacklist-hit audit stream, and the subject's stop controls.
    Boundary,
}

impl TheHostSection {
    /// The section's nav/page label (also the scene tab's suffix).
    pub(crate) fn label<'a>(self, text: &'a ShellText) -> &'a str {
        match self {
            Self::Overview => &text.the_host_section_overview,
            Self::Workbench => &text.the_host_section_workbench,
            Self::Knowledge => &text.the_host_section_knowledge,
            Self::Capability => &text.the_host_section_capability,
            Self::Boundary => &text.the_host_section_boundary,
        }
    }

    /// The sidebar nav row glyph (v2: home / board / book / plug / shield).
    pub(crate) fn icon(self) -> IconName {
        match self {
            Self::Overview => IconName::House,
            Self::Workbench => IconName::Kanban,
            Self::Knowledge => IconName::BookOpen,
            Self::Capability => IconName::Plug,
            Self::Boundary => IconName::Shield,
        }
    }
}

/// The shell-local repair-loop status published with the workboard snapshot.
/// These facts die with the shell process (no daemon), so the durable ledger
/// cannot carry them; the runtime event does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TheHostLoopStatus {
    /// The loop's tick interval in seconds.
    pub tick_secs: u64,
    /// When the last tick completed; `None` before the first one.
    pub last_tick_at_ms: Option<i64>,
    /// Whether the last tick's repair dispatch was held by the quiet window
    /// (R4 F batch). Read-only pulses keep running regardless.
    pub quiet_hold: bool,
}

impl Default for TheHostLoopStatus {
    fn default() -> Self {
        Self {
            tick_secs: 60,
            last_tick_at_ms: None,
            quiet_hold: false,
        }
    }
}

/// Contract states that wait on a person rather than on the host: a proposal
/// needs approval before it may open, a blocked case needs an owner input, and
/// a review-state case needs the PR looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AttentionKind {
    Proposal,
    Blocked,
    Review,
}

impl AttentionKind {
    fn label<'a>(self, text: &'a ShellText) -> &'a str {
        match self {
            Self::Proposal => &text.the_host_need_proposal,
            Self::Blocked => &text.the_host_need_blocked,
            Self::Review => &text.the_host_need_review,
        }
    }

    fn tone(self) -> CaseStateTone {
        match self {
            Self::Proposal => CaseStateTone::Warning,
            Self::Blocked => CaseStateTone::Danger,
            Self::Review => CaseStateTone::Info,
        }
    }
}

fn attention_kind(state: WorkCaseState) -> Option<AttentionKind> {
    match state {
        WorkCaseState::Proposed => Some(AttentionKind::Proposal),
        WorkCaseState::Blocked => Some(AttentionKind::Blocked),
        WorkCaseState::Review => Some(AttentionKind::Review),
        _ => None,
    }
}

/// The human-attention queue, in the v2 order: PR review first (ready to act),
/// then blocked (needs input), then proposals (need approval). Within one kind
/// the snapshot order stays (newest updated first).
pub(crate) fn attention_cases(cases: &[WorkCase]) -> Vec<(AttentionKind, &WorkCase)> {
    let mut rows = Vec::new();
    for kind in [
        AttentionKind::Review,
        AttentionKind::Blocked,
        AttentionKind::Proposal,
    ] {
        rows.extend(
            cases
                .iter()
                .filter(|case| attention_kind(case.state) == Some(kind))
                .map(|case| (kind, case)),
        );
    }
    rows
}

/// CI badge label. `Unknown` is a first-class answer: it renders its own label
/// and never borrows the green success tone.
fn main_ci_label(state: MainCiState, text: &ShellText) -> &str {
    match state {
        MainCiState::Green => &text.the_host_ci_green,
        MainCiState::Red => &text.the_host_ci_red,
        MainCiState::Unknown => &text.the_host_ci_unknown,
    }
}

fn main_ci_tone(state: MainCiState) -> CaseStateTone {
    match state {
        MainCiState::Green => CaseStateTone::Success,
        MainCiState::Red => CaseStateTone::Danger,
        MainCiState::Unknown => CaseStateTone::Warning,
    }
}

/// Next pulse = the last completed tick plus one interval. `None` while the
/// loop is paused or before the first tick; the strip renders that state in
/// words instead of guessing a time.
pub(crate) fn next_pulse_at_ms(on_duty: bool, status: TheHostLoopStatus) -> Option<i64> {
    if !on_duty {
        return None;
    }
    status
        .last_tick_at_ms
        .map(|at_ms| at_ms + (status.tick_secs as i64) * 1000)
}

/// Everything the workbench card renders. Owned by the shell window (one
/// page state per window, like the task board).
#[derive(Debug, Clone)]
pub(crate) struct TheHostPageState {
    pub snapshot: WorkboardSnapshot,
    pub standing_orders: Vec<StandingOrder>,
    /// Enablement by managed cron job id: the cron-side truth while live, the
    /// embedded fixture before the first live snapshot.
    pub standing_order_enabled: BTreeMap<String, bool>,
    pub blacklist: Vec<BlacklistEntry>,
    /// The subject's on-duty switch; pausing skips repair-loop ticks.
    pub on_duty: bool,
    /// The case whose detail view is open within the workbench section; `None`
    /// renders the board. The page keeps the board ↔ detail switch local
    /// (like the task board's day panel) instead of minting a second scene.
    pub selected_case: Option<String>,
    /// Overview (总览) or workbench (工作台). Overview is the scene's front
    /// page; the M5 nav grouping will give each a sidebar row.
    pub section: TheHostSection,
    /// The last main-branch CI observation the loop published. `None` means
    /// no observation yet (bootstrap, degraded host), which renders as an
    /// explicit `Unknown`, never as green.
    pub main_ci: Option<MainCiSignal>,
    /// Tick interval and last tick, from the shell-local loop.
    pub loop_status: TheHostLoopStatus,
    /// The knowledge base's distilled claims (`knowledge.json` through the
    /// host service). Read-only on this page; distillation and review live in
    /// the owning service. Empty is an honest state: the ledger may simply
    /// have no fact-shaped event yet, and the page says that instead of
    /// showing demo claims.
    pub knowledge_claims: Vec<KnowledgeClaim>,
    /// The capability page's skill slots (the host service's built-in
    /// projection). Read-only on this page: registration and gating stay with
    /// the owning service. Empty is a defensive state (contract drift), and
    /// the page says so instead of rendering demo rows.
    pub skill_slots: Vec<SkillSlot>,
    /// `true` once the host service projected a real snapshot. `false` means
    /// the page still shows the embedded demo fixture (unit tests, degraded
    /// bootstrap) and must say so.
    pub live: bool,
    /// The last workbench action failure (open/approve/veto). The ledger did
    /// not change, so the banner stays visible until the owner acts again; a
    /// snapshot does not clear it (the failure is still the last word).
    pub action_error: Option<String>,
    /// The destination of the last audit export (R4 E batch). Stays visible
    /// so the owner can find the file; the next export replaces it.
    pub exported_path: Option<String>,
}

impl TheHostPageState {
    /// Adopts the live host projection. Toggles and the open section stay
    /// where the user put them; only the ledger, orders, cron enable state,
    /// CI observation, and loop clock are replaced.
    pub(crate) fn apply_host_snapshot(
        &mut self,
        snapshot: WorkboardSnapshot,
        standing_orders: Vec<StandingOrder>,
        standing_order_enabled: BTreeMap<String, bool>,
        main_ci: Option<MainCiSignal>,
        loop_status: TheHostLoopStatus,
        knowledge_claims: Vec<KnowledgeClaim>,
        skill_slots: Vec<SkillSlot>,
    ) {
        self.snapshot = snapshot;
        self.standing_orders = standing_orders;
        self.standing_order_enabled = standing_order_enabled;
        self.main_ci = main_ci;
        self.loop_status = loop_status;
        self.knowledge_claims = knowledge_claims;
        self.skill_slots = skill_slots;
        self.live = true;
    }
}

impl Default for TheHostPageState {
    fn default() -> Self {
        Self {
            snapshot: serde_json::from_str(FIXTURE_SNAPSHOT)
                .expect("embedded the-host fixture snapshot is valid JSON"),
            standing_orders: serde_json::from_str(FIXTURE_STANDING_ORDERS)
                .expect("embedded the-host fixture standing orders are valid JSON"),
            standing_order_enabled: FIXTURE_STANDING_ORDER_ENABLED
                .iter()
                .map(|(job_id, enabled)| ((*job_id).to_string(), *enabled))
                .collect(),
            blacklist: fixture_blacklist(),
            on_duty: true,
            selected_case: None,
            section: TheHostSection::default(),
            main_ci: Some(
                serde_json::from_str(FIXTURE_MAIN_CI)
                    .expect("embedded the-host fixture CI signal is valid JSON"),
            ),
            loop_status: TheHostLoopStatus {
                tick_secs: 60,
                last_tick_at_ms: Some(FIXTURE_LAST_TICK_AT_MS),
                quiet_hold: false,
            },
            knowledge_claims: serde_json::from_str(FIXTURE_KNOWLEDGE_CLAIMS)
                .expect("embedded the-host fixture knowledge claims are valid JSON"),
            skill_slots: serde_json::from_str(FIXTURE_SKILL_SLOTS)
                .expect("embedded the-host fixture skill slots are valid JSON"),
            live: false,
            action_error: None,
            exported_path: None,
        }
    }
}

/// Who opened the case, read from its `created` event detail
/// (`"opened by host"` / `"opened by owner"`). Legacy events carry no detail:
/// the provenance is unknown then, and the page must not guess it.
pub(crate) fn case_opened_by(case_id: &str, events: &[WorkCaseEvent]) -> Option<WorkCaseActor> {
    // The read model lists newest first; the earliest `created` is the one
    // that opened the case (a case has exactly one, but replay tolerates more).
    events
        .iter()
        .rev()
        .find(|event| event.case_id == case_id && event.kind == WorkCaseEventKind::Created)?
        .detail
        .as_deref()
        .and_then(|detail| detail.trim().strip_prefix("opened by "))
        .and_then(|actor| match actor {
            "host" => Some(WorkCaseActor::Host),
            "owner" => Some(WorkCaseActor::Owner),
            _ => None,
        })
}

/// The subject identity the runtime chain stamped on this run's ledger
/// events: the newest stamped event wins (the read model lists newest first).
/// `None` means the run's events predate the identity contract or the chain
/// has no stamp yet — the header says 「未注入」 and never borrows a version.
pub(crate) fn run_subject_identity<'a>(
    session_id: &str,
    events: &'a [WorkCaseEvent],
) -> Option<&'a openbitfun_product_domains::the_host::SubjectIdentity> {
    events
        .iter()
        .filter(|event| event.run_id.as_deref() == Some(session_id))
        .find_map(|event| event.identity.as_ref())
}

/// The case's linked draft PR: the newest `pull_request_linked` event detail.
/// Appends win on equal timestamps, matching the ledger's append-only order.
pub(crate) fn case_pull_request_url<'a>(
    case_id: &str,
    events: &'a [WorkCaseEvent],
) -> Option<&'a str> {
    events
        .iter()
        .filter(|event| {
            event.case_id == case_id && event.kind == WorkCaseEventKind::PullRequestLinked
        })
        .max_by_key(|event| event.at_ms)
        .and_then(|event| event.detail.as_deref())
}

/// Whether any ledger event of this case is inside the snapshot's visible
/// (capped) tail. The tail is the only evidence a surface has: a case silent
/// in the tail has no PR fact either way, so "not created" would be an
/// invention, not a projection.
pub(crate) fn case_has_visible_events(case_id: &str, events: &[WorkCaseEvent]) -> bool {
    events.iter().any(|event| event.case_id == case_id)
}

/// The case a session (= run) is attributed to: the newest-updated case whose
/// `run_ids` contain the session id. The attribution bridge links runs when a
/// cron turn opens or advances its case, so a session without a link is an
/// unattributed (manual) session and renders no run header.
pub(crate) fn case_for_run<'a>(cases: &'a [WorkCase], run_id: &str) -> Option<&'a WorkCase> {
    cases
        .iter()
        .filter(|case| case.run_ids.iter().any(|id| id == run_id))
        .max_by_key(|case| case.updated_at_ms)
}

/// What the run's first turn says about its trigger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RunTrigger<'a> {
    /// A managed cron turn: the standing order that produced the run.
    StandingOrder(&'a StandingOrder),
    /// A cron turn whose job no registered standing order owns (the order was
    /// deleted after the run started): the job id still names the trigger.
    CronJob(String),
    /// A hand-started turn.
    Manual,
}

/// Resolves the run's trigger from its first turn id: cron turns carry
/// `cronjob_{job_id}_{scheduled_at_ms}`, and the managed standing-order
/// registry maps that job id back to its order. A manual run never borrows
/// the case's standing order, and an unmanaged cron job is still named as a
/// cron job instead of being passed off as manual.
pub(crate) fn run_trigger<'a>(
    first_turn_id: Option<&str>,
    orders: &'a [StandingOrder],
) -> RunTrigger<'a> {
    let Some(trigger) =
        first_turn_id.and_then(openbitfun_core::service::the_host::parse_cron_turn_id)
    else {
        return RunTrigger::Manual;
    };
    match orders
        .iter()
        .find(|order| order.cron_job_id == trigger.job_id)
    {
        Some(order) => RunTrigger::StandingOrder(order),
        None => RunTrigger::CronJob(trigger.job_id),
    }
}

/// The run's wall-clock window: the earliest turn start through the latest
/// turn end. A turn that started but has not settled keeps the window open
/// (`end_ms` = `None`, rendered as 进行中), so a live run never shows a fake
/// end time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct RunWindow {
    pub start_ms: Option<u64>,
    pub end_ms: Option<u64>,
}

impl RunWindow {
    /// A started run whose newest turn has not settled yet.
    pub(crate) fn is_open(&self) -> bool {
        self.start_ms.is_some() && self.end_ms.is_none()
    }
}

/// Derives the run window from the session's per-turn clocks (the same
/// `TurnTimes` the transcript footer uses). Turns without a start are ignored:
/// the window is a fact about observed turn time, not a guess.
pub(crate) fn run_window(
    times: &std::collections::HashMap<String, crate::runtime::TurnTimes>,
) -> RunWindow {
    let mut start_ms: Option<u64> = None;
    let mut end_ms: Option<u64> = None;
    let mut open = false;
    for time in times.values() {
        let Some(start) = time.started_at_ms else {
            continue;
        };
        start_ms = Some(start_ms.map_or(start, |current| current.min(start)));
        match time.ended_at_ms {
            Some(end) => end_ms = Some(end_ms.map_or(end, |current| current.max(end))),
            None => open = true,
        }
    }
    if open {
        end_ms = None;
    }
    RunWindow { start_ms, end_ms }
}

/// When the ledger linked this run to its case: the fallback start for a
/// session whose transcript carries no turn clock yet.
pub(crate) fn run_linked_at_ms(
    case_id: &str,
    run_id: &str,
    events: &[WorkCaseEvent],
) -> Option<i64> {
    events
        .iter()
        .filter(|event| {
            event.case_id == case_id
                && event.kind == WorkCaseEventKind::RunLinked
                && event.run_id.as_deref() == Some(run_id)
        })
        .map(|event| event.at_ms)
        .min()
}

/// One phase of the run's step strip, derived from a work item's state. The
/// marks mirror the verification boundary: only a host-verified item is done,
/// a self-reported item waits (never success-colored), and a failed item
/// never hides behind "pending".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunStepMark {
    Done,
    Awaiting,
    Current,
    Failed,
    Pending,
}

fn run_step_mark(state: WorkItemState) -> RunStepMark {
    match state {
        WorkItemState::Verified => RunStepMark::Done,
        WorkItemState::NeedsVerification => RunStepMark::Awaiting,
        WorkItemState::InProgress => RunStepMark::Current,
        WorkItemState::Failed => RunStepMark::Failed,
        WorkItemState::Pending => RunStepMark::Pending,
    }
}

/// One work item as a step of the run's phase bar. The bar derives from the
/// case's work items alone — the shell invents no extra phases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RunStep<'a> {
    pub title: &'a str,
    pub mark: RunStepMark,
}

pub(crate) fn run_steps(case: &WorkCase) -> Vec<RunStep<'_>> {
    case.work_items
        .iter()
        .map(|item| RunStep {
            title: item.title.as_str(),
            mark: run_step_mark(item.state),
        })
        .collect()
}

/// Host-verified items over all items, the strip's trailing counter
/// (`宿主校验 n/m`).
pub(crate) fn run_verified_count(case: &WorkCase) -> (usize, usize) {
    let verified = case
        .work_items
        .iter()
        .filter(|item| item.state == WorkItemState::Verified)
        .count();
    (verified, case.work_items.len())
}

pub(crate) fn badge(label: String, tone: gpui_kit::Hsla, cx: &App) -> gpui_kit::Div {
    div()
        .flex_shrink_0()
        .px_1p5()
        .py_0p5()
        .rounded(cx.theme().radius)
        .bg(tone.opacity(0.12))
        .text_xs()
        .text_color(tone)
        .child(label)
}

/// The on-duty switch shared by the workbench header, the overview status
/// strip, and the boundary header. Renders exactly once per section, so the
/// element id never collides.
fn duty_switch(
    view: WeakEntity<ShellWindow>,
    checked: bool,
    element_id: SharedString,
) -> gpui_kit::component::switch::Switch {
    Switch::new(element_id)
        .checked(checked)
        .on_click(move |checked: &bool, _window, cx| {
            let Some(shell) = view.upgrade() else {
                return;
            };
            let next = *checked;
            shell.update(cx, |shell, cx| {
                shell.the_host.on_duty = next;
                // The switch is the loop's pause control: it stays
                // process-lifetime, the switch only skips ticks. Before the
                // first live snapshot the fixture banner owns the page and
                // says so, so the runtime loop is not touched.
                if shell.the_host.live {
                    if let Some(handle) = crate::runtime::runtime_handle() {
                        handle.set_the_host_on_duty(next);
                    }
                }
                cx.notify();
            });
        })
}

/// The header's duty text + switch pair. The id prefix keeps the element ids
/// unique per section while the visual shape stays one control.
fn duty_control(
    state: &TheHostPageState,
    view: WeakEntity<ShellWindow>,
    text: &ShellText,
    id_prefix: &'static str,
    cx: &App,
) -> gpui_kit::Div {
    let state_selector = format!("{id_prefix}-state");
    let switch_selector = format!("{id_prefix}-switch");
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .child(
            div()
                .debug_selector(move || state_selector.clone())
                .text_sm()
                .text_color(if state.on_duty {
                    cx.theme().success
                } else {
                    cx.theme().muted_foreground
                })
                .child(if state.on_duty {
                    text.the_host_duty_on.clone()
                } else {
                    text.the_host_duty_off.clone()
                }),
        )
        .child(
            div()
                .debug_selector(move || switch_selector.clone())
                .child(duty_switch(
                    view,
                    state.on_duty,
                    SharedString::from(format!("{id_prefix}-switch")),
                )),
        )
}

/// The page header: the section's own title and description. The duty control
/// lives in the header on the workbench and on the boundary; the overview's
/// status strip owns it there.
fn render_header(
    state: &TheHostPageState,
    view: WeakEntity<ShellWindow>,
    text: &ShellText,
    cx: &App,
) -> gpui_kit::Div {
    let (title, subtitle) = match state.section {
        TheHostSection::Overview => (
            text.the_host_section_overview.clone(),
            text.the_host_overview_page_desc.clone(),
        ),
        TheHostSection::Workbench => (
            text.the_host_section_workbench.clone(),
            text.the_host_subtitle.clone(),
        ),
        TheHostSection::Knowledge => (
            text.the_host_section_knowledge.clone(),
            text.the_host_knowledge_page_desc.clone(),
        ),
        TheHostSection::Capability => (
            text.the_host_section_capability.clone(),
            text.the_host_capability_page_desc.clone(),
        ),
        TheHostSection::Boundary => (
            text.the_host_section_boundary.clone(),
            text.the_host_boundary_page_desc.clone(),
        ),
    };
    let title_row = div()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .min_w_0()
        .child(
            div()
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(cx.theme().foreground)
                .child(title),
        );
    let mut header = div()
        .flex()
        .flex_row()
        .items_start()
        .justify_between()
        .gap_4()
        .child(
            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .min_w_0()
                .child(title_row)
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(subtitle),
                ),
        );
    match state.section {
        TheHostSection::Workbench => {
            // 开案 closes the CRUD loop for the owner: the dialog writes a
            // proposal through the host service, and the 需要你 queue owns the
            // approve/veto answer. Demo data cannot be written, so the button
            // is disabled until the first live snapshot lands.
            let open_view = view.clone();
            let open_case = Button::new("the-host-open-case")
                .debug_selector(|| "the-host-open-case".to_string())
                .label(text.the_host_open_case.clone())
                .small()
                .with_variant(ButtonVariant::Secondary)
                .disabled(!state.live)
                .on_click(move |_, window, cx| {
                    crate::shell::open_the_host_case_dialog(open_view.clone(), window, cx);
                });
            header = header.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .child(open_case)
                    .child(duty_control(state, view, text, "the-host-duty", cx)),
            );
        }
        TheHostSection::Boundary => {
            header = header.child(boundary_duty_control(state, view, text, cx));
        }
        TheHostSection::Overview | TheHostSection::Knowledge | TheHostSection::Capability => {}
    }
    header
}

/// The boundary header's stop controls: the same on-duty switch pair plus the
/// explicit one-click pause. One click sets `on_duty` false and synchronizes
/// the shell-local repair loop; the switch stays the resume path.
fn boundary_duty_control(
    state: &TheHostPageState,
    view: WeakEntity<ShellWindow>,
    text: &ShellText,
    cx: &App,
) -> gpui_kit::Div {
    let pause_view = view.clone();
    let pause = Button::new("the-host-boundary-pause")
        .label(text.the_host_boundary_pause.clone())
        .small()
        .with_variant(ButtonVariant::Danger)
        .disabled(!state.on_duty)
        .on_click(move |_, _, cx| {
            let Some(shell) = pause_view.upgrade() else {
                return;
            };
            shell.update(cx, |shell, cx| {
                shell.the_host.on_duty = false;
                // Same fixture-mode gate as the duty switch: the boundary
                // pause only reaches the runtime once the page is live.
                if shell.the_host.live {
                    if let Some(handle) = crate::runtime::runtime_handle() {
                        handle.set_the_host_on_duty(false);
                    }
                }
                cx.notify();
            });
        });
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap_3()
        .child(duty_control(
            state,
            view,
            text,
            "the-host-boundary-duty",
            cx,
        ))
        .child(
            div()
                .debug_selector(|| "the-host-boundary-pause".to_string())
                .child(pause),
        )
}

/// The overview status strip: on-duty switch, repair-loop tick, next pulse,
/// and the main-branch CI tri-state. Every value is a projection of the live
/// loop status or the last CI observation; a missing observation renders as
/// `Unknown` with its reason, never as green.
fn render_status_strip(
    state: &TheHostPageState,
    view: WeakEntity<ShellWindow>,
    text: &ShellText,
    cx: &App,
) -> gpui_kit::AnyElement {
    let separator = |cx: &App| {
        div()
            .flex_shrink_0()
            .w(px(1.))
            .h(px(16.))
            .bg(cx.theme().border)
    };
    let duty_color = if state.on_duty {
        cx.theme().success
    } else {
        cx.theme().muted_foreground
    };
    let duty = div()
        .debug_selector(|| "the-host-status-duty".to_string())
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .child(
            div()
                .flex_shrink_0()
                .size(px(7.))
                .rounded_full()
                .bg(duty_color),
        )
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(duty_color)
                .child(if state.on_duty {
                    text.the_host_duty_on.clone()
                } else {
                    text.the_host_duty_off.clone()
                }),
        );
    let tick = div()
        .debug_selector(|| "the-host-status-tick".to_string())
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(text.the_host_status_tick_label.clone()),
        )
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(cx.theme().foreground)
                .child(gpui_foundation::i18n::the_host_status_tick_value(
                    state.loop_status.tick_secs,
                    cx,
                )),
        )
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(text.the_host_status_tick_stop.clone()),
        )
        .children(state.loop_status.quiet_hold.then(|| {
            div()
                .debug_selector(|| "the-host-status-quiet-hold".to_string())
                .child(badge(
                    text.the_host_status_quiet_hold.clone(),
                    cx.theme().info,
                    cx,
                ))
        }));
    let (next_value, next_tone) = match next_pulse_at_ms(state.on_duty, state.loop_status) {
        Some(at_ms) => (
            crate::tasks::format_occurrence_datetime(at_ms),
            cx.theme().foreground,
        ),
        None if !state.on_duty => (
            text.the_host_status_next_paused.clone(),
            cx.theme().muted_foreground,
        ),
        None => (
            text.the_host_status_next_waiting.clone(),
            cx.theme().muted_foreground,
        ),
    };
    let next = div()
        .debug_selector(|| "the-host-status-next".to_string())
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(text.the_host_status_next.clone()),
        )
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(next_tone)
                .child(next_value),
        );
    let ci = {
        let (label, tone, message) = match state.main_ci.as_ref() {
            Some(signal) => (
                main_ci_label(signal.state, text).to_string(),
                main_ci_tone(signal.state).color(cx),
                signal
                    .message
                    .clone()
                    .unwrap_or_else(|| text.the_host_ci_ok.clone()),
            ),
            None => (
                text.the_host_ci_unknown.clone(),
                main_ci_tone(MainCiState::Unknown).color(cx),
                text.the_host_ci_waiting.clone(),
            ),
        };
        div()
            .debug_selector(|| "the-host-status-ci".to_string())
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .min_w_0()
            .child(
                div()
                    .flex_shrink_0()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(text.the_host_status_ci.clone()),
            )
            .child(
                div()
                    .debug_selector(|| "the-host-status-ci-value".to_string())
                    .flex_shrink_0()
                    .child(badge(label, tone, cx)),
            )
            .child(
                div()
                    .debug_selector(|| "the-host-status-ci-message".to_string())
                    .min_w_0()
                    .flex_shrink(1.)
                    .truncate()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(message),
            )
    };
    div()
        .debug_selector(|| "the-host-status-strip".to_string())
        .w_full()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_3()
        .px_4()
        .py_3()
        .bg(cx.theme().group_box)
        .border_1()
        .border_color(cx.theme().border)
        .rounded(cx.theme().radius_lg)
        .child(duty)
        .child(separator(cx))
        .child(tick)
        .child(separator(cx))
        .child(next)
        .child(separator(cx))
        .child(ci)
        .child(
            div()
                .debug_selector(|| "the-host-status-duty-switch".to_string())
                .ml_auto()
                .child(duty_switch(
                    view,
                    state.on_duty,
                    SharedString::from("the-host-status-duty-switch"),
                )),
        )
        .into_any_element()
}

/// One overview row that opens the case detail: the only real action the
/// contract supports until case CRUD lands with R1. The detail lives in the
/// workbench section, so the click switches there too.
fn case_open_row(
    case_id: String,
    view: WeakEntity<ShellWindow>,
    element_id: String,
    selector: String,
    divider: bool,
    body: gpui_kit::AnyElement,
    cx: &App,
) -> impl IntoElement {
    let open = div()
        .id(SharedString::from(element_id))
        .debug_selector(move || selector.clone())
        .cursor_pointer()
        .occlude()
        .hover(|style| style.bg(cx.theme().sidebar_accent))
        .on_click(move |_, _, cx| {
            let Some(shell) = view.upgrade() else {
                return;
            };
            let case_id = case_id.clone();
            shell.update(cx, |shell, cx| {
                shell.the_host.section = TheHostSection::Workbench;
                shell.the_host.selected_case = Some(case_id);
                cx.notify();
            });
        })
        .child(body);
    #[cfg(test)]
    let open = open.test_support();
    scene_card_row(divider, cx).child(open)
}

/// 进行中: every `active` case with its contract next action. The full board
/// stays one click away on the workbench tab.
fn render_now_card(
    state: &TheHostPageState,
    view: WeakEntity<ShellWindow>,
    text: &ShellText,
    cx: &App,
) -> gpui_kit::AnyElement {
    let active: Vec<&WorkCase> = state
        .snapshot
        .cases
        .iter()
        .filter(|case| case.state == WorkCaseState::Active)
        .collect();
    let mut card = scene_card("the-host-now", cx).child(scene_card_head(
        format!("{} ({})", text.the_host_now_title, active.len()),
        Some(text.the_host_now_desc.clone()),
        None,
        cx,
    ));
    if active.is_empty() {
        card = card.child(
            scene_card_row(false, cx)
                .debug_selector(|| "the-host-now-empty".to_string())
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(text.the_host_now_empty.clone()),
                ),
        );
    }
    for (index, case) in active.iter().enumerate() {
        // Who opened this case is a ledger fact, not page state: the
        // `created` event detail carries the actor. A subject-opened case
        // shows its provenance and the owner's veto stays one click away;
        // an owner-opened case says so and offers no veto.
        let provenance = case_opened_by(&case.id, &state.snapshot.recent_events);
        let mut body = div()
            .flex()
            .flex_col()
            .gap_1()
            .min_w_0()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(case.id.clone()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().foreground)
                            .child(case.title.clone()),
                    )
                    .child(div().flex_1())
                    .child(div().flex_shrink_0().child(badge(
                        case_state_label(case.state, text).to_string(),
                        case_state_tone(case.state).color(cx),
                        cx,
                    ))),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap_2()
                    .min_w_0()
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(text.the_host_case_next.clone()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .text_color(cx.theme().foreground)
                            .child(
                                case.next_action
                                    .clone()
                                    .unwrap_or_else(|| text.the_host_case_awaiting_owner.clone()),
                            ),
                    ),
            );
        if let Some(provenance) = provenance {
            let (origin_selector, origin_label, origin_tone) = match provenance {
                WorkCaseActor::Host => (
                    format!("the-host-now-origin-host-{}", case.id),
                    text.the_host_case_opened_by_host.clone(),
                    CaseStateTone::Warning.color(cx),
                ),
                WorkCaseActor::Owner => (
                    format!("the-host-now-origin-owner-{}", case.id),
                    text.the_host_case_opened_by_owner.clone(),
                    CaseStateTone::Muted.color(cx),
                ),
            };
            let mut meta = div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .min_w_0()
                .child(
                    div()
                        .debug_selector(move || origin_selector.clone())
                        .flex_shrink_0()
                        .child(badge(origin_label, origin_tone, cx)),
                );
            if provenance == WorkCaseActor::Host {
                // 自主开案留痕可否决: the subject opened this case on its own
                // and the ledger says so; the owner can stop it here.
                let veto_selector = format!("the-host-now-veto-{}", case.id);
                let veto_case_id = case.id.clone();
                let veto_view = view.clone();
                let live = state.live;
                meta = meta.child(
                    Button::new(SharedString::from(format!("the-host-now-veto-{}", case.id)))
                        .debug_selector(move || veto_selector.clone())
                        .label(text.the_host_need_veto.clone())
                        .small()
                        .with_variant(ButtonVariant::Danger)
                        .disabled(!live)
                        .on_click(move |_, _, cx| {
                            let Some(shell) = veto_view.upgrade() else {
                                return;
                            };
                            let case_id = veto_case_id.clone();
                            shell.update(cx, |shell, cx| {
                                shell.the_host.action_error = None;
                                if shell.the_host.live {
                                    if let Some(handle) = crate::runtime::runtime_handle() {
                                        handle
                                            .the_host_cancel_case(case_id, shell.event_tx.clone());
                                    }
                                }
                                cx.notify();
                            });
                            cx.stop_propagation();
                        }),
                );
            }
            body = body.child(meta);
        }
        card = card.child(case_open_row(
            case.id.clone(),
            view.clone(),
            format!("the-host-now-case-open-{}", case.id),
            format!("the-host-now-case-{}", case.id),
            index > 0,
            body.into_any_element(),
            cx,
        ));
    }
    card.into_any_element()
}

/// 需要你: the human-attention queue over the contract states that wait on a
/// person (review, blocked, proposed). Review rows carry their linked draft
/// PR as a real link; every row opens the case detail.
fn render_needs_card(
    state: &TheHostPageState,
    view: WeakEntity<ShellWindow>,
    text: &ShellText,
    cx: &App,
) -> gpui_kit::AnyElement {
    let rows = attention_cases(&state.snapshot.cases);
    let count = div()
        .debug_selector(|| "the-host-need-count".to_string())
        .child(badge(
            format!("{} {}", rows.len(), text.the_host_need_unit),
            CaseStateTone::Warning.color(cx),
            cx,
        ));
    let mut card = scene_card("the-host-needs", cx)
        .border_color(cx.theme().warning.opacity(0.45))
        .child(scene_card_head(
            text.the_host_need_title.clone(),
            Some(text.the_host_need_desc.clone()),
            Some(count.into_any_element()),
            cx,
        ));
    if rows.is_empty() {
        card = card.child(
            scene_card_row(false, cx)
                .debug_selector(|| "the-host-need-empty".to_string())
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(text.the_host_need_empty.clone()),
                ),
        );
    }
    for (index, (kind, case)) in rows.iter().enumerate() {
        let kind_selector = format!("the-host-need-kind-{}", case.id);
        let mut body = div()
            .flex()
            .flex_row()
            .items_start()
            .gap_3()
            .min_w_0()
            .child(
                div()
                    .debug_selector(move || kind_selector.clone())
                    .flex_shrink_0()
                    .child(badge(
                        kind.label(text).to_string(),
                        kind.tone().color(cx),
                        cx,
                    )),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(case.id.clone()),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(cx.theme().foreground)
                                    .child(case.title.clone()),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(
                                case.next_action
                                    .clone()
                                    .unwrap_or_else(|| text.the_host_case_awaiting_owner.clone()),
                            ),
                    ),
            );
        if *kind == AttentionKind::Review {
            if let Some(url) = case_pull_request_url(&case.id, &state.snapshot.recent_events) {
                let open = url.to_string();
                let label = url.to_string();
                let pr_selector = format!("the-host-need-pr-{}", case.id);
                body = body.child(
                    div()
                        .debug_selector(move || pr_selector.clone())
                        .flex_shrink_0()
                        .child(
                            div()
                                .id(SharedString::from(format!("the-host-need-pr-{}", case.id)))
                                .cursor_pointer()
                                .text_xs()
                                .text_color(cx.theme().info)
                                .truncate()
                                .hover(|style| style.underline())
                                .on_click(move |_, _, cx| {
                                    crate::markdown::open_external(&open);
                                    cx.stop_propagation();
                                })
                                .child(label),
                        ),
                );
            }
        }
        if *kind == AttentionKind::Proposal {
            // The owner's answer to a proposal: approve opens the case,
            // veto cancels it (`proposed -> cancelled (by owner)`). Both go
            // through the host service; the republished snapshot is the only
            // truth. Fixture mode disables them and the card footer says why.
            let live = state.live;
            let approve_selector = format!("the-host-need-approve-{}", case.id);
            let veto_selector = format!("the-host-need-veto-{}", case.id);
            let approve_case_id = case.id.clone();
            let veto_case_id = case.id.clone();
            let approve_view = view.clone();
            let veto_view = view.clone();
            body = body.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .flex_shrink_0()
                    .child(
                        Button::new(SharedString::from(format!(
                            "the-host-need-approve-{}",
                            case.id
                        )))
                        .debug_selector(move || approve_selector.clone())
                        .label(text.the_host_need_approve.clone())
                        .small()
                        .with_variant(ButtonVariant::Primary)
                        .disabled(!live)
                        .on_click(move |_, _, cx| {
                            let Some(shell) = approve_view.upgrade() else {
                                return;
                            };
                            let case_id = approve_case_id.clone();
                            shell.update(cx, |shell, cx| {
                                shell.the_host.action_error = None;
                                if shell.the_host.live {
                                    if let Some(handle) = crate::runtime::runtime_handle() {
                                        handle.the_host_approve_proposal(
                                            case_id,
                                            shell.event_tx.clone(),
                                        );
                                    }
                                }
                                cx.notify();
                            });
                            cx.stop_propagation();
                        }),
                    )
                    .child(
                        Button::new(SharedString::from(format!(
                            "the-host-need-veto-{}",
                            case.id
                        )))
                        .debug_selector(move || veto_selector.clone())
                        .label(text.the_host_need_veto.clone())
                        .small()
                        .with_variant(ButtonVariant::Ghost)
                        .disabled(!live)
                        .on_click(move |_, _, cx| {
                            let Some(shell) = veto_view.upgrade() else {
                                return;
                            };
                            let case_id = veto_case_id.clone();
                            shell.update(cx, |shell, cx| {
                                shell.the_host.action_error = None;
                                if shell.the_host.live {
                                    if let Some(handle) = crate::runtime::runtime_handle() {
                                        handle
                                            .the_host_cancel_case(case_id, shell.event_tx.clone());
                                    }
                                }
                                cx.notify();
                            });
                            cx.stop_propagation();
                        }),
                    ),
            );
        }
        card = card.child(case_open_row(
            case.id.clone(),
            view.clone(),
            format!("the-host-need-open-{}", case.id),
            format!("the-host-need-{}", case.id),
            index > 0,
            body.into_any_element(),
            cx,
        ));
    }
    if !state.live
        && rows
            .iter()
            .any(|(kind, _)| *kind == AttentionKind::Proposal)
    {
        // Demo data must not look actionable: the buttons above are disabled
        // and this line says why, instead of a click that silently no-ops.
        card = card.child(
            scene_card_row(true, cx)
                .debug_selector(|| "the-host-need-fixture-gate".to_string())
                .child(
                    div()
                        .px_4()
                        .py_2()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(text.the_host_need_fixture_gate.clone()),
                ),
        );
    }
    card.into_any_element()
}

/// 职责: the mandate record has no contract fields yet (v2 marks it R1), so
/// the card is an explicit dashed placeholder instead of invented goals and
/// metrics.
fn render_mandate_card(text: &ShellText, cx: &App) -> gpui_kit::AnyElement {
    let chip = div()
        .debug_selector(|| "the-host-mandate-r1".to_string())
        .flex_shrink_0()
        .px_1p5()
        .py_0p5()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border)
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(text.the_host_mandate_chip.clone());
    scene_card("the-host-mandate", cx)
        .border_dashed()
        .border_color(cx.theme().border)
        .child(scene_card_head(
            text.the_host_mandate_title.clone(),
            Some(text.the_host_mandate_desc.clone()),
            Some(chip.into_any_element()),
            cx,
        ))
        .into_any_element()
}

/// 节律: the managed standing orders (the subject's cron rhythm) with their
/// schedule reference, prompt, and the cron-side enable state. Read-only: the
/// workbench's orders card owns the toggles.
fn render_rhythm_card(
    state: &TheHostPageState,
    text: &ShellText,
    cx: &App,
) -> gpui_kit::AnyElement {
    let mut card = scene_card("the-host-rhythm", cx).child(scene_card_head(
        text.the_host_rhythm_title.clone(),
        Some(text.the_host_rhythm_desc.clone()),
        None,
        cx,
    ));
    if state.standing_orders.is_empty() {
        card = card.child(
            scene_card_row(false, cx)
                .debug_selector(|| "the-host-rhythm-empty".to_string())
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(text.the_host_rhythm_empty.clone()),
                ),
        );
    }
    for (index, order) in state.standing_orders.iter().enumerate() {
        // Enablement lives on the cron side; a job the map does not know is
        // an unknown state, not a running one.
        let enable_state = state
            .standing_order_enabled
            .get(&order.cron_job_id)
            .copied();
        let selector = format!("the-host-rhythm-{}", order.id);
        let state_suffix = match enable_state {
            Some(true) => "running",
            Some(false) => "paused",
            None => "unknown",
        };
        let state_selector = format!("the-host-rhythm-{state_suffix}-{}", order.id);
        let (label, tone) = match enable_state {
            Some(true) => (
                text.the_host_order_running.clone(),
                CaseStateTone::Success.color(cx),
            ),
            Some(false) => (
                text.the_host_order_paused.clone(),
                CaseStateTone::Muted.color(cx),
            ),
            None => (
                text.the_host_order_unknown.clone(),
                CaseStateTone::Warning.color(cx),
            ),
        };
        card = card.child(
            scene_card_row(index > 0, cx)
                .debug_selector(move || selector.clone())
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_3()
                        .min_w_0()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap_2()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .font_family(cx.theme().mono_font_family.clone())
                                                .text_sm()
                                                .text_color(cx.theme().foreground)
                                                .child(order.id.clone()),
                                        )
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(order.schedule_ref.clone()),
                                        ),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(order.prompt.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .debug_selector(move || state_selector.clone())
                                .child(badge(label, tone, cx)),
                        ),
                ),
        );
    }
    card.into_any_element()
}

/// The overview body: 进行中, 需要你, 职责, 节律 — the v2 duo's left and right
/// columns stacked in one column (the shell has no two-column page grid yet).
fn render_overview_body(
    state: &TheHostPageState,
    view: WeakEntity<ShellWindow>,
    text: &ShellText,
    cx: &App,
) -> gpui_kit::AnyElement {
    div()
        .debug_selector(|| "the-host-overview-body".to_string())
        .w_full()
        .flex()
        .flex_col()
        .gap_3()
        .child(render_now_card(state, view.clone(), text, cx))
        .child(render_needs_card(state, view.clone(), text, cx))
        .child(render_mandate_card(text, cx))
        .child(render_rhythm_card(state, text, cx))
        .into_any_element()
}

/// The page: the shared provenance banner plus the active section body. The
/// five sections are the sidebar nav destinations (M5 lifts the T4-T6 page
/// switch into the 主理人 THE-HOST nav group). The overview carries the loop
/// status strip and the human-attention surface; the workbench keeps the R0
/// board/detail and standing orders; knowledge projects the distilled claims
/// (T13); capability projects the built-in skill slots with their trust,
/// envelope, and eval facts (M4/D batch); the boundary owns the three semantic
/// zones, the danger-operation blacklist, the blacklist-hit audit stream, and
/// the subject's stop controls. Every section is a live projection now: the
/// provenance banner renders on all of them, and the last planned route page
/// retired with the capability graduation.
pub(crate) fn render_page(
    state: &TheHostPageState,
    view: WeakEntity<ShellWindow>,
    text: &ShellText,
    cx: &App,
) -> gpui_kit::AnyElement {
    let mut column = div()
        .w_full()
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .debug_selector(|| "the-host-page-content".to_string())
        .child(render_header(state, view.clone(), text, cx));
    // Loud provenance banner: live host projection once the service published
    // a snapshot, demo fixture before that. The page never passes fixture data
    // off as host history. Every section projects ledger- or contract-backed
    // facts now, so no section opts out of the banner.
    column = column.child(
        div()
            .debug_selector(|| "the-host-fixture-note".to_string())
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(if state.live {
                text.the_host_live_note.clone()
            } else {
                text.the_host_fixture_note.clone()
            }),
    );
    if let Some(error) = state.action_error.as_deref() {
        // A failed open/approve/veto: the ledger did not change, so the page
        // reports the failure instead of silently snapping back.
        column = column.child(
            div()
                .debug_selector(|| "the-host-action-error".to_string())
                .text_sm()
                .text_color(cx.theme().danger)
                .child(format!("{} {error}", text.the_host_action_failed)),
        );
    }

    match state.section {
        TheHostSection::Overview => {
            column = column
                .child(render_status_strip(state, view.clone(), text, cx))
                .child(render_overview_body(state, view, text, cx));
        }
        TheHostSection::Workbench => {
            // Board ↔ detail is a page-local switch (the v2 board-list ↔
            // case-detail pair): the header and provenance banner stay put,
            // the body swaps. A selection the live snapshot no longer carries
            // falls back to the board instead of a void.
            let detail_case = state
                .selected_case
                .as_deref()
                .and_then(|case_id| state.snapshot.cases.iter().find(|case| case.id == case_id));
            if let Some(case) = detail_case {
                column = column.child(render_case_detail(state, case, view, text, cx));
            } else {
                column = column.child(render_overview(state, text, cx));
                column = column.child(render_cases(state, view.clone(), text, cx));
                column = column.child(render_standing_orders(state, view, text, cx));
            }
        }
        TheHostSection::Knowledge => {
            column = column.child(render_knowledge(state, text, cx));
        }
        TheHostSection::Capability => {
            column = column.child(render_capability(state, view, text, cx));
        }
        TheHostSection::Boundary => {
            column = column.child(render_boundary_body(state, view, text, cx));
        }
    }

    column.into_any_element()
}

/// 知识: the R2 knowledge page (T13). Each claim renders its statement, the
/// provenance pointers it was distilled from, its confidence, and its review
/// state. The page invents nothing: an empty provenance list renders as a
/// missing-provenance line, an unscored claim says 未评分 instead of 0%, and
/// an empty base keeps the honest empty card. Before the first live snapshot
/// the embedded fixture renders under its own demo gate.
fn render_knowledge(state: &TheHostPageState, text: &ShellText, cx: &App) -> gpui_kit::AnyElement {
    let mut card = scene_card("the-host-knowledge", cx).child(scene_card_head(
        format!(
            "{} ({})",
            text.the_host_knowledge_claims_title,
            state.knowledge_claims.len()
        ),
        Some(text.the_host_knowledge_claims_desc.clone()),
        None,
        cx,
    ));
    if state.knowledge_claims.is_empty() {
        card = card.child(
            scene_card_row(false, cx)
                .debug_selector(|| "the-host-knowledge-empty".to_string())
                .gap_1()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cx.theme().foreground)
                        .child(text.the_host_knowledge_empty_title.clone()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(text.the_host_knowledge_empty_desc.clone()),
                ),
        );
    }
    for (index, claim) in state.knowledge_claims.iter().enumerate() {
        card = card.child(render_knowledge_claim(claim, index > 0, text, cx));
    }
    if !state.live {
        card = card.child(
            scene_card_row(true, cx)
                .debug_selector(|| "the-host-knowledge-fixture-gate".to_string())
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(text.the_host_knowledge_fixture_gate.clone()),
                ),
        );
    }
    card.into_any_element()
}

/// One claim row: statement, confidence and review badges, then the
/// provenance chips. The selectors carry the claim id so the frame pass can
/// point at one record.
fn render_knowledge_claim(
    claim: &KnowledgeClaim,
    divider: bool,
    text: &ShellText,
    cx: &App,
) -> gpui_kit::Div {
    let row_selector = format!("the-host-claim-{}", claim.id);
    // The selector names the rendered branch, so the frame/test pass can tell
    // an unscored badge from a scored one without reading pixels.
    let confidence_selector = match claim.confidence_pct() {
        Some(_) => format!("the-host-claim-confidence-{}", claim.id),
        None => format!("the-host-claim-confidence-unscored-{}", claim.id),
    };
    let review_selector = format!(
        "the-host-claim-review-{}-{}",
        claim.review_state.as_str(),
        claim.id
    );
    let (confidence_label, confidence_tone) = match claim.confidence_pct() {
        Some(pct) => (
            format!("{} {}%", text.the_host_knowledge_confidence_label, pct),
            cx.theme().info,
        ),
        // Absent confidence is unknown, not zero: the contract says readers
        // must not invent a value.
        None => (
            format!(
                "{} {}",
                text.the_host_knowledge_confidence_label,
                text.the_host_knowledge_confidence_unscored
            ),
            cx.theme().muted_foreground,
        ),
    };
    let mut row = scene_card_row(divider, cx)
        .debug_selector(move || row_selector.clone())
        .gap_2()
        .child(
            div()
                .flex()
                .flex_row()
                .items_start()
                .gap_2()
                .min_w_0()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .text_color(cx.theme().foreground)
                        .child(claim.statement.clone()),
                )
                .child(
                    div()
                        .debug_selector(move || confidence_selector.clone())
                        .child(badge(confidence_label, confidence_tone, cx)),
                )
                .child(
                    div()
                        .debug_selector(move || review_selector.clone())
                        .child(badge(
                            knowledge_review_label(claim.review_state, text).to_string(),
                            knowledge_review_tone(claim.review_state, cx),
                            cx,
                        )),
                ),
        );
    let sources_selector = format!("the-host-claim-sources-{}", claim.id);
    if claim.sources.is_empty() {
        // The tolerant parser accepts old records without provenance; the
        // page reports that gap instead of pretending the claim is grounded.
        let missing_selector = format!("the-host-claim-sources-missing-{}", claim.id);
        row = row.child(
            div()
                .debug_selector(move || missing_selector.clone())
                .text_xs()
                .text_color(cx.theme().warning)
                .child(text.the_host_knowledge_sources_missing.clone()),
        );
    } else {
        let mut sources = div()
            .debug_selector(move || sources_selector.clone())
            .flex()
            .flex_row()
            .items_center()
            .flex_wrap()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(text.the_host_knowledge_sources_label.clone()),
            );
        for source in &claim.sources {
            sources = sources.child(badge(
                format!(
                    "{} · {}",
                    knowledge_source_label(source.kind, text),
                    source.reference
                ),
                cx.theme().info,
                cx,
            ));
        }
        row = row.child(sources);
    }
    row
}

fn knowledge_review_label<'a>(state: KnowledgeReviewState, text: &'a ShellText) -> &'a str {
    match state {
        KnowledgeReviewState::Proposed => &text.the_host_knowledge_review_proposed,
        KnowledgeReviewState::Approved => &text.the_host_knowledge_review_approved,
        KnowledgeReviewState::Rejected => &text.the_host_knowledge_review_rejected,
    }
}

fn knowledge_review_tone(state: KnowledgeReviewState, cx: &App) -> gpui_kit::Hsla {
    match state {
        KnowledgeReviewState::Proposed => cx.theme().warning,
        KnowledgeReviewState::Approved => cx.theme().success,
        KnowledgeReviewState::Rejected => cx.theme().danger,
    }
}

fn knowledge_source_label<'a>(kind: KnowledgeSourceKind, text: &'a ShellText) -> &'a str {
    match kind {
        KnowledgeSourceKind::LedgerEvent => &text.the_host_knowledge_source_ledger_event,
        KnowledgeSourceKind::Session => &text.the_host_knowledge_source_session,
        KnowledgeSourceKind::Retro => &text.the_host_knowledge_source_retro,
    }
}

/// 能力: the R3 capability page (M4/D batch). Three read-only cards project
/// the capability contract: the V1 config template (a recorded product
/// decision, not contract data), the built-in skill slots with their
/// trust/envelope/eval facts, and the registration-gate state line. The page
/// invents nothing: the slot rows render exactly the service projection, the
/// eval badge stays "not built" instead of a fabricated score, and an empty
/// projection keeps the honest empty card. Before the first live snapshot the
/// embedded fixture renders under its own demo gate.
fn render_capability(
    state: &TheHostPageState,
    view: WeakEntity<ShellWindow>,
    text: &ShellText,
    cx: &App,
) -> gpui_kit::AnyElement {
    let mut column = div().flex().flex_col().gap_3();

    // 配置模板: the V1 scope decision (engineering only) as static product
    // facts — the same treatment as the boundary page's zone explanations.
    let template_card = scene_card("the-host-capability-template", cx)
        .child(scene_card_head(
            text.the_host_capability_template_title.clone(),
            Some(text.the_host_capability_template_desc.clone()),
            None,
            cx,
        ))
        .child(
            scene_card_row(false, cx)
                .debug_selector(|| "the-host-capability-template-engineering".to_string())
                .child(capability_row_labels(
                    text.the_host_capability_template_engineering.clone(),
                    text.the_host_capability_template_engineering_desc.clone(),
                    cx,
                ))
                .child(div().flex().justify_end().child(badge(
                    text.the_host_capability_template_in_use.clone(),
                    cx.theme().success,
                    cx,
                ))),
        )
        .child(
            scene_card_row(true, cx)
                .debug_selector(|| "the-host-capability-template-product".to_string())
                .child(capability_row_labels(
                    text.the_host_capability_template_product.clone(),
                    text.the_host_capability_template_product_desc.clone(),
                    cx,
                ))
                .child(div().flex().justify_end().child(badge(
                    text.the_host_capability_template_deferred.clone(),
                    cx.theme().muted_foreground,
                    cx,
                ))),
        );
    column = column.child(template_card);

    // 技能槽: one row per projected closure, badges naming their branch so
    // the frame pass can point at one fact. The one real destination that
    // exists today (the skills settings page) stays the card's action.
    let mut slots_card = scene_card("the-host-capability-slots", cx).child(scene_card_head(
        format!(
            "{} ({})",
            text.the_host_capability_slots_title,
            state.skill_slots.len()
        ),
        Some(text.the_host_capability_slots_desc.clone()),
        Some(open_skills_action(view, text).into_any_element()),
        cx,
    ));
    if state.skill_slots.is_empty() {
        slots_card = slots_card.child(
            scene_card_row(false, cx)
                .debug_selector(|| "the-host-capability-empty".to_string())
                .gap_1()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cx.theme().foreground)
                        .child(text.the_host_capability_empty_title.clone()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(text.the_host_capability_empty_desc.clone()),
                ),
        );
    }
    for (index, slot) in state.skill_slots.iter().enumerate() {
        slots_card = slots_card.child(render_skill_slot(slot, index > 0, text, cx));
    }
    if !state.live {
        slots_card = slots_card.child(
            scene_card_row(true, cx)
                .debug_selector(|| "the-host-capability-fixture-gate".to_string())
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(text.the_host_capability_fixture_gate.clone()),
                ),
        );
    }
    column = column.child(slots_card);

    // 注册门禁: the five-step state line. The built-in closures ship with the
    // binary and never register dynamically, so steps ①-④ are the standing
    // facts; step ⑤ (sandbox smoke + eval) has no mechanism yet and renders
    // in the warning tone instead of pretending a gate ran.
    let gate_steps = [
        (text.the_host_capability_gate_step_1.clone(), true),
        (text.the_host_capability_gate_step_2.clone(), true),
        (text.the_host_capability_gate_step_3.clone(), true),
        (text.the_host_capability_gate_step_4.clone(), true),
        (text.the_host_capability_gate_step_5.clone(), false),
    ];
    let mut gate_row = div().flex().flex_row().flex_wrap().gap_2();
    for (step, (label, hit)) in gate_steps.iter().enumerate() {
        gate_row = gate_row.child(
            div()
                .debug_selector(|| format!("the-host-capability-gate-step-{}", step + 1))
                .child(badge(
                    label.clone(),
                    if *hit {
                        cx.theme().success
                    } else {
                        cx.theme().warning
                    },
                    cx,
                )),
        );
    }
    let gate_card = scene_card("the-host-capability-gate", cx)
        .child(scene_card_head(
            text.the_host_capability_gate_title.clone(),
            None,
            None,
            cx,
        ))
        .child(scene_card_row(false, cx).child(gate_row))
        .child(
            scene_card_row(true, cx).child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(text.the_host_capability_gate_note.clone()),
            ),
        );
    column = column.child(gate_card);

    column.into_any_element()
}

/// The skills-settings destination: the one real write surface the
/// capability page has always pointed at, kept from the route-card days.
fn open_skills_action(view: WeakEntity<ShellWindow>, text: &ShellText) -> Button {
    Button::new("the-host-capability-open-skills")
        .debug_selector(|| "the-host-capability-open-skills".to_string())
        .label(text.the_host_capability_open_skills.clone())
        .small()
        .with_variant(ButtonVariant::Secondary)
        .on_click(move |_, window, cx| {
            let Some(shell) = view.upgrade() else {
                return;
            };
            shell.update(cx, |shell, cx| {
                shell.open_settings_entry(crate::settings::SettingsEntry::Skills, window, cx);
            });
        })
}

/// A skill-slot row: contract name and fact summary, then the badge line
/// (kind, trust, envelope, eval). Selectors carry the closure id and the
/// rendered branch, so tests and frames can point at one fact of one slot.
fn render_skill_slot(slot: &SkillSlot, divider: bool, text: &ShellText, cx: &App) -> gpui_kit::Div {
    let id = slot.id.clone();
    // Selector strings are built eagerly and cloned into their closures: the
    // four badge selectors share the slot id, and a moved `String` cannot be
    // formatted twice.
    let kind_selector = format!("the-host-slot-kind-{}-{id}", slot.kind.as_str());
    let trust_selector = format!("the-host-slot-trust-{}-{id}", slot.trust.as_str());
    let envelope_selector = format!("the-host-slot-envelope-{}-{id}", slot.envelope.as_str());
    let eval_selector = format!("the-host-slot-eval-{}-{id}", slot.eval.as_str());
    let badges = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .gap_1p5()
        .child(
            div()
                .debug_selector(move || kind_selector.clone())
                .child(badge(
                    skill_kind_label(slot.kind, text),
                    cx.theme().info,
                    cx,
                )),
        )
        .child(
            div()
                .debug_selector(move || trust_selector.clone())
                .child(badge(
                    skill_trust_label(slot.trust, text),
                    trust_tone(slot.trust, cx),
                    cx,
                )),
        )
        .child(
            div()
                .debug_selector(move || envelope_selector.clone())
                .child(badge(
                    skill_envelope_label(slot.envelope, text),
                    cx.theme().muted_foreground,
                    cx,
                )),
        )
        .child(
            div()
                .debug_selector(move || eval_selector.clone())
                .child(badge(
                    skill_eval_label(slot.eval, text),
                    cx.theme().warning,
                    cx,
                )),
        );
    scene_card_row(divider, cx)
        .debug_selector(move || format!("the-host-slot-{}", slot.id))
        .gap_1()
        .child(capability_row_labels(
            slot.name.clone(),
            slot.summary.clone(),
            cx,
        ))
        .child(badges)
}

/// Left lane of a template/slot row: the bold name over the muted fact line.
fn capability_row_labels(name: String, summary: String, cx: &App) -> gpui_kit::Div {
    div()
        .flex()
        .flex_col()
        .gap_0p5()
        .min_w_0()
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(cx.theme().foreground)
                .child(name),
        )
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(summary),
        )
}

fn skill_kind_label(kind: SkillKind, text: &ShellText) -> String {
    match kind {
        SkillKind::Builtin => text.the_host_skill_kind_builtin.clone(),
        SkillKind::Adapter => text.the_host_skill_kind_adapter.clone(),
    }
}

fn skill_trust_label(trust: SkillTrust, text: &ShellText) -> String {
    match trust {
        SkillTrust::Verified => text.the_host_skill_trust_verified.clone(),
        SkillTrust::PendingGate => text.the_host_skill_trust_pending_gate.clone(),
    }
}

fn trust_tone(trust: SkillTrust, cx: &App) -> gpui_kit::Hsla {
    match trust {
        SkillTrust::Verified => cx.theme().success,
        // An unverified slot must read as not-yet-gated, never as trusted.
        SkillTrust::PendingGate => cx.theme().warning,
    }
}

fn skill_envelope_label(envelope: SkillEnvelope, text: &ShellText) -> String {
    match envelope {
        SkillEnvelope::FreeZone => text.the_host_skill_envelope_free_zone.clone(),
        SkillEnvelope::ReadOnly => text.the_host_skill_envelope_read_only.clone(),
    }
}

fn skill_eval_label(eval: SkillEval, text: &ShellText) -> String {
    match eval {
        SkillEval::NotBuilt => text.the_host_skill_eval_not_built.clone(),
    }
}

fn render_overview(state: &TheHostPageState, text: &ShellText, cx: &App) -> gpui_kit::AnyElement {
    let counts = state.snapshot.counts;
    let metric = |value: usize, label: &str| {
        div()
            .flex()
            .flex_col()
            .gap_0p5()
            .min_w(px(96.))
            .child(
                div()
                    .text_2xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(cx.theme().foreground)
                    .child(value.to_string()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(label.to_string()),
            )
    };
    let metrics = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .gap_6()
        .px_4()
        .pb_4()
        .child(metric(counts.total_cases, &text.the_host_count_total))
        .child(metric(counts.open_cases, &text.the_host_count_open))
        .child(metric(counts.active_cases, &text.the_host_count_active))
        .child(metric(counts.blocked_cases, &text.the_host_count_blocked))
        .child(metric(
            counts.cases_awaiting_verification,
            &text.the_host_count_awaiting,
        ));

    scene_card("the-host-overview", cx)
        .child(scene_card_head(
            text.the_host_overview_title.clone(),
            Some(text.the_host_overview_desc.clone()),
            None,
            cx,
        ))
        .child(metrics)
        .into_any_element()
}

fn render_cases(
    state: &TheHostPageState,
    view: WeakEntity<ShellWindow>,
    text: &ShellText,
    cx: &App,
) -> gpui_kit::AnyElement {
    let mut card = scene_card("the-host-cases", cx)
        .child(scene_card_head(
            format!(
                "{} ({})",
                text.the_host_cases_title,
                state.snapshot.cases.len()
            ),
            Some(text.the_host_cases_desc.clone()),
            None,
            cx,
        ))
        // The rows are the detail entry; the hint keeps that discoverable
        // without inventing a toolbar (the v2 board's click-to-open hint).
        .child(
            div()
                .debug_selector(|| "the-host-cases-hint".to_string())
                .px_4()
                .pb_2()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(text.the_host_cases_hint.clone()),
        );
    if state.snapshot.cases.is_empty() {
        // The live ledger starts at zero cases; an explicit row keeps "(0)"
        // from reading as a broken list.
        card = card.child(
            scene_card_row(false, cx)
                .debug_selector(|| "the-host-cases-empty".to_string())
                .child(
                    div()
                        .px_4()
                        .py_1()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(text.the_host_cases_empty.clone()),
                ),
        );
    }
    for (index, case) in state.snapshot.cases.iter().enumerate() {
        let selector = format!("the-host-case-{}", case.id);
        let badge_tone = case_state_tone(case.state).color(cx);
        let verification = CaseVerification::of(case);
        let (verification_label, verification_tone) = match verification {
            CaseVerification::Verified => {
                (text.the_host_verify_verified.clone(), cx.theme().success)
            }
            CaseVerification::NeedsVerification => {
                (text.the_host_verify_needs.clone(), cx.theme().warning)
            }
            CaseVerification::Unverified => (
                text.the_host_verify_pending.clone(),
                cx.theme().muted_foreground,
            ),
        };

        let id_selector = format!("the-host-case-id-{}", case.id);
        let state_selector = format!("the-host-case-state-{}", case.id);
        let next_selector = format!("the-host-case-next-{}", case.id);
        let verify_selector = format!("the-host-case-verify-{}", case.id);
        let pr_selector = format!("the-host-case-pr-{}", case.id);
        let runs_selector = format!("the-host-case-runs-{}", case.id);
        let order_selector = format!("the-host-case-order-{}", case.id);
        let updated_selector = format!("the-host-case-updated-{}", case.id);
        let open_selector = format!("the-host-case-open-{}", case.id);
        let open_case_id = case.id.clone();
        let open_view = view.clone();

        // A terminal case no longer waits on anyone: it reports its outcome
        // instead of a next action (the v2 board's 结果 row).
        let (next_label, next_text) = if case.state.is_terminal() {
            (
                text.the_host_case_outcome.clone(),
                case.outcome
                    .clone()
                    .unwrap_or_else(|| text.the_host_case_outcome_none.clone()),
            )
        } else {
            (
                text.the_host_case_next.clone(),
                case.next_action
                    .clone()
                    .unwrap_or_else(|| text.the_host_case_awaiting_owner.clone()),
            )
        };
        let runs_text = if case.run_ids.is_empty() {
            text.the_host_case_runs_none.clone()
        } else {
            case.run_ids.join(" · ")
        };
        let updated_text = crate::tasks::format_occurrence_datetime(case.updated_at_ms);
        let body = div()
            .id(SharedString::from(format!(
                "the-host-case-open-{}",
                case.id
            )))
            .debug_selector(move || open_selector.clone())
            .cursor_pointer()
            .occlude()
            .hover(|style| style.bg(cx.theme().sidebar_accent))
            .on_click(move |_, _window, cx| {
                let Some(shell) = open_view.upgrade() else {
                    return;
                };
                let case_id = open_case_id.clone();
                shell.update(cx, |shell, cx| {
                    shell.the_host.selected_case = Some(case_id);
                    cx.notify();
                });
            })
            .flex()
            .flex_col()
            .gap_1()
            .min_w_0()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(
                        div()
                            .debug_selector(move || id_selector.clone())
                            .flex_shrink_0()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(case.id.clone()),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().foreground)
                            .truncate()
                            .child(case.title.clone()),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .debug_selector(move || state_selector.clone())
                            .child(badge(
                                case_state_label(case.state, text).to_string(),
                                badge_tone,
                                cx,
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap_2()
                    .min_w_0()
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(next_label),
                    )
                    .child(
                        div()
                            .debug_selector(move || next_selector.clone())
                            .min_w_0()
                            .text_sm()
                            .text_color(cx.theme().foreground)
                            .truncate()
                            .child(next_text),
                    ),
            )
            // Contract meta row: verification, PR, runs, standing-order link,
            // updated time. Planned-but-unlanded fields (P0/P1 priority,
            // budget, mandate ownership) stay off the card — a chip the
            // ledger cannot back is a lie, not a placeholder (PLAN 字段纪律).
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .flex_shrink_0()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(text.the_host_case_verify.clone()),
                            )
                            .child(
                                div()
                                    .debug_selector(move || verify_selector.clone())
                                    .child(badge(verification_label, verification_tone, cx)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .min_w_0()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(text.the_host_case_pr.clone()),
                            )
                            .child(
                                match case_pull_request_url(&case.id, &state.snapshot.recent_events)
                                {
                                    Some(url) => {
                                        let open = url.to_string();
                                        let label = url.to_string();
                                        div()
                                            .id(SharedString::from(format!("the-host-pr-{index}")))
                                            .debug_selector(move || pr_selector.clone())
                                            .min_w_0()
                                            .cursor_pointer()
                                            .text_xs()
                                            .text_color(cx.theme().info)
                                            .truncate()
                                            .hover(|style| style.underline())
                                            .on_click(move |_, _window, cx| {
                                                crate::markdown::open_external(&open);
                                                cx.stop_propagation();
                                            })
                                            .child(label)
                                            .into_any_element()
                                    }
                                    None => {
                                        // The snapshot carries only the newest
                                        // ledger events. "Not created" is a
                                        // fact only when this case has any
                                        // event in the visible tail; a case
                                        // silent in the tail has no PR fact
                                        // either way.
                                        let offtail = !case_has_visible_events(
                                            &case.id,
                                            &state.snapshot.recent_events,
                                        );
                                        div()
                                            .debug_selector(move || pr_selector.clone())
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(if offtail {
                                                text.the_host_case_pr_offtail.clone()
                                            } else {
                                                text.the_host_case_pr_none.clone()
                                            })
                                            .into_any_element()
                                    }
                                },
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .flex_shrink_0()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(text.the_host_case_runs.clone()),
                            )
                            .child(if case.run_ids.is_empty() {
                                div()
                                    .debug_selector(move || runs_selector.clone())
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(runs_text)
                                    .into_any_element()
                            } else {
                                div()
                                    .debug_selector(move || runs_selector.clone())
                                    .text_xs()
                                    .text_color(cx.theme().foreground)
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .truncate()
                                    .child(runs_text)
                                    .into_any_element()
                            }),
                    )
                    .children(case.standing_order_id.as_ref().map(|order_id| {
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .flex_shrink_0()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(text.the_host_case_order.clone()),
                            )
                            .child(
                                div()
                                    .debug_selector(move || order_selector.clone())
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .child(order_id.clone()),
                            )
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .flex_shrink_0()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(text.the_host_case_updated.clone()),
                            )
                            .child(
                                div()
                                    .debug_selector(move || updated_selector.clone())
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(updated_text),
                            ),
                    ),
            );

        #[cfg(test)]
        let body = body.test_support();

        card = card.child(
            scene_card_row(index > 0, cx)
                .debug_selector(move || selector.clone())
                .child(body),
        );
    }
    card.into_any_element()
}

/// The case detail body (v2 case-detail): lifecycle strip, closure
/// conditions and work items, the event timeline, and the run/standing-order
/// association card. The page header, provenance banner, and duty control
/// stay above it, so the detail keeps the same live/fixture caveat.
fn render_case_detail(
    state: &TheHostPageState,
    case: &WorkCase,
    view: WeakEntity<ShellWindow>,
    text: &ShellText,
    cx: &App,
) -> gpui_kit::AnyElement {
    div()
        .debug_selector(|| "the-host-case-detail".to_string())
        .w_full()
        .flex()
        .flex_col()
        .gap_3()
        .child(render_detail_head(case, view, text, cx))
        .child(render_lifecycle(case, text, cx))
        .child(render_work_items(case, text, cx))
        .child(render_timeline(state, case, text, cx))
        .child(render_runs(state, case, text, cx))
        .into_any_element()
}

fn render_detail_head(
    case: &WorkCase,
    view: WeakEntity<ShellWindow>,
    text: &ShellText,
    cx: &App,
) -> gpui_kit::Div {
    let back_view = view;
    let back = div()
        .id("the-host-detail-back")
        .debug_selector(|| "the-host-detail-back".to_string())
        .cursor_pointer()
        .text_sm()
        .text_color(cx.theme().info)
        .hover(|style| style.underline())
        .on_click(move |_, _window, cx| {
            let Some(shell) = back_view.upgrade() else {
                return;
            };
            shell.update(cx, |shell, cx| {
                shell.the_host.selected_case = None;
                cx.notify();
            });
        })
        .child(text.the_host_detail_back.clone());
    #[cfg(test)]
    let back = back.test_support();
    let state_tone = case_state_tone(case.state).color(cx);
    div()
        .debug_selector(|| "the-host-case-detail-head".to_string())
        .w_full()
        .flex()
        .flex_col()
        .gap_2()
        .child(back)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .min_w_0()
                .child(
                    div()
                        .debug_selector(|| "the-host-case-detail-id".to_string())
                        .flex_shrink_0()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(case.id.clone()),
                )
                .child(
                    div()
                        .debug_selector(|| "the-host-case-detail-title".to_string())
                        .min_w_0()
                        .truncate()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(cx.theme().foreground)
                        .child(case.title.clone()),
                )
                .child(
                    div()
                        .debug_selector(|| "the-host-case-detail-state".to_string())
                        .flex_shrink_0()
                        .child(badge(
                            case_state_label(case.state, text).to_string(),
                            state_tone,
                            cx,
                        )),
                ),
        )
}

/// One state chip on the lifecycle strip: `Current` carries the state's own
/// tone, `Hit` is outlined, `Future` stays muted. All seven contract states
/// render; the strip never invents READY/FAILED.
fn lifecycle_chip(
    state: WorkCaseState,
    mark: LifecycleMark,
    text: &ShellText,
    cx: &App,
) -> gpui_kit::Div {
    let selector = format!("the-host-detail-lifecycle-{}", state.as_str());
    let label = case_state_label(state, text).to_string();
    let tone = case_state_tone(state).color(cx);
    let chip = div()
        .debug_selector(move || selector.clone())
        .flex_shrink_0()
        .px_2()
        .py_0p5()
        .rounded(cx.theme().radius)
        .text_xs();
    match mark {
        LifecycleMark::Current => chip
            .bg(tone.opacity(0.14))
            .text_color(tone)
            .font_weight(FontWeight::MEDIUM),
        LifecycleMark::Hit => chip
            .border_1()
            .border_color(cx.theme().border)
            .text_color(cx.theme().foreground),
        LifecycleMark::Future => chip.text_color(cx.theme().muted_foreground),
    }
    .child(label)
}

fn render_lifecycle(case: &WorkCase, text: &ShellText, cx: &App) -> gpui_kit::AnyElement {
    use WorkCaseState::{Active, Archived, Closed, Proposed, Review};
    const MAIN_PATH: [WorkCaseState; 5] = [Proposed, Active, Review, Closed, Archived];
    let lifecycle = case_lifecycle(case.state);
    let mut flow = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_1()
        .px_4()
        .pb_3();
    for (index, state) in MAIN_PATH.iter().enumerate() {
        if index > 0 {
            flow = flow.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("→"),
            );
        }
        flow = flow.child(lifecycle_chip(*state, lifecycle.main[index], text, cx));
    }
    let bypass = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_1()
        .px_4()
        .pb_4()
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(text.the_host_detail_bypass.clone()),
        )
        .child(lifecycle_chip(
            WorkCaseState::Blocked,
            lifecycle.blocked,
            text,
            cx,
        ))
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child("·"),
        )
        .child(lifecycle_chip(
            WorkCaseState::Cancelled,
            lifecycle.cancelled,
            text,
            cx,
        ));
    scene_card("the-host-detail-lifecycle", cx)
        .child(scene_card_head(
            text.the_host_detail_lifecycle_title.clone(),
            Some(format!(
                "{} {} · {} {}",
                text.the_host_detail_created,
                crate::tasks::format_occurrence_datetime(case.created_at_ms),
                text.the_host_detail_revision,
                case.revision
            )),
            None,
            cx,
        ))
        .child(flow)
        .child(bypass)
        .into_any_element()
}

fn render_work_items(case: &WorkCase, text: &ShellText, cx: &App) -> gpui_kit::AnyElement {
    let mut card =
        scene_card("the-host-detail-items", cx)
            .child(scene_card_head(
                text.the_host_detail_items_title.clone(),
                Some(text.the_host_detail_items_desc.clone()),
                None,
                cx,
            ))
            // The closure condition: what closing the case must make true.
            .child(
                scene_card_row(false, cx)
                    .debug_selector(|| "the-host-detail-outcome".to_string())
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_start()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(text.the_host_case_outcome.clone()),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .text_sm()
                                    .text_color(cx.theme().foreground)
                                    .child(case.outcome.clone().unwrap_or_else(|| {
                                        text.the_host_case_outcome_none.clone()
                                    })),
                            ),
                    ),
            );
    if case.work_items.is_empty() {
        card = card.child(
            scene_card_row(true, cx)
                .debug_selector(|| "the-host-detail-items-empty".to_string())
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(text.the_host_detail_items_empty.clone()),
                ),
        );
    }
    for (index, item) in case.work_items.iter().enumerate() {
        let selector = format!("the-host-detail-item-{}", item.id);
        let tone = work_item_state_tone(item.state).color(cx);
        let label = work_item_state_label(item.state, text).to_string();
        let acceptance = item.acceptance.as_ref().map(|command| {
            div()
                .font_family(cx.theme().mono_font_family.clone())
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(gpui_foundation::i18n::the_host_work_item_acceptance(
                    command, cx,
                ))
        });
        let verified_at = item.verified_at_ms.map(|at_ms| {
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(crate::tasks::format_occurrence_datetime(at_ms))
        });
        card = card.child(
            scene_card_row(true, cx)
                .debug_selector(move || selector.clone())
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap_3()
                        .min_w_0()
                        .child(
                            div()
                                .flex_shrink_0()
                                .w(px(20.))
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child((index + 1).to_string()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(cx.theme().foreground)
                                        .child(item.title.clone()),
                                )
                                .children(acceptance),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .flex_col()
                                .items_end()
                                .gap_0p5()
                                .child(badge(label, tone, cx))
                                .children(verified_at),
                        ),
                ),
        );
    }
    card.into_any_element()
}

/// The case's own timeline: only events carrying this case id, newest first,
/// one badge per contract kind. The detail renders the event payload the
/// ledger stored — it never synthesizes prose the events do not carry.
fn render_timeline(
    state: &TheHostPageState,
    case: &WorkCase,
    text: &ShellText,
    cx: &App,
) -> gpui_kit::AnyElement {
    let timeline = case_timeline_events(&case.id, &state.snapshot.recent_events);
    let mut card = scene_card("the-host-detail-timeline", cx)
        .child(scene_card_head(
            text.the_host_detail_timeline_title.clone(),
            Some(text.the_host_detail_timeline_desc.clone()),
            None,
            cx,
        ))
        .child(
            div()
                .debug_selector(|| "the-host-detail-timeline-body".to_string())
                .flex()
                .flex_col(),
        );
    if timeline.is_empty() {
        // The snapshot's tail is capped: this case being silent inside a
        // non-empty tail means its events fell off the tail, not that the
        // case never had events.
        let offtail = !state.snapshot.recent_events.is_empty();
        card = card.child(
            scene_card_row(false, cx)
                .debug_selector(|| "the-host-detail-timeline-empty".to_string())
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(if offtail {
                            text.the_host_detail_timeline_offtail.clone()
                        } else {
                            text.the_host_detail_timeline_empty.clone()
                        }),
                ),
        );
    }
    for (index, event) in timeline.iter().enumerate() {
        let selector = format!("the-host-detail-event-{}", event.id);
        let tone = event_kind_tone(event.kind).color(cx);
        let kind_label = event_kind_label(event.kind, text).to_string();
        let wire_kind = event.kind.as_str().to_string();
        let run_chip = event.run_id.as_ref().map(|run_id| {
            div()
                .font_family(cx.theme().mono_font_family.clone())
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(run_id.clone())
        });
        let is_pr_link = event.kind == WorkCaseEventKind::PullRequestLinked
            && event
                .detail
                .as_deref()
                .is_some_and(|detail| detail.starts_with("http"));
        let body = match (&event.detail, is_pr_link) {
            (Some(detail), true) => {
                let open = detail.clone();
                let label = detail.clone();
                let pr_selector = format!("the-host-detail-pr-{}", event.id);
                div()
                    .id(SharedString::from(format!(
                        "the-host-detail-pr-{}",
                        event.id
                    )))
                    .debug_selector(move || pr_selector.clone())
                    .cursor_pointer()
                    .min_w_0()
                    .text_sm()
                    .text_color(cx.theme().info)
                    .truncate()
                    .hover(|style| style.underline())
                    .on_click(move |_, _window, cx| {
                        crate::markdown::open_external(&open);
                        cx.stop_propagation();
                    })
                    .child(label)
                    .into_any_element()
            }
            (Some(detail), false) => div()
                .min_w_0()
                .text_sm()
                .text_color(cx.theme().foreground)
                .child(detail.clone())
                .into_any_element(),
            (None, _) => {
                // The meta row already carries the wire kind; a detail-less
                // event renders no duplicated body text.
                div().into_any_element()
            }
        };
        let meta = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(
                div()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(wire_kind),
            )
            .children(run_chip.map(|chip| {
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("·"),
                    )
                    .child(chip)
            }));
        card = card.child(
            scene_card_row(index > 0, cx)
                .debug_selector(move || selector.clone())
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap_3()
                        .min_w_0()
                        .child(
                            div()
                                .flex_shrink_0()
                                .w(px(84.))
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(crate::tasks::format_occurrence_datetime(event.at_ms)),
                        )
                        .child(div().flex_shrink_0().child(badge(kind_label, tone, cx)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(body)
                                .child(meta),
                        ),
                ),
        );
    }
    card.into_any_element()
}

/// Runs and standing-order association: every run id the case carries (newest
/// last in the contract, newest first here) with how many of the case's
/// events name it, plus the standing order that keeps producing runs. The
/// run-scene jump lands with M3; this card only projects the contract facts.
fn render_runs(
    state: &TheHostPageState,
    case: &WorkCase,
    text: &ShellText,
    cx: &App,
) -> gpui_kit::AnyElement {
    let timeline = case_timeline_events(&case.id, &state.snapshot.recent_events);
    let mut card = scene_card("the-host-detail-runs", cx).child(scene_card_head(
        text.the_host_detail_runs_title.clone(),
        Some(text.the_host_detail_runs_desc.clone()),
        None,
        cx,
    ));
    if case.run_ids.is_empty() {
        card = card.child(
            scene_card_row(false, cx)
                .debug_selector(|| "the-host-detail-runs-empty".to_string())
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(text.the_host_detail_runs_empty.clone()),
                ),
        );
    }
    for (index, run_id) in case.run_ids.iter().rev().enumerate() {
        let selector = format!("the-host-detail-run-{run_id}");
        let event_count = timeline
            .iter()
            .filter(|event| event.run_id.as_deref() == Some(run_id.as_str()))
            .count();
        card = card.child(
            scene_card_row(index > 0, cx)
                .debug_selector(move || selector.clone())
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_3()
                        .min_w_0()
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_sm()
                                .text_color(cx.theme().foreground)
                                .child(run_id.clone()),
                        )
                        .child(div().flex_1())
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                // The count comes from the snapshot's capped
                                // tail; the copy names the window instead of
                                // implying the case's full event count.
                                .child(gpui_foundation::i18n::the_host_detail_runs_events_in_tail(
                                    event_count,
                                    cx,
                                )),
                        ),
                ),
        );
    }
    // The standing-order row is the association target of
    // WorkCase.standingOrderId; enablement comes from the cron-side map, and
    // the schedule/prompt from the registry record when it synced.
    let order_row = match case.standing_order_id.as_deref() {
        Some(order_id) => {
            let order = state
                .standing_orders
                .iter()
                .find(|order| order.id == order_id);
            let (schedule, prompt, enabled) = match order {
                Some(order) => {
                    // A cron-side miss stays None: unknown is not running.
                    let enabled = state
                        .standing_order_enabled
                        .get(&order.cron_job_id)
                        .copied();
                    (
                        Some(order.schedule_ref.clone()),
                        Some(order.prompt.clone()),
                        enabled,
                    )
                }
                None => (None, None, None),
            };
            let enabled_label = match enabled {
                Some(true) => Some((
                    text.the_host_order_running.clone(),
                    CaseStateTone::Success.color(cx),
                )),
                Some(false) => Some((
                    text.the_host_order_paused.clone(),
                    CaseStateTone::Muted.color(cx),
                )),
                None => None,
            };
            scene_card_row(!case.run_ids.is_empty(), cx)
                .debug_selector(|| "the-host-detail-order".to_string())
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_3()
                        .min_w_0()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap_2()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(text.the_host_case_order.clone()),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .font_family(cx.theme().mono_font_family.clone())
                                                .text_sm()
                                                .text_color(cx.theme().foreground)
                                                .child(order_id.to_string()),
                                        )
                                        .children(schedule.map(|schedule| {
                                            div()
                                                .min_w_0()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .truncate()
                                                .child(schedule)
                                        })),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(prompt.unwrap_or_else(|| {
                                            text.the_host_detail_order_missing.clone()
                                        })),
                                ),
                        )
                        .children(enabled_label.map(|(label, tone)| {
                            div().flex_shrink_0().child(badge(label, tone, cx))
                        })),
                )
        }
        None => scene_card_row(!case.run_ids.is_empty(), cx)
            .debug_selector(|| "the-host-detail-order-none".to_string())
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(text.the_host_detail_order_none.clone()),
            ),
    };
    card.child(order_row).into_any_element()
}

fn render_standing_orders(
    state: &TheHostPageState,
    view: WeakEntity<ShellWindow>,
    text: &ShellText,
    cx: &App,
) -> gpui_kit::AnyElement {
    let mut card = scene_card("the-host-orders", cx).child(scene_card_head(
        format!(
            "{} ({})",
            text.the_host_orders_title,
            state.standing_orders.len()
        ),
        Some(text.the_host_orders_desc.clone()),
        None,
        cx,
    ));
    if state.standing_orders.is_empty() {
        card = card.child(
            scene_card_row(false, cx)
                .debug_selector(|| "the-host-orders-empty".to_string())
                .child(
                    div()
                        .px_4()
                        .py_1()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(text.the_host_orders_empty.clone()),
                ),
        );
    }
    for (index, order) in state.standing_orders.iter().enumerate() {
        // The switch is an actuator, not a display: without a cron-side
        // truth it defaults on, and a write to a missing job fails loudly
        // and re-syncs, so no invented state is displayed here.
        let enabled = state
            .standing_order_enabled
            .get(&order.cron_job_id)
            .copied()
            .unwrap_or(true);
        let toggle_view = view.clone();
        let job_id = order.cron_job_id.clone();
        let toggle_selector = format!("the-host-order-toggle-{}", order.id);
        let record_selector = format!("the-host-order-record-{}", order.id);
        let meta = format!(
            "{} · {} · {} {}",
            order.id, order.schedule_ref, text.the_host_orders_case, order.case_id
        );
        card = card.child(
            scene_card_row(index > 0, cx)
                .debug_selector(move || record_selector.clone())
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_3()
                        .min_w_0()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(if enabled {
                                            cx.theme().foreground
                                        } else {
                                            cx.theme().muted_foreground
                                        })
                                        .truncate()
                                        .child(order.prompt.clone()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .truncate()
                                        .child(meta),
                                ),
                        )
                        .child(
                            div().debug_selector(move || toggle_selector.clone()).child(
                                Switch::new(SharedString::from(format!(
                                    "the-host-order-toggle-{}",
                                    order.cron_job_id
                                )))
                                .checked(enabled)
                                .on_click(
                                    move |checked: &bool, _window, cx| {
                                        let Some(shell) = toggle_view.upgrade() else {
                                            return;
                                        };
                                        let next = *checked;
                                        let job_id = job_id.clone();
                                        shell.update(cx, |shell, cx| {
                                            let live = shell.the_host.live;
                                            shell
                                                .the_host
                                                .standing_order_enabled
                                                .insert(job_id.clone(), next);
                                            if live {
                                                // Live mode: the switch is the
                                                // managed cron job's enable
                                                // state, not a page-local flag.
                                                if let Some(handle) =
                                                    crate::runtime::runtime_handle()
                                                {
                                                    handle.set_the_host_standing_order_enabled(
                                                        job_id.clone(),
                                                        next,
                                                        shell.event_tx.clone(),
                                                    );
                                                }
                                            }
                                            cx.notify();
                                        });
                                    },
                                ),
                            ),
                        ),
                ),
        );
    }
    card.into_any_element()
}

/// Entry counts by contract kind: (command, path, external action). The
/// boundary card's head badges read this instead of hardcoding the split.
pub(crate) fn blacklist_kind_counts(entries: &[BlacklistEntry]) -> (usize, usize, usize) {
    let count = |kind: BlacklistKind| entries.iter().filter(|entry| entry.kind == kind).count();
    (
        count(BlacklistKind::Command),
        count(BlacklistKind::Path),
        count(BlacklistKind::ExternalAction),
    )
}

fn render_blacklist(state: &TheHostPageState, text: &ShellText, cx: &App) -> gpui_kit::AnyElement {
    let (commands, paths, external) = blacklist_kind_counts(&state.blacklist);
    let kind_badge =
        |label: &str, count: usize| badge(format!("{label} {count}"), cx.theme().danger, cx);
    let counts = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_1()
        .child(kind_badge(
            blacklist_kind_label(BlacklistKind::Command, text),
            commands,
        ))
        .child(kind_badge(
            blacklist_kind_label(BlacklistKind::Path, text),
            paths,
        ))
        .child(kind_badge(
            blacklist_kind_label(BlacklistKind::ExternalAction, text),
            external,
        ));
    let mut card = scene_card("the-host-blacklist", cx)
        .child(scene_card_head(
            format!(
                "{} ({})",
                text.the_host_blacklist_title,
                state.blacklist.len()
            ),
            Some(text.the_host_blacklist_desc.clone()),
            Some(counts.into_any_element()),
            cx,
        ))
        .child(
            div()
                .debug_selector(|| "the-host-blacklist-body".to_string())
                .flex()
                .flex_col(),
        );
    for (index, entry) in state.blacklist.iter().enumerate() {
        let selector = format!("the-host-blacklist-entry-{index}");
        card = card.child(
            scene_card_row(index > 0, cx)
                .debug_selector(move || selector.clone())
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap_3()
                        .min_w_0()
                        .child(div().flex_shrink_0().w(px(64.)).child(badge(
                            blacklist_kind_label(entry.kind, text).to_string(),
                            cx.theme().danger,
                            cx,
                        )))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_xs()
                                        .text_color(cx.theme().foreground)
                                        .truncate()
                                        .child(entry.pattern.clone()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .truncate()
                                        .child(entry.reason.clone()),
                                ),
                        ),
                ),
        );
    }
    card.into_any_element()
}

/// The boundary page body: the three semantic zones (11-29 decision copy),
/// the moved-in danger-operation blacklist, the ledger event tail as the audit
/// stream (lane badges + 导出), and the budget/quiet-hours card.
fn render_boundary_body(
    state: &TheHostPageState,
    view: WeakEntity<ShellWindow>,
    text: &ShellText,
    cx: &App,
) -> gpui_kit::AnyElement {
    div()
        .debug_selector(|| "the-host-boundary-body".to_string())
        .w_full()
        .flex()
        .flex_col()
        .gap_3()
        .child(render_zones(text, cx))
        .child(render_blacklist(state, text, cx))
        .child(render_audit_stream(state, view.clone(), text, cx))
        .child(render_budget_card(state, view, text, cx))
        .into_any_element()
}

/// One zone column's copy, borrowed from [`ShellText`].
struct ZoneCopy<'a> {
    id: &'static str,
    title: &'a str,
    badge_text: &'a str,
    desc: &'a str,
    items: [&'a str; 4],
    tone: CaseStateTone,
}

/// The three boundary zones in the v2 order. The copy is the 11-29 decision
/// semantics (report = after-the-fact notice, no pre-approval); the contract
/// carries no zone data, so the card invents no per-zone state.
fn boundary_zones(text: &ShellText) -> [ZoneCopy<'_>; 3] {
    [
        ZoneCopy {
            id: "free",
            title: &text.the_host_zone_free,
            badge_text: &text.the_host_zone_free_badge,
            desc: &text.the_host_zone_free_desc,
            items: [
                &text.the_host_zone_free_item_1,
                &text.the_host_zone_free_item_2,
                &text.the_host_zone_free_item_3,
                &text.the_host_zone_free_item_4,
            ],
            tone: CaseStateTone::Success,
        },
        ZoneCopy {
            id: "report",
            title: &text.the_host_zone_report,
            badge_text: &text.the_host_zone_report_badge,
            desc: &text.the_host_zone_report_desc,
            items: [
                &text.the_host_zone_report_item_1,
                &text.the_host_zone_report_item_2,
                &text.the_host_zone_report_item_3,
                &text.the_host_zone_report_item_4,
            ],
            tone: CaseStateTone::Warning,
        },
        ZoneCopy {
            id: "forbid",
            title: &text.the_host_zone_forbid,
            badge_text: &text.the_host_zone_forbid_badge,
            desc: &text.the_host_zone_forbid_desc,
            items: [
                &text.the_host_zone_forbid_item_1,
                &text.the_host_zone_forbid_item_2,
                &text.the_host_zone_forbid_item_3,
                &text.the_host_zone_forbid_item_4,
            ],
            tone: CaseStateTone::Danger,
        },
    ]
}

fn render_zones(text: &ShellText, cx: &App) -> gpui_kit::AnyElement {
    let mut body = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_start()
        .gap_4()
        .px_4()
        .pb_4();
    for zone in boundary_zones(text) {
        let selector = format!("the-host-zone-{}", zone.id);
        let tone = zone.tone.color(cx);
        let mut items = div().flex().flex_col().gap_1();
        for item in zone.items {
            items = items.child(
                div()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap_2()
                    .min_w_0()
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("·"),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(item.to_string()),
                    ),
            );
        }
        body = body.child(
            div()
                .debug_selector(move || selector.clone())
                .flex_1()
                .min_w(px(220.))
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().foreground)
                                .child(zone.title.to_string()),
                        )
                        .child(badge(zone.badge_text.to_string(), tone, cx)),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(zone.desc.to_string()),
                )
                .child(items),
        );
    }
    scene_card("the-host-zones", cx)
        .child(scene_card_head(
            text.the_host_zones_title.clone(),
            Some(text.the_host_zones_desc.clone()),
            None,
            cx,
        ))
        .child(body)
        .into_any_element()
}

/// How many ledger events the audit stream shows. The snapshot already caps
/// its tail at the contract limit; the page keeps the visible slice shorter so
/// the safety page stays scannable.
const AUDIT_STREAM_LIMIT: usize = 20;

/// Which governance lane an audited action belongs to. Derived from the event
/// itself — the eight contract kinds and the audit-note detail prefixes carry
/// the category, so no new contract field is needed (R4 E batch).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AuditCategory {
    /// A blacklist hit: the hard stop and its audit number.
    Blacklist,
    /// A permission decision that denied or cancelled a tool call (R5).
    Permission,
    /// An owner decision ("(by owner)" / "opened by owner"): done, reported.
    Report,
    /// A host-side action (loop transitions, verifier stamps, budget facts).
    Host,
}

impl AuditCategory {
    fn label(self, text: &ShellText) -> &str {
        match self {
            AuditCategory::Blacklist => &text.the_host_audit_cat_blacklist,
            AuditCategory::Permission => &text.the_host_audit_cat_permission,
            AuditCategory::Report => &text.the_host_audit_cat_report,
            AuditCategory::Host => &text.the_host_audit_cat_host,
        }
    }

    fn tone(self) -> CaseStateTone {
        match self {
            AuditCategory::Blacklist => CaseStateTone::Danger,
            AuditCategory::Permission => CaseStateTone::Warning,
            AuditCategory::Report => CaseStateTone::Info,
            AuditCategory::Host => CaseStateTone::Muted,
        }
    }

    fn selector(self) -> &'static str {
        match self {
            AuditCategory::Blacklist => "the-host-audit-cat-blacklist",
            AuditCategory::Permission => "the-host-audit-cat-permission",
            AuditCategory::Report => "the-host-audit-cat-report",
            AuditCategory::Host => "the-host-audit-cat-host",
        }
    }
}

/// The governance lane of one ledger event. Owner attribution is read from
/// the same detail suffixes the ledger already writes ("(by owner)",
/// "opened by owner"); everything else is a host-side action, and a
/// blacklist hit is always the hard-stop lane.
fn audit_category(event: &WorkCaseEvent) -> AuditCategory {
    if event.kind == WorkCaseEventKind::BlacklistHit {
        return AuditCategory::Blacklist;
    }
    let detail = event.detail.as_deref().unwrap_or("");
    if detail.starts_with("permission denied: ") || detail.starts_with("permission cancelled: ") {
        AuditCategory::Permission
    } else if detail.contains("(by owner)") || detail.contains("opened by owner") {
        AuditCategory::Report
    } else {
        AuditCategory::Host
    }
}

/// The audit stream: the ledger's newest-first event tail. Every row is a
/// fact ("事件即审计") tagged with its governance lane; a `blacklist_hit` row
/// additionally names the entry's audit number — the event id the core audit
/// wrote (`evt_xxxx`). The 导出 button dumps the uncapped ledger to a JSONL
/// file in Downloads (live only).
fn render_audit_stream(
    state: &TheHostPageState,
    view: WeakEntity<ShellWindow>,
    text: &ShellText,
    cx: &App,
) -> gpui_kit::AnyElement {
    let events: Vec<&WorkCaseEvent> = state
        .snapshot
        .recent_events
        .iter()
        .take(AUDIT_STREAM_LIMIT)
        .collect();
    let export_view = view.clone();
    let export_button = Button::new("the-host-audit-export")
        .debug_selector(|| "the-host-audit-export".to_string())
        .label(text.the_host_audit_export.clone())
        .small()
        .disabled(!state.live)
        .on_click(move |_, _, cx| {
            let Some(shell) = export_view.upgrade() else {
                return;
            };
            shell.update(cx, |shell, cx| {
                shell.the_host.action_error = None;
                if let Some(handle) = crate::runtime::runtime_handle() {
                    handle.the_host_export_audit(shell.event_tx.clone());
                }
                cx.notify();
            });
        });
    let mut tags = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_1()
        .child(export_button);
    for category in [
        AuditCategory::Blacklist,
        AuditCategory::Permission,
        AuditCategory::Report,
        AuditCategory::Host,
    ] {
        tags = tags.child(badge(
            category.label(text).to_string(),
            category.tone().color(cx),
            cx,
        ));
    }
    let card = scene_card("the-host-audit", cx).child(scene_card_head(
        format!("{} ({})", text.the_host_audit_title, events.len()),
        Some(text.the_host_audit_desc.clone()),
        Some(tags.into_any_element()),
        cx,
    ));
    let mut rows = div()
        .debug_selector(|| "the-host-audit-body".to_string())
        .flex()
        .flex_col();
    if events.is_empty() {
        rows = rows.child(
            scene_card_row(false, cx)
                .debug_selector(|| "the-host-audit-empty".to_string())
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(text.the_host_audit_empty.clone()),
                ),
        );
    } else if !state.live {
        rows = rows.child(
            scene_card_row(false, cx)
                .debug_selector(|| "the-host-audit-fixture-gate".to_string())
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(text.the_host_audit_fixture_gate.clone()),
                ),
        );
    }
    if let Some(path) = state.exported_path.as_ref() {
        let path_text = path.clone();
        rows = rows.child(
            scene_card_row(false, cx)
                .debug_selector(|| "the-host-audit-exported".to_string())
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().info)
                                .child(text.the_host_audit_exported.clone()),
                        )
                        .child(
                            div()
                                .debug_selector(|| "the-host-audit-exported-path".to_string())
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .truncate()
                                .child(path_text),
                        ),
                ),
        );
    }
    for (index, event) in events.iter().enumerate() {
        let selector = format!("the-host-audit-{}", event.id);
        let tone = event_kind_tone(event.kind).color(cx);
        let kind_label = event_kind_label(event.kind, text).to_string();
        let hit = event.kind == WorkCaseEventKind::BlacklistHit;
        let category = audit_category(event);
        // The lane badge is scoped per event: several rows share a lane, and
        // duplicate debug ids crash the accessibility audit in debug builds.
        let cat_selector = format!("{}-{}", category.selector(), event.id);
        let cat_label = category.label(text).to_string();
        let cat_tone = category.tone().color(cx);
        let mut meta = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(
                div()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(event.case_id.clone()),
            );
        if let Some(run_id) = event.run_id.as_ref() {
            meta = meta
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("·"),
                )
                .child(
                    div()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(run_id.clone()),
                );
        }
        if hit {
            let audit_id = event.id.clone();
            meta = meta
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("·"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(text.the_host_audit_number.clone()),
                )
                .child(
                    div()
                        .debug_selector(move || format!("the-host-audit-number-{audit_id}"))
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(format!("#{}", event.id)),
                );
        }
        let body = match event.detail.as_deref() {
            Some(detail) => div()
                .min_w_0()
                .text_sm()
                .text_color(cx.theme().foreground)
                .child(detail.to_string())
                .into_any_element(),
            None => div()
                .min_w_0()
                .font_family(cx.theme().mono_font_family.clone())
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(event.kind.as_str().to_string())
                .into_any_element(),
        };
        rows = rows.child(
            scene_card_row(index > 0, cx)
                .debug_selector(move || selector.clone())
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap_3()
                        .min_w_0()
                        .child(
                            div()
                                .flex_shrink_0()
                                .w(px(84.))
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(crate::tasks::format_occurrence_datetime(event.at_ms)),
                        )
                        .child(div().flex_shrink_0().child(badge(kind_label, tone, cx)))
                        .child(
                            div()
                                .debug_selector(move || cat_selector.clone())
                                .flex_shrink_0()
                                .child(badge(cat_label, cat_tone, cx)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(body)
                                .child(meta),
                        ),
                ),
        );
    }
    card.child(rows).into_any_element()
}

/// One case's advisory budget facts: usage is the number of runs attributed
/// to the case (the service's derivation, not a stored counter) and status is
/// the contract's own threshold math. Cases without a budget are absent from
/// the projection — no budget is not a zero budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CaseBudgetFacts<'a> {
    pub case_id: &'a str,
    pub title: &'a str,
    pub max_turns: u32,
    pub warn_at_pct: u8,
    pub used_turns: u32,
    pub used_pct: u32,
    pub status: CaseBudgetStatus,
    pub enforce: bool,
}

/// Projects the snapshot's budgeted cases in snapshot order (newest-updated
/// first). Pure so the card's derivation is unit-testable without a frame; the
/// component test pins the rendered selectors on the same facts.
pub(crate) fn case_budget_facts(cases: &[WorkCase]) -> Vec<CaseBudgetFacts<'_>> {
    cases
        .iter()
        .filter_map(|case| {
            let budget = case.budget.as_ref()?;
            let used_turns = case.run_ids.len() as u32;
            Some(CaseBudgetFacts {
                case_id: case.id.as_str(),
                title: case.title.as_str(),
                max_turns: budget.max_turns,
                warn_at_pct: budget.warn_at_pct,
                used_turns,
                used_pct: budget.used_pct(used_turns),
                status: budget.status(used_turns),
                enforce: budget.enforce,
            })
        })
        .collect()
}

/// "23:00" for minute 1380; 1440 (midnight of the next day) renders "24:00".
fn quiet_hhmm(minute: u32) -> String {
    format!("{:02}:{:02}", minute / 60, minute % 60)
}

/// The quiet-window row of the budget card, real since R4 F batch: the
/// effective window (stored value, else the behavioral default), its on/off
/// state, the storage honesty note, and the live-gated enable switch.
fn render_quiet_row(
    state: &TheHostPageState,
    view: WeakEntity<ShellWindow>,
    text: &ShellText,
    cx: &App,
) -> gpui_kit::AnyElement {
    let stored = state.snapshot.quiet_window.clone();
    let effective = stored
        .clone()
        .unwrap_or(openbitfun_product_domains::the_host::TheHostQuietWindow::default_window());
    let window_text = format!(
        "{}–{}",
        quiet_hhmm(effective.start_minute),
        quiet_hhmm(effective.end_minute)
    );
    let (state_text, state_tone) = if effective.enabled {
        (
            text.the_host_budget_quiet_enabled.clone(),
            cx.theme().success,
        )
    } else {
        (
            text.the_host_budget_quiet_disabled.clone(),
            cx.theme().muted_foreground,
        )
    };
    let switch_view = view.clone();
    // The quiet switch has its own write path (settings.json + snapshot
    // republish), unlike the duty switch which only pauses loop ticks.
    let switch =
        gpui_kit::component::switch::Switch::new(SharedString::from("the-host-quiet-switch"))
            .checked(effective.enabled)
            .on_click(move |checked: &bool, _window, cx| {
                let Some(shell) = switch_view.upgrade() else {
                    return;
                };
                let next = *checked;
                shell.update(cx, |shell, cx| {
                    // Before the first live snapshot the fixture banner owns
                    // the page; the switch stays inert instead of writing
                    // demo settings anywhere.
                    if shell.the_host.live {
                        if let Some(handle) = crate::runtime::runtime_handle() {
                            handle.the_host_set_quiet_window(next, shell.event_tx.clone());
                        }
                    }
                    cx.notify();
                });
            });
    scene_card_row(true, cx)
        .debug_selector(|| "the-host-quiet-row".to_string())
        .child(
            div()
                .flex()
                .flex_row()
                .items_start()
                .justify_between()
                .gap_4()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().foreground)
                                .child(text.the_host_budget_quiet.clone()),
                        )
                        .child(
                            div()
                                .debug_selector(|| "the-host-quiet-value".to_string())
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_sm()
                                        .text_color(cx.theme().foreground)
                                        .child(window_text),
                                )
                                .child(div().text_sm().text_color(state_tone).child(state_text)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(if stored.is_some() {
                                    text.the_host_budget_quiet_stored.clone()
                                } else {
                                    text.the_host_budget_quiet_default_note.clone()
                                }),
                        ),
                )
                .child(div().flex_shrink_0().child(switch)),
        )
        .into_any_element()
}

/// The boundary budget card: each case that carries a budget renders its
/// usage (attributed runs), allowance, threshold, and advisory status; cases
/// without a budget are counted, never drawn as zero usage. Below the rows the
/// card projects the contract's default threshold — the value new budgets
/// start from — while quiet hours stay an explicit plan note (not contracted).
fn render_budget_card(
    state: &TheHostPageState,
    view: WeakEntity<ShellWindow>,
    text: &ShellText,
    cx: &App,
) -> gpui_kit::AnyElement {
    let facts = case_budget_facts(&state.snapshot.cases);
    let unbudgeted = state.snapshot.cases.len() - facts.len();

    let row =
        |label: &str, value: &str, divider: bool, extra: Option<gpui_kit::AnyElement>, cx: &App| {
            scene_card_row(divider, cx).child(
                div()
                    .flex()
                    .flex_row()
                    .items_start()
                    .justify_between()
                    .gap_4()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(cx.theme().foreground)
                                    .child(label.to_string()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(value.to_string()),
                            ),
                    )
                    .children(extra),
            )
        };

    let mut card = scene_card("the-host-budget", cx).child(scene_card_head(
        text.the_host_budget_title.clone(),
        Some(text.the_host_budget_desc.clone()),
        Some(
            badge(
                text.the_host_budget_warn_only.clone(),
                cx.theme().warning,
                cx,
            )
            .into_any_element(),
        ),
        cx,
    ));

    if facts.is_empty() {
        card = card.child(
            scene_card_row(false, cx)
                .debug_selector(|| "the-host-budget-empty".to_string())
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(text.the_host_budget_empty.clone()),
                ),
        );
    }
    for (index, fact) in facts.iter().enumerate() {
        let case_selector = format!("the-host-budget-case-{}", fact.case_id);
        let usage_selector = format!("the-host-budget-usage-{}", fact.case_id);
        let threshold_selector = format!("the-host-budget-threshold-{}", fact.case_id);
        let status_selector = format!("the-host-budget-status-{}", fact.case_id);
        let mode_selector = format!("the-host-budget-mode-{}", fact.case_id);
        let (mode_label, mode_tone) = if fact.enforce {
            (text.the_host_budget_enforce.clone(), CaseStateTone::Danger)
        } else {
            (
                text.the_host_budget_warn_only.clone(),
                CaseStateTone::Warning,
            )
        };
        // The enforce switch rewrites the case's own budget with the flag
        // flipped (same allowance and threshold). Before the first live
        // snapshot the fixture banner owns the page; the switch stays inert
        // instead of writing demo budgets anywhere.
        let switch_selector = format!("the-host-budget-enforce-switch-{}", fact.case_id);
        let switch_view = view.clone();
        let switch_case_id = fact.case_id.to_string();
        let (switch_max_turns, switch_warn_at_pct) = (fact.max_turns, fact.warn_at_pct);
        let enforce_switch =
            gpui_kit::component::switch::Switch::new(SharedString::from(switch_selector.clone()))
                .checked(fact.enforce)
                .on_click(move |checked: &bool, _window, cx| {
                    let Some(shell) = switch_view.upgrade() else {
                        return;
                    };
                    let next = *checked;
                    let case_id = switch_case_id.clone();
                    shell.update(cx, |shell, cx| {
                        if shell.the_host.live {
                            if let Some(handle) = crate::runtime::runtime_handle() {
                                handle.the_host_set_case_budget(
                                    case_id,
                                    switch_max_turns,
                                    switch_warn_at_pct,
                                    next,
                                    shell.event_tx.clone(),
                                );
                            }
                        }
                        cx.notify();
                    });
                });
        let (status_label, status_tone) = match fact.status {
            CaseBudgetStatus::Within => (
                text.the_host_budget_status_within.clone(),
                CaseStateTone::Success,
            ),
            CaseBudgetStatus::Warning => (
                text.the_host_budget_status_warning.clone(),
                CaseStateTone::Warning,
            ),
            CaseBudgetStatus::Exceeded => (
                text.the_host_budget_status_exceeded.clone(),
                CaseStateTone::Danger,
            ),
        };
        card = card.child(
            scene_card_row(index > 0, cx)
                .debug_selector(move || case_selector.clone())
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_start()
                        .justify_between()
                        .gap_4()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap_2()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .font_family(cx.theme().mono_font_family.clone())
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(fact.case_id.to_string()),
                                        )
                                        .child(
                                            div()
                                                .min_w_0()
                                                .text_sm()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(cx.theme().foreground)
                                                .truncate()
                                                .child(fact.title.to_string()),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .flex_wrap()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .debug_selector(move || usage_selector.clone())
                                                .text_xs()
                                                .text_color(cx.theme().foreground)
                                                .child(format!(
                                                    "{}/{} {} · {}%",
                                                    fact.used_turns,
                                                    fact.max_turns,
                                                    text.the_host_budget_turns_unit,
                                                    fact.used_pct
                                                )),
                                        )
                                        .child(
                                            div()
                                                .debug_selector(move || threshold_selector.clone())
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(format!(
                                                    "{} {}%",
                                                    text.the_host_budget_threshold,
                                                    fact.warn_at_pct
                                                )),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .debug_selector(move || mode_selector.clone())
                                        .child(badge(mode_label, mode_tone.color(cx), cx)),
                                )
                                .child(
                                    div()
                                        .debug_selector(move || status_selector.clone())
                                        .child(badge(status_label, status_tone.color(cx), cx)),
                                )
                                .child(
                                    div()
                                        .debug_selector(move || switch_selector.clone())
                                        .child(enforce_switch),
                                ),
                        ),
                ),
        );
    }

    if !facts.is_empty() && unbudgeted > 0 {
        card = card.child(
            scene_card_row(true, cx)
                .debug_selector(|| "the-host-budget-unbudgeted".to_string())
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_4()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().foreground)
                                .child(text.the_host_budget_unbudgeted.clone()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!(
                                    "{} {}",
                                    unbudgeted, text.the_host_budget_case_unit
                                )),
                        ),
                ),
        );
    }

    card
        // The writable threshold policy is not contracted yet, so the card
        // projects the contract default and says where a case's own value
        // wins instead of inventing a shell-local setting.
        .child(
            scene_card_row(true, cx)
                .debug_selector(|| "the-host-budget-default-threshold".to_string())
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_start()
                        .justify_between()
                        .gap_4()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(cx.theme().foreground)
                                        .child(text.the_host_budget_default_threshold.clone()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(text.the_host_budget_default_threshold_note.clone()),
                                ),
                        )
                        .child(
                            div()
                                .debug_selector(|| {
                                    "the-host-budget-default-threshold-value".to_string()
                                })
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_sm()
                                .text_color(cx.theme().foreground)
                                .child(format!("{}%", CASE_BUDGET_DEFAULT_WARN_AT_PCT)),
                        ),
                ),
        )
        .child(render_quiet_row(state, view, text, cx))
        .child(row(
            &text.the_host_budget_stop,
            &text.the_host_budget_stop_value,
            true,
            Some(
                badge(
                    text.the_host_budget_available.clone(),
                    cx.theme().success,
                    cx,
                )
                .into_any_element(),
            ),
            cx,
        ))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use openbitfun_product_domains::the_host::CaseBudget;

    #[test]
    fn fixture_parses_the_contract_wire_shape() {
        let state = TheHostPageState::default();
        assert_eq!(state.snapshot.counts.total_cases, 6);
        assert_eq!(state.snapshot.counts.open_cases, 5);
        assert_eq!(state.snapshot.counts.cases_awaiting_verification, 1);
        assert_eq!(state.snapshot.cases.len(), 6);
        // The snapshot keeps the read model's newest-updated-first order.
        let ids: Vec<&str> = state
            .snapshot
            .cases
            .iter()
            .map(|case| case.id.as_str())
            .collect();
        assert_eq!(
            ids,
            [
                "CASE-0007",
                "CASE-0008",
                "CASE-0004",
                "CASE-0006",
                "CASE-0005",
                "CASE-0003"
            ]
        );
        assert_eq!(state.snapshot.cases[0].state, WorkCaseState::Active);
        assert_eq!(
            state.snapshot.cases[0].work_items[1].state,
            WorkItemState::NeedsVerification
        );
        // Every case carries the updated-time source the meta column renders.
        assert!(state
            .snapshot
            .cases
            .iter()
            .all(|case| case.updated_at_ms > 0));
        // The standing-order chip reads the contract's own linkage field.
        assert_eq!(
            state.snapshot.cases[0].standing_order_id.as_deref(),
            Some("so-main-red")
        );
        assert_eq!(state.snapshot.cases[3].standing_order_id, None);
        // The fixture exercises in-flight and terminal badge tones alike.
        assert_eq!(state.snapshot.cases[2].state, WorkCaseState::Proposed);
        assert_eq!(state.snapshot.cases[5].state, WorkCaseState::Closed);
        assert!(state.snapshot.recent_events.iter().any(|event| {
            event.kind == WorkCaseEventKind::PullRequestLinked && event.case_id == "CASE-0006"
        }));
        // The second review case supplies the attention queue's second PR
        // review row (v2: proposal + blocked + two PR reviews).
        assert!(state.snapshot.recent_events.iter().any(|event| {
            event.kind == WorkCaseEventKind::PullRequestLinked
                && event.case_id == "CASE-0008"
                && event
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail.ends_with("/pull/3820"))
        }));
        // The fixture exercises every one of the eight contract event kinds, so
        // the detail timeline has a badge for each without inventing rows
        // (e-15 seeds the E-batch audit-note lane, e-16 the R5 permission lane).
        assert_eq!(state.snapshot.recent_events.len(), 16);
        let kinds: std::collections::BTreeSet<&str> = state
            .snapshot
            .recent_events
            .iter()
            .map(|event| event.kind.as_str())
            .collect();
        assert_eq!(
            kinds,
            [
                "created",
                "state_changed",
                "run_linked",
                "item_verified",
                "item_failed",
                "blacklist_hit",
                "pull_request_linked",
                "note",
            ]
            .into_iter()
            .collect()
        );
        assert_eq!(state.standing_orders.len(), 2);
        assert_eq!(state.blacklist.len(), 17);
        // The fixture status strip carries a real tri-state signal and a tick
        // clock; the section opens on the overview.
        let ci = state.main_ci.as_ref().expect("fixture carries a CI signal");
        assert_eq!(ci.state, MainCiState::Red);
        assert_eq!(state.loop_status.tick_secs, 60);
        assert!(state.loop_status.last_tick_at_ms.is_some());
        assert_eq!(state.section, TheHostSection::Overview);
        // T4 fixture sync: opening/approving details carry the actor suffix the
        // new open path writes, and run-scoped events carry the subject
        // identity (explicit `unhashed`, never a fabricated hash).
        assert_eq!(
            case_opened_by("CASE-0007", &state.snapshot.recent_events),
            Some(WorkCaseActor::Host)
        );
        assert_eq!(
            case_opened_by("CASE-0004", &state.snapshot.recent_events),
            Some(WorkCaseActor::Owner)
        );
        assert_eq!(
            case_opened_by("CASE-0005", &state.snapshot.recent_events),
            None
        );
        assert!(state.snapshot.recent_events.iter().any(|event| {
            event
                .identity
                .as_ref()
                .is_some_and(|identity| identity.version == 1 && identity.focus_hash == "unhashed")
        }));
        assert!(state
            .snapshot
            .recent_events
            .iter()
            .any(|event| event.detail.as_deref() == Some("proposed -> active (by host)")));
    }

    #[test]
    fn case_lifecycle_marks_the_contract_path_and_bypass() {
        use LifecycleMark::{Current, Future, Hit};
        let lifecycle = case_lifecycle(WorkCaseState::Proposed);
        assert_eq!(lifecycle.main, [Current, Future, Future, Future, Future]);
        assert_eq!((lifecycle.blocked, lifecycle.cancelled), (Future, Future));

        let lifecycle = case_lifecycle(WorkCaseState::Active);
        assert_eq!(lifecycle.main, [Hit, Current, Future, Future, Future]);

        // Blocked is an Active pause: Active reads as hit, Blocked current.
        let lifecycle = case_lifecycle(WorkCaseState::Blocked);
        assert_eq!(lifecycle.main, [Hit, Hit, Future, Future, Future]);
        assert_eq!(lifecycle.blocked, Current);
        assert_eq!(lifecycle.cancelled, Future);

        let lifecycle = case_lifecycle(WorkCaseState::Review);
        assert_eq!(lifecycle.main, [Hit, Hit, Current, Future, Future]);

        let lifecycle = case_lifecycle(WorkCaseState::Closed);
        assert_eq!(lifecycle.main, [Hit, Hit, Hit, Current, Future]);

        let lifecycle = case_lifecycle(WorkCaseState::Archived);
        assert_eq!(lifecycle.main, [Hit, Hit, Hit, Hit, Current]);

        // Cancelled is the early exit; the current state alone only proves the
        // case was opened, so the later main-path chips stay future.
        let lifecycle = case_lifecycle(WorkCaseState::Cancelled);
        assert_eq!(lifecycle.main, [Hit, Future, Future, Future, Future]);
        assert_eq!(lifecycle.blocked, Future);
        assert_eq!(lifecycle.cancelled, Current);
    }

    #[test]
    fn work_item_badges_cover_the_five_contract_states() {
        use openbitfun_core::service::i18n::LocaleId;
        use WorkItemState::{Failed, InProgress, NeedsVerification, Pending, Verified};

        assert_eq!(work_item_state_tone(Pending), CaseStateTone::Muted);
        assert_eq!(work_item_state_tone(InProgress), CaseStateTone::Info);
        assert_eq!(
            work_item_state_tone(NeedsVerification),
            CaseStateTone::Warning
        );
        assert_eq!(work_item_state_tone(Verified), CaseStateTone::Success);
        assert_eq!(work_item_state_tone(Failed), CaseStateTone::Danger);

        let text = gpui_foundation::i18n::fallback_text(LocaleId::EnUS);
        assert_eq!(work_item_state_label(Pending, &text), "Pending");
        assert_eq!(work_item_state_label(InProgress, &text), "In progress");
        assert_eq!(
            work_item_state_label(NeedsVerification, &text),
            "Needs verification"
        );
        assert_eq!(work_item_state_label(Verified, &text), "Verified");
        assert_eq!(work_item_state_label(Failed, &text), "Failed");
    }

    #[test]
    fn event_kind_badges_cover_the_eight_contract_kinds() {
        use openbitfun_core::service::i18n::LocaleId;
        use WorkCaseEventKind::{
            BlacklistHit, Created, ItemFailed, ItemVerified, Note, PullRequestLinked, RunLinked,
            StateChanged,
        };

        let text = gpui_foundation::i18n::fallback_text(LocaleId::EnUS);
        for (kind, label) in [
            (Created, "Open"),
            (StateChanged, "State"),
            (RunLinked, "Run"),
            (ItemVerified, "Verified"),
            (ItemFailed, "Failed"),
            (BlacklistHit, "Blocked"),
            (PullRequestLinked, "PR"),
            (Note, "Note"),
        ] {
            assert_eq!(event_kind_label(kind, &text), label);
        }
        assert_eq!(event_kind_tone(Created), CaseStateTone::Info);
        assert_eq!(event_kind_tone(StateChanged), CaseStateTone::Info);
        assert_eq!(event_kind_tone(RunLinked), CaseStateTone::Muted);
        assert_eq!(event_kind_tone(ItemVerified), CaseStateTone::Success);
        assert_eq!(event_kind_tone(ItemFailed), CaseStateTone::Danger);
        assert_eq!(event_kind_tone(BlacklistHit), CaseStateTone::Danger);
        assert_eq!(event_kind_tone(PullRequestLinked), CaseStateTone::Info);
        assert_eq!(event_kind_tone(Note), CaseStateTone::Muted);
    }

    /// The governance lane derives from the event itself: kind first, then
    /// the owner attribution the ledger detail already carries. No detail
    /// means host lane (structural facts are host actions), never a guess.
    #[test]
    fn audit_categories_cover_the_ledger_kinds_and_owner_details() {
        let event = |kind: WorkCaseEventKind, detail: Option<&str>| WorkCaseEvent {
            id: "e-1".to_string(),
            case_id: "CASE-1".to_string(),
            kind,
            at_ms: 0,
            run_id: None,
            detail: detail.map(|detail| detail.to_string()),
            identity: None,
        };
        assert_eq!(
            audit_category(&event(
                WorkCaseEventKind::BlacklistHit,
                Some("rm -rf denied")
            )),
            AuditCategory::Blacklist,
            "a blacklist hit is the hard-stop lane even with owner words"
        );
        for detail in [
            "permission denied: bash (user-rule)",
            "permission denied: Write (model)",
            "permission denied: bash (system)",
            "permission denied: bash (interactive)",
            "permission denied: bash (hook)",
            "permission cancelled: bash",
        ] {
            assert_eq!(
                audit_category(&event(WorkCaseEventKind::Note, Some(detail))),
                AuditCategory::Permission,
                "permission facts keep their own lane: {detail}"
            );
        }
        for (kind, detail) in [
            (
                WorkCaseEventKind::Note,
                "next action set: await draft PR (by owner)",
            ),
            (WorkCaseEventKind::Created, "opened by owner"),
            (
                WorkCaseEventKind::StateChanged,
                "proposed -> active (by owner)",
            ),
        ] {
            assert_eq!(
                audit_category(&event(kind, Some(detail))),
                AuditCategory::Report,
                "owner attribution reports: {detail}"
            );
        }
        for (kind, detail) in [
            (WorkCaseEventKind::Created, Some("opened by host")),
            (
                WorkCaseEventKind::Note,
                Some("budget set: 0/4 turns, warn at 50%"),
            ),
            (WorkCaseEventKind::Note, None),
            (WorkCaseEventKind::ItemVerified, Some("cargo test passed")),
            (WorkCaseEventKind::RunLinked, None),
        ] {
            assert_eq!(
                audit_category(&event(kind, detail)),
                AuditCategory::Host,
                "host-side actions stay the host lane: {kind:?} {detail:?}"
            );
        }
        assert_eq!(AuditCategory::Blacklist.tone(), CaseStateTone::Danger);
        assert_eq!(AuditCategory::Permission.tone(), CaseStateTone::Warning);
        assert_eq!(AuditCategory::Report.tone(), CaseStateTone::Info);
        assert_eq!(AuditCategory::Host.tone(), CaseStateTone::Muted);
    }

    #[test]
    fn case_timeline_filters_to_the_case_and_orders_newest_first() {
        let event = |id: &str, case_id: &str, at_ms: i64| WorkCaseEvent {
            id: id.to_string(),
            case_id: case_id.to_string(),
            kind: WorkCaseEventKind::Note,
            at_ms,
            run_id: None,
            detail: None,
            identity: None,
        };
        let events = vec![
            event("old", "CASE-1", 10),
            event("other", "CASE-2", 50),
            event("new", "CASE-1", 30),
            event("tie-a", "CASE-1", 30),
            event("tie-b", "CASE-1", 30),
        ];
        let timeline = case_timeline_events("CASE-1", &events);
        let ids: Vec<&str> = timeline.iter().map(|event| event.id.as_str()).collect();
        // Newest first; the stable sort keeps ledger append order on ties.
        assert_eq!(ids, ["new", "tie-a", "tie-b", "old"]);
        assert!(case_timeline_events("CASE-3", &events).is_empty());
    }

    #[test]
    fn case_state_tone_covers_the_seven_contract_states() {
        use WorkCaseState::{Active, Archived, Blocked, Cancelled, Closed, Proposed, Review};
        assert_eq!(case_state_tone(Proposed), CaseStateTone::Warning);
        assert_eq!(case_state_tone(Active), CaseStateTone::Success);
        assert_eq!(case_state_tone(Blocked), CaseStateTone::Danger);
        assert_eq!(case_state_tone(Review), CaseStateTone::Info);
        // The terminal trio shares the muted tone: settled is not in flight.
        assert_eq!(case_state_tone(Closed), CaseStateTone::Muted);
        assert_eq!(case_state_tone(Cancelled), CaseStateTone::Muted);
        assert_eq!(case_state_tone(Archived), CaseStateTone::Muted);
    }

    #[test]
    fn verification_badge_separates_needs_verification_from_verified() {
        let state = TheHostPageState::default();
        let active = state
            .snapshot
            .cases
            .iter()
            .find(|case| case.id == "CASE-0007")
            .expect("fixture has the active case");
        assert_eq!(
            CaseVerification::of(active),
            CaseVerification::NeedsVerification
        );
        let review = state
            .snapshot
            .cases
            .iter()
            .find(|case| case.id == "CASE-0006")
            .expect("fixture has the review case");
        assert_eq!(CaseVerification::of(review), CaseVerification::Verified);
        let blocked = state
            .snapshot
            .cases
            .iter()
            .find(|case| case.id == "CASE-0005")
            .expect("fixture has the blocked case");
        assert_eq!(CaseVerification::of(blocked), CaseVerification::Unverified);
        let proposed = state
            .snapshot
            .cases
            .iter()
            .find(|case| case.id == "CASE-0004")
            .expect("fixture has the proposed case");
        assert_eq!(CaseVerification::of(proposed), CaseVerification::Unverified);
        let closed = state
            .snapshot
            .cases
            .iter()
            .find(|case| case.id == "CASE-0003")
            .expect("fixture has the closed case");
        assert_eq!(CaseVerification::of(closed), CaseVerification::Verified);
    }

    #[test]
    fn pull_request_url_reads_the_newest_linked_event() {
        let events = vec![
            WorkCaseEvent {
                id: "old".to_string(),
                case_id: "CASE-1".to_string(),
                kind: WorkCaseEventKind::PullRequestLinked,
                at_ms: 10,
                run_id: None,
                detail: Some("https://example.test/pull/1".to_string()),
                identity: None,
            },
            WorkCaseEvent {
                id: "new".to_string(),
                case_id: "CASE-1".to_string(),
                kind: WorkCaseEventKind::PullRequestLinked,
                at_ms: 20,
                run_id: None,
                detail: Some("https://example.test/pull/2".to_string()),
                identity: None,
            },
            WorkCaseEvent {
                id: "other".to_string(),
                case_id: "CASE-2".to_string(),
                kind: WorkCaseEventKind::PullRequestLinked,
                at_ms: 30,
                run_id: None,
                detail: Some("https://example.test/pull/3".to_string()),
                identity: None,
            },
        ];
        assert_eq!(
            case_pull_request_url("CASE-1", &events),
            Some("https://example.test/pull/2")
        );
        assert_eq!(case_pull_request_url("CASE-3", &events), None);
    }

    #[test]
    fn on_duty_and_standing_orders_default_from_the_fixture() {
        let state = TheHostPageState::default();
        assert!(state.on_duty);
        assert!(!state.live);
        assert_eq!(
            state.standing_order_enabled.get("job-main-red"),
            Some(&true)
        );
        assert_eq!(
            state.standing_order_enabled.get("job-weekly-summary"),
            Some(&false)
        );
    }

    #[test]
    fn live_snapshot_replaces_the_fixture_projection() {
        let mut state = TheHostPageState::default();
        assert!(!state.live);

        state.apply_host_snapshot(
            WorkboardSnapshot::default(),
            Vec::new(),
            BTreeMap::new(),
            None,
            TheHostLoopStatus::default(),
            Vec::new(),
            Vec::new(),
        );

        assert!(state.live);
        assert_eq!(state.snapshot.counts.total_cases, 0);
        assert!(state.snapshot.cases.is_empty());
        assert!(state.standing_orders.is_empty());
        assert!(state.standing_order_enabled.is_empty());
        // No observation yet is `None` (rendered as Unknown), never the
        // fixture's red signal carried over as if it were live.
        assert!(state.main_ci.is_none());
        assert_eq!(state.loop_status.last_tick_at_ms, None);
        // The blacklist is the contract's compiled default, not page state.
        assert_eq!(state.blacklist.len(), default_blacklist_entries().len());
        // Knowledge is live state too: an empty service registry must replace
        // the fixture claims, never leave demo records on the page.
        assert!(state.knowledge_claims.is_empty());
        // Skill slots follow the same rule: the live projection replaces the
        // fixture rows wholesale.
        assert!(state.skill_slots.is_empty());
    }

    /// T13: the fixture exercises every knowledge display branch — two-source
    /// confidence (60%), single-source confidence (50%), an unscored legacy
    /// claim (absent confidence), missing provenance, and all three review
    /// states. The parser is the contract's own tolerant reader, so the
    /// fixture also proves the wire shape the page consumes.
    #[test]
    fn knowledge_fixture_covers_confidence_and_review_branches() {
        let state = TheHostPageState::default();
        assert_eq!(state.knowledge_claims.len(), 5);

        let approved = state
            .knowledge_claims
            .iter()
            .find(|claim| claim.id == "claim_7a1f0c2e")
            .expect("fixture carries the two-source approved claim");
        assert_eq!(approved.sources.len(), 2);
        assert_eq!(approved.confidence_pct(), Some(60));
        assert_eq!(approved.review_state, KnowledgeReviewState::Approved);
        assert!(approved
            .sources
            .iter()
            .any(|source| source.kind == KnowledgeSourceKind::Session));

        let proposed = state
            .knowledge_claims
            .iter()
            .find(|claim| claim.id == "claim_3b8d5e91")
            .expect("fixture carries the single-source proposed claim");
        assert_eq!(proposed.sources.len(), 1);
        assert_eq!(proposed.confidence_pct(), Some(50));
        assert_eq!(proposed.review_state, KnowledgeReviewState::Proposed);

        let unscored = state
            .knowledge_claims
            .iter()
            .find(|claim| claim.id == "claim_9c4a7d10")
            .expect("fixture carries the unscored legacy claim");
        assert_eq!(
            unscored.confidence_pct(),
            None,
            "absent confidence stays unknown; the page must not render 0%"
        );
        assert_eq!(unscored.review_state, KnowledgeReviewState::Proposed);

        let rejected = state
            .knowledge_claims
            .iter()
            .find(|claim| claim.id == "claim_5e2f6a83")
            .expect("fixture carries the rejected claim");
        assert_eq!(rejected.confidence_pct(), Some(60));
        assert_eq!(rejected.review_state, KnowledgeReviewState::Rejected);

        let legacy = state
            .knowledge_claims
            .iter()
            .find(|claim| claim.id == "claim_0f9e8d77")
            .expect("fixture carries the provenance-less legacy claim");
        assert!(!legacy.has_sources());
        assert_eq!(legacy.confidence_pct(), None);
    }

    /// T13: a live snapshot adopts the service's claims verbatim (no sorting
    /// or filtering on this page), and the next snapshot may empty them.
    #[test]
    fn live_snapshot_adopts_the_service_knowledge_claims() {
        use openbitfun_product_domains::the_host::KnowledgeSource;

        let mut state = TheHostPageState::default();
        let claim = KnowledgeClaim {
            id: "claim_live_1".to_string(),
            statement: "the host service owns distillation".to_string(),
            sources: vec![KnowledgeSource {
                kind: KnowledgeSourceKind::LedgerEvent,
                reference: "evt_live_1".to_string(),
            }],
            confidence: Some(50),
            review_state: KnowledgeReviewState::Proposed,
        };
        state.apply_host_snapshot(
            WorkboardSnapshot::default(),
            Vec::new(),
            BTreeMap::new(),
            None,
            TheHostLoopStatus::default(),
            vec![claim.clone()],
            Vec::new(),
        );
        assert_eq!(state.knowledge_claims, vec![claim]);

        state.apply_host_snapshot(
            WorkboardSnapshot::default(),
            Vec::new(),
            BTreeMap::new(),
            None,
            TheHostLoopStatus::default(),
            Vec::new(),
            Vec::new(),
        );
        assert!(state.knowledge_claims.is_empty());
    }

    /// T13: every review state has its own label; the page never reuses the
    /// proposed wording for a reviewed claim.
    #[test]
    fn knowledge_review_labels_are_distinct() {
        let text =
            gpui_foundation::i18n::fallback_text(openbitfun_core::service::i18n::LocaleId::EnUS);
        let proposed = knowledge_review_label(KnowledgeReviewState::Proposed, &text);
        let approved = knowledge_review_label(KnowledgeReviewState::Approved, &text);
        let rejected = knowledge_review_label(KnowledgeReviewState::Rejected, &text);
        assert_eq!(proposed, "Proposed");
        assert_eq!(approved, "Approved");
        assert_eq!(rejected, "Rejected");
        assert_ne!(proposed, approved);
        assert_ne!(approved, rejected);
        assert_eq!(
            knowledge_source_label(KnowledgeSourceKind::LedgerEvent, &text),
            "Ledger event"
        );
        assert_eq!(
            knowledge_source_label(KnowledgeSourceKind::Session, &text),
            "Session"
        );
        assert_eq!(
            knowledge_source_label(KnowledgeSourceKind::Retro, &text),
            "Retro"
        );
    }

    #[test]
    fn attention_queue_covers_review_blocked_and_proposed() {
        let state = TheHostPageState::default();
        let rows = attention_cases(&state.snapshot.cases);
        let ids: Vec<&str> = rows.iter().map(|(_, case)| case.id.as_str()).collect();
        // v2 order: the two PR reviews first (snapshot order inside the kind),
        // then the blocked case, then the proposal.
        assert_eq!(ids, ["CASE-0008", "CASE-0006", "CASE-0005", "CASE-0004"]);
        assert_eq!(
            rows.iter().map(|(kind, _)| *kind).collect::<Vec<_>>(),
            [
                AttentionKind::Review,
                AttentionKind::Review,
                AttentionKind::Blocked,
                AttentionKind::Proposal
            ]
        );
        // Terminal and active cases never enter the queue.
        assert!(!ids.contains(&"CASE-0007"));
        assert!(!ids.contains(&"CASE-0003"));
    }

    fn created_event(id: &str, case_id: &str, at_ms: i64, detail: Option<&str>) -> WorkCaseEvent {
        WorkCaseEvent {
            id: id.to_string(),
            case_id: case_id.to_string(),
            kind: WorkCaseEventKind::Created,
            at_ms,
            run_id: None,
            detail: detail.map(str::to_string),
            identity: None,
        }
    }

    #[test]
    fn case_opened_by_reads_only_recorded_provenance() {
        let events = vec![
            created_event("e-2", "C-2", 20, Some("opened by owner")),
            created_event("e-1", "C-1", 10, Some("opened by host")),
        ];
        assert_eq!(case_opened_by("C-1", &events), Some(WorkCaseActor::Host));
        assert_eq!(case_opened_by("C-2", &events), Some(WorkCaseActor::Owner));
        assert_eq!(case_opened_by("C-9", &events), None);
        // Legacy events predate the actor suffix: the provenance is unknown
        // and must not be guessed from the case state.
        let legacy = vec![created_event("e-3", "C-3", 30, None)];
        assert_eq!(case_opened_by("C-3", &legacy), None);
        let unknown = vec![created_event("e-4", "C-4", 40, Some("opened by pulse"))];
        assert_eq!(case_opened_by("C-4", &unknown), None);
    }

    #[test]
    fn run_subject_identity_reads_only_stamped_events_of_that_run() {
        use openbitfun_product_domains::the_host::SubjectIdentity;

        let stamped = WorkCaseEvent {
            id: "e-stamped".to_string(),
            case_id: "C-1".to_string(),
            kind: WorkCaseEventKind::RunLinked,
            at_ms: 10,
            run_id: Some("run-a".to_string()),
            detail: None,
            identity: Some(SubjectIdentity::current_unhashed()),
        };
        let unstamped = WorkCaseEvent {
            id: "e-plain".to_string(),
            case_id: "C-1".to_string(),
            kind: WorkCaseEventKind::Note,
            at_ms: 11,
            run_id: Some("run-b".to_string()),
            detail: None,
            identity: None,
        };
        let events = vec![unstamped, stamped];
        let identity = run_subject_identity("run-a", &events).expect("stamped run has identity");
        assert_eq!(identity.version, 1);
        assert_eq!(identity.focus_hash, "unhashed");
        // A run whose events carry no stamp stays explicitly absent, and an
        // unknown run never borrows another run's identity.
        assert_eq!(run_subject_identity("run-b", &events), None);
        assert_eq!(run_subject_identity("run-missing", &events), None);
    }

    #[test]
    fn main_ci_badges_cover_the_three_contract_states() {
        use openbitfun_core::service::i18n::LocaleId;

        let text = gpui_foundation::i18n::fallback_text(LocaleId::EnUS);
        assert_eq!(main_ci_label(MainCiState::Green, &text), "Green");
        assert_eq!(main_ci_label(MainCiState::Red, &text), "Red");
        assert_eq!(main_ci_label(MainCiState::Unknown, &text), "Unknown");
        assert_eq!(main_ci_tone(MainCiState::Green), CaseStateTone::Success);
        assert_eq!(main_ci_tone(MainCiState::Red), CaseStateTone::Danger);
        // Unknown must never borrow the green success tone.
        assert_eq!(main_ci_tone(MainCiState::Unknown), CaseStateTone::Warning);
        assert_ne!(
            main_ci_tone(MainCiState::Unknown),
            main_ci_tone(MainCiState::Green)
        );
    }

    #[test]
    fn next_pulse_is_the_last_tick_plus_one_interval() {
        let status = TheHostLoopStatus {
            tick_secs: 60,
            last_tick_at_ms: Some(1_000_000),
            quiet_hold: false,
        };
        assert_eq!(next_pulse_at_ms(true, status), Some(1_060_000));
        // Paused: no next pulse, the strip says so in words.
        assert_eq!(next_pulse_at_ms(false, status), None);
        // Before the first tick there is no pulse to project yet.
        assert_eq!(
            next_pulse_at_ms(
                true,
                TheHostLoopStatus {
                    tick_secs: 60,
                    last_tick_at_ms: None,
                    quiet_hold: false
                }
            ),
            None
        );
    }

    /// T5: a session is a run only when the ledger linked it; the header
    /// never guesses attribution from a name or a title.
    #[test]
    fn run_attribution_follows_the_ledger_run_links() {
        let state = TheHostPageState::default();
        let cases = &state.snapshot.cases;

        assert_eq!(
            case_for_run(cases, "run-31").map(|case| case.id.as_str()),
            Some("CASE-0007")
        );
        assert_eq!(
            case_for_run(cases, "run-32").map(|case| case.id.as_str()),
            Some("CASE-0008")
        );
        // CASE-0006 carries two runs.
        assert_eq!(
            case_for_run(cases, "run-30").map(|case| case.id.as_str()),
            Some("CASE-0006")
        );
        assert_eq!(
            case_for_run(cases, "run-29").map(|case| case.id.as_str()),
            Some("CASE-0006")
        );
        // An unattributed session renders no run header at all.
        assert!(case_for_run(cases, "session-unlinked").is_none());

        // If two cases ever claim one run, the newest-updated case wins.
        let mut older = cases
            .iter()
            .find(|case| case.id == "CASE-0007")
            .cloned()
            .unwrap();
        older.updated_at_ms = 1;
        older.run_ids = vec!["run-shared".to_string()];
        let mut newer = older.clone();
        newer.id = "CASE-9999".to_string();
        newer.updated_at_ms = 99;
        let cases = [older, newer];
        let picked = case_for_run(&cases, "run-shared").unwrap();
        assert_eq!(picked.id, "CASE-9999");
    }

    /// T5: the trigger chip reads the run's own first turn id. A cron turn
    /// maps to its standing order; a manual turn never borrows one; a cron
    /// turn whose order vanished is still named as a cron job.
    #[test]
    fn run_trigger_resolves_cron_turns_to_standing_orders() {
        let state = TheHostPageState::default();
        let orders = &state.standing_orders;

        let cron = run_trigger(Some("cronjob_job-main-red_1764410000000"), orders);
        match cron {
            RunTrigger::StandingOrder(order) => {
                assert_eq!(order.id, "so-main-red");
                assert_eq!(order.schedule_ref, "every 15m");
            }
            other => panic!("expected a standing order, got {other:?}"),
        }

        let weekly = run_trigger(Some("cronjob_job-weekly-summary_42"), orders);
        match weekly {
            RunTrigger::StandingOrder(order) => assert_eq!(order.id, "so-weekly-summary"),
            other => panic!("expected a standing order, got {other:?}"),
        }

        // Manual sessions and malformed/absent turn ids stay manual.
        assert_eq!(run_trigger(Some("turn-1"), orders), RunTrigger::Manual);
        assert_eq!(
            run_trigger(Some("cronjob_broken"), orders),
            RunTrigger::Manual
        );
        assert_eq!(run_trigger(None, orders), RunTrigger::Manual);
        // An unmanaged cron job is still a cron trigger, named by its job id.
        assert_eq!(
            run_trigger(Some("cronjob_unknown-job_1"), orders),
            RunTrigger::CronJob("unknown-job".to_string())
        );
    }

    /// T5: the window is the earliest turn start through the latest turn end;
    /// an unsettled turn keeps it open (进行中), and turns without a recorded
    /// start contribute nothing.
    #[test]
    fn run_window_spans_settled_turns_and_stays_open_while_running() {
        let times = |entries: &[(&str, Option<u64>, Option<u64>)]| {
            let mut map = std::collections::HashMap::new();
            for (id, started, ended) in entries {
                map.insert(
                    (*id).to_string(),
                    crate::runtime::TurnTimes {
                        started_at_ms: *started,
                        ended_at_ms: *ended,
                        duration_ms: None,
                        cancelled: false,
                    },
                );
            }
            map
        };

        let empty = run_window(&times(&[]));
        assert_eq!(empty, RunWindow::default());
        assert!(!empty.is_open());

        let settled = run_window(&times(&[
            ("t1", Some(1_000), Some(31_000)),
            ("t2", Some(61_000), Some(63_000)),
            ("no-clock", None, None),
        ]));
        assert_eq!(
            settled,
            RunWindow {
                start_ms: Some(1_000),
                end_ms: Some(63_000)
            }
        );
        assert!(!settled.is_open());

        // A live turn (started, not settled) keeps the window open even when
        // older turns already ended.
        let live = run_window(&times(&[
            ("t1", Some(1_000), Some(31_000)),
            ("t2", Some(61_000), None),
        ]));
        assert_eq!(live.start_ms, Some(1_000));
        assert_eq!(live.end_ms, None);
        assert!(live.is_open());
    }

    /// T5: without a transcript clock the header may fall back to the moment
    /// the ledger linked the run, never to a fabricated time.
    #[test]
    fn run_link_time_is_the_ledger_fallback_start() {
        let state = TheHostPageState::default();
        let events = &state.snapshot.recent_events;
        assert_eq!(
            run_linked_at_ms("CASE-0007", "run-31", events),
            Some(1764411000000)
        );
        assert_eq!(
            run_linked_at_ms("CASE-0008", "run-32", events),
            Some(1764412800000)
        );
        // Wrong case, wrong run, non-link events: no fallback invented.
        assert!(run_linked_at_ms("CASE-0008", "run-31", events).is_none());
        assert!(run_linked_at_ms("CASE-0007", "run-99", events).is_none());
    }

    /// T5: the phase bar is exactly the case's work items. All five contract
    /// states map to distinct marks; the verification counter counts the host
    /// stamp alone.
    #[test]
    fn run_steps_derive_from_the_work_item_states() {
        use openbitfun_product_domains::the_host::{WorkCase, WorkItem};

        let item = |id: &str, state| WorkItem {
            id: id.to_string(),
            title: format!("step {id}"),
            state,
            acceptance: None,
            verified_at_ms: None,
        };
        let case = WorkCase {
            id: "CASE-1".to_string(),
            title: "t".to_string(),
            state: WorkCaseState::Active,
            outcome: None,
            next_action: None,
            work_items: vec![
                item("a", WorkItemState::Verified),
                item("b", WorkItemState::NeedsVerification),
                item("c", WorkItemState::InProgress),
                item("d", WorkItemState::Failed),
                item("e", WorkItemState::Pending),
            ],
            run_ids: Vec::new(),
            standing_order_id: None,
            budget: None,
            created_at_ms: 1,
            updated_at_ms: 2,
            revision: 0,
        };

        let steps = run_steps(&case);
        let marks: Vec<RunStepMark> = steps.iter().map(|step| step.mark).collect();
        assert_eq!(
            marks,
            [
                RunStepMark::Done,
                RunStepMark::Awaiting,
                RunStepMark::Current,
                RunStepMark::Failed,
                RunStepMark::Pending,
            ]
        );
        assert_eq!(steps[1].title, "step b");
        assert_eq!(run_verified_count(&case), (1, 5));

        // The fixture's active case: one verified, one awaiting, one pending.
        let state = TheHostPageState::default();
        let case = state
            .snapshot
            .cases
            .iter()
            .find(|case| case.id == "CASE-0007")
            .unwrap();
        let marks: Vec<RunStepMark> = run_steps(case).iter().map(|step| step.mark).collect();
        assert_eq!(
            marks,
            [
                RunStepMark::Done,
                RunStepMark::Awaiting,
                RunStepMark::Pending
            ]
        );
        assert_eq!(run_verified_count(case), (1, 3));
    }

    #[test]
    fn blacklist_kind_counts_split_the_contract_defaults() {
        let entries = fixture_blacklist();
        assert_eq!(entries.len(), 17, "the contract ships 17 default entries");
        assert_eq!(
            blacklist_kind_counts(&entries),
            (9, 7, 1),
            "command 9 / path 7 / external action 1"
        );

        // Empty and single-kind lists stay correct: the counts are derived,
        // never hardcoded.
        assert_eq!(blacklist_kind_counts(&[]), (0, 0, 0));
        assert_eq!(
            blacklist_kind_counts(&[BlacklistEntry {
                kind: BlacklistKind::Path,
                pattern: "/etc/*".to_string(),
                reason: "r".to_string(),
            }]),
            (0, 1, 0)
        );
    }

    #[test]
    fn fixture_carries_each_budget_status_and_the_projection_derives_them() {
        let state = TheHostPageState::default();
        let facts = case_budget_facts(&state.snapshot.cases);
        let ids: Vec<&str> = facts.iter().map(|fact| fact.case_id).collect();
        assert_eq!(
            ids,
            ["CASE-0007", "CASE-0008", "CASE-0006", "CASE-0003"],
            "budgeted cases project in snapshot order (newest-updated first)"
        );
        let statuses: Vec<CaseBudgetStatus> = facts.iter().map(|fact| fact.status).collect();
        assert_eq!(
            statuses,
            [
                CaseBudgetStatus::Within,
                CaseBudgetStatus::Warning,
                CaseBudgetStatus::Exceeded,
                CaseBudgetStatus::Within,
            ]
        );
        // Usage is derived from the attributed runs, not stored on the case.
        assert_eq!((facts[0].used_turns, facts[0].used_pct), (1, 33));
        assert_eq!((facts[1].used_turns, facts[1].used_pct), (1, 50));
        assert_eq!((facts[2].used_turns, facts[2].used_pct), (2, 100));
        assert_eq!(facts[2].warn_at_pct, 80, "the case's own threshold wins");
        // Enforcement is a per-case flag: the fixture pins one enforced
        // case (the exceeded one) and the projection carries it untouched.
        let enforced: Vec<bool> = facts.iter().map(|fact| fact.enforce).collect();
        assert_eq!(enforced, [false, false, true, false]);
        // The two unbudgeted fixture cases stay out of the projection.
        assert_eq!(facts.len(), state.snapshot.cases.len() - 2);
    }

    #[test]
    fn budget_projection_never_invents_a_budget_or_a_warning() {
        let state = TheHostPageState::default();
        let mut case = state.snapshot.cases[0].clone();
        case.budget = None;
        assert!(
            case_budget_facts(std::slice::from_ref(&case)).is_empty(),
            "a case without a budget must not project as zero usage"
        );

        // A budgeted case with no attributed runs sits at zero and within,
        // never at the warning threshold.
        let mut budgeted = case;
        budgeted.budget = Some(CaseBudget {
            max_turns: 3,
            warn_at_pct: 0,
            enforce: false,
        });
        budgeted.run_ids = Vec::new();
        let facts = case_budget_facts(std::slice::from_ref(&budgeted));
        assert_eq!(facts.len(), 1);
        assert_eq!((facts[0].used_turns, facts[0].used_pct), (0, 0));
        assert_eq!(facts[0].status, CaseBudgetStatus::Within);

        // Enforcement changes the consequence, not the threshold math: an
        // enforced budget with no runs stays within at zero usage.
        budgeted.budget = Some(CaseBudget {
            max_turns: 3,
            warn_at_pct: 0,
            enforce: true,
        });
        let facts = case_budget_facts(std::slice::from_ref(&budgeted));
        assert_eq!(facts[0].status, CaseBudgetStatus::Within);
        assert!(facts[0].enforce);
    }
}
