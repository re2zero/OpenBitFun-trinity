//! The-host workbench card (R0-12/R0-13): the shell-side projection of the
//! work-case ledger plus the subject's standing orders, danger-operation
//! blacklist, and on-duty switch.
//!
//! T13 wires the card to the live host service: `RuntimeEvent::TheHostSnapshot`
//! carries the real `workboard_snapshot`, the managed standing orders, and
//! their cron enable state. Until that first event lands (unit tests, or a
//! degraded bootstrap) the page renders an embedded fixture in the same wire
//! shape and says so out loud; it never passes demo cases off as host history.
//! The debug selectors and the fixture banner's removal point stay stable for
//! the frame pass.

use std::collections::BTreeMap;

use gpui_foundation::i18n::ShellText;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::ActiveTheme;
use gpui_kit::InteractiveElement as _;
// `test_support()` registers the plain-div actions (case entry, back) with the
// UI test observation layer; the wrapper exists only in test builds, so the
// production shell links no observation machinery.
#[cfg(test)]
use gpui_kit::test::TestSupportExt as _;
use gpui_kit::{div, prelude::*, px, App, FontWeight, IntoElement, SharedString, WeakEntity};
use openbitfun_product_domains::the_host::{
    default_blacklist_entries, BlacklistEntry, BlacklistKind, StandingOrder, WorkCase,
    WorkCaseEvent, WorkCaseEventKind, WorkCaseState, WorkItemState, WorkboardSnapshot,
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
      "standingOrderId": "so-main-red",
      "createdAtMs": 1764409200000,
      "updatedAtMs": 1764416400000,
      "revision": 9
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
      "createdAtMs": 1764067200000,
      "updatedAtMs": 1764153600000,
      "revision": 21
    }
  ],
  "recentEvents": [
    {
      "id": "e-5",
      "caseId": "CASE-0007",
      "kind": "state_changed",
      "atMs": 1764416400000,
      "detail": "proposed -> active"
    },
    {
      "id": "e-4",
      "caseId": "CASE-0007",
      "kind": "blacklist_hit",
      "atMs": 1764414600000,
      "runId": "run-31",
      "detail": "rm -rf build/ denied (forced recursive deletion)"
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
      "detail": "cargo test -p openbitfun-core --lib the_host_ -> runner timeout"
    },
    {
      "id": "e-2",
      "caseId": "CASE-0007",
      "kind": "run_linked",
      "atMs": 1764411000000,
      "runId": "run-31"
    },
    {
      "id": "e-9",
      "caseId": "CASE-0004",
      "kind": "created",
      "atMs": 1764411000000
    },
    {
      "id": "e-1",
      "caseId": "CASE-0007",
      "kind": "created",
      "atMs": 1764409200000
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
      "detail": "https://github.com/example/bitfun/pull/3811"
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
      "detail": "https://github.com/example/bitfun/pull/3790"
    }
  ],
  "counts": {
    "totalCases": 5,
    "openCases": 4,
    "activeCases": 1,
    "blockedCases": 1,
    "casesAwaitingVerification": 1
  }
}"#;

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

/// Fixture blacklist: the contract's own default entries, so the fixture and
/// the enforced rules can never drift. Read-only here — enforcement happens in
/// the core service.
fn fixture_blacklist() -> Vec<BlacklistEntry> {
    default_blacklist_entries().to_vec()
}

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
fn case_state_tone(state: WorkCaseState) -> CaseStateTone {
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
    fn color(self, cx: &App) -> gpui_kit::Hsla {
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

fn case_state_label(state: WorkCaseState, text: &ShellText) -> &str {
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
    /// The case whose detail view is open within the workbench scene; `None`
    /// renders the board. The page keeps the board ↔ detail switch local
    /// (like the task board's day panel) instead of minting a second scene.
    pub selected_case: Option<String>,
    /// `true` once the host service projected a real snapshot. `false` means
    /// the page still shows the embedded demo fixture (unit tests, degraded
    /// bootstrap) and must say so.
    pub live: bool,
}

impl TheHostPageState {
    /// Adopts the live host projection. Toggles stay where the user put them;
    /// only the ledger, orders, and cron enable state are replaced.
    pub(crate) fn apply_host_snapshot(
        &mut self,
        snapshot: WorkboardSnapshot,
        standing_orders: Vec<StandingOrder>,
        standing_order_enabled: BTreeMap<String, bool>,
    ) {
        self.snapshot = snapshot;
        self.standing_orders = standing_orders;
        self.standing_order_enabled = standing_order_enabled;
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
            live: false,
        }
    }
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

fn badge(label: String, tone: gpui_kit::Hsla, cx: &App) -> gpui_kit::Div {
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

/// The workbench page: header with the on-duty switch, the ledger overview,
/// one card per case family, the standing orders, and the blacklist.
pub(crate) fn render_page(
    state: &TheHostPageState,
    view: WeakEntity<ShellWindow>,
    text: &ShellText,
    cx: &App,
) -> gpui_kit::AnyElement {
    let duty_view = view.clone();
    let duty_state = div()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .child(
            div()
                .debug_selector(|| "the-host-duty-state".to_string())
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
            Switch::new(SharedString::from("the-host-duty"))
                .checked(state.on_duty)
                .on_click(move |checked: &bool, _window, cx| {
                    let Some(shell) = duty_view.upgrade() else {
                        return;
                    };
                    let next = *checked;
                    shell.update(cx, |shell, cx| {
                        shell.the_host.on_duty = next;
                        // The switch is the loop's pause control: it stays
                        // process-lifetime, the switch only skips ticks.
                        if let Some(handle) = crate::runtime::runtime_handle() {
                            handle.set_the_host_on_duty(next);
                        }
                        cx.notify();
                    });
                }),
        );
    let header = div()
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
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(cx.theme().foreground)
                        .child(text.the_host_title.clone()),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(text.the_host_subtitle.clone()),
                ),
        )
        .child(duty_state);

    let mut column = div()
        .w_full()
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .debug_selector(|| "the-host-page-content".to_string())
        .child(header)
        .child(
            // Loud provenance banner: live host projection once the service
            // published a snapshot, demo fixture before that. The page never
            // passes fixture cases off as host history.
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

    // Board ↔ detail is a page-local switch (the v2 board-list ↔ case-detail
    // pair): the header, provenance banner, and duty control stay put, the
    // body swaps. A selection the live snapshot no longer carries falls back
    // to the board instead of rendering a void.
    let detail_case = state
        .selected_case
        .as_deref()
        .and_then(|case_id| state.snapshot.cases.iter().find(|case| case.id == case_id));
    if let Some(case) = detail_case {
        column = column.child(render_case_detail(state, case, view, text, cx));
    } else {
        column = column.child(render_overview(state, text, cx));
        column = column.child(render_cases(state, view.clone(), text, cx));
        column = column.child(render_standing_orders(state, view.clone(), text, cx));
        column = column.child(render_blacklist(state, text, cx));
    }

    column.into_any_element()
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
                                    None => div()
                                        .debug_selector(move || pr_selector.clone())
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(text.the_host_case_pr_none.clone())
                                        .into_any_element(),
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
                                    .child("outcome"),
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
                .child(format!("acceptance: {command}"))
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
        card = card.child(
            scene_card_row(false, cx)
                .debug_selector(|| "the-host-detail-timeline-empty".to_string())
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(text.the_host_detail_timeline_empty.clone()),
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
            (None, _) => div()
                .min_w_0()
                .font_family(cx.theme().mono_font_family.clone())
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(wire_kind.clone())
                .into_any_element(),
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
                                .child(format!(
                                    "{} {}",
                                    event_count, text.the_host_detail_runs_events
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
                    let enabled = state
                        .standing_order_enabled
                        .get(&order.cron_job_id)
                        .copied()
                        .unwrap_or(true);
                    (
                        Some(order.schedule_ref.clone()),
                        Some(order.prompt.clone()),
                        Some(enabled),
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
    for (index, order) in state.standing_orders.iter().enumerate() {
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

fn render_blacklist(state: &TheHostPageState, text: &ShellText, cx: &App) -> gpui_kit::AnyElement {
    let mut card = scene_card("the-host-blacklist", cx)
        .child(scene_card_head(
            format!(
                "{} ({})",
                text.the_host_blacklist_title,
                state.blacklist.len()
            ),
            Some(text.the_host_blacklist_desc.clone()),
            None,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_parses_the_contract_wire_shape() {
        let state = TheHostPageState::default();
        assert_eq!(state.snapshot.counts.total_cases, 5);
        assert_eq!(state.snapshot.counts.open_cases, 4);
        assert_eq!(state.snapshot.counts.cases_awaiting_verification, 1);
        assert_eq!(state.snapshot.cases.len(), 5);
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
        assert_eq!(state.snapshot.cases[2].standing_order_id, None);
        // The fixture exercises in-flight and terminal badge tones alike.
        assert_eq!(state.snapshot.cases[1].state, WorkCaseState::Proposed);
        assert_eq!(state.snapshot.cases[4].state, WorkCaseState::Closed);
        assert!(state.snapshot.recent_events.iter().any(|event| {
            event.kind == WorkCaseEventKind::PullRequestLinked && event.case_id == "CASE-0006"
        }));
        // The fixture exercises every one of the eight contract event kinds, so
        // the detail timeline has a badge for each without inventing rows.
        assert_eq!(state.snapshot.recent_events.len(), 11);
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

    #[test]
    fn case_timeline_filters_to_the_case_and_orders_newest_first() {
        let event = |id: &str, case_id: &str, at_ms: i64| WorkCaseEvent {
            id: id.to_string(),
            case_id: case_id.to_string(),
            kind: WorkCaseEventKind::Note,
            at_ms,
            run_id: None,
            detail: None,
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
            },
            WorkCaseEvent {
                id: "new".to_string(),
                case_id: "CASE-1".to_string(),
                kind: WorkCaseEventKind::PullRequestLinked,
                at_ms: 20,
                run_id: None,
                detail: Some("https://example.test/pull/2".to_string()),
            },
            WorkCaseEvent {
                id: "other".to_string(),
                case_id: "CASE-2".to_string(),
                kind: WorkCaseEventKind::PullRequestLinked,
                at_ms: 30,
                run_id: None,
                detail: Some("https://example.test/pull/3".to_string()),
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

        state.apply_host_snapshot(WorkboardSnapshot::default(), Vec::new(), BTreeMap::new());

        assert!(state.live);
        assert_eq!(state.snapshot.counts.total_cases, 0);
        assert!(state.snapshot.cases.is_empty());
        assert!(state.standing_orders.is_empty());
        assert!(state.standing_order_enabled.is_empty());
        // The blacklist is the contract's compiled default, not page state.
        assert_eq!(state.blacklist.len(), default_blacklist_entries().len());
    }
}
