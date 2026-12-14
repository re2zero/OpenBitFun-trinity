//! Workspace catalog and host administration: desktop parity over the shared
//! services.
//!
//! Mirrors the desktop handlers in src/apps/desktop/src/api/commands.rs,
//! system_api.rs and runtime_api.rs. Every command runs deferred
//! ([`super::deferred`]): the bodies call services only and never touch the
//! GPUI `App`.
//!
//! Commands whose desktop body also re-applies the active workspace context to
//! the Tauri window or identity watchers (assistant workspace create/delete/
//! reset, invalid-workspace cleanup, workspace info updates) are not in this
//! table yet: a faithful port needs the host's own active-workspace switch,
//! not the desktop's `apply_active_workspace_context`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use openbitfun_core::service::workspace::WorkspaceKind;
use openbitfun_product_commands::dto::WorkspaceInfoDto;

use super::commands::{block_on, parse, request, require_context, to_json};

/// The commands this domain owns; [`super::parity`] mounts the table by this
/// list and checks it against [`dispatch`].
pub(crate) const COMMANDS: &[&str] = &[
    "append_flow_chat_diagnostics",
    "check_command_exists",
    "check_commands_exist",
    "cleanup_invalid_workspaces",
    "create_assistant_workspace",
    "delete_assistant_workspace",
    "get_assistant_workspaces",
    "get_health_status",
    "get_prevent_sleep_enabled",
    "get_primary_assistant_workspace",
    "get_runtime_capabilities",
    "open_remote_workspace",
    "probe_magpie_gateway",
    "project_ai_model_reasoning_catalog",
    "refresh_models_dev_catalog_now",
    "remote_connect_get_methods",
    "remove_recent_workspace",
    "reorder_opened_workspaces",
    "report_ide_control_result",
    "reset_assistant_workspace",
    "reset_workspace_persona_files",
    "set_primary_assistant_workspace",
    "set_workspace_icon",
    "update_workspace_info",
];

pub(crate) fn dispatch(cmd: &str, args: &Value) -> Option<Result<Value, String>> {
    let payload = request(args);
    let outcome = match cmd {
        "check_command_exists" => check_command_exists(payload),
        "check_commands_exist" => check_commands_exist(payload),
        "get_assistant_workspaces" => get_assistant_workspaces(),
        "get_primary_assistant_workspace" => get_primary_assistant_workspace(),
        "get_runtime_capabilities" => get_runtime_capabilities(),
        "probe_magpie_gateway" => probe_magpie_gateway(payload),
        "project_ai_model_reasoning_catalog" => project_ai_model_reasoning_catalog(payload),
        "refresh_models_dev_catalog_now" => refresh_models_dev_catalog_now(),
        "remove_recent_workspace" => remove_recent_workspace(payload),
        "reorder_opened_workspaces" => reorder_opened_workspaces(payload),
        "report_ide_control_result" => report_ide_control_result(payload),
        "reset_workspace_persona_files" => reset_workspace_persona_files(payload),
        "set_primary_assistant_workspace" => set_primary_assistant_workspace(payload),
        "set_workspace_icon" => set_workspace_icon(payload),
        "open_remote_workspace" => block_on(open_remote_workspace(payload)).and_then(|inner| inner),
        "remote_connect_get_methods" => remote_connect_get_methods(),
        "append_flow_chat_diagnostics" => append_flow_chat_diagnostics(payload),
        "cleanup_invalid_workspaces" => {
            block_on(cleanup_invalid_workspaces(payload)).and_then(|inner| inner)
        }
        "create_assistant_workspace" => {
            block_on(create_assistant_workspace(payload)).and_then(|inner| inner)
        }
        "delete_assistant_workspace" => {
            block_on(delete_assistant_workspace(payload)).and_then(|inner| inner)
        }
        "get_health_status" => get_health_status(payload),
        "get_prevent_sleep_enabled" => get_prevent_sleep_enabled(payload),
        "reset_assistant_workspace" => {
            block_on(reset_assistant_workspace(payload)).and_then(|inner| inner)
        }
        "update_workspace_info" => block_on(update_workspace_info(payload)).and_then(|inner| inner),
        _ => return None,
    };
    Some(outcome)
}

// ---------------------------------------------------------------------------
// workspace catalog
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoveRecentWorkspaceRequest {
    workspace_id: String,
}

fn remove_recent_workspace(payload: &Value) -> Result<Value, String> {
    let request: RemoveRecentWorkspaceRequest = parse("remove_recent_workspace", payload)?;
    let context = require_context()?;
    block_on(
        context
            .workspace_service
            .remove_workspace_from_recent(&request.workspace_id),
    )?
    .map_err(|error| format!("Failed to remove workspace from recent: {error}"))?;
    Ok(Value::Null)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReorderOpenedWorkspacesRequest {
    workspace_ids: Vec<String>,
}

fn reorder_opened_workspaces(payload: &Value) -> Result<Value, String> {
    let request: ReorderOpenedWorkspacesRequest = parse("reorder_opened_workspaces", payload)?;
    let context = require_context()?;
    block_on(
        context
            .workspace_service
            .reorder_opened_workspaces(request.workspace_ids.clone()),
    )?
    .map_err(|error| format!("Failed to reorder opened workspaces: {error}"))?;
    tracing::info!(
        target: "web_host",
        "Opened workspaces reordered: count={}",
        request.workspace_ids.len()
    );
    Ok(Value::Null)
}

fn get_assistant_workspaces() -> Result<Value, String> {
    let context = require_context()?;
    let workspaces = block_on(context.workspace_service.get_assistant_workspaces())?
        .iter()
        .map(WorkspaceInfoDto::from_workspace_info)
        .collect::<Vec<_>>();
    to_json("get_assistant_workspaces", workspaces)
}

fn get_primary_assistant_workspace() -> Result<Value, String> {
    let context = require_context()?;
    let workspace = block_on(context.workspace_service.get_primary_assistant_workspace())?
        .map(|workspace| WorkspaceInfoDto::from_workspace_info(&workspace));
    to_json("get_primary_assistant_workspace", workspace)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetPrimaryAssistantWorkspaceRequest {
    workspace_id: String,
}

fn set_primary_assistant_workspace(payload: &Value) -> Result<Value, String> {
    let request: SetPrimaryAssistantWorkspaceRequest =
        parse("set_primary_assistant_workspace", payload)?;
    let context = require_context()?;
    let workspace = block_on(
        context
            .workspace_service
            .set_primary_assistant_workspace(&request.workspace_id),
    )?
    .map_err(|error| format!("Failed to set primary assistant workspace: {error}"))?;
    tracing::info!(
        target: "web_host",
        "Primary assistant workspace changed: workspace_id={}, assistant_id={:?}",
        workspace.id,
        workspace.assistant_id
    );
    to_json(
        "set_primary_assistant_workspace",
        WorkspaceInfoDto::from_workspace_info(&workspace),
    )
}

fn set_workspace_icon(payload: &Value) -> Result<Value, String> {
    let request: openbitfun_core::service::workspace::SetWorkspaceIconRequest =
        parse("set_workspace_icon", payload)?;
    let context = require_context()?;
    let snapshot = block_on(context.workspace_service.set_workspace_icon(request))?
        .map_err(|error| error.to_string())?;
    to_json("set_workspace_icon", snapshot)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResetWorkspacePersonaFilesRequest {
    /// Owning assistant workspace ID; authoritative when present.
    #[serde(default)]
    workspace_id: Option<String>,
    /// Legacy path reference for pre-ID clients; the root is only an IO operand.
    #[serde(default)]
    workspace_path: Option<String>,
}

fn reset_workspace_persona_files(payload: &Value) -> Result<Value, String> {
    let request: ResetWorkspacePersonaFilesRequest =
        parse("reset_workspace_persona_files", payload)?;
    let context = require_context()?;
    let service = &context.workspace_service;
    let workspace_id = request
        .workspace_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let legacy_path = request
        .workspace_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty());
    let workspace = match (workspace_id, legacy_path) {
        (Some(id), _) => {
            block_on(service.require_workspace(id))?.map_err(|error| error.to_string())?
        }
        (None, Some(path)) => {
            block_on(service.resolve_legacy_workspace_reference(None, path, None, None))?
                .map_err(|error| error.to_string())?
                .ok_or_else(|| {
                    format!(
                "Workspace path {path} is not an open workspace; select the assistant by its ID"
            )
                })?
        }
        (None, None) => {
            return Err("A workspace ID is required to reset persona files".to_string());
        }
    };
    if workspace.workspace_kind != WorkspaceKind::Assistant
        || !service.is_manageable_assistant_workspace_path(&workspace.root_path)
    {
        return Err(format!(
            "Workspace {} is not a managed assistant workspace",
            workspace.id
        ));
    }
    block_on(
        openbitfun_core::service::reset_workspace_persona_files_to_default(&workspace.root_path),
    )?
    .map_err(|error| {
        tracing::error!(
            target: "web_host",
            "Failed to reset workspace persona files: workspace_id={} error={}",
            workspace.id,
            error
        );
        format!("Failed to reset workspace persona files: {error}")
    })?;
    tracing::info!(
        target: "web_host",
        "Workspace persona files reset to defaults: workspace_id={}",
        workspace.id
    );
    Ok(Value::Null)
}

// ---------------------------------------------------------------------------
// host queries
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
struct CheckCommandResponse {
    exists: bool,
    path: Option<String>,
}

fn check_command_exists(payload: &Value) -> Result<Value, String> {
    #[derive(Deserialize)]
    struct Request {
        command: String,
    }
    let request: Request = parse("check_command_exists", payload)?;
    let result = openbitfun_services_core::system::check_command(&request.command);
    to_json(
        "check_command_exists",
        CheckCommandResponse {
            exists: result.exists,
            path: result.path,
        },
    )
}

fn check_commands_exist(payload: &Value) -> Result<Value, String> {
    #[derive(Deserialize)]
    struct Request {
        commands: Vec<String>,
    }
    let request: Request = parse("check_commands_exist", payload)?;
    let refs: Vec<&str> = request.commands.iter().map(String::as_str).collect();
    let results = openbitfun_services_core::system::check_commands(&refs)
        .into_iter()
        .map(|(name, result)| {
            (
                name,
                CheckCommandResponse {
                    exists: result.exists,
                    path: result.path,
                },
            )
        })
        .collect::<Vec<_>>();
    to_json("check_commands_exist", results)
}

fn get_runtime_capabilities() -> Result<Value, String> {
    let manager =
        openbitfun_core::service::RuntimeManager::new().map_err(|error| error.to_string())?;
    to_json("get_runtime_capabilities", manager.get_capabilities())
}

fn probe_magpie_gateway(payload: &Value) -> Result<Value, String> {
    let request: openbitfun_core_types::magpie::MagpieProbeRequest =
        parse("probe_magpie_gateway", payload)?;
    let context = require_context()?;
    let config: openbitfun_core::service::config::GlobalConfig =
        block_on(context.config_service.get_config(None))?
            .map_err(|_| "Failed to read proxy configuration".to_string())?;
    let result = block_on(openbitfun_core::infrastructure::ai::magpie::probe(
        request,
        Some(config.ai.proxy),
    ))?;
    to_json("probe_magpie_gateway", result)
}

fn project_ai_model_reasoning_catalog(payload: &Value) -> Result<Value, String> {
    let request: openbitfun_core_types::ReasoningCatalogProjectionRequest =
        parse("project_ai_model_reasoning_catalog", payload)?;
    let projection = block_on(openbitfun_core::project_ai_model_reasoning_catalog(request))?;
    to_json("project_ai_model_reasoning_catalog", projection)
}

fn refresh_models_dev_catalog_now() -> Result<Value, String> {
    let result = block_on(openbitfun_core::refresh_models_dev_catalog_now())??;
    to_json("refresh_models_dev_catalog_now", result)
}

fn report_ide_control_result(payload: &Value) -> Result<Value, String> {
    #[derive(Deserialize)]
    struct Request {
        request_id: String,
        success: bool,
        message: Option<String>,
        error: Option<String>,
        timestamp: i64,
    }
    let request: Request = parse("report_ide_control_result", payload)?;
    if !request.success {
        if let Some(error) = &request.error {
            tracing::error!(
                target: "web_host",
                "IDE Control operation failed: request_id={}, error={}",
                request.request_id,
                error
            );
        }
    }
    Ok(Value::Null)
}

// ---------------------------------------------------------------------------
// workspace context and assistant workspaces (desktop commands.rs)
// ---------------------------------------------------------------------------

/// Re-apply an active workspace after a catalog change (the desktop
/// `apply_active_workspace_context`). A switch failure is logged, never turned
/// into a failed catalog operation, exactly like the desktop.
fn reapply_active_workspace(
    cmd: &str,
    workspace: &openbitfun_core::service::workspace::WorkspaceInfo,
) {
    let dto = WorkspaceInfoDto::from_workspace_info(workspace);
    if let Err(error) = super::commands::activate_workspace(cmd, &dto) {
        tracing::warn!(
            target: "web_host",
            "{cmd}: failed to bind the active workspace: {error}"
        );
    }
}

async fn sync_identity_watchers(after: &str) {
    let Ok(context) = require_context() else {
        return;
    };
    if let Err(error) = context
        .parity
        .workspace_identity_watch_service
        .sync_watched_workspaces()
        .await
    {
        tracing::warn!(
            target: "web_host",
            "Failed to sync workspace identity watchers after {after}: {error}"
        );
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateWorkspaceInfoRequest {
    workspace_id: String,
    name: Option<String>,
    description: Option<String>,
    tags: Option<Vec<String>>,
    related_paths: Option<Vec<openbitfun_core::service::workspace::RelatedPath>>,
}

async fn update_workspace_info(payload: &Value) -> Result<Value, String> {
    let request: UpdateWorkspaceInfoRequest = parse("update_workspace_info", payload)?;
    let context = require_context()?;
    let updates = openbitfun_core::service::workspace::WorkspaceInfoUpdates {
        name: request.name,
        description: request.description,
        tags: request.tags,
        related_paths: request.related_paths,
    };
    match context
        .workspace_service
        .update_workspace_info(&request.workspace_id, updates)
        .await
    {
        Ok(workspace_info) => {
            let is_active = context
                .workspace_service
                .get_current_workspace()
                .await
                .map(|workspace| workspace.id == workspace_info.id)
                .unwrap_or(false);
            if is_active {
                reapply_active_workspace("update_workspace_info", &workspace_info);
            }
            tracing::info!(
                target: "web_host",
                "Workspace info updated: workspace_id={}, path={}",
                workspace_info.id,
                workspace_info.root_path.display()
            );
            to_json(
                "update_workspace_info",
                WorkspaceInfoDto::from_workspace_info(&workspace_info),
            )
        }
        Err(error) => {
            tracing::error!(
                target: "web_host",
                "Failed to update workspace info: {error}"
            );
            Err(format!("Failed to update workspace info: {error}"))
        }
    }
}

async fn cleanup_invalid_workspaces(_payload: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let removed_count = context
        .workspace_service
        .cleanup_invalid_workspaces()
        .await
        .map_err(|error| error.to_string())?;
    if let Some(workspace_info) = context.workspace_service.get_current_workspace().await {
        reapply_active_workspace("cleanup_invalid_workspaces", &workspace_info);
    }
    sync_identity_watchers("workspace cleanup").await;
    tracing::info!(
        target: "web_host",
        "Invalid workspaces cleaned up: removed_count={removed_count}"
    );
    to_json("cleanup_invalid_workspaces", removed_count)
}

async fn create_assistant_workspace(_payload: &Value) -> Result<Value, String> {
    let context = require_context()?;
    match context
        .workspace_service
        .create_assistant_workspace(None)
        .await
    {
        Ok(workspace_info) => {
            reapply_active_workspace("create_assistant_workspace", &workspace_info);
            sync_identity_watchers("assistant workspace creation").await;
            tracing::info!(
                target: "web_host",
                "Assistant workspace created: workspace_id={}, path={}",
                workspace_info.id,
                workspace_info.root_path.display()
            );
            to_json(
                "create_assistant_workspace",
                WorkspaceInfoDto::from_workspace_info(&workspace_info),
            )
        }
        Err(error) => {
            tracing::error!(
                target: "web_host",
                "Failed to create assistant workspace: {error}"
            );
            Err(format!("Failed to create assistant workspace: {error}"))
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeleteAssistantWorkspaceRequest {
    workspace_id: String,
}

#[derive(Debug)]
enum AssistantWorkspaceDirectoryPlan {
    /// Managed layout (current or legacy): delete the directory when present.
    DeleteDirectoryWhenPresent,
    /// The directory does not exist: remove the registry entry only.
    RegistryEntryOnly,
}

/// Guards `delete_assistant_workspace` against deleting arbitrary directories.
///
/// Existing directories outside the managed assistant roots (the current
/// layout and the pre-rename layout left behind by the brand migration) are
/// refused; a record whose directory is already gone resolves to a
/// registry-only cleanup.
fn assistant_workspace_directory_plan(
    path: &Path,
    is_managed_path: bool,
) -> Result<AssistantWorkspaceDirectoryPlan, String> {
    if is_managed_path {
        return Ok(AssistantWorkspaceDirectoryPlan::DeleteDirectoryWhenPresent);
    }
    if path.exists() {
        Err(format!(
            "Workspace path is not a managed assistant workspace: {}",
            path.display()
        ))
    } else {
        Ok(AssistantWorkspaceDirectoryPlan::RegistryEntryOnly)
    }
}

async fn delete_assistant_workspace(payload: &Value) -> Result<Value, String> {
    let request: DeleteAssistantWorkspaceRequest = parse("delete_assistant_workspace", payload)?;
    let context = require_context()?;
    let workspace_info = context
        .workspace_service
        .get_workspace(&request.workspace_id)
        .await
        .ok_or_else(|| format!("Assistant workspace not found: {}", request.workspace_id))?;
    if workspace_info.workspace_kind != WorkspaceKind::Assistant {
        return Err(format!(
            "Workspace is not an assistant workspace: {}",
            request.workspace_id
        ));
    }
    if context
        .workspace_service
        .is_primary_assistant_workspace(&request.workspace_id)
        .await
    {
        return Err("Primary assistant workspace cannot be deleted".to_string());
    }
    let is_managed_path = context
        .workspace_service
        .is_manageable_assistant_workspace_path(&workspace_info.root_path);
    let directory_plan =
        assistant_workspace_directory_plan(&workspace_info.root_path, is_managed_path)?;
    let is_active = context
        .workspace_service
        .get_current_workspace()
        .await
        .map(|workspace| workspace.id == request.workspace_id)
        .unwrap_or(false);
    if is_active {
        context
            .workspace_service
            .close_workspace(&request.workspace_id)
            .await
            .map_err(|error| {
                format!("Failed to close assistant workspace before deletion: {error}")
            })?;
    }
    let workspace_path = workspace_info.root_path.to_string_lossy().to_string();
    // Re-check presence so a directory that disappears between the guard and
    // the deletion still resolves as a registry-only cleanup.
    let delete_files = matches!(
        directory_plan,
        AssistantWorkspaceDirectoryPlan::DeleteDirectoryWhenPresent
    ) && workspace_info.root_path.exists();
    if delete_files {
        context
            .parity
            .filesystem_service
            .delete_directory(&workspace_path, true)
            .await
            .map_err(|error| format!("Failed to delete assistant workspace files: {error}"))?;
    } else {
        tracing::info!(
            target: "web_host",
            "Assistant workspace directory is missing; removing registry entry only: workspace_id={}, path={}",
            request.workspace_id,
            workspace_info.root_path.display()
        );
    }
    context
        .workspace_service
        .remove_workspace(&request.workspace_id)
        .await
        .map_err(|error| format!("Failed to remove assistant workspace state: {error}"))?;
    if let Some(current_workspace) = context.workspace_service.get_current_workspace().await {
        reapply_active_workspace("delete_assistant_workspace", &current_workspace);
    }
    sync_identity_watchers("assistant workspace deletion").await;
    tracing::info!(
        target: "web_host",
        "Assistant workspace deleted: workspace_id={}, assistant_id={:?}, path={}",
        request.workspace_id,
        workspace_info.assistant_id,
        workspace_info.root_path.display()
    );
    Ok(Value::Null)
}

async fn clear_directory_contents(directory: &Path) -> Result<(), String> {
    tokio::fs::create_dir_all(directory)
        .await
        .map_err(|error| {
            format!(
                "Failed to create workspace directory '{}': {error}",
                directory.display()
            )
        })?;
    let mut entries = tokio::fs::read_dir(directory).await.map_err(|error| {
        format!(
            "Failed to read workspace directory '{}': {error}",
            directory.display()
        )
    })?;
    while let Some(entry) = entries.next_entry().await.map_err(|error| {
        format!(
            "Failed to iterate workspace directory '{}': {error}",
            directory.display()
        )
    })? {
        let path = entry.path();
        let file_type = entry
            .file_type()
            .await
            .map_err(|error| format!("Failed to inspect '{}': {error}", path.display()))?;
        if file_type.is_dir() {
            tokio::fs::remove_dir_all(&path).await.map_err(|error| {
                format!("Failed to remove directory '{}': {error}", path.display())
            })?;
        } else {
            tokio::fs::remove_file(&path)
                .await
                .map_err(|error| format!("Failed to remove file '{}': {error}", path.display()))?;
        }
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResetAssistantWorkspaceRequest {
    workspace_id: String,
}

async fn reset_assistant_workspace(payload: &Value) -> Result<Value, String> {
    let request: ResetAssistantWorkspaceRequest = parse("reset_assistant_workspace", payload)?;
    let context = require_context()?;
    let workspace_info = context
        .workspace_service
        .get_workspace(&request.workspace_id)
        .await
        .ok_or_else(|| format!("Assistant workspace not found: {}", request.workspace_id))?;
    if workspace_info.workspace_kind != WorkspaceKind::Assistant {
        return Err(format!(
            "Workspace is not an assistant workspace: {}",
            request.workspace_id
        ));
    }
    if !context
        .workspace_service
        .is_manageable_assistant_workspace_path(&workspace_info.root_path)
    {
        return Err(format!(
            "Workspace path is not a managed assistant workspace: {}",
            workspace_info.root_path.display()
        ));
    }
    block_on(clear_directory_contents(&workspace_info.root_path))??;
    block_on(
        openbitfun_core::service::reset_workspace_persona_files_to_default(
            &workspace_info.root_path,
        ),
    )?
    .map_err(|error| format!("Failed to restore assistant workspace persona files: {error}"))?;
    let updated_workspace = context
        .workspace_service
        .rescan_workspace(&request.workspace_id)
        .await
        .map_err(|error| format!("Failed to rescan assistant workspace after reset: {error}"))?;
    let is_active = context
        .workspace_service
        .get_current_workspace()
        .await
        .map(|workspace| workspace.id == request.workspace_id)
        .unwrap_or(false);
    if is_active {
        reapply_active_workspace("reset_assistant_workspace", &updated_workspace);
    }
    tracing::info!(
        target: "web_host",
        "Assistant workspace reset: workspace_id={}, assistant_id={:?}, path={}",
        request.workspace_id,
        workspace_info.assistant_id,
        workspace_info.root_path.display()
    );
    to_json(
        "reset_assistant_workspace",
        WorkspaceInfoDto::from_workspace_info(&updated_workspace),
    )
}

// ---------------------------------------------------------------------------
// sleep preference, diagnostics and health
// ---------------------------------------------------------------------------

fn get_prevent_sleep_enabled(_payload: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let enabled = block_on(
        context
            .config_service
            .get_config::<bool>(Some("app.prevent_sleep")),
    )?
    .map_err(|error| format!("Failed to read prevent-sleep preference: {error}"))?;
    Ok(serde_json::json!(enabled))
}

const FLOW_CHAT_LOG_FILE_NAME: &str = "flowchat.log";
const FLOW_CHAT_LOG_MAX_FILE_SIZE: u64 = 10 * 1024 * 1024;
const FLOW_CHAT_LOG_MAX_BATCH_ENTRIES: usize = 256;
const FLOW_CHAT_LOG_MAX_BATCH_BYTES: usize = 1024 * 1024;
const FLOW_CHAT_LOG_MAX_ENTRY_BYTES: usize = 32 * 1024;

static FLOW_CHAT_DIAGNOSTICS_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The host log directory's Flow Chat diagnostics file (the desktop writes
/// into its session log directory; this host keeps one log root).
fn flow_chat_log_path() -> Result<PathBuf, String> {
    Ok(openbitfun_core::infrastructure::try_get_path_manager_arc()
        .map_err(|error| error.to_string())?
        .logs_dir()
        .join(FLOW_CHAT_LOG_FILE_NAME))
}

fn rotated_flow_chat_log_path(path: &Path, index: usize) -> PathBuf {
    PathBuf::from(format!("{}.{}", path.to_string_lossy(), index))
}

fn rotate_flow_chat_log_if_needed(
    path: &Path,
    incoming_bytes: usize,
    max_file_size: u64,
) -> Result<(), String> {
    let current_size = std::fs::metadata(path)
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    if current_size + incoming_bytes as u64 <= max_file_size {
        return Ok(());
    }
    let first_backup = rotated_flow_chat_log_path(path, 1);
    let second_backup = rotated_flow_chat_log_path(path, 2);
    if second_backup.exists() {
        std::fs::remove_file(&second_backup)
            .map_err(|error| format!("Failed to remove old Flow Chat log backup: {error}"))?;
    }
    if first_backup.exists() {
        std::fs::rename(&first_backup, &second_backup)
            .map_err(|error| format!("Failed to rotate Flow Chat log backup: {error}"))?;
    }
    if path.exists() {
        std::fs::rename(path, &first_backup)
            .map_err(|error| format!("Failed to rotate Flow Chat log: {error}"))?;
    }
    Ok(())
}

fn serialize_flow_chat_diagnostics(entries: &[Value]) -> Result<Vec<u8>, String> {
    if entries.is_empty() {
        return Ok(Vec::new());
    }
    if entries.len() > FLOW_CHAT_LOG_MAX_BATCH_ENTRIES {
        return Err(format!(
            "Flow Chat diagnostics batch exceeds {FLOW_CHAT_LOG_MAX_BATCH_ENTRIES} entries"
        ));
    }
    let mut output = Vec::new();
    for entry in entries {
        if !entry.is_object() {
            return Err("Flow Chat diagnostics entries must be JSON objects".to_string());
        }
        let serialized = serde_json::to_vec(entry)
            .map_err(|error| format!("Failed to serialize Flow Chat diagnostic: {error}"))?;
        if serialized.len() > FLOW_CHAT_LOG_MAX_ENTRY_BYTES {
            return Err(format!(
                "Flow Chat diagnostic entry exceeds {FLOW_CHAT_LOG_MAX_ENTRY_BYTES} bytes"
            ));
        }
        if output.len() + serialized.len() + 1 > FLOW_CHAT_LOG_MAX_BATCH_BYTES {
            return Err(format!(
                "Flow Chat diagnostics batch exceeds {FLOW_CHAT_LOG_MAX_BATCH_BYTES} bytes"
            ));
        }
        output.extend_from_slice(&serialized);
        output.push(b'\n');
    }
    Ok(output)
}

#[derive(Debug, Deserialize)]
struct AppendFlowChatDiagnosticsRequest {
    entries: Vec<Value>,
}

fn append_flow_chat_diagnostics(payload: &Value) -> Result<Value, String> {
    use std::io::Write as _;
    let request: AppendFlowChatDiagnosticsRequest = parse("append_flow_chat_diagnostics", payload)?;
    let entries = request.entries;
    if entries.is_empty() {
        return Ok(serde_json::json!(0));
    }
    let output = serialize_flow_chat_diagnostics(&entries)?;
    let _guard = FLOW_CHAT_DIAGNOSTICS_WRITE_LOCK
        .lock()
        .map_err(|_| "Flow Chat diagnostics writer lock is poisoned".to_string())?;
    let path = flow_chat_log_path()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("Failed to create Flow Chat log directory: {error}"))?;
    }
    rotate_flow_chat_log_if_needed(&path, output.len(), FLOW_CHAT_LOG_MAX_FILE_SIZE)?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|error| format!("Failed to open Flow Chat log: {error}"))?;
    file.write_all(&output)
        .map_err(|error| format!("Failed to write Flow Chat log: {error}"))?;
    file.flush()
        .map_err(|error| format!("Failed to flush Flow Chat log: {error}"))?;
    Ok(serde_json::json!(entries.len()))
}

/// The services this host can honestly report on (the desktop reads its whole
/// `AppState`; this host owns a subset).
fn get_health_status(_payload: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let runtime_ready = crate::runtime::runtime_handle().is_some();
    let mut services = std::collections::HashMap::new();
    services.insert("agentRuntime", runtime_ready);
    services.insert("workspaceService", true);
    services.insert("configService", true);
    services.insert("speechService", true);
    let healthy = services.values().all(|ready| *ready);
    Ok(serde_json::json!({
        "status": if healthy { "healthy" } else { "degraded" },
        "message": "GPUI web host services",
        "services": services,
        "uptime_seconds": context.parity.started.elapsed().as_secs(),
    }))
}

// ---------------------------------------------------------------------------
// remote workspaces (desktop commands.rs)
// ---------------------------------------------------------------------------

/// The desktop `state.get_ssh_manager_async()`: the host's SSH manager slot
/// ([`super::commands::WebCommandContext::ssh`]).
async fn ssh_manager() -> Result<openbitfun_core::service::remote_ssh::SSHConnectionManager, String>
{
    let context = require_context()?;
    let guard = context.ssh.read().await;
    guard.clone().ok_or_else(|| {
        "No SSH connection manager is available on this host; remote workspace operations are unsupported here".to_string()
    })
}

/// The desktop `state.get_remote_file_service_async()`.
async fn remote_file_service(
) -> Result<openbitfun_core::service::remote_ssh::RemoteFileService, String> {
    let context = require_context()?;
    let guard = context.files.remote_files.read().await;
    guard
        .clone()
        .ok_or_else(|| "Remote file service is not available on this host".to_string())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenRemoteWorkspaceRequest {
    connection_id: String,
    connection_name: String,
    remote_path: String,
    ssh_host: Option<String>,
    #[serde(default)]
    promote_if_opened: bool,
    #[serde(default)]
    rebind_connection: bool,
}

async fn open_remote_workspace(payload: &Value) -> Result<Value, String> {
    use openbitfun_core::service::remote_ssh::normalize_remote_workspace_path;
    use openbitfun_core::service::remote_ssh::workspace_state::remote_workspace_stable_id_for_connection;
    use openbitfun_core::service::workspace::{
        remote_workspace_connection_conflict_message, RemoteConnectionRebind, ScanOptions,
        WorkspaceCreateOptions,
    };

    let request: OpenRemoteWorkspaceRequest = parse("open_remote_workspace", payload)?;
    let ssh = ssh_manager().await?;
    let saved = ssh
        .get_saved_connections()
        .await
        .into_iter()
        .find(|profile| profile.id == request.connection_id)
        .ok_or("Remote workspace requires a connection saved on this host")?;
    if request
        .ssh_host
        .as_deref()
        .is_some_and(|host| !host.trim().is_empty() && host.trim() != saved.host)
    {
        return Err("SSH host identity does not match the saved connection".into());
    }
    if !request.remote_path.starts_with('/') || request.remote_path.contains('\0') {
        return Err("Remote workspace path must be an absolute POSIX path".into());
    }
    ssh.ensure_connected(&request.connection_id)
        .await
        .map_err(|error| error.to_string())?;
    let files = remote_file_service().await?;
    if !files
        .is_dir(&request.connection_id, &request.remote_path)
        .await
        .map_err(|error| error.to_string())?
    {
        return Err("Remote workspace path is not a directory".into());
    }

    let remote_path = normalize_remote_workspace_path(&request.remote_path);
    let mut ssh_host = request
        .ssh_host
        .as_deref()
        .map(str::trim)
        .filter(|host| !host.is_empty())
        .map(str::to_string);
    if ssh_host.is_none() {
        if let Ok(manager) = ssh_manager().await {
            ssh_host = manager
                .get_saved_host_for_connection_id(&request.connection_id)
                .await;
        }
    }
    if ssh_host.is_none() {
        if let Ok(manager) = ssh_manager().await {
            ssh_host = manager
                .get_connection_config(&request.connection_id)
                .await
                .map(|config| config.host)
                .map(|host| host.trim().to_string())
                .filter(|host| !host.is_empty());
        }
    }
    let ssh_host = ssh_host.unwrap_or_else(|| {
        tracing::warn!(
            target: "web_host",
            "open_remote_workspace: no ssh host from request, saved profile, or active connection; using connection_name (may not match session mirror): connection_id={}",
            request.connection_id
        );
        request.connection_name.clone()
    });
    let stable_workspace_id = remote_workspace_stable_id_for_connection(
        &ssh_host,
        Some(&request.connection_id),
        &remote_path,
    );
    let display_name = remote_path
        .split('/')
        .rfind(|segment| !segment.is_empty())
        .unwrap_or(remote_path.as_str())
        .to_string();
    let options = WorkspaceCreateOptions {
        scan_options: ScanOptions {
            calculate_statistics: false,
            ..ScanOptions::default()
        },
        auto_set_current: true,
        add_to_recent: true,
        promote_if_opened: request.promote_if_opened,
        workspace_kind: WorkspaceKind::Remote,
        assistant_id: None,
        display_name: Some(display_name),
        description: None,
        tags: Vec::new(),
        remote_connection_id: Some(request.connection_id.clone()),
        remote_ssh_host: Some(ssh_host.clone()),
        stable_workspace_id: Some(stable_workspace_id),
        remote_connection_rebind: if request.rebind_connection {
            RemoteConnectionRebind::UserConfirmed
        } else {
            RemoteConnectionRebind::Reject
        },
    };
    let context = require_context()?;
    match context
        .workspace_service
        .open_workspace_with_options(remote_path.clone().into(), options)
        .await
    {
        Ok(mut workspace_info) => {
            workspace_info.metadata.insert(
                "connectionId".to_string(),
                serde_json::Value::String(request.connection_id.clone()),
            );
            workspace_info.metadata.insert(
                "connectionName".to_string(),
                serde_json::Value::String(request.connection_name.clone()),
            );
            workspace_info.metadata.insert(
                "sshHost".to_string(),
                serde_json::Value::String(ssh_host.clone()),
            );
            {
                let manager = context.workspace_service.get_manager();
                let mut manager = manager.write().await;
                if let Some(workspace) = manager.get_workspaces_mut().get_mut(&workspace_info.id) {
                    workspace.metadata = workspace_info.metadata.clone();
                }
            }
            if let Err(error) = context.workspace_service.manual_save().await {
                tracing::warn!(
                    target: "web_host",
                    "Failed to save workspace data after opening remote workspace: {error}"
                );
            }
            // Register the remote mapping before applying the workspace
            // context so session storage path resolution and related setup
            // see this connection.
            let remote_workspace = openbitfun_product_commands::state::RemoteWorkspace {
                connection_id: request.connection_id.clone(),
                connection_name: request.connection_name.clone(),
                remote_path: remote_path.clone(),
                ssh_host: ssh_host.clone(),
            };
            if let Some(services) = super::remote_workspace_commands::services() {
                if let Err(error) = block_on(services.store.set_remote_workspace(remote_workspace))
                    .and_then(|inner| inner.map_err(|error| error.to_string()))
                {
                    tracing::warn!(
                        target: "web_host",
                        "Failed to set remote workspace state: {error}"
                    );
                }
            }
            reapply_active_workspace("open_remote_workspace", &workspace_info);
            tracing::info!(
                target: "web_host",
                "Remote workspace opened: name={}, remote_path={}, connection_id={}",
                workspace_info.name,
                workspace_info.root_path.display(),
                request.connection_id
            );
            to_json(
                "open_remote_workspace",
                WorkspaceInfoDto::from_workspace_info(&workspace_info),
            )
        }
        Err(error) => {
            let message = error.to_string();
            if let Some(conflict) = remote_workspace_connection_conflict_message(&message) {
                tracing::warn!(
                    target: "web_host",
                    "Remote workspace open needs a connection rebind decision: {conflict}"
                );
                return Err(conflict.to_string());
            }
            tracing::error!(
                target: "web_host",
                "Failed to open remote workspace: {error}"
            );
            Err(format!("Failed to open remote workspace: {error}"))
        }
    }
}

/// `remote_connect_get_methods` (remote_connect_api.rs): the connection
/// methods the Remote Connect surface offers.
///
/// The desktop lists whatever the relay service supports. This host serves
/// the official relay only: LAN serving is refused at its entry points
/// (`account_commands`), and IM bots are refused explicitly, so listing them
/// here would offer choices that cannot connect.
fn remote_connect_get_methods() -> Result<Value, String> {
    Ok(serde_json::json!([
        {
            "id": "openbitfun_server",
            "name": "OpenBitFun Server",
            "available": true,
            "description": "Official OpenBitFun relay",
        },
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_sorted_unique() {
        let mut sorted = COMMANDS.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted, COMMANDS);
    }

    #[test]
    fn every_listed_command_is_owned_for_any_argument_shape() {
        for cmd in COMMANDS {
            for args in [
                Value::Null,
                serde_json::json!({}),
                serde_json::json!({ "request": {} }),
            ] {
                assert!(dispatch(cmd, &args).is_some(), "{cmd}: {args}");
            }
        }
    }

    #[test]
    fn an_unlisted_command_is_not_owned() {
        assert!(dispatch("workspace_admin_telemetry", &Value::Null).is_none());
    }

    #[test]
    fn the_command_probe_answers_the_desktop_shape() {
        // `sh` exists on this host; a nonsense name does not.
        let value = check_command_exists(&serde_json::json!({ "command": "sh" })).unwrap();
        assert_eq!(value["exists"], true);
        assert!(value["path"].is_string() || value["path"].is_null());
        let value =
            check_command_exists(&serde_json::json!({ "command": "definitely-not-a-command-xyz" }))
                .unwrap();
        assert_eq!(value["exists"], false);

        let value = check_commands_exist(
            &serde_json::json!({ "commands": ["sh", "definitely-not-a-command-xyz"] }),
        )
        .unwrap();
        let pairs = value.as_array().expect("pair list");
        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs[0][0], "sh");
        assert_eq!(pairs[0][1]["exists"], true);
        assert_eq!(pairs[1][1]["exists"], false);
    }

    #[test]
    fn a_malformed_request_is_rejected_before_any_service() {
        assert!(remove_recent_workspace(&serde_json::json!({ "workspaceId": 7 })).is_err());
        assert!(reorder_opened_workspaces(&serde_json::json!({})).is_err());
        assert!(set_primary_assistant_workspace(&serde_json::json!({})).is_err());
        assert!(set_workspace_icon(&serde_json::json!({ "workspaceId": 7 })).is_err());
    }
}
