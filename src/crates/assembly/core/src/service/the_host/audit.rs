//! TheHost audit facts: best-effort ledger traces for blacklist hits and
//! permission decisions.
//!
//! A policy deny that the enforced blacklist also produces lands two audit
//! facts: a loud English log line, and one `blacklist_hit` ledger event on
//! every work case attributed to the run (= session). Permission decisions
//! that denied or cancelled a tool call land plain `note` events whose
//! stable detail prefix keeps them out of knowledge distillation.
//! The audit observes the decision and never blocks it: a missing ledger
//! service, a run without cases, or a failed append only logs and returns.

use openbitfun_product_domains::the_host::{
    default_blacklist_entries, matching_blacklist_entry, WorkCaseEventKind,
};
use openbitfun_product_domains::tool_permissions::PermissionResourceCaseSensitivity;

use super::service::{
    get_global_the_host_service, TheHostService, PERMISSION_CANCELLED_NOTE_PREFIX,
    PERMISSION_DENIED_NOTE_PREFIX,
};

/// Best-effort blacklist audit for one policy-denied tool intent, landing
/// facts through the process-wide ledger service when one is installed.
/// Returns whether the enforced blacklist covered the deny, so callers can
/// avoid duplicating the same fact in the permission lane.
pub async fn audit_blacklist_hit(
    session_id: &str,
    action: &str,
    resources: &[String],
    case_sensitivity: PermissionResourceCaseSensitivity,
    read_only: bool,
) -> bool {
    let service = get_global_the_host_service();
    audit_blacklist_hit_against(
        service.as_deref(),
        session_id,
        action,
        resources,
        case_sensitivity,
        read_only,
    )
    .await
}

/// The testable core: identical behavior against an explicit service.
async fn audit_blacklist_hit_against(
    service: Option<&TheHostService>,
    session_id: &str,
    action: &str,
    resources: &[String],
    case_sensitivity: PermissionResourceCaseSensitivity,
    read_only: bool,
) -> bool {
    // First covered resource wins: the deny reports the whole intent, the
    // event names the entry that explains it. Shell intents carry one
    // command, so this is the common shape.
    let Some((resource, entry)) = resources.iter().find_map(|resource| {
        matching_blacklist_entry(
            default_blacklist_entries(),
            action,
            resource,
            case_sensitivity,
            read_only,
        )
        .map(|entry| (resource.as_str(), entry))
    }) else {
        return false;
    };

    let detail = format!(
        "{action} \"{resource}\" matched blacklist pattern \"{}\" ({})",
        entry.pattern, entry.reason
    );
    log::warn!(
        "TheHost blacklist hit: session={session_id} action={action} resource=\"{resource}\" pattern=\"{}\" reason=\"{}\"",
        entry.pattern, entry.reason
    );
    land_on_run_cases(
        service,
        session_id,
        WorkCaseEventKind::BlacklistHit,
        &detail,
    )
    .await;
    true
}

/// Best-effort permission audit for one denied tool call. Infallible by
/// design: the deny already happened and automation must not be blocked by
/// an audit failure (the host principle: non-safety facts never gate work).
/// `source` is one of `user-rule`, `model`, `system`, `interactive`, `hook`.
pub async fn audit_permission_denied(session_id: &str, tool_name: &str, source: &str) {
    let service = get_global_the_host_service();
    audit_permission_denied_against(service.as_deref(), session_id, tool_name, source).await;
}

/// The testable core of [`audit_permission_denied`].
async fn audit_permission_denied_against(
    service: Option<&TheHostService>,
    session_id: &str,
    tool_name: &str,
    source: &str,
) {
    let detail = format!("{PERMISSION_DENIED_NOTE_PREFIX}{tool_name} ({source})");
    log::warn!("TheHost permission denied: session={session_id} tool={tool_name} source={source}");
    land_on_run_cases(service, session_id, WorkCaseEventKind::Note, &detail).await;
}

/// Best-effort permission audit for one interactive tool-call cancellation.
/// Same infallible contract as [`audit_permission_denied`].
pub async fn audit_permission_cancelled(session_id: &str, tool_name: &str) {
    let service = get_global_the_host_service();
    audit_permission_cancelled_against(service.as_deref(), session_id, tool_name).await;
}

/// The testable core of [`audit_permission_cancelled`].
async fn audit_permission_cancelled_against(
    service: Option<&TheHostService>,
    session_id: &str,
    tool_name: &str,
) {
    let detail = format!("{PERMISSION_CANCELLED_NOTE_PREFIX}{tool_name}");
    log::warn!("TheHost permission cancelled: session={session_id} tool={tool_name}");
    land_on_run_cases(service, session_id, WorkCaseEventKind::Note, &detail).await;
}

/// Lands one audit fact on every case the run serves, through the public
/// ledger API. Facts can follow closure: terminal cases still accept events.
async fn land_on_run_cases(
    service: Option<&TheHostService>,
    session_id: &str,
    kind: WorkCaseEventKind,
    detail: &str,
) {
    let Some(service) = service else {
        return;
    };
    for case_id in service.case_ids_for_run(session_id).await {
        if let Err(error) = service
            .append_case_event(
                &case_id,
                kind,
                Some(session_id.to_string()),
                Some(detail.to_string()),
            )
            .await
        {
            log::warn!("TheHost audit event append failed: case={case_id} error={error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Arc;

    use crate::infrastructure::PathManager;

    const SENSITIVE: PermissionResourceCaseSensitivity =
        PermissionResourceCaseSensitivity::Sensitive;

    fn temp_user_root() -> PathBuf {
        std::env::temp_dir().join(format!(
            "openbitfun_the_host_audit_test_{}",
            uuid::Uuid::new_v4().simple()
        ))
    }

    async fn new_service(user_root: PathBuf) -> TheHostService {
        TheHostService::new(Arc::new(PathManager::with_user_root_for_tests(user_root)))
            .await
            .expect("the_host service creation")
    }

    async fn hit(
        service: Option<&TheHostService>,
        session: &str,
        action: &str,
        resources: &[&str],
    ) {
        let owned: Vec<String> = resources.iter().map(|value| value.to_string()).collect();
        audit_blacklist_hit_against(service, session, action, &owned, SENSITIVE, false).await;
    }

    #[tokio::test]
    async fn the_host_audit_only_lands_mutate_hits_for_non_read_only_commands() {
        let service = new_service(temp_user_root()).await;
        let case = service
            .create_case("inspect system paths".to_string(), None)
            .await
            .expect("create");
        service
            .link_run(&case.id, "session_1")
            .await
            .expect("link run");
        let resources = vec!["ls /usr/lib/x86_64-linux-gnu/cmake".to_string()];

        // The same command text: a proven read-only plan is not a hit for a
        // mutate-only entry, a non-read-only classification still is.
        assert!(
            !audit_blacklist_hit_against(
                Some(&service),
                "session_1",
                "process.execute",
                &resources,
                SENSITIVE,
                true,
            )
            .await
        );
        assert!(
            audit_blacklist_hit_against(
                Some(&service),
                "session_1",
                "process.execute",
                &resources,
                SENSITIVE,
                false,
            )
            .await
        );
    }

    #[tokio::test]
    async fn the_host_audit_lands_blacklist_hit_events_on_cases_of_the_run() {
        let service = new_service(temp_user_root()).await;
        let case = service
            .create_case("guard the machine".to_string(), None)
            .await
            .expect("create");
        service
            .link_run(&case.id, "session_1")
            .await
            .expect("link run");

        hit(Some(&service), "session_1", "bash", &["rm -rf target"]).await;

        let snapshot = service.workboard_snapshot().await;
        let event = snapshot
            .recent_events
            .iter()
            .find(|event| event.kind == WorkCaseEventKind::BlacklistHit)
            .expect("blacklist hit must land a ledger event");
        assert_eq!(event.case_id, case.id);
        assert_eq!(event.run_id.as_deref(), Some("session_1"));
        let detail = event.detail.as_deref().expect("audit detail present");
        assert!(
            detail.contains("rm -rf *"),
            "detail names the pattern: {detail}"
        );
        assert!(
            detail.contains("forced recursive deletion"),
            "detail names the reason: {detail}"
        );
        assert!(
            detail.contains("rm -rf target"),
            "detail names the resource"
        );
    }

    #[tokio::test]
    async fn the_host_audit_stays_silent_outside_the_blacklist() {
        let service = new_service(temp_user_root()).await;
        let case = service
            .create_case("normal work".to_string(), None)
            .await
            .expect("create");
        service
            .link_run(&case.id, "session_1")
            .await
            .expect("link run");

        // Normal command: denied or not, the blacklist never covered it.
        hit(Some(&service), "session_1", "bash", &["cargo test --lib"]).await;
        // Non-shell actions are outside the blacklist's honest coverage.
        hit(Some(&service), "session_1", "edit", &["/etc/hosts"]).await;

        let snapshot = service.workboard_snapshot().await;
        assert!(
            !snapshot
                .recent_events
                .iter()
                .any(|event| event.kind == WorkCaseEventKind::BlacklistHit),
            "non-blacklist denies must not land audit events"
        );
    }

    #[tokio::test]
    async fn the_host_audit_survives_missing_service_and_unlinked_runs() {
        // No ledger installed: the log line is the whole audit, no panic.
        hit(None, "session_1", "bash", &["git push --force origin main"]).await;

        // A run with no attributed case has nowhere to land the fact.
        let service = new_service(temp_user_root()).await;
        service
            .create_case("unlinked".to_string(), None)
            .await
            .expect("create");
        hit(Some(&service), "session_other", "bash", &["shred data.bin"]).await;
        let snapshot = service.workboard_snapshot().await;
        assert!(
            !snapshot
                .recent_events
                .iter()
                .any(|event| event.kind == WorkCaseEventKind::BlacklistHit),
            "facts only land on cases the run serves"
        );
    }

    #[tokio::test]
    async fn the_host_audit_reaches_terminal_cases_and_every_serving_case() {
        let service = new_service(temp_user_root()).await;
        let closed = service
            .create_case("closed earlier".to_string(), None)
            .await
            .expect("create");
        let active = service
            .create_case("still open".to_string(), None)
            .await
            .expect("create");
        service
            .link_run(&closed.id, "session_1")
            .await
            .expect("link closed");
        service
            .link_run(&active.id, "session_1")
            .await
            .expect("link active");
        service
            .transition_case(
                &closed.id,
                openbitfun_product_domains::the_host::WorkCaseState::Cancelled,
            )
            .await
            .expect("cancel");

        // Facts can follow closure: every case the run serves gets the event.
        hit(
            Some(&service),
            "session_1",
            "bash",
            &["git push --force origin main"],
        )
        .await;

        let snapshot = service.workboard_snapshot().await;
        let hit_cases: Vec<&str> = snapshot
            .recent_events
            .iter()
            .filter(|event| event.kind == WorkCaseEventKind::BlacklistHit)
            .map(|event| event.case_id.as_str())
            .collect();
        assert_eq!(hit_cases.len(), 2, "every serving case gets the fact");
        assert!(hit_cases.contains(&closed.id.as_str()));
        assert!(hit_cases.contains(&active.id.as_str()));
    }

    async fn denied(service: Option<&TheHostService>, session: &str, tool: &str, source: &str) {
        audit_permission_denied_against(service, session, tool, source).await;
    }

    #[tokio::test]
    async fn the_host_audit_lands_permission_denied_notes_for_every_source() {
        let service = new_service(temp_user_root()).await;
        let case = service
            .create_case("guard the machine".to_string(), None)
            .await
            .expect("create");
        service
            .link_run(&case.id, "session_1")
            .await
            .expect("link run");

        let sources = ["user-rule", "model", "system", "interactive", "hook"];
        for source in sources {
            denied(Some(&service), "session_1", "bash", source).await;
        }

        let snapshot = service.workboard_snapshot().await;
        let mut denied_details: Vec<String> = snapshot
            .recent_events
            .iter()
            .filter(|event| {
                event.kind == WorkCaseEventKind::Note
                    && event
                        .detail
                        .as_deref()
                        .is_some_and(|detail| detail.starts_with("permission denied: "))
            })
            .filter_map(|event| event.detail.clone())
            .collect();
        denied_details.sort();
        let mut expected: Vec<String> = ["user-rule", "model", "system", "interactive", "hook"]
            .into_iter()
            .map(|source| format!("permission denied: bash ({source})"))
            .collect();
        expected.sort();
        assert_eq!(denied_details, expected);
        let event = snapshot
            .recent_events
            .iter()
            .find(|event| {
                event
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail == "permission denied: bash (user-rule)")
            })
            .expect("denied note present");
        assert_eq!(event.case_id, case.id);
        assert_eq!(event.run_id.as_deref(), Some("session_1"));
    }

    #[tokio::test]
    async fn the_host_audit_lands_permission_cancelled_notes() {
        let service = new_service(temp_user_root()).await;
        let case = service
            .create_case("cancel work".to_string(), None)
            .await
            .expect("create");
        service
            .link_run(&case.id, "session_1")
            .await
            .expect("link run");

        audit_permission_cancelled_against(Some(&service), "session_1", "write").await;

        let snapshot = service.workboard_snapshot().await;
        let event = snapshot
            .recent_events
            .iter()
            .find(|event| {
                event.kind == WorkCaseEventKind::Note
                    && event.detail.as_deref() == Some("permission cancelled: write")
            })
            .expect("cancelled note lands on the run's case");
        assert_eq!(event.case_id, case.id);
        assert_eq!(event.run_id.as_deref(), Some("session_1"));
        assert!(
            !snapshot
                .recent_events
                .iter()
                .any(|event| event.kind == WorkCaseEventKind::BlacklistHit),
            "permission facts never pose as blacklist hits"
        );
    }

    #[tokio::test]
    async fn the_host_audit_permission_facts_survive_missing_service_and_unlinked_runs() {
        // No ledger installed: the log line is the whole audit, no panic.
        denied(None, "session_1", "bash", "hook").await;
        audit_permission_cancelled_against(None, "session_1", "bash").await;

        // A run with no attributed case has nowhere to land the fact.
        let service = new_service(temp_user_root()).await;
        service
            .create_case("unlinked".to_string(), None)
            .await
            .expect("create");
        denied(Some(&service), "session_other", "bash", "model").await;
        audit_permission_cancelled_against(Some(&service), "session_other", "bash").await;

        let snapshot = service.workboard_snapshot().await;
        assert!(
            !snapshot.recent_events.iter().any(|event| {
                event.detail.as_deref().is_some_and(|detail| {
                    detail.starts_with("permission denied: ")
                        || detail.starts_with("permission cancelled: ")
                })
            }),
            "facts only land on cases the run serves"
        );
    }

    #[tokio::test]
    async fn the_host_audit_permission_prefixes_are_distillation_excluded() {
        for prefix in [
            "permission denied: bash (model)",
            "permission cancelled: bash",
        ] {
            assert!(
                super::super::service::is_audit_note_detail(prefix),
                "audit prefix must stay out of knowledge distillation: {prefix}"
            );
        }
    }
}
