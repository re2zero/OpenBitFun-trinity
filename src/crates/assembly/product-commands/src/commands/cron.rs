//! Scheduled-job (todos / task-board) command projections (r7 T16).
//!
//! The scheduled-jobs surface runs on the core `CronService` the host
//! initializes (the shared `jobs.json` store guarded by the scheduling lease).
//! The workspace filter resolves through the shared workspace catalog so a
//! legacy path-only request still maps onto the authoritative workspace id;
//! a host without a workspace service answers the missing service instead of
//! listing silently unfiltered jobs.
//!
//! The command payloads stay identical to the Tauri desktop (r7 D9: operation
//! ids transfer unchanged).

use log::{debug, error};
use openbitfun_core::service::cron::{
    get_global_cron_service, CreateCronJobRequest, CronJob, CronJobTargetKind, CronService,
    UpdateCronJobRequest,
};
use openbitfun_core::service::workspace::WorkspaceService;
use serde::Deserialize;
use std::sync::Arc;

/// The host services the scheduled-job commands resolve through.
#[derive(Clone)]
pub struct CronCommandServices {
    /// Workspace catalog used to resolve legacy path/connection filters.
    /// A bare test harness may omit it; a filtered listing then answers
    /// "Workspace service is unavailable".
    pub workspace_service: Option<Arc<WorkspaceService>>,
}

impl CronCommandServices {
    pub fn new(workspace_service: Arc<WorkspaceService>) -> Self {
        Self {
            workspace_service: Some(workspace_service),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListCronJobsRequest {
    #[serde(default)]
    pub workspace_path: Option<String>,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub remote_connection_id: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub target_kind: Option<CronJobTargetKind>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCronJobCommandRequest {
    pub job_id: String,
    #[serde(flatten)]
    pub changes: UpdateCronJobRequest,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteCronJobRequest {
    pub job_id: String,
}

fn cron_service() -> Result<Arc<CronService>, String> {
    get_global_cron_service().ok_or_else(|| "Cron service is not initialized".to_string())
}

pub async fn list_cron_jobs(
    services: &CronCommandServices,
    request: ListCronJobsRequest,
) -> Result<Vec<CronJob>, String> {
    debug!(
        "Listing scheduled jobs: workspace_path={:?}, workspace_id={:?}, remote_connection_id={:?}, session_id={:?}, target_kind={:?}",
        request.workspace_path,
        request.workspace_id,
        request.remote_connection_id,
        request.session_id,
        request.target_kind
    );

    let service = cron_service()?;
    // Legacy wire ingress only. Filtering below has no path-based API.
    let workspace_id = if request.workspace_id.is_some()
        || request.workspace_path.is_some()
        || request.remote_connection_id.is_some()
    {
        let workspaces = services
            .workspace_service
            .as_ref()
            .ok_or_else(|| "Workspace service is unavailable".to_string())?;
        Some(
            workspaces
                .resolve_legacy_workspace_reference(
                    request.workspace_id.as_deref(),
                    request.workspace_path.as_deref().unwrap_or_default(),
                    request.remote_connection_id.as_deref(),
                    None,
                )
                .await
                .map_err(|error| error.to_string())?
                .ok_or_else(|| "Scheduled job workspace is unavailable".to_string())?
                .id,
        )
    } else {
        None
    };
    Ok(service
        .list_jobs_filtered(
            workspace_id.as_deref(),
            request.session_id.as_deref(),
            request.target_kind,
        )
        .await)
}

pub async fn create_cron_job(request: CreateCronJobRequest) -> Result<CronJob, String> {
    debug!(
        "Creating scheduled job: name={}, target={:?}",
        request.name, request.target
    );

    let service = cron_service()?;
    service.create_job(request).await.map_err(|error| {
        error!("Failed to create scheduled job: {}", error);
        format!("Failed to create scheduled job: {}", error)
    })
}

pub async fn update_cron_job(request: UpdateCronJobCommandRequest) -> Result<CronJob, String> {
    debug!("Updating scheduled job: job_id={}", request.job_id);

    let service = cron_service()?;
    service
        .update_job(&request.job_id, request.changes)
        .await
        .map_err(|error| {
            error!(
                "Failed to update scheduled job {}: {}",
                request.job_id, error
            );
            format!("Failed to update scheduled job: {}", error)
        })
}

pub async fn delete_cron_job(request: DeleteCronJobRequest) -> Result<bool, String> {
    debug!("Deleting scheduled job: job_id={}", request.job_id);

    let service = cron_service()?;
    service.delete_job(&request.job_id).await.map_err(|error| {
        error!(
            "Failed to delete scheduled job {}: {}",
            request.job_id, error
        );
        format!("Failed to delete scheduled job: {}", error)
    })
}

pub async fn notify_cron_host_ready() -> Result<(), String> {
    debug!("Received scheduled job host ready signal");

    let service = cron_service()?;
    // `start` is idempotent, so the frontend readiness signal can safely race
    // with the host fallback timer.
    service.start();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_request_accepts_the_legacy_and_current_shapes() {
        let legacy: ListCronJobsRequest = serde_json::from_value(serde_json::json!({
            "workspacePath": "/tmp/project"
        }))
        .unwrap();
        assert_eq!(legacy.workspace_path.as_deref(), Some("/tmp/project"));
        assert_eq!(legacy.workspace_id, None);
        assert_eq!(legacy.target_kind, None);

        let current: ListCronJobsRequest = serde_json::from_value(serde_json::json!({
            "workspaceId": "ws-1",
            "sessionId": "s-1",
            "targetKind": "session"
        }))
        .unwrap();
        assert_eq!(current.workspace_id.as_deref(), Some("ws-1"));
        assert_eq!(current.session_id.as_deref(), Some("s-1"));
        assert_eq!(current.target_kind, Some(CronJobTargetKind::Session));
    }

    #[test]
    fn update_request_flattens_the_change_fields() {
        let request: UpdateCronJobCommandRequest = serde_json::from_value(serde_json::json!({
            "jobId": "job-1",
            "name": "nightly",
            "enabled": false
        }))
        .unwrap();
        assert_eq!(request.job_id, "job-1");
        assert_eq!(request.changes.name.as_deref(), Some("nightly"));
        assert_eq!(request.changes.enabled, Some(false));
        assert_eq!(request.changes.schedule, None);
    }
}
