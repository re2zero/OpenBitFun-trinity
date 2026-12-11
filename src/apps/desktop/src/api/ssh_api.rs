//! SSH remote workspace Tauri adapter (r7 T20).
//!
//! Connection management, remote file IO, transfers, remote workspace state,
//! and port forwarding moved to
//! `openbitfun_product_commands::commands::remote_workspace`; this module keeps
//! the Tauri command names and argument shapes and projects transfer progress
//! onto the desktop app handle (`download_progress` / `upload_progress`).

use std::sync::Arc;
use std::time::Instant;

use tauri::{Emitter, State};

use crate::startup_trace::DesktopStartupTrace;
use crate::AppState;
use openbitfun_core::service::remote_ssh::{
    ConnectionTestReport, DockerContainerInfo, PortForward, PortForwardRequest,
    RemoteListeningPort, RemoteTreeNode, SSHConfigEntry, SSHConfigLookupResult,
    SSHConnectionConfig, SSHConnectionResult, SavedConnection, ServerInfo,
};
use openbitfun_product_commands::commands::remote_workspace::{
    self as shared, RemoteTransferEventSink, RemoteWorkspaceCommandServices,
};

pub use openbitfun_product_commands::commands::remote_workspace::RemoteUploadResult;

/// Desktop projection of transfer progress onto the Tauri event bus.
struct DesktopTransferEventSink(tauri::AppHandle);

impl RemoteTransferEventSink for DesktopTransferEventSink {
    fn emit(&self, event: &str, payload: serde_json::Value) {
        let _ = self.0.emit(event, payload);
    }
}

fn services(state: &AppState) -> RemoteWorkspaceCommandServices {
    RemoteWorkspaceCommandServices::new(
        state.remote_workspace_store(),
        state.port_forward_manager.clone(),
        state.active_transfers.clone(),
    )
}

fn services_with_events(
    state: &AppState,
    app_handle: &tauri::AppHandle,
) -> RemoteWorkspaceCommandServices {
    services(state).with_transfer_events(Arc::new(DesktopTransferEventSink(app_handle.clone())))
}

// === SSH Connection Management ===

#[tauri::command]
pub async fn ssh_list_wsl_distributions(
) -> Result<openbitfun_core::service::remote_ssh::WslDistributions, String> {
    shared::ssh_list_wsl_distributions().await
}

#[tauri::command]
pub async fn ssh_list_saved_connections(
    state: State<'_, AppState>,
) -> Result<Vec<SavedConnection>, String> {
    shared::ssh_list_saved_connections(&services(&state)).await
}

#[tauri::command]
pub async fn ssh_save_connection(
    state: State<'_, AppState>,
    config: SSHConnectionConfig,
) -> Result<(), String> {
    shared::ssh_save_connection(&services(&state), config).await
}

#[tauri::command]
pub async fn ssh_delete_connection(
    state: State<'_, AppState>,
    connection_id: String,
) -> Result<(), String> {
    shared::ssh_delete_connection(&services(&state), connection_id).await
}

#[tauri::command]
pub async fn ssh_has_stored_password(
    state: State<'_, AppState>,
    connection_id: String,
) -> Result<bool, String> {
    shared::ssh_has_stored_password(&services(&state), connection_id).await
}

#[tauri::command]
pub async fn ssh_connect(
    state: State<'_, AppState>,
    config: SSHConnectionConfig,
) -> Result<SSHConnectionResult, String> {
    shared::ssh_connect(&services(&state), config).await
}

#[tauri::command]
pub async fn ssh_test_connection(
    state: State<'_, AppState>,
    config: SSHConnectionConfig,
) -> Result<ConnectionTestReport, String> {
    shared::ssh_test_connection(&services(&state), config).await
}

#[tauri::command]
pub async fn ssh_list_docker_containers(
    state: State<'_, AppState>,
    config: SSHConnectionConfig,
) -> Result<Vec<DockerContainerInfo>, String> {
    shared::ssh_list_docker_containers(&services(&state), config).await
}

#[tauri::command]
pub async fn ssh_disconnect(
    state: State<'_, AppState>,
    connection_id: String,
) -> Result<(), String> {
    shared::ssh_disconnect(&services(&state), connection_id).await
}

#[tauri::command]
pub async fn ssh_disconnect_all(state: State<'_, AppState>) -> Result<(), String> {
    shared::ssh_disconnect_all(&services(&state)).await
}

#[tauri::command]
pub async fn ssh_is_connected(
    state: State<'_, AppState>,
    connection_id: String,
) -> Result<bool, String> {
    shared::ssh_is_connected(&services(&state), connection_id).await
}

#[tauri::command]
pub async fn ssh_get_server_info(
    state: State<'_, AppState>,
    connection_id: String,
) -> Result<Option<ServerInfo>, String> {
    shared::ssh_get_server_info(&services(&state), connection_id).await
}

#[tauri::command]
pub async fn ssh_get_config(
    state: State<'_, AppState>,
    host: String,
) -> Result<SSHConfigLookupResult, String> {
    shared::ssh_get_config(&services(&state), host).await
}

#[tauri::command]
pub async fn ssh_list_config_hosts(
    state: State<'_, AppState>,
) -> Result<Vec<SSHConfigEntry>, String> {
    shared::ssh_list_config_hosts(&services(&state)).await
}

// === Remote File System Operations ===

#[tauri::command]
pub async fn remote_read_file(
    state: State<'_, AppState>,
    connection_id: String,
    path: String,
) -> Result<String, String> {
    shared::remote_read_file(&services(&state), connection_id, path).await
}

#[tauri::command]
pub async fn remote_write_file(
    state: State<'_, AppState>,
    connection_id: String,
    path: String,
    content: String,
) -> Result<(), String> {
    shared::remote_write_file(&services(&state), connection_id, path, content).await
}

#[tauri::command]
pub async fn remote_exists(
    state: State<'_, AppState>,
    connection_id: String,
    path: String,
) -> Result<bool, String> {
    shared::remote_exists(&services(&state), connection_id, path).await
}

#[tauri::command]
pub async fn remote_read_dir(
    state: State<'_, AppState>,
    connection_id: String,
    path: String,
) -> Result<Vec<openbitfun_core::service::remote_ssh::RemoteDirEntry>, String> {
    shared::remote_read_dir(&services(&state), connection_id, path).await
}

#[tauri::command]
pub async fn remote_get_tree(
    state: State<'_, AppState>,
    connection_id: String,
    path: String,
    depth: Option<u32>,
) -> Result<RemoteTreeNode, String> {
    shared::remote_get_tree(&services(&state), connection_id, path, depth).await
}

#[tauri::command]
pub async fn remote_create_dir(
    state: State<'_, AppState>,
    connection_id: String,
    path: String,
    recursive: bool,
) -> Result<(), String> {
    shared::remote_create_dir(&services(&state), connection_id, path, recursive).await
}

#[tauri::command]
pub async fn remote_remove(
    state: State<'_, AppState>,
    connection_id: String,
    path: String,
    recursive: bool,
) -> Result<(), String> {
    shared::remote_remove(&services(&state), connection_id, path, recursive).await
}

#[tauri::command]
pub async fn remote_rename(
    state: State<'_, AppState>,
    connection_id: String,
    old_path: String,
    new_path: String,
) -> Result<(), String> {
    shared::remote_rename(&services(&state), connection_id, old_path, new_path).await
}

#[tauri::command]
pub async fn remote_download_to_local_path(
    app_handle: tauri::AppHandle,
    state: State<'_, AppState>,
    connection_id: String,
    remote_path: String,
    local_path: String,
    transfer_id: String,
) -> Result<(), String> {
    shared::remote_download_to_local_path(
        &services_with_events(&state, &app_handle),
        connection_id,
        remote_path,
        local_path,
        transfer_id,
    )
    .await
}

#[tauri::command]
pub async fn remote_upload_from_local_path(
    app_handle: tauri::AppHandle,
    state: State<'_, AppState>,
    connection_id: String,
    local_path: String,
    remote_path: String,
    transfer_id: String,
) -> Result<RemoteUploadResult, String> {
    shared::remote_upload_from_local_path(
        &services_with_events(&state, &app_handle),
        connection_id,
        local_path,
        remote_path,
        transfer_id,
    )
    .await
}

#[tauri::command]
pub async fn cancel_transfer(
    state: State<'_, AppState>,
    transfer_id: String,
) -> Result<(), String> {
    shared::cancel_transfer(&services(&state), transfer_id).await
}

#[tauri::command]
pub async fn remote_execute(
    state: State<'_, AppState>,
    connection_id: String,
    command: String,
) -> Result<(String, String, i32), String> {
    shared::remote_execute(&services(&state), connection_id, command).await
}

// === Remote Workspace Management ===

#[tauri::command]
pub async fn remote_open_workspace(
    state: State<'_, AppState>,
    connection_id: String,
    remote_path: String,
) -> Result<(), String> {
    shared::remote_open_workspace(&services(&state), connection_id, remote_path).await
}

#[tauri::command]
pub async fn remote_close_workspace(state: State<'_, AppState>) -> Result<(), String> {
    shared::remote_close_workspace(&services(&state)).await
}

#[tauri::command]
pub async fn remote_remove_workspace(
    state: State<'_, AppState>,
    connection_id: String,
    remote_path: String,
) -> Result<(), String> {
    shared::remote_remove_workspace(&services(&state), connection_id, remote_path).await
}

#[tauri::command]
pub async fn remote_get_workspace_info(
    state: State<'_, AppState>,
    startup_trace: State<'_, DesktopStartupTrace>,
) -> Result<Option<crate::api::RemoteWorkspace>, String> {
    let trace_started = Instant::now();
    let workspace = shared::remote_get_workspace_info(&services(&state)).await?;
    log::info!("remote_get_workspace_info: returning {:?}", workspace);
    startup_trace.record_tauri_command_elapsed("remote_get_workspace_info", None, trace_started);
    Ok(workspace)
}

// === Port Forwarding ===

#[tauri::command]
pub async fn ssh_start_port_forward(
    state: State<'_, AppState>,
    request: PortForwardRequest,
) -> Result<PortForward, String> {
    shared::ssh_start_port_forward(&services(&state), request).await
}

#[tauri::command]
pub async fn ssh_stop_port_forward(
    state: State<'_, AppState>,
    forward_id: String,
) -> Result<(), String> {
    shared::ssh_stop_port_forward(&services(&state), forward_id).await
}

#[tauri::command]
pub async fn ssh_list_port_forwards(
    state: State<'_, AppState>,
    connection_id: Option<String>,
) -> Result<Vec<PortForward>, String> {
    shared::ssh_list_port_forwards(&services(&state), connection_id).await
}

#[tauri::command]
pub async fn ssh_list_remote_listening_ports(
    state: State<'_, AppState>,
    connection_id: String,
) -> Result<Vec<RemoteListeningPort>, String> {
    shared::ssh_list_remote_listening_ports(&services(&state), connection_id).await
}
