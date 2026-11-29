//! TheHost blacklist audit: best-effort facts for enforced-deny hits.
//!
//! A policy deny that the enforced blacklist also produces lands two audit
//! facts: a loud English log line, and one `blacklist_hit` ledger event on
//! every work case attributed to the run (= session). The audit observes the
//! deny and never blocks it: a missing ledger service, a run without cases,
//! or a failed append only logs and returns.

use openbitfun_product_domains::the_host::{
    default_blacklist_entries, matching_blacklist_entry, WorkCaseEventKind,
};
use openbitfun_product_domains::tool_permissions::PermissionResourceCaseSensitivity;

use super::service::{get_global_the_host_service, TheHostService};

/// Best-effort blacklist audit for one policy-denied tool intent, landing
/// facts through the process-wide ledger service when one is installed.
pub async fn audit_blacklist_hit(
    session_id: &str,
    action: &str,
    resources: &[String],
    case_sensitivity: PermissionResourceCaseSensitivity,
) {
    let service = get_global_the_host_service();
    audit_blacklist_hit_against(
        service.as_deref(),
        session_id,
        action,
        resources,
        case_sensitivity,
    )
    .await;
}

/// The testable core: identical behavior against an explicit service.
async fn audit_blacklist_hit_against(
    service: Option<&TheHostService>,
    session_id: &str,
    action: &str,
    resources: &[String],
    case_sensitivity: PermissionResourceCaseSensitivity,
) {
    // First covered resource wins: the deny reports the whole intent, the
    // event names the entry that explains it. Shell intents carry one
    // command, so this is the common shape.
    let Some((resource, entry)) = resources.iter().find_map(|resource| {
        matching_blacklist_entry(
            default_blacklist_entries(),
            action,
            resource,
            case_sensitivity,
        )
        .map(|entry| (resource.as_str(), entry))
    }) else {
        return;
    };

    let detail = format!(
        "{action} \"{resource}\" matched blacklist pattern \"{}\" ({})",
        entry.pattern, entry.reason
    );
    log::warn!(
        "TheHost blacklist hit: session={session_id} action={action} resource=\"{resource}\" pattern=\"{}\" reason=\"{}\"",
        entry.pattern, entry.reason
    );

    let Some(service) = service else {
        return;
    };
    for case_id in service.case_ids_for_run(session_id).await {
        // Facts can follow closure: terminal cases still accept events.
        if let Err(error) = service
            .append_case_event(
                &case_id,
                WorkCaseEventKind::BlacklistHit,
                Some(session_id.to_string()),
                Some(detail.clone()),
            )
            .await
        {
            log::warn!("TheHost blacklist audit event append failed: case={case_id} error={error}");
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
        audit_blacklist_hit_against(service, session, action, &owned, SENSITIVE).await;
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
}
