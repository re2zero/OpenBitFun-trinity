//! Workspace command projections (r7 T9).
//!
//! The desktop Tauri handlers and the GPUI web host share the request shapes
//! and the workspace-service semantics: startup snapshot, read-side catalog
//! queries, and open/activate. Host-owned side effects (window/session reload,
//! identity watchers) stay on the host side; the neutral part is exactly the
//! catalog mutation.

use openbitfun_core::service::workspace::manager::WorkspaceInfo;
use openbitfun_core::service::workspace::WorkspaceService;
use serde::{Deserialize, Serialize};

use crate::dto::WorkspaceInfoDto;

/// The startup snapshot the frontend's `initialize_workspace_startup_state`
/// contract expects (same wire shape as the desktop DTO).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceStartupStateSnapshot {
    pub cleanup_removed_count: usize,
    pub current_workspace: Option<WorkspaceInfoDto>,
    pub recent_workspaces: Vec<WorkspaceInfoDto>,
    pub opened_workspaces: Vec<WorkspaceInfoDto>,
    pub assistant_workspaces: Vec<WorkspaceInfoDto>,
    pub primary_assistant_workspace_id: Option<String>,
    /// Legacy single remote-workspace pointer; the web host has no SSH connect
    /// surface yet, so it answers `null`.
    pub legacy_remote_workspace: Option<crate::state::RemoteWorkspace>,
}

/// `open_workspace` request (ID-aware selection, folder creation, or the
/// upgrade-only path payload). Field names match the desktop command.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct OpenWorkspaceRequest {
    #[serde(default, rename = "createLocal")]
    pub create_local: bool,
    #[serde(default, rename = "workspaceId")]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub path: String,
    #[serde(default, rename = "remoteConnectionId")]
    pub remote_connection_id: Option<String>,
}

fn dto(workspace: &WorkspaceInfo) -> WorkspaceInfoDto {
    WorkspaceInfoDto::from_workspace_info(workspace)
}

/// The effective current workspace: the service selection, or the host's
/// active workspace when the shared catalog has no current selection (the
/// GPUI shell tracks its own active workspace per process).
pub async fn current_workspace(
    service: &WorkspaceService,
    host_current: Option<&WorkspaceInfo>,
) -> Option<WorkspaceInfoDto> {
    match service.get_current_workspace().await {
        Some(workspace) => Some(dto(&workspace)),
        None => host_current.map(dto),
    }
}

pub async fn recent_workspaces(service: &WorkspaceService) -> Vec<WorkspaceInfoDto> {
    service
        .get_recent_workspaces()
        .await
        .iter()
        .map(dto)
        .collect()
}

/// Opened workspaces plus the host's active workspace when the catalog does
/// not list it (the shell registers its workspace without opening it in the
/// shared catalog, so the frontend must still see a usable workbench).
pub async fn opened_workspaces(
    service: &WorkspaceService,
    host_current: Option<&WorkspaceInfo>,
) -> Vec<WorkspaceInfoDto> {
    let mut opened = service
        .get_opened_workspaces()
        .await
        .iter()
        .map(dto)
        .collect::<Vec<_>>();
    if let Some(host_current) = host_current {
        if !opened
            .iter()
            .any(|workspace| workspace.id == host_current.id)
        {
            opened.push(dto(host_current));
        }
    }
    opened
}

/// Collect the startup snapshot. Invalid-workspace cleanup is best effort: a
/// cleanup failure must not block startup, so it degrades to a zero count
/// with a logged warning.
pub async fn startup_state(
    service: &WorkspaceService,
    host_current: Option<&WorkspaceInfo>,
) -> WorkspaceStartupStateSnapshot {
    let cleanup_removed_count = match service.cleanup_invalid_workspaces().await {
        Ok(removed) => removed,
        Err(error) => {
            log::warn!("Failed to clean invalid workspaces at startup: {error}");
            0
        }
    };
    let current_workspace = current_workspace(service, host_current).await;
    let recent_workspaces = recent_workspaces(service).await;
    let opened_workspaces = opened_workspaces(service, host_current).await;
    let assistant_workspaces = service
        .get_assistant_workspaces()
        .await
        .iter()
        .map(dto)
        .collect();
    let primary_assistant_workspace_id = service
        .get_primary_assistant_workspace()
        .await
        .map(|workspace| workspace.id);
    WorkspaceStartupStateSnapshot {
        cleanup_removed_count,
        current_workspace,
        recent_workspaces,
        opened_workspaces,
        assistant_workspaces,
        primary_assistant_workspace_id,
        legacy_remote_workspace: None,
    }
}

/// Open one workspace by ID, folder creation, or the upgrade-only path
/// payload; returns the opened record.
pub async fn open_workspace(
    service: &WorkspaceService,
    request: OpenWorkspaceRequest,
) -> Result<WorkspaceInfoDto, String> {
    let result = if let Some(id) = request.workspace_id.as_deref() {
        service.open_workspace_by_id(id).await
    } else if request.create_local {
        service.open_workspace(request.path.into()).await
    } else {
        // Upgrade-only request adapter; normal selection always supplies ID.
        service
            .upgrade_legacy_workspace_open(
                request.path.into(),
                request.remote_connection_id.as_deref(),
                None,
            )
            .await
    };
    result
        .map(|workspace| dto(&workspace))
        .map_err(|error| format!("Failed to open workspace: {error}"))
}

/// Make one opened workspace the active selection; returns the new current
/// record.
///
/// A host's own workspace may exist in the catalog without being opened in the
/// shared selection (the GPUI shell registers its workspace without touching
/// the desktop/CLI catalog). Activating it is the same user action that opens
/// it, so a not-opened rejection retries through the ID-aware open path once.
pub async fn set_active_workspace(
    service: &WorkspaceService,
    workspace_id: &str,
) -> Result<WorkspaceInfoDto, String> {
    match service.set_active_workspace(workspace_id).await {
        Ok(()) => {}
        Err(activate_error) => {
            log::debug!(
                "Workspace {workspace_id} was not opened for activation ({activate_error}); opening it by ID first"
            );
            service
                .open_workspace_by_id(workspace_id)
                .await
                .map_err(|error| format!("Failed to open workspace: {error}"))?;
            service
                .set_active_workspace(workspace_id)
                .await
                .map_err(|error| format!("Failed to set active workspace: {error}"))?;
        }
    }
    let workspace = service
        .get_current_workspace()
        .await
        .ok_or_else(|| "Active workspace not found after switching".to_string())?;
    Ok(dto(&workspace))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_request_accepts_the_desktop_wire_shape() {
        let request: OpenWorkspaceRequest = serde_json::from_value(serde_json::json!({
            "createLocal": true,
            "path": "/tmp/project",
            "workspaceId": "ws-1",
            "remoteConnectionId": "conn-1"
        }))
        .expect("deserializes");
        assert!(request.create_local);
        assert_eq!(request.path, "/tmp/project");
        assert_eq!(request.workspace_id.as_deref(), Some("ws-1"));
        assert_eq!(request.remote_connection_id.as_deref(), Some("conn-1"));

        let minimal: OpenWorkspaceRequest =
            serde_json::from_value(serde_json::json!({})).expect("all fields optional");
        assert!(!minimal.create_local);
        assert!(minimal.workspace_id.is_none());
    }

    #[test]
    fn startup_snapshot_serializes_with_the_frontend_contract() {
        let snapshot = WorkspaceStartupStateSnapshot {
            cleanup_removed_count: 1,
            current_workspace: None,
            recent_workspaces: Vec::new(),
            opened_workspaces: Vec::new(),
            assistant_workspaces: Vec::new(),
            primary_assistant_workspace_id: None,
            legacy_remote_workspace: None,
        };
        let value = serde_json::to_value(&snapshot).expect("serializable");
        assert_eq!(value["cleanupRemovedCount"], 1);
        assert!(value.get("currentWorkspace").is_some());
        assert!(value.get("openedWorkspaces").is_some());
        assert!(value.get("assistantWorkspaces").is_some());
        assert!(value.get("legacyRemoteWorkspace").is_some());
    }
}
