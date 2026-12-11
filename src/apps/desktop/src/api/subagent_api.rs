//! Subagent API (desktop transport wrapper).
//!
//! The command bodies moved to
//! `openbitfun_product_commands::commands::agents` (r7 T15); this module keeps
//! the Tauri wrappers, the desktop service projection and the wire DTO
//! re-exports.

use crate::api::app_state::AppState;
use openbitfun_core::agentic::agents::{AgentInfo, CustomSubagentDetail};
use openbitfun_product_commands::commands::agents;
use tauri::State;

pub use openbitfun_product_commands::commands::agents::{
    CreateSubagentRequest, DeleteSubagentRequest, GetSubagentDetailRequest,
    ListManageableSubagentsRequest, ListSubagentsRequest, ListVisibleSubagentsRequest,
    ReloadSubagentsRequest, SubagentLevel, UpdateSubagentConfigRequest,
    UpdateSubagentConfigResponse, UpdateSubagentRequest,
};

/// Project the shared `AppState` services the agent commands run on.
pub(crate) fn agents_services(state: &AppState) -> agents::AgentsCommandServices {
    agents::AgentsCommandServices::new(
        state.agent_registry.clone(),
        state.workspace_service.clone(),
        state.tool_registry.clone(),
        state.config_service.clone(),
    )
}

#[tauri::command]
pub async fn list_subagents(
    state: State<'_, AppState>,
    request: ListSubagentsRequest,
) -> Result<Vec<AgentInfo>, String> {
    agents::list_subagents(&agents_services(&state), request).await
}

#[tauri::command]
pub async fn list_visible_subagents(
    state: State<'_, AppState>,
    request: ListVisibleSubagentsRequest,
) -> Result<Vec<AgentInfo>, String> {
    agents::list_visible_subagents(&agents_services(&state), request).await
}

#[tauri::command]
pub async fn list_manageable_subagents(
    state: State<'_, AppState>,
    request: ListManageableSubagentsRequest,
) -> Result<Vec<AgentInfo>, String> {
    agents::list_manageable_subagents(&agents_services(&state), request).await
}

#[tauri::command]
pub async fn get_subagent_detail(
    state: State<'_, AppState>,
    request: GetSubagentDetailRequest,
) -> Result<CustomSubagentDetail, String> {
    agents::get_subagent_detail(&agents_services(&state), request).await
}

#[tauri::command]
pub async fn delete_subagent(
    state: State<'_, AppState>,
    request: DeleteSubagentRequest,
) -> Result<(), String> {
    agents::delete_subagent(&agents_services(&state), request).await
}

#[tauri::command]
pub async fn update_subagent(
    state: State<'_, AppState>,
    request: UpdateSubagentRequest,
) -> Result<(), String> {
    agents::update_subagent(&agents_services(&state), request).await
}

#[tauri::command]
pub async fn create_subagent(
    state: State<'_, AppState>,
    request: CreateSubagentRequest,
) -> Result<(), String> {
    agents::create_subagent(&agents_services(&state), request).await
}

#[tauri::command]
pub async fn reload_subagents(
    state: State<'_, AppState>,
    request: ReloadSubagentsRequest,
) -> Result<(), String> {
    agents::reload_subagents(&agents_services(&state), request).await
}

#[tauri::command]
pub async fn list_agent_tool_names(state: State<'_, AppState>) -> Result<Vec<String>, String> {
    agents::list_agent_tool_names(&agents_services(&state)).await
}

#[tauri::command]
pub async fn update_subagent_config(
    state: State<'_, AppState>,
    request: UpdateSubagentConfigRequest,
) -> Result<UpdateSubagentConfigResponse, String> {
    agents::update_subagent_config(&agents_services(&state), request).await
}
