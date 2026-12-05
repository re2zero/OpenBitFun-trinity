//! Custom Agent API (desktop transport wrapper).
//!
//! The command bodies moved to
//! `openbitfun_product_commands::commands::agents` (r7 T15); this module keeps
//! the Tauri wrappers and the wire DTO re-exports.

use crate::api::app_state::AppState;
use crate::api::subagent_api::agents_services;
use openbitfun_core::agentic::agents::CustomAgentDetail;
use openbitfun_product_commands::commands::agents;
use tauri::State;

pub use openbitfun_product_commands::commands::agents::{
    CreateCustomAgentRequest, DeleteCustomAgentRequest, GetCustomAgentDetailRequest,
    ReloadCustomAgentsRequest, UpdateCustomAgentRequest,
};

#[tauri::command]
pub async fn get_custom_agent_detail(
    state: State<'_, AppState>,
    request: GetCustomAgentDetailRequest,
) -> Result<CustomAgentDetail, String> {
    agents::get_custom_agent_detail(&agents_services(&state), request).await
}

#[tauri::command]
pub async fn create_custom_agent(
    state: State<'_, AppState>,
    request: CreateCustomAgentRequest,
) -> Result<(), String> {
    agents::create_custom_agent(&agents_services(&state), request).await
}

#[tauri::command]
pub async fn update_custom_agent(
    state: State<'_, AppState>,
    request: UpdateCustomAgentRequest,
) -> Result<(), String> {
    agents::update_custom_agent(&agents_services(&state), request).await
}

#[tauri::command]
pub async fn delete_custom_agent(
    state: State<'_, AppState>,
    request: DeleteCustomAgentRequest,
) -> Result<(), String> {
    agents::delete_custom_agent(&agents_services(&state), request).await
}

#[tauri::command]
pub async fn reload_custom_agents(
    state: State<'_, AppState>,
    request: ReloadCustomAgentsRequest,
) -> Result<(), String> {
    agents::reload_custom_agents(&agents_services(&state), request).await
}
