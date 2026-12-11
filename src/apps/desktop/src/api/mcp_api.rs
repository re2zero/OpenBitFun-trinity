//! MCP API (desktop transport wrapper).
//!
//! The command bodies moved to `openbitfun_product_commands::commands::mcp`
//! (r7 T15); this module keeps the Tauri wrappers, the startup trace and the
//! wire DTO re-exports so every `api::mcp_api::*` path keeps resolving.

use crate::api::app_state::AppState;
use crate::startup_trace::DesktopStartupTrace;
use openbitfun_core::service::mcp::auth::MCPRemoteOAuthSessionSnapshot;
use openbitfun_core::service::mcp::protocol::{
    MCPPrompt, MCPResource, PromptsGetResult, ResourcesReadResult,
};
use openbitfun_product_commands::commands::mcp;
use std::time::Instant;
use tauri::State;

pub use openbitfun_product_commands::commands::mcp::{
    CancelMCPRemoteOAuthRequest, ClearMCPRemoteAuthRequest, DeleteMCPServerRequest,
    FetchMCPAppResourceRequest, FetchMCPAppResourceResponse, GetMCPPromptRequest,
    GetMCPRemoteOAuthSessionRequest, ListMCPPromptsRequest, ListMCPResourcesRequest,
    MCPAppResourceContent, MCPServerInfo, McpUiResourceCsp, McpUiResourcePermissions,
    ReadMCPResourceRequest, SendMCPAppMessageRequest, SendMCPAppMessageResponse,
    StartMCPRemoteOAuthRequest, SubmitMCPInteractionError, SubmitMCPInteractionResponseRequest,
    UpdateMCPRemoteAuthRequest,
};

/// Project the process-global MCP service (the desktop host initializes it in
/// `AppState::new_async` and installs the global slot). The desktop compiles
/// core's external-source module, so imported receipts get their ecosystem id.
fn services(state: &AppState) -> mcp::McpCommandServices {
    mcp::McpCommandServices::new(state.mcp_service.clone()).with_import_origin_ecosystem(
        openbitfun_core::external_sources::ecosystem_for_imported_mcp_candidate,
    )
}

#[tauri::command]
pub async fn initialize_mcp_servers(
    state: State<'_, AppState>,
    startup_trace: State<'_, DesktopStartupTrace>,
) -> Result<(), String> {
    let trace_started = Instant::now();
    let result = mcp::initialize_mcp_servers(&services(&state)).await;
    startup_trace.record_tauri_command_elapsed("initialize_mcp_servers", None, trace_started);
    result
}

#[tauri::command]
pub async fn initialize_mcp_servers_non_destructive(
    state: State<'_, AppState>,
    startup_trace: State<'_, DesktopStartupTrace>,
) -> Result<(), String> {
    let trace_started = Instant::now();
    let result = mcp::initialize_mcp_servers_non_destructive(&services(&state)).await;
    startup_trace.record_tauri_command_elapsed(
        "initialize_mcp_servers_non_destructive",
        None,
        trace_started,
    );
    result
}

#[tauri::command]
pub async fn get_mcp_servers(state: State<'_, AppState>) -> Result<Vec<MCPServerInfo>, String> {
    mcp::get_mcp_servers(&services(&state)).await
}

#[tauri::command]
pub async fn list_mcp_resources(
    state: State<'_, AppState>,
    request: ListMCPResourcesRequest,
) -> Result<Vec<MCPResource>, String> {
    mcp::list_mcp_resources(&services(&state), request).await
}

#[tauri::command]
pub async fn read_mcp_resource(
    state: State<'_, AppState>,
    request: ReadMCPResourceRequest,
) -> Result<ResourcesReadResult, String> {
    mcp::read_mcp_resource(&services(&state), request).await
}

#[tauri::command]
pub async fn list_mcp_prompts(
    state: State<'_, AppState>,
    request: ListMCPPromptsRequest,
) -> Result<Vec<MCPPrompt>, String> {
    mcp::list_mcp_prompts(&services(&state), request).await
}

#[tauri::command]
pub async fn get_mcp_prompt(
    state: State<'_, AppState>,
    request: GetMCPPromptRequest,
) -> Result<PromptsGetResult, String> {
    mcp::get_mcp_prompt(&services(&state), request).await
}

#[tauri::command]
pub async fn start_mcp_server(state: State<'_, AppState>, server_id: String) -> Result<(), String> {
    mcp::start_mcp_server(&services(&state), &server_id).await
}

#[tauri::command]
pub async fn stop_mcp_server(state: State<'_, AppState>, server_id: String) -> Result<(), String> {
    mcp::stop_mcp_server(&services(&state), &server_id).await
}

#[tauri::command]
pub async fn restart_mcp_server(
    state: State<'_, AppState>,
    server_id: String,
) -> Result<(), String> {
    mcp::restart_mcp_server(&services(&state), &server_id).await
}

#[tauri::command]
pub async fn get_mcp_server_status(
    state: State<'_, AppState>,
    server_id: String,
) -> Result<String, String> {
    mcp::get_mcp_server_status(&services(&state), &server_id).await
}

#[tauri::command]
pub async fn load_mcp_json_config(
    state: State<'_, AppState>,
) -> Result<openbitfun_core::service::mcp::config::MCPJsonConfigSnapshot, String> {
    mcp::load_mcp_json_config(&services(&state)).await
}

#[tauri::command]
pub async fn save_mcp_json_config(
    state: State<'_, AppState>,
    json_config: String,
    expected_fingerprint: String,
) -> Result<(), String> {
    mcp::save_mcp_json_config(
        &services(&state),
        mcp::SaveMCPJsonConfigRequest {
            json_config,
            expected_fingerprint,
        },
    )
    .await
}

#[tauri::command]
pub async fn get_mcp_tool_ui_uri(
    state: State<'_, AppState>,
    tool_name: String,
) -> Result<Option<String>, String> {
    mcp::get_mcp_tool_ui_uri(&services(&state), &tool_name).await
}

#[tauri::command]
pub async fn fetch_mcp_app_resource(
    state: State<'_, AppState>,
    request: FetchMCPAppResourceRequest,
) -> Result<FetchMCPAppResourceResponse, String> {
    mcp::fetch_mcp_app_resource(&services(&state), request).await
}

#[tauri::command]
pub async fn send_mcp_app_message(
    state: State<'_, AppState>,
    request: SendMCPAppMessageRequest,
) -> Result<SendMCPAppMessageResponse, String> {
    mcp::send_mcp_app_message(&services(&state), request).await
}

#[tauri::command]
pub async fn submit_mcp_interaction_response(
    state: State<'_, AppState>,
    request: SubmitMCPInteractionResponseRequest,
) -> Result<(), String> {
    mcp::submit_mcp_interaction_response(&services(&state), request).await
}

#[tauri::command]
pub async fn update_mcp_remote_auth(
    state: State<'_, AppState>,
    request: UpdateMCPRemoteAuthRequest,
) -> Result<(), String> {
    mcp::update_mcp_remote_auth(&services(&state), request).await
}

#[tauri::command]
pub async fn clear_mcp_remote_auth(
    state: State<'_, AppState>,
    request: ClearMCPRemoteAuthRequest,
) -> Result<(), String> {
    mcp::clear_mcp_remote_auth(&services(&state), request).await
}

#[tauri::command]
pub async fn delete_mcp_server(
    state: State<'_, AppState>,
    request: DeleteMCPServerRequest,
) -> Result<(), String> {
    mcp::delete_mcp_server(&services(&state), request).await
}

#[tauri::command]
pub async fn start_mcp_remote_oauth(
    state: State<'_, AppState>,
    request: StartMCPRemoteOAuthRequest,
) -> Result<MCPRemoteOAuthSessionSnapshot, String> {
    mcp::start_mcp_remote_oauth(&services(&state), request).await
}

#[tauri::command]
pub async fn get_mcp_remote_oauth_session(
    state: State<'_, AppState>,
    request: GetMCPRemoteOAuthSessionRequest,
) -> Result<Option<MCPRemoteOAuthSessionSnapshot>, String> {
    mcp::get_mcp_remote_oauth_session(&services(&state), request).await
}

#[tauri::command]
pub async fn cancel_mcp_remote_oauth(
    state: State<'_, AppState>,
    request: CancelMCPRemoteOAuthRequest,
) -> Result<(), String> {
    mcp::cancel_mcp_remote_oauth(&services(&state), request).await
}
