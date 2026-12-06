//! SSH task dispatch Tauri adapter (r7 T20).
//!
//! The command bodies moved to
//! `openbitfun_product_commands::commands::dispatch`; this module keeps the
//! Tauri command names and argument shapes, the desktop account-device RPC
//! bridge, and the Agent product-control entry.

use std::sync::Arc;

use async_trait::async_trait;
use openbitfun_core::infrastructure::PathManager;
use openbitfun_core::service::dispatch::{
    decode_device_dispatch_response, encode_device_dispatch_command, execute_dispatch_control,
    DeviceDispatchRpc, DispatchAccountAccess, DispatchAnswerRequest, DispatchAppendRequest,
    DispatchConnectionRequest, DispatchContinueRequest, DispatchJobRequest,
    DispatchListJobsRequest, DispatchListTargetsRequest, DispatchProbeTargetRequest,
    DispatchQueryJobRequest, DispatchSaveTranscriptRequest, DispatchStatusRequest,
    DispatchSubmitRequest, DispatchSyncResultRequest, DispatchTargetOption,
    DispatchTranscriptRequest, OutboundDispatchStore,
};
use openbitfun_core::service::remote_connect::account_runtime::AccountDevice;
use openbitfun_core::service::remote_ssh::dispatch_ssh::DispatchSshProbe;
use openbitfun_product_commands::commands::dispatch::{self as shared, DispatchCommandServices};
use openbitfun_product_domains::detached_dispatch_control::DetachedDispatchControlRequest;
use serde_json::Value;
use tauri::State;

use super::app_state::AppState;

struct AccountDeviceDispatchRpc;

#[async_trait]
impl DeviceDispatchRpc for AccountDeviceDispatchRpc {
    async fn invoke(&self, device_id: &str, command: &str, args: Value) -> anyhow::Result<Value> {
        let command_json = encode_device_dispatch_command(command, args)?;
        let raw = super::remote_connect_api::account_device_rpc(
            device_id.to_string(),
            command_json,
            None,
        )
        .await
        .map_err(anyhow::Error::msg)?;
        decode_device_dispatch_response(command, &raw)
    }
}

/// Desktop account session for the shared Agent dispatch-control executor.
struct DesktopDispatchAccountAccess;

#[async_trait]
impl DispatchAccountAccess for DesktopDispatchAccountAccess {
    async fn list_devices(&self) -> anyhow::Result<Vec<AccountDevice>> {
        let devices = super::remote_connect_api::account_list_devices()
            .await
            .map_err(anyhow::Error::msg)?;
        Ok(devices
            .into_iter()
            .map(|device| AccountDevice {
                device_id: device.device_id,
                device_name: device.device_name,
                device_kind: device.device_kind,
                device_alias: device.device_alias,
                device_model: device.device_model,
                device_os: device.device_os,
                device_os_version: device.device_os_version,
                device_client_version: device.device_client_version,
                device_client_protocol: device.device_client_protocol,
                compatible: device.compatible,
                online: device.online,
            })
            .collect())
    }

    fn device_rpc(&self) -> Arc<dyn DeviceDispatchRpc> {
        Arc::new(AccountDeviceDispatchRpc)
    }
}

/// Run one Agent product-control dispatch request on this desktop.
pub(crate) async fn execute_agent_dispatch_control(
    state: &AppState,
    path_manager: &PathManager,
    request: DetachedDispatchControlRequest,
) -> Result<Value, String> {
    let store = OutboundDispatchStore::new(path_manager);
    let ssh = state
        .get_ssh_manager_async()
        .await
        .map_err(|error| error.to_string());
    let local_device_id = super::remote_connect_api::remote_connect_get_device_info()
        .await
        .ok()
        .map(|device| device.device_id);
    let context = openbitfun_core::service::dispatch::DispatchControlContext {
        store: &store,
        ssh,
        account: Some(&DesktopDispatchAccountAccess),
        local_device_id,
    };
    execute_dispatch_control(&context, request)
        .await
        .map_err(|error| format!("{error:#}"))
}

fn services(state: &AppState, path_manager: &Arc<PathManager>) -> DispatchCommandServices {
    DispatchCommandServices::new(state.ssh_manager.clone(), path_manager.clone())
        .with_account(Arc::new(DesktopDispatchAccountAccess))
}

#[tauri::command]
pub async fn dispatch_list_targets(
    state: State<'_, AppState>,
    request: DispatchListTargetsRequest,
) -> Result<Vec<DispatchTargetOption>, String> {
    let local_device_id = if request.ssh_only {
        None
    } else {
        super::remote_connect_api::remote_connect_get_device_info()
            .await
            .ok()
            .map(|device| device.device_id)
    };
    shared::dispatch_list_targets(
        &services(&state, state.workspace_service.path_manager())
            .with_local_device_id(local_device_id),
        request,
    )
    .await
}

#[tauri::command]
pub async fn dispatch_probe_target(
    state: State<'_, AppState>,
    request: DispatchProbeTargetRequest,
) -> Result<DispatchSshProbe, String> {
    shared::dispatch_probe_target(
        &services(&state, state.workspace_service.path_manager()),
        request,
    )
    .await
}

#[tauri::command]
pub async fn dispatch_sync_model_config(
    state: State<'_, AppState>,
    request: DispatchConnectionRequest,
) -> Result<(), String> {
    shared::dispatch_sync_model_config(
        &services(&state, state.workspace_service.path_manager()),
        request,
    )
    .await
}

#[tauri::command]
pub async fn dispatch_submit(
    state: State<'_, AppState>,
    path_manager: State<'_, Arc<PathManager>>,
    request: DispatchSubmitRequest,
) -> Result<Value, String> {
    shared::dispatch_submit(&services(&state, &path_manager), request).await
}

#[tauri::command]
pub async fn dispatch_status(
    state: State<'_, AppState>,
    path_manager: State<'_, Arc<PathManager>>,
    request: DispatchStatusRequest,
) -> Result<Value, String> {
    shared::dispatch_status(&services(&state, &path_manager), request).await
}

/// Bring a job's work back into the controller's baseline worktree.
#[tauri::command]
pub async fn dispatch_sync_result(
    state: State<'_, AppState>,
    path_manager: State<'_, Arc<PathManager>>,
    request: DispatchSyncResultRequest,
) -> Result<Value, String> {
    shared::dispatch_sync_result(&services(&state, &path_manager), request).await
}

/// Start the next turn of a dispatch session.
#[tauri::command]
pub async fn dispatch_continue(
    state: State<'_, AppState>,
    path_manager: State<'_, Arc<PathManager>>,
    request: DispatchContinueRequest,
) -> Result<Value, String> {
    shared::dispatch_continue(&services(&state, &path_manager), request).await
}

#[tauri::command]
pub async fn dispatch_query(
    state: State<'_, AppState>,
    path_manager: State<'_, Arc<PathManager>>,
    request: DispatchQueryJobRequest,
) -> Result<Value, String> {
    shared::dispatch_query(&services(&state, &path_manager), request).await
}

#[tauri::command]
pub async fn dispatch_cancel(
    state: State<'_, AppState>,
    path_manager: State<'_, Arc<PathManager>>,
    request: DispatchJobRequest,
) -> Result<Value, String> {
    shared::dispatch_cancel(&services(&state, &path_manager), request).await
}

#[tauri::command]
pub async fn dispatch_list_jobs(
    state: State<'_, AppState>,
    path_manager: State<'_, Arc<PathManager>>,
    request: DispatchListJobsRequest,
) -> Result<Value, String> {
    shared::dispatch_list_jobs(&services(&state, &path_manager), request).await
}

#[tauri::command]
pub async fn dispatch_answer(
    state: State<'_, AppState>,
    path_manager: State<'_, Arc<PathManager>>,
    request: DispatchAnswerRequest,
) -> Result<Value, String> {
    shared::dispatch_answer(&services(&state, &path_manager), request).await
}

#[tauri::command]
pub async fn dispatch_append(
    state: State<'_, AppState>,
    path_manager: State<'_, Arc<PathManager>>,
    request: DispatchAppendRequest,
) -> Result<Value, String> {
    shared::dispatch_append(&services(&state, &path_manager), request).await
}

/// Read this controller's cached observer transcript for one dispatch job.
#[tauri::command]
pub async fn dispatch_load_transcript(
    path_manager: State<'_, Arc<PathManager>>,
    request: DispatchTranscriptRequest,
) -> Result<Option<Value>, String> {
    shared::dispatch_load_transcript(path_manager.as_ref(), request).await
}

/// Persist this controller's observer transcript for one dispatch job.
#[tauri::command]
pub async fn dispatch_save_transcript(
    path_manager: State<'_, Arc<PathManager>>,
    request: DispatchSaveTranscriptRequest,
) -> Result<bool, String> {
    shared::dispatch_save_transcript(path_manager.as_ref(), request).await
}
