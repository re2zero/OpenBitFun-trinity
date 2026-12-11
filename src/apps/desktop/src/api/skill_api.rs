//! Skill Management API (desktop transport wrapper).
//!
//! The command bodies moved to
//! `openbitfun_product_commands::commands::skills` (r7 T15); this module keeps
//! the Tauri wrappers and the wire DTO re-exports.

use crate::api::app_state::AppState;
use openbitfun_product_commands::commands::skills;
use tauri::State;

pub use openbitfun_product_commands::commands::skills::{
    GetGlobalSkillSettingsRequest, GlobalSkillSettingsResponse, ReplaceModeSkillSelectionRequest,
    ResetModeSkillSelectionRequest, SetGlobalSkillDisabledRequest, SkillMarketDownloadRequest,
    SkillMarketDownloadResponse, SkillMarketItem, SkillMarketListRequest, SkillMarketResponse,
    SkillMarketResults, SkillMarketSearchRequest, SkillValidationResult,
};

fn services(state: &AppState) -> skills::SkillsCommandServices {
    skills::SkillsCommandServices::new(
        state.config_service.clone(),
        state.workspace_service.clone(),
        state.remote_file_service.clone(),
    )
}

#[tauri::command]
pub async fn get_skill_configs(
    state: State<'_, AppState>,
    force_refresh: Option<bool>,
    include_diagnostics: Option<bool>,
    workspace_id: Option<String>,
    workspace_path: Option<String>,
) -> Result<serde_json::Value, String> {
    skills::get_skill_configs(
        &services(&state),
        force_refresh,
        include_diagnostics,
        workspace_id,
        workspace_path,
    )
    .await
}

#[tauri::command]
pub async fn get_global_skill_settings(
    state: State<'_, AppState>,
    request: Option<GetGlobalSkillSettingsRequest>,
) -> Result<GlobalSkillSettingsResponse, String> {
    skills::get_global_skill_settings(&services(&state), request).await
}

#[tauri::command]
pub async fn set_global_skill_disabled(
    state: State<'_, AppState>,
    request: SetGlobalSkillDisabledRequest,
) -> Result<GlobalSkillSettingsResponse, String> {
    skills::set_global_skill_disabled(&services(&state), request).await
}

#[tauri::command]
pub async fn get_mode_skill_configs(
    state: State<'_, AppState>,
    mode_id: String,
    force_refresh: Option<bool>,
    include_diagnostics: Option<bool>,
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    summary_mode_ids: Option<Vec<String>>,
) -> Result<serde_json::Value, String> {
    skills::get_mode_skill_configs(
        &services(&state),
        mode_id,
        force_refresh,
        include_diagnostics,
        workspace_id,
        workspace_path,
        summary_mode_ids,
    )
    .await
}

#[tauri::command]
pub async fn set_mode_skill_disabled(
    state: State<'_, AppState>,
    mode_id: String,
    skill_key: String,
    disabled: bool,
    workspace_id: Option<String>,
    workspace_path: Option<String>,
) -> Result<String, String> {
    skills::set_mode_skill_disabled(
        &services(&state),
        mode_id,
        skill_key,
        disabled,
        workspace_id,
        workspace_path,
    )
    .await
}

#[tauri::command]
pub async fn replace_mode_skill_selection(
    state: State<'_, AppState>,
    request: ReplaceModeSkillSelectionRequest,
) -> Result<String, String> {
    skills::replace_mode_skill_selection(&services(&state), request).await
}

#[tauri::command]
pub async fn reset_mode_skill_selection(
    state: State<'_, AppState>,
    request: ResetModeSkillSelectionRequest,
) -> Result<String, String> {
    skills::reset_mode_skill_selection(&services(&state), request).await
}

#[tauri::command]
pub async fn validate_skill_path(
    state: State<'_, AppState>,
    path: String,
    source_key: Option<String>,
    workspace_id: Option<String>,
    workspace_path: Option<String>,
) -> Result<SkillValidationResult, String> {
    skills::validate_skill_path(
        &services(&state),
        path,
        source_key,
        workspace_id,
        workspace_path,
    )
    .await
}

#[tauri::command]
pub async fn add_skill(
    state: State<'_, AppState>,
    source_path: String,
    level: String,
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    source_key: Option<String>,
    target_name: Option<String>,
    expected_source_fingerprint: Option<String>,
) -> Result<String, String> {
    skills::add_skill(
        &services(&state),
        source_path,
        level,
        workspace_id,
        workspace_path,
        source_key,
        target_name,
        expected_source_fingerprint,
    )
    .await
}

#[tauri::command]
pub async fn delete_skill(
    state: State<'_, AppState>,
    skill_key: String,
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    expected_import_id: Option<String>,
) -> Result<String, String> {
    skills::delete_skill(
        &services(&state),
        skill_key,
        workspace_id,
        workspace_path,
        expected_import_id,
    )
    .await
}

#[tauri::command]
pub async fn list_skill_market(
    state: State<'_, AppState>,
    request: SkillMarketListRequest,
) -> Result<SkillMarketResponse, String> {
    skills::list_skill_market(&services(&state), request).await
}

#[tauri::command]
pub async fn search_skill_market(
    state: State<'_, AppState>,
    request: SkillMarketSearchRequest,
) -> Result<SkillMarketResponse, String> {
    skills::search_skill_market(&services(&state), request).await
}

#[tauri::command]
pub async fn download_skill_market(
    state: State<'_, AppState>,
    request: SkillMarketDownloadRequest,
) -> Result<SkillMarketDownloadResponse, String> {
    skills::download_skill_market(&services(&state), request).await
}
