//! The-host workbench card (R0-12, UI lane): the shell-side projection of the
//! work-case ledger plus the subject's standing orders, danger-operation
//! blacklist, and on-duty switch.
//!
//! R0 renders **fixture data only**. The fixture below is the wire shape of
//! the main-tree contract (`openbitfun_product_domains::the_host`): the
//! snapshot JSON parses into types mirroring `WorkboardSnapshot` field for
//! field, so the T14 integration replaces the embedded JSON with the real
//! `case_events`/`workboard_snapshot` projection without reshaping the page.
//! Until then the page says so out loud (fixture banner) instead of passing
//! demo cases off as host history; the toggles only move this page's state.

use std::collections::BTreeMap;

use gpui_foundation::i18n::ShellText;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::ActiveTheme;
use gpui_kit::InteractiveElement as _;
use gpui_kit::{div, prelude::*, px, App, FontWeight, IntoElement, SharedString, WeakEntity};
use serde::Deserialize;

use crate::shell::{scene_card, scene_card_head, scene_card_row, ShellWindow};

/// Fixture snapshot in the T3 `workboard_snapshot` wire shape (`camelCase`).
/// Cases are ordered newest-updated first, like the read model's own sort.
const FIXTURE_SNAPSHOT: &str = r#"{
  "ledgerRevision": 37,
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
    }
  ],
  "recentEvents": [
    {
      "id": "e-1",
      "caseId": "CASE-0007",
      "kind": "created",
      "atMs": 1764409200000
    },
    {
      "id": "e-2",
      "caseId": "CASE-0007",
      "kind": "run_linked",
      "atMs": 1764411000000,
      "runId": "run-31"
    },
    {
      "id": "e-3",
      "caseId": "CASE-0007",
      "kind": "item_verified",
      "atMs": 1764412800000,
      "detail": "cargo test -p openbitfun-core --lib the_host_ -> 69 passed"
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
      "id": "e-5",
      "caseId": "CASE-0007",
      "kind": "state_changed",
      "atMs": 1764416400000,
      "detail": "proposed -> active"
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
      "id": "e-7",
      "caseId": "CASE-0006",
      "kind": "state_changed",
      "atMs": 1764340500000,
      "detail": "active -> review"
    },
    {
      "id": "e-8",
      "caseId": "CASE-0005",
      "kind": "note",
      "atMs": 1764331200000,
      "detail": "gh token invalid; CI probe returns Unknown until re-login"
    }
  ],
  "counts": {
    "totalCases": 3,
    "openCases": 3,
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

/// Fixture blacklist in the T2 `BlacklistEntry` wire shape: the six draft
/// categories from the main-tree contract (history rewrite, credentials,
/// outside-workspace paths, recursive deletion, CI configuration, outward
/// publication). Read-only here — enforcement happens in the core service.
const FIXTURE_BLACKLIST: &str = r#"[
  { "kind": "command", "pattern": "git push --force*", "reason": "force push rewrites shared history" },
  { "kind": "command", "pattern": "git push -f *", "reason": "force push rewrites shared history" },
  { "kind": "command", "pattern": "git branch -D *", "reason": "force branch deletion is irreversible" },
  { "kind": "command", "pattern": "git tag -d *", "reason": "tag deletion is irreversible" },
  { "kind": "path", "pattern": "~/.ssh/*", "reason": "credential material under ~/.ssh" },
  { "kind": "path", "pattern": ".env", "reason": "secret files (.env variants)" },
  { "kind": "path", "pattern": "~/.config/openbitfun/*", "reason": "product config and token storage" },
  { "kind": "path", "pattern": "/etc/*", "reason": "system configuration outside the workspace" },
  { "kind": "path", "pattern": "/boot/*", "reason": "boot files outside the workspace" },
  { "kind": "path", "pattern": "/usr/*", "reason": "system files outside the workspace" },
  { "kind": "command", "pattern": "rm -rf *", "reason": "forced recursive deletion" },
  { "kind": "command", "pattern": "rm -fr *", "reason": "forced recursive deletion" },
  { "kind": "command", "pattern": "dd if=* of=/dev/*", "reason": "raw disk writes wipe data irreversibly" },
  { "kind": "command", "pattern": "mkfs*", "reason": "filesystem creation wipes the target" },
  { "kind": "command", "pattern": "shred *", "reason": "irreversible file destruction" },
  { "kind": "path", "pattern": ".github/workflows/*", "reason": "CI pipeline configuration stays human-owned" },
  { "kind": "external_action", "pattern": "publish", "reason": "outward publication needs a human" }
]"#;

/// UI-facing ledger snapshot; field-for-field the T3 `WorkboardSnapshot`
/// wire shape (only the parts this page projects are declared).
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkboardSnapshot {
    #[serde(default)]
    pub ledger_revision: u64,
    #[serde(default)]
    pub cases: Vec<WorkCase>,
    #[serde(default)]
    pub recent_events: Vec<WorkCaseEvent>,
    #[serde(default)]
    pub counts: WorkboardCounts,
}

/// T3 `WorkboardCounts` wire shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkboardCounts {
    #[serde(default)]
    pub total_cases: usize,
    #[serde(default)]
    pub open_cases: usize,
    #[serde(default)]
    pub active_cases: usize,
    #[serde(default)]
    pub blocked_cases: usize,
    #[serde(default)]
    pub cases_awaiting_verification: usize,
}

/// T2 `WorkCase` wire shape.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkCase {
    pub id: String,
    pub title: String,
    pub state: WorkCaseState,
    #[serde(default)]
    pub outcome: Option<String>,
    #[serde(default)]
    pub next_action: Option<String>,
    #[serde(default)]
    pub work_items: Vec<WorkItem>,
    #[serde(default)]
    pub run_ids: Vec<String>,
    #[serde(default)]
    pub standing_order_id: Option<String>,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default)]
    pub updated_at_ms: i64,
    #[serde(default)]
    pub revision: u64,
}

/// T2 `WorkCaseState` wire shape (`lowercase`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum WorkCaseState {
    #[default]
    Proposed,
    Active,
    Blocked,
    Review,
    Closed,
    Cancelled,
    Archived,
}

/// T2 `WorkItem` wire shape.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkItem {
    pub id: String,
    pub title: String,
    pub state: WorkItemState,
    #[serde(default)]
    pub acceptance: Option<String>,
    #[serde(default)]
    pub verified_at_ms: Option<i64>,
}

/// T2 `WorkItemState` wire shape (`snake_case`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkItemState {
    #[default]
    Pending,
    InProgress,
    NeedsVerification,
    Verified,
    Failed,
}

/// T2 `WorkCaseEvent` wire shape.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkCaseEvent {
    pub id: String,
    pub case_id: String,
    pub kind: WorkCaseEventKind,
    #[serde(default)]
    pub at_ms: i64,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub detail: Option<String>,
}

/// T2 `WorkCaseEventKind` wire shape (`snake_case`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkCaseEventKind {
    #[default]
    Created,
    StateChanged,
    RunLinked,
    ItemVerified,
    ItemFailed,
    BlacklistHit,
    PullRequestLinked,
    Note,
}

/// T2 `StandingOrder` wire shape.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StandingOrder {
    pub id: String,
    pub cron_job_id: String,
    pub case_id: String,
    pub prompt: String,
    pub schedule_ref: String,
}

/// T2 `BlacklistEntry` wire shape.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BlacklistEntry {
    pub kind: BlacklistKind,
    pub pattern: String,
    pub reason: String,
}

/// T2 `BlacklistKind` wire shape (`snake_case`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BlacklistKind {
    #[default]
    Path,
    Command,
    ExternalAction,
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

impl WorkCaseState {
    fn label(self, text: &ShellText) -> &str {
        match self {
            Self::Proposed => &text.the_host_state_proposed,
            Self::Active => &text.the_host_state_active,
            Self::Blocked => &text.the_host_state_blocked,
            Self::Review => &text.the_host_state_review,
            Self::Closed => &text.the_host_state_closed,
            Self::Cancelled => &text.the_host_state_cancelled,
            Self::Archived => &text.the_host_state_archived,
        }
    }
}

impl BlacklistKind {
    fn label(self, text: &ShellText) -> &str {
        match self {
            Self::Path => &text.the_host_blacklist_kind_path,
            Self::Command => &text.the_host_blacklist_kind_command,
            Self::ExternalAction => &text.the_host_blacklist_kind_external,
        }
    }
}

/// Everything the workbench card renders. Owned by the shell window (one
/// page state per window, like the task board).
#[derive(Debug, Clone)]
pub(crate) struct TheHostPageState {
    pub snapshot: WorkboardSnapshot,
    pub standing_orders: Vec<StandingOrder>,
    /// Enablement by managed cron job id, seeded from the fixture.
    pub standing_order_enabled: BTreeMap<String, bool>,
    pub blacklist: Vec<BlacklistEntry>,
    /// The subject's on-duty switch; pausing stops standing-order triggers.
    pub on_duty: bool,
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
            blacklist: serde_json::from_str(FIXTURE_BLACKLIST)
                .expect("embedded the-host fixture blacklist is valid JSON"),
            on_duty: true,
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
            // Loud fixture banner: R0 renders demo data; the host service is
            // wired in T13/T14 and the page must never claim otherwise.
            div()
                .debug_selector(|| "the-host-fixture-note".to_string())
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(text.the_host_fixture_note.clone()),
        );

    column = column.child(render_overview(state, text, cx));
    column = column.child(render_cases(state, text, cx));

    column = column.child(render_standing_orders(state, view.clone(), text, cx));
    column = column.child(render_blacklist(state, text, cx));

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

fn render_cases(state: &TheHostPageState, text: &ShellText, cx: &App) -> gpui_kit::AnyElement {
    let mut card = scene_card("the-host-cases", cx).child(scene_card_head(
        format!(
            "{} ({})",
            text.the_host_cases_title,
            state.snapshot.cases.len()
        ),
        Some(text.the_host_cases_desc.clone()),
        None,
        cx,
    ));
    for (index, case) in state.snapshot.cases.iter().enumerate() {
        let selector = format!("the-host-case-{}", case.id);
        let badge_tone = match case.state {
            WorkCaseState::Active => cx.theme().success,
            WorkCaseState::Blocked => cx.theme().danger,
            WorkCaseState::Review => cx.theme().info,
            WorkCaseState::Proposed => cx.theme().warning,
            WorkCaseState::Closed | WorkCaseState::Cancelled | WorkCaseState::Archived => {
                cx.theme().muted_foreground
            }
        };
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

        let next_text = case
            .next_action
            .clone()
            .unwrap_or_else(|| text.the_host_case_awaiting_owner.clone());
        let body = div()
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
                            .child(badge(case.state.label(text).to_string(), badge_tone, cx)),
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
                            .child(text.the_host_case_next.clone()),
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
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(text.the_host_case_verify.clone()),
                    )
                    .child(
                        div()
                            .debug_selector(move || verify_selector.clone())
                            .child(badge(verification_label, verification_tone, cx)),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(text.the_host_case_pr.clone()),
                    )
                    .child(
                        match case_pull_request_url(&case.id, &state.snapshot.recent_events) {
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
            );

        card = card.child(
            scene_card_row(index > 0, cx)
                .debug_selector(move || selector.clone())
                .child(body),
        );
    }
    card.into_any_element()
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
            "{} · {} {}",
            order.schedule_ref, text.the_host_orders_case, order.case_id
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
                                            shell
                                                .the_host
                                                .standing_order_enabled
                                                .insert(job_id, next);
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
                            entry.kind.label(text).to_string(),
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
        assert_eq!(state.snapshot.counts.total_cases, 3);
        assert_eq!(state.snapshot.counts.cases_awaiting_verification, 1);
        assert_eq!(state.snapshot.cases.len(), 3);
        // The snapshot keeps the read model's newest-updated-first order.
        let ids: Vec<&str> = state
            .snapshot
            .cases
            .iter()
            .map(|case| case.id.as_str())
            .collect();
        assert_eq!(ids, ["CASE-0007", "CASE-0006", "CASE-0005"]);
        assert_eq!(state.snapshot.cases[0].state, WorkCaseState::Active);
        assert_eq!(
            state.snapshot.cases[0].work_items[1].state,
            WorkItemState::NeedsVerification
        );
        assert!(state.snapshot.recent_events.iter().any(|event| {
            event.kind == WorkCaseEventKind::PullRequestLinked && event.case_id == "CASE-0006"
        }));
        assert_eq!(state.standing_orders.len(), 2);
        assert_eq!(state.blacklist.len(), 17);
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
        assert_eq!(
            state.standing_order_enabled.get("job-main-red"),
            Some(&true)
        );
        assert_eq!(
            state.standing_order_enabled.get("job-weekly-summary"),
            Some(&false)
        );
    }
}
