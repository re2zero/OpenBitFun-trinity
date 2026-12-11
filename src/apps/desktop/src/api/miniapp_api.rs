//! MiniApp API — Tauri commands for MiniApp CRUD, JS Worker, and dialog.
//!
//! r7 T19: the command bodies live in
//! `openbitfun_product_commands::commands::miniapp` and are shared with the
//! GPUI web host; this module keeps the Tauri signatures, the desktop AI stream
//! transport (`AppHandle::emit`), and the presentation/shell entry points that
//! need the desktop window registry.

use crate::api::app_state::AppState;
use crate::startup_trace::DesktopStartupTrace;
use openbitfun_core::miniapp::ai_bridge::MiniAppAiModelInfo;
use openbitfun_core::miniapp::{
    InstallResult as CoreInstallResult, MiniApp, MiniAppCustomizationMetadata, MiniAppDraft,
    MiniAppMeta, MiniAppPermissionDiff,
};
use openbitfun_product_commands::commands::miniapp as shared;
use serde_json::Value;
use std::time::Instant;
use tauri::{AppHandle, Emitter, State};

pub use openbitfun_product_commands::commands::miniapp::{
    CreateMiniAppRequest, EsmDepDto, GetMiniAppRequest, MiniAppAiCancelRequest,
    MiniAppAiChatMessage, MiniAppAiChatRequest, MiniAppAiChatStartedResponse,
    MiniAppAiCompleteRequest, MiniAppAiCompleteResponse, MiniAppAiListModelsRequest,
    MiniAppDeclineBuiltinUpdateRequest, MiniAppDraftCreateRequest, MiniAppDraftHostCallRequest,
    MiniAppDraftPermissionsRequest, MiniAppDraftRequest, MiniAppDraftStorageRequest,
    MiniAppDraftStorageSetRequest, MiniAppDraftWorkerCallRequest, MiniAppHostCallRequest,
    MiniAppImportFromPathRequest, MiniAppRecompileRequest, MiniAppSourceDto,
    MiniAppSyncFromFsRequest, MiniAppWorkerCallRequest, NpmDepDto, RecompileResult, RuntimeStatus,
    UpdateMiniAppRequest,
};

#[tauri::command]
pub(crate) async fn miniapp_presentation(
    app: AppHandle,
    webview: tauri::Webview,
    request: crate::miniapp_desktop::PresentationRequest,
) -> Result<Value, String> {
    crate::miniapp_desktop::miniapp_presentation(app, webview, request).await
}

#[tauri::command]
pub(crate) fn miniapp_shell_call(request: Value) -> Result<Value, String> {
    crate::miniapp_desktop::miniapp_shell_call(request)
}

// ============== Shared command services ==============

fn services(state: &State<'_, AppState>) -> shared::MiniAppCommandServices {
    shared::MiniAppCommandServices::new(state.miniapp_manager.clone(), state.js_worker_pool.clone())
}

/// Desktop AI stream transport: every chunk is a `miniapp://ai-stream` Tauri
/// event broadcast to the product windows, exactly as before the move.
struct DesktopAiStreamSink(tauri::AppHandle);

impl shared::MiniAppAiStreamSink for DesktopAiStreamSink {
    fn emit_stream(&self, payload: &Value) {
        if let Err(error) = self.0.emit("miniapp://ai-stream", payload) {
            log::warn!("Failed to emit AI stream chunk: {}", error);
        }
    }
}

// ============== App management commands ==============

#[tauri::command]
pub async fn list_miniapps(
    state: State<'_, AppState>,
    startup_trace: State<'_, DesktopStartupTrace>,
) -> Result<Vec<MiniAppMeta>, String> {
    let trace_started = Instant::now();
    let result = shared::list_miniapps(&services(&state)).await;
    startup_trace.record_tauri_command_elapsed("list_miniapps", None, trace_started);
    result
}

#[tauri::command]
pub async fn get_miniapp(
    state: State<'_, AppState>,
    request: GetMiniAppRequest,
) -> Result<MiniApp, String> {
    shared::get_miniapp(&services(&state), request).await
}

#[tauri::command]
pub async fn create_miniapp(
    state: State<'_, AppState>,
    request: CreateMiniAppRequest,
) -> Result<MiniApp, String> {
    shared::create_miniapp(&services(&state), request).await
}

#[tauri::command]
pub async fn update_miniapp(
    state: State<'_, AppState>,
    app_id: String,
    request: UpdateMiniAppRequest,
) -> Result<MiniApp, String> {
    shared::update_miniapp(&services(&state), app_id, request).await
}

#[tauri::command]
pub async fn delete_miniapp(state: State<'_, AppState>, app_id: String) -> Result<(), String> {
    shared::delete_miniapp(&services(&state), &app_id).await
}

#[tauri::command]
pub async fn get_miniapp_versions(
    state: State<'_, AppState>,
    app_id: String,
) -> Result<Vec<u32>, String> {
    shared::get_miniapp_versions(&services(&state), &app_id).await
}

#[tauri::command]
pub async fn rollback_miniapp(
    state: State<'_, AppState>,
    app_id: String,
    version: u32,
) -> Result<MiniApp, String> {
    shared::rollback_miniapp(&services(&state), &app_id, version).await
}

#[tauri::command]
pub async fn get_miniapp_storage(
    state: State<'_, AppState>,
    app_id: String,
    key: String,
) -> Result<Value, String> {
    shared::get_miniapp_storage(&services(&state), &app_id, &key).await
}

#[tauri::command]
pub async fn set_miniapp_storage(
    state: State<'_, AppState>,
    app_id: String,
    key: String,
    value: Value,
) -> Result<(), String> {
    shared::set_miniapp_storage(&services(&state), &app_id, &key, value).await
}

#[tauri::command]
pub async fn grant_miniapp_workspace(
    state: State<'_, AppState>,
    app_id: String,
) -> Result<(), String> {
    shared::grant_miniapp_workspace(&services(&state), &app_id).await
}

#[tauri::command]
pub async fn grant_miniapp_path(
    state: State<'_, AppState>,
    app_id: String,
    path: String,
) -> Result<(), String> {
    shared::grant_miniapp_path(&services(&state), &app_id, path.into()).await
}

// ============== JS Worker & Runtime ==============

#[tauri::command]
pub async fn miniapp_runtime_status(state: State<'_, AppState>) -> Result<RuntimeStatus, String> {
    shared::miniapp_runtime_status(&services(&state)).await
}

#[tauri::command]
pub async fn miniapp_worker_call(
    state: State<'_, AppState>,
    request: MiniAppWorkerCallRequest,
) -> Result<Value, String> {
    shared::miniapp_worker_call(&services(&state), request).await
}

/// Host-side framework primitive RPC.
///
/// Routes `fs.*` / `shell.*` / `os.*` / `net.*` calls directly to the Rust
/// implementation in `openbitfun_core::miniapp::host_dispatch`, no Bun/Node Worker
/// required. Used for MiniApps with `permissions.node.enabled = false` (and as
/// the future migration target for everyone, since these calls don't actually
/// need a JS sandbox).
#[tauri::command]
pub async fn miniapp_host_call(
    state: State<'_, AppState>,
    request: MiniAppHostCallRequest,
) -> Result<Value, String> {
    shared::miniapp_host_call(&services(&state), request).await
}

#[tauri::command]
pub async fn miniapp_worker_stop(state: State<'_, AppState>, app_id: String) -> Result<(), String> {
    shared::miniapp_worker_stop(&services(&state), &app_id).await
}

#[tauri::command]
pub async fn miniapp_worker_list_running(
    state: State<'_, AppState>,
    startup_trace: State<'_, DesktopStartupTrace>,
) -> Result<Vec<String>, String> {
    let trace_started = Instant::now();
    let result = shared::miniapp_worker_list_running(&services(&state)).await;
    startup_trace.record_tauri_command_elapsed("miniapp_worker_list_running", None, trace_started);
    result
}

#[tauri::command]
pub async fn miniapp_install_deps(
    state: State<'_, AppState>,
    app_id: String,
) -> Result<CoreInstallResult, String> {
    shared::miniapp_install_deps(&services(&state), &app_id).await
}

#[tauri::command]
pub async fn miniapp_recompile(
    state: State<'_, AppState>,
    request: MiniAppRecompileRequest,
) -> Result<RecompileResult, String> {
    shared::miniapp_recompile(&services(&state), request).await
}

#[tauri::command]
pub async fn miniapp_dialog_message(
    _state: State<'_, AppState>,
    _app_id: String,
    _options: Value,
) -> Result<Value, String> {
    // Tauri dialog is handled by frontend useMiniAppBridge via @tauri-apps/plugin-dialog.
    // This command can be used if we want backend to show message box; for now return not implemented.
    Err("Use dialog from frontend bridge".to_string())
}

#[tauri::command]
pub async fn miniapp_import_from_path(
    state: State<'_, AppState>,
    request: MiniAppImportFromPathRequest,
) -> Result<MiniApp, String> {
    shared::miniapp_import_from_path(&services(&state), request).await
}

#[tauri::command]
pub async fn miniapp_sync_from_fs(
    state: State<'_, AppState>,
    request: MiniAppSyncFromFsRequest,
) -> Result<MiniApp, String> {
    shared::miniapp_sync_from_fs(&services(&state), request).await
}

// ============== Draft commands ==============

#[tauri::command]
pub async fn miniapp_create_draft(
    state: State<'_, AppState>,
    request: MiniAppDraftCreateRequest,
) -> Result<MiniAppDraft, String> {
    shared::miniapp_create_draft(&services(&state), request).await
}

#[tauri::command]
pub async fn miniapp_get_draft(
    state: State<'_, AppState>,
    request: MiniAppDraftRequest,
) -> Result<MiniAppDraft, String> {
    shared::miniapp_get_draft(&services(&state), request).await
}

#[tauri::command]
pub async fn miniapp_sync_draft_from_fs(
    state: State<'_, AppState>,
    request: MiniAppDraftRequest,
) -> Result<MiniAppDraft, String> {
    shared::miniapp_sync_draft_from_fs(&services(&state), request).await
}

#[tauri::command]
pub async fn miniapp_set_draft_permissions(
    state: State<'_, AppState>,
    request: MiniAppDraftPermissionsRequest,
) -> Result<MiniAppDraft, String> {
    shared::miniapp_set_draft_permissions(&services(&state), request).await
}

#[tauri::command]
pub async fn miniapp_permission_diff_for_draft(
    state: State<'_, AppState>,
    request: MiniAppDraftRequest,
) -> Result<MiniAppPermissionDiff, String> {
    shared::miniapp_permission_diff_for_draft(&services(&state), request).await
}

#[tauri::command]
pub async fn miniapp_apply_draft(
    state: State<'_, AppState>,
    request: MiniAppDraftRequest,
) -> Result<MiniApp, String> {
    shared::miniapp_apply_draft(&services(&state), request).await
}

#[tauri::command]
pub async fn miniapp_discard_draft(
    state: State<'_, AppState>,
    request: MiniAppDraftRequest,
) -> Result<(), String> {
    shared::miniapp_discard_draft(&services(&state), request).await
}

#[tauri::command]
pub async fn get_miniapp_draft_storage(
    state: State<'_, AppState>,
    request: MiniAppDraftStorageRequest,
) -> Result<Value, String> {
    shared::get_miniapp_draft_storage(&services(&state), request).await
}

#[tauri::command]
pub async fn set_miniapp_draft_storage(
    state: State<'_, AppState>,
    request: MiniAppDraftStorageSetRequest,
) -> Result<(), String> {
    shared::set_miniapp_draft_storage(&services(&state), request).await
}

#[tauri::command]
pub async fn miniapp_draft_worker_call(
    state: State<'_, AppState>,
    request: MiniAppDraftWorkerCallRequest,
) -> Result<Value, String> {
    shared::miniapp_draft_worker_call(&services(&state), request).await
}

#[tauri::command]
pub async fn miniapp_draft_host_call(
    state: State<'_, AppState>,
    request: MiniAppDraftHostCallRequest,
) -> Result<Value, String> {
    shared::miniapp_draft_host_call(&services(&state), request).await
}

#[tauri::command]
pub async fn miniapp_draft_worker_stop(
    state: State<'_, AppState>,
    request: MiniAppDraftRequest,
) -> Result<(), String> {
    shared::miniapp_draft_worker_stop(&services(&state), request).await
}

// ============== Customization commands ==============

#[tauri::command]
pub async fn miniapp_get_customization_metadata(
    state: State<'_, AppState>,
    app_id: String,
) -> Result<Option<MiniAppCustomizationMetadata>, String> {
    shared::miniapp_get_customization_metadata(&services(&state), &app_id).await
}

#[tauri::command]
pub async fn miniapp_decline_builtin_update(
    state: State<'_, AppState>,
    request: MiniAppDeclineBuiltinUpdateRequest,
) -> Result<Option<MiniAppCustomizationMetadata>, String> {
    shared::miniapp_decline_builtin_update(&services(&state), request).await
}

// ============== AI commands ==============

/// Non-streaming AI completion — waits for the full response before returning.
#[tauri::command]
pub async fn miniapp_ai_complete(
    state: State<'_, AppState>,
    request: MiniAppAiCompleteRequest,
) -> Result<MiniAppAiCompleteResponse, String> {
    shared::miniapp_ai_complete(&services(&state), request).await
}

/// Streaming AI chat — returns immediately, emits chunks via "miniapp://ai-stream" events.
#[tauri::command]
pub async fn miniapp_ai_chat(
    app: AppHandle,
    state: State<'_, AppState>,
    request: MiniAppAiChatRequest,
) -> Result<MiniAppAiChatStartedResponse, String> {
    let sink = std::sync::Arc::new(DesktopAiStreamSink(app));
    shared::miniapp_ai_chat(&services(&state), sink, request).await
}

/// Explicit instance shutdown also owns streams whose presentation was closed.
pub(crate) fn cancel_miniapp_streams(app_id: &str) {
    shared::cancel_miniapp_streams(app_id);
}

/// Cancel an ongoing AI stream.
#[tauri::command]
pub async fn miniapp_ai_cancel(
    _state: State<'_, AppState>,
    request: MiniAppAiCancelRequest,
) -> Result<(), String> {
    shared::miniapp_ai_cancel(request).await
}

/// List AI models available to a MiniApp (no sensitive fields).
#[tauri::command]
pub async fn miniapp_ai_list_models(
    state: State<'_, AppState>,
    request: MiniAppAiListModelsRequest,
) -> Result<Vec<MiniAppAiModelInfo>, String> {
    shared::miniapp_ai_list_models(&services(&state), &state.config_service, request).await
}
