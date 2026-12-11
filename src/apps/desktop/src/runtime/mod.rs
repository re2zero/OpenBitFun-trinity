//! Desktop projection of the neutral product command runtime (r7 T6).
//!
//! The session application boundary, runtime context, and permission pump
//! moved to `openbitfun-product-commands` so the GPUI web host serves the same
//! surface. This module keeps every `crate::runtime` import path valid and
//! owns the desktop-specific pieces: the ACP-backed host effects and the
//! Tauri permission event projection.

pub use openbitfun_product_commands::runtime::{
    DesktopRuntimeContext, DesktopSessionApplication, DesktopSessionApplicationError,
    DesktopSessionApplicationResult, DesktopSessionExecutionSnapshot, DesktopSessionHostEffects,
    DesktopSessionScopeRequest, DesktopSessionViewRestore, DesktopSessionWithTurnsRestore,
    PermissionEventSink, UiSessionMetadataField,
};

mod session_host_effects;

pub(crate) use session_host_effects::{AcpJournalAdapter, ProductionDesktopSessionHostEffects};

use openbitfun_agent_runtime::sdk::PermissionRequestEvent;
use tauri::Emitter;

/// Tauri projection of Agent permission events.
///
/// The shared pump (in `openbitfun-product-commands`) owns subscription, lag
/// recovery, and stream-closed reconciliation; this sink owns the desktop
/// transport: Tauri event emission plus remote peer fan-out.
pub(crate) struct TauriPermissionEventSink {
    app: tauri::AppHandle,
}

impl TauriPermissionEventSink {
    pub(crate) fn new(app: tauri::AppHandle) -> Self {
        Self { app }
    }
}

impl PermissionEventSink for TauriPermissionEventSink {
    fn project(&self, event: &PermissionRequestEvent) {
        let fanout = crate::api::peer_host_invoke::track_permission_event(event);
        if fanout {
            if let Ok(payload) = serde_json::to_value(event) {
                crate::api::remote_connect_api::maybe_fanout_peer_ui_event(
                    "permission://event",
                    payload,
                );
            }
        }
        let _ = self.app.emit("permission://event", event);
    }

    fn on_stream_closed(&self) {
        let request_ids = crate::api::peer_host_invoke::take_tracked_permission_requests();
        tauri::async_runtime::spawn(async move {
            if let Err(error) = crate::api::peer_host_invoke::fail_closed_permission_requests(
                request_ids,
                "Peer permission event stream closed",
            )
            .await
            {
                log::warn!("Peer permission requests were not fully cancelled: {error}");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn desktop_runtime_wiring_reuses_existing_core_owners() {
        let app_source = include_str!("../lib.rs");
        assert!(app_source.contains("DesktopRuntimeContext::build("));
        assert!(app_source.contains(".manage(desktop_runtime)"));

        let session_commands = include_str!("../api/session_api.rs");
        assert_eq!(
            session_commands.matches("PersistenceManager::new").count(),
            0,
            "Tauri Session commands must delegate persistence ownership to the application boundary"
        );

        let snapshot_commands = include_str!("../api/snapshot_service.rs");
        assert!(snapshot_commands.contains("begin_snapshot_history_read"));
        assert!(snapshot_commands.contains("open_snapshot_manager_for_view"));
        assert!(snapshot_commands.contains("ensure_local_snapshot_mutation_path"));

        let rollback_source = &snapshot_commands[snapshot_commands
            .find("pub async fn rollback_session_to_turn")
            .expect("rollback command must exist")..];
        let remote_guard = rollback_source
            .find("ensure_complete_rollback_supported")
            .expect("remote rollback guard must remain host-owned");
        let runtime_revert = rollback_source
            .find(".rollback_session_to_turn(request)")
            .expect("rollback must delegate to the Agent Session transaction");
        assert!(remote_guard < runtime_revert);
    }

    #[test]
    fn desktop_session_writes_reuse_the_coordinator_ownership_owner() {
        let app_entrypoint = include_str!("../lib.rs");
        let agentic_api = include_str!("../api/agentic_api.rs");
        let remote_connect_api = include_str!("../api/remote_connect_api.rs");
        let snapshot_api = include_str!("../api/snapshot_service.rs");

        assert!(
            app_entrypoint.contains("CoreRuntimeOwnership::embedded"),
            "Desktop composition must inject one lazy multi-workspace Core owner"
        );

        let create_session = agentic_api
            .split_once("pub async fn create_session")
            .expect("create_session")
            .1
            .split_once("pub async fn update_session_model")
            .expect("create_session boundary")
            .0;
        assert!(
            create_session.contains("session_application()")
                && create_session.contains("ensure_workspace_runtime_ownership"),
            "Desktop session creation must validate remote facts through the shared application scope resolver"
        );

        for (mutation, end) in [
            ("if is_idempotent_review_create", "let config = request"),
            (
                "pub async fn set_session_memory_mode",
                "pub async fn clear_session_thread_goal",
            ),
        ] {
            let source = agentic_api
                .split_once(mutation)
                .unwrap_or_else(|| panic!("missing Desktop mutation: {mutation}"))
                .1
                .split_once(end)
                .unwrap_or_else(|| panic!("missing Desktop mutation boundary: {end}"))
                .0;
            assert!(
                source.contains("ensure_workspace_runtime_ownership")
                    || source.contains("ensure_session_runtime_ownership"),
                "Desktop mutation {mutation} must pass through the Core ownership owner"
            );
        }

        for retired_mutation in [
            "pub async fn account_import_remote_sessions",
            "pub async fn account_fetch_session_turns",
            "async fn import_session_bundle",
            "async fn pull_and_reconcile",
        ] {
            assert!(
                !remote_connect_api.contains(retired_mutation),
                "retired cloud import {retired_mutation} must not mutate controller sessions"
            );
        }
        let device_dispatch = remote_connect_api
            .split_once("async fn execute_local_remote_command(")
            .expect("device command dispatcher")
            .1
            .split_once("#[cfg(test)]")
            .expect("device command dispatcher boundary")
            .0;
        assert!(
            device_dispatch.contains("crate::api::peer_host_invoke::dispatch(command, args.clone())")
                && device_dispatch.contains("server.dispatch(other).await"),
            "device commands must reuse the host and RemoteServer dispatchers that own runtime access"
        );

        for mutation in [
            "pub async fn rollback_session",
            "pub async fn rollback_session_to_turn",
            "pub async fn accept_session",
            "pub async fn accept_file",
            "pub async fn reject_file",
            "pub async fn accept_operation",
            "pub async fn reject_operation",
        ] {
            let source = snapshot_api
                .split_once(mutation)
                .unwrap_or_else(|| panic!("missing snapshot mutation: {mutation}"))
                .1
                .split_once("#[tauri::command]")
                .unwrap_or_else(|| panic!("missing snapshot mutation boundary: {mutation}"))
                .0;
            assert!(
                source.contains("ensure_local_runtime_ownership"),
                "snapshot mutation {mutation} must acquire ownership before side effects"
            );
        }
    }
}
