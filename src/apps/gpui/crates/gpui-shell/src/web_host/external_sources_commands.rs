//! External ecosystems: discovery and import of OpenCode/Codex/Claude
//! configuration, hooks and removed external sessions.
//!
//! Mirrors the desktop handlers in
//! src/apps/desktop/src/api/external_sources_api.rs, external_hooks_api.rs and
//! external_session_import_api.rs. Every command runs deferred
//! ([`super::deferred`]): the bodies call services only and never touch the
//! GPUI `App`.
//!
//! The desktop answers these commands with `ExternalSourceOperationError`
//! values the page parses for `code`, `detail`, `retryable` and recovery
//! actions. The bridge can only carry a synchronous failure as fixed text, so
//! the structured error travels as its JSON string: the page's
//! `parseOperationError` parses strings exactly like the Tauri error object.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use openbitfun_core::external_sources::{
    acknowledge_external_ecosystems, apply_external_source_control_action,
    choose_external_mcp_conflict, choose_external_subagent_conflict,
    expand_external_prompt_command, external_source_snapshot, native_prompt_command_conflicts,
    sanitize_external_source_operation_error, set_external_mcp_server_decision,
    set_external_mcp_servers_enabled, set_external_prompt_command_conflict_choice,
    set_external_source_enabled, set_external_subagent_activation,
    set_external_subagent_model_binding, set_external_subagents_enabled,
    set_external_tool_conflict_choice, set_external_tool_target_decision,
    set_external_tool_targets_enabled, set_native_prompt_command_conflict_choice,
    unacknowledged_external_ecosystems, update_external_integration_policy,
    workspace_reference_snapshot, ExternalIntegrationPolicyMutation,
    ExternalSourceControlRequestV1, ExternalSourcePublicSnapshot,
    ExternalSubagentModelBindingTarget, NativePromptCommandDescriptor,
    PromptCommandShellReviewDecision,
};
use openbitfun_core::service::workspace::WorkspaceKind;
use openbitfun_product_domains::external_hook_import::{
    ExternalHookImportApplyRequestV1, ExternalHookImportMutationRequestV1,
};
use openbitfun_product_domains::external_sources::{
    ExternalMcpImportApplyRequestV1, ExternalSourceOperationError,
    ExternalSourceOperationErrorCode, ExternalSourceOperationResult, SourceKey,
};

use super::commands::{block_on, parse, request, require_context, to_json};

/// The commands this domain owns; [`super::parity`] mounts the table by this
/// list and checks it against [`dispatch`].
pub(crate) const COMMANDS: &[&str] = &[
    "acknowledge_external_ecosystems_command",
    "apply_external_hook_import_command",
    "apply_external_mcp_import_command",
    "apply_external_source_control_action_command",
    "choose_external_mcp_conflict_command",
    "choose_external_subagent_conflict_command",
    "expand_external_prompt_command_command",
    "get_external_ecosystem_awareness_command",
    "get_external_hook_catalog",
    "get_external_hook_import_snapshot",
    "get_external_source_snapshot",
    "get_instruction_source_catalog",
    "get_native_prompt_command_conflicts_command",
    "get_workspace_reference_snapshot",
    "list_removed_external_sessions",
    "mutate_external_hook_import_command",
    "plan_external_hook_import_command",
    "plan_external_mcp_import_command",
    "restore_removed_external_session",
    "set_external_mcp_server_decision_command",
    "set_external_mcp_servers_enabled_command",
    "set_external_source_conflict_choice_command",
    "set_external_source_enabled_command",
    "set_external_subagent_activation_command",
    "set_external_subagent_model_binding_command",
    "set_external_subagents_enabled_command",
    "set_external_tool_conflict_choice_command",
    "set_external_tool_target_decision_command",
    "set_external_tool_targets_enabled_command",
    "set_native_prompt_command_conflict_choice_command",
    "update_external_integration_policy_command",
];

pub(crate) fn dispatch(cmd: &str, args: &Value) -> Option<Result<Value, String>> {
    let payload = request(args);
    let outcome = match cmd {
        "acknowledge_external_ecosystems_command" => {
            acknowledge_external_ecosystems_command(payload)
        }
        "apply_external_hook_import_command" => apply_external_hook_import_command(payload),
        "apply_external_mcp_import_command" => apply_external_mcp_import_command(payload),
        "apply_external_source_control_action_command" => {
            apply_external_source_control_action_command(payload)
        }
        "choose_external_mcp_conflict_command" => choose_external_mcp_conflict_command(payload),
        "choose_external_subagent_conflict_command" => {
            choose_external_subagent_conflict_command(payload)
        }
        "expand_external_prompt_command_command" => expand_external_prompt_command_command(payload),
        "get_external_ecosystem_awareness_command" => {
            get_external_ecosystem_awareness_command(payload)
        }
        "get_external_hook_catalog" => get_external_hook_catalog(payload),
        "get_external_hook_import_snapshot" => get_external_hook_import_snapshot(payload),
        "get_external_source_snapshot" => get_external_source_snapshot(payload),
        "get_instruction_source_catalog" => get_instruction_source_catalog(payload),
        "get_native_prompt_command_conflicts_command" => {
            get_native_prompt_command_conflicts_command(payload)
        }
        "get_workspace_reference_snapshot" => get_workspace_reference_snapshot(payload),
        "list_removed_external_sessions" => list_removed_external_sessions(payload),
        "restore_removed_external_session" => restore_removed_external_session(payload),
        "mutate_external_hook_import_command" => mutate_external_hook_import_command(payload),
        "plan_external_hook_import_command" => plan_external_hook_import_command(payload),
        "plan_external_mcp_import_command" => plan_external_mcp_import_command(payload),
        "set_external_mcp_server_decision_command" => {
            set_external_mcp_server_decision_command(payload)
        }
        "set_external_mcp_servers_enabled_command" => {
            set_external_mcp_servers_enabled_command(payload)
        }
        "set_external_source_conflict_choice_command" => {
            set_external_source_conflict_choice_command(payload)
        }
        "set_external_source_enabled_command" => set_external_source_enabled_command(payload),
        "set_external_subagent_activation_command" => {
            set_external_subagent_activation_command(payload)
        }
        "set_external_subagent_model_binding_command" => {
            set_external_subagent_model_binding_command(payload)
        }
        "set_external_subagents_enabled_command" => set_external_subagents_enabled_command(payload),
        "set_external_tool_conflict_choice_command" => {
            set_external_tool_conflict_choice_command(payload)
        }
        "set_external_tool_target_decision_command" => {
            set_external_tool_target_decision_command(payload)
        }
        "set_external_tool_targets_enabled_command" => {
            set_external_tool_targets_enabled_command(payload)
        }
        "set_native_prompt_command_conflict_choice_command" => {
            set_native_prompt_command_conflict_choice_command(payload)
        }
        "update_external_integration_policy_command" => {
            update_external_integration_policy_command(payload)
        }
        _ => return None,
    };
    Some(outcome)
}

/// The structured error as the page's parser reads it.
fn operation_error(error: ExternalSourceOperationError) -> String {
    serde_json::to_string(&error).unwrap_or_else(|_| format!("{error:?}"))
}

fn operation_outcome<T: serde::Serialize>(
    cmd: &str,
    outcome: ExternalSourceOperationResult<T>,
) -> Result<Value, String> {
    match outcome {
        Ok(value) => to_json(cmd, value),
        Err(error) => Err(operation_error(error)),
    }
}

// ---------------------------------------------------------------------------
// workspace resolution (the desktop private helpers)
// ---------------------------------------------------------------------------

/// The desktop `require_local_workspace`, root-path form: the root of the
/// workspace record a request names, or `None` for pre-ID clients that sent
/// no reference. A reference that is not a registered local workspace is
/// refused like the desktop before anything touches the file system.
async fn workspace_root(
    workspace_id: Option<&str>,
    workspace_path: Option<&str>,
) -> ExternalSourceOperationResult<Option<PathBuf>> {
    if workspace_id.is_none() && workspace_path.is_none() {
        return Ok(None);
    }
    let service =
        openbitfun_core::service::workspace::get_global_workspace_service().ok_or_else(|| {
            ExternalSourceOperationError::invalid_request("Workspace service is unavailable")
        })?;
    let record = service
        .resolve_legacy_workspace_reference(
            workspace_id,
            workspace_path.unwrap_or_default(),
            None,
            None,
        )
        .await
        .map_err(|error| ExternalSourceOperationError::invalid_request(error.to_string()))?
        .ok_or_else(|| {
            ExternalSourceOperationError::invalid_request("Unknown workspace reference")
        })?;
    ensure_registered_workspace_reference_kind(Some(&record.workspace_kind))?;
    Ok(Some(record.root_path))
}

/// The desktop `require_local_workspace`: resolves the workspace ID the core
/// external-source services key by, and refuses a reference that is not a
/// registered local workspace.
async fn require_local_workspace(
    workspace_id: Option<&str>,
    legacy_path: Option<&str>,
) -> ExternalSourceOperationResult<Option<String>> {
    if workspace_id.is_none() && legacy_path.is_none() {
        return Ok(None);
    }
    let service =
        openbitfun_core::service::workspace::get_global_workspace_service().ok_or_else(|| {
            ExternalSourceOperationError::invalid_request("Workspace service is unavailable")
        })?;
    let record = service
        .resolve_legacy_workspace_reference(
            workspace_id,
            legacy_path.unwrap_or_default(),
            None,
            None,
        )
        .await
        .map_err(|error| ExternalSourceOperationError::invalid_request(error.to_string()))?
        .ok_or_else(|| {
            ExternalSourceOperationError::invalid_request("Unknown workspace reference")
        })?;
    ensure_registered_workspace_reference_kind(Some(&record.workspace_kind))?;
    Ok(Some(record.id))
}

fn ensure_registered_workspace_reference_kind(
    workspace_kind: Option<&WorkspaceKind>,
) -> ExternalSourceOperationResult<()> {
    match workspace_kind {
        None => Err(ExternalSourceOperationError::new(
            ExternalSourceOperationErrorCode::NotFound,
            "Workspace references require a registered workspace",
            false,
        )),
        Some(WorkspaceKind::Remote) => Err(ExternalSourceOperationError::new(
            ExternalSourceOperationErrorCode::HostUnavailable,
            "The remote workspace is not running the external compatibility service",
            true,
        )),
        Some(WorkspaceKind::Normal | WorkspaceKind::Assistant) => Ok(()),
    }
}

// ---------------------------------------------------------------------------
// request types (the desktop wire contract, unchanged)
// ---------------------------------------------------------------------------

/// `{ workspaceId?, workspacePath?, forceRefresh? }` (desktop
/// `ExternalSourceSnapshotRequest`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExternalSourceSnapshotRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    #[serde(default)]
    force_refresh: bool,
}

/// `{ workspacePath?, workspaceId?, forceRefresh? }` (desktop
/// `WorkspaceReferenceSnapshotRequest`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WorkspaceReferenceSnapshotRequest {
    #[serde(default)]
    workspace_path: String,
    #[serde(default)]
    workspace_id: Option<String>,
    #[serde(default)]
    force_refresh: bool,
}

/// `{ workspaceId?, workspacePath?, control }` (desktop
/// `ExternalSourceControlCommandRequest`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExternalSourceControlCommandRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    control: ExternalSourceControlRequestV1,
}

/// `{ workspaceId?, workspacePath?, sourceKey, enabled,
/// expectedPreferenceRevision }` (desktop `SetExternalSourceEnabledRequest`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SetExternalSourceEnabledRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    source_key: String,
    enabled: bool,
    expected_preference_revision: u64,
}

/// `{ workspaceId?, workspacePath? }` (desktop
/// `ExternalEcosystemAwarenessRequest`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExternalEcosystemAwarenessRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
}

/// The desktop `ExternalEcosystemAwarenessResponse`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExternalEcosystemAwarenessResponse {
    unacknowledged_ecosystem_ids: Vec<String>,
}

/// `{ workspaceId?, workspacePath?, ecosystemIds }` (desktop
/// `AcknowledgeExternalEcosystemsRequest`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AcknowledgeExternalEcosystemsRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    ecosystem_ids: Vec<String>,
}

/// `{ workspaceId?, workspacePath?, mutation }` (desktop
/// `UpdateExternalIntegrationPolicyRequest`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateExternalIntegrationPolicyRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    mutation: ExternalIntegrationPolicyMutation,
}

/// `{ workspaceId?, workspacePath?, conflictKey, candidateId,
/// expectedPreferenceRevision }` (desktop
/// `SetExternalSourceConflictChoiceRequest`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SetExternalSourceConflictChoiceRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    conflict_key: String,
    candidate_id: String,
    expected_preference_revision: u64,
}

/// `{ workspaceId?, workspacePath?, nativeCommands }` (desktop
/// `NativePromptCommandConflictsRequest`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NativePromptCommandConflictsRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    native_commands: Vec<NativePromptCommandDescriptor>,
}

/// `{ workspaceId?, workspacePath?, nativeCommands, selectedCandidateId,
/// expectedPreferenceRevision }` (desktop
/// `SetNativePromptCommandConflictChoiceRequest`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SetNativePromptCommandConflictChoiceRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    native_commands: Vec<NativePromptCommandDescriptor>,
    selected_candidate_id: String,
    expected_preference_revision: u64,
}

/// `{ workspaceId?, workspacePath?, name, arguments, nativeCommands,
/// candidateId, expectedContentVersion, expectedNativeConflictKey?,
/// expectedPreferenceRevision?, shellReviewDecision? }` (desktop
/// `ExpandExternalPromptCommandRequest`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExpandExternalPromptCommandRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    name: String,
    #[serde(default)]
    arguments: String,
    native_commands: Vec<NativePromptCommandDescriptor>,
    candidate_id: String,
    expected_content_version: String,
    #[serde(default)]
    expected_native_conflict_key: Option<String>,
    #[serde(default)]
    expected_preference_revision: Option<u64>,
    #[serde(default)]
    shell_review_decision: Option<PromptCommandShellReviewDecision>,
}

/// `{ workspaceId?, workspacePath?, approvalKey, decisionKey, approved,
/// expectedPreferenceRevision }` (desktop
/// `SetExternalToolTargetDecisionRequest`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SetExternalToolTargetDecisionRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    approval_key: String,
    decision_key: String,
    approved: bool,
    expected_preference_revision: u64,
}

/// The desktop `ExternalToolDecisionRef`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExternalToolDecisionRef {
    approval_key: String,
    decision_key: String,
}

/// `{ workspaceId?, workspacePath?, decisions, enabled,
/// expectedCatalogGeneration, expectedPreferenceRevision }` (desktop
/// `SetExternalToolTargetsEnabledRequest`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SetExternalToolTargetsEnabledRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    decisions: Vec<ExternalToolDecisionRef>,
    enabled: bool,
    expected_catalog_generation: u64,
    expected_preference_revision: u64,
}

/// `{ workspaceId?, workspacePath?, conflictKey, candidateId,
/// expectedPreferenceRevision }` (desktop
/// `SetExternalToolConflictChoiceRequest`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SetExternalToolConflictChoiceRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    conflict_key: String,
    candidate_id: String,
    expected_preference_revision: u64,
}

/// `{ workspaceId?, workspacePath?, candidateId, approved,
/// expectedSubagentGeneration, expectedPreferenceRevision, decisionKey }`
/// (desktop `SetExternalSubagentActivationRequest`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SetExternalSubagentActivationRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    candidate_id: String,
    approved: bool,
    expected_subagent_generation: u64,
    expected_preference_revision: u64,
    decision_key: String,
}

/// The desktop `ExternalCandidateDecisionRef`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExternalCandidateDecisionRef {
    candidate_id: String,
    decision_key: String,
}

/// `{ workspaceId?, workspacePath?, decisions, enabled,
/// expectedSubagentGeneration, expectedPreferenceRevision }` (desktop
/// `SetExternalSubagentsEnabledRequest`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SetExternalSubagentsEnabledRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    decisions: Vec<ExternalCandidateDecisionRef>,
    enabled: bool,
    expected_subagent_generation: u64,
    expected_preference_revision: u64,
}

/// `{ workspaceId?, workspacePath?, bindingKey, target,
/// expectedSubagentGeneration, expectedPreferenceRevision }` (desktop
/// `SetExternalSubagentModelBindingRequest`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SetExternalSubagentModelBindingRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    binding_key: String,
    target: Option<ExternalSubagentModelBindingTarget>,
    expected_subagent_generation: u64,
    expected_preference_revision: u64,
}

/// `{ workspaceId?, workspacePath?, conflictKey, candidateId,
/// approveExternal, expectedSubagentGeneration, expectedPreferenceRevision }`
/// (desktop `ChooseExternalSubagentConflictRequest`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ChooseExternalSubagentConflictRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    conflict_key: String,
    candidate_id: String,
    #[serde(default)]
    approve_external: bool,
    expected_subagent_generation: u64,
    expected_preference_revision: u64,
}

/// `{ workspaceId?, workspacePath?, candidateId, decisionKey, approved,
/// expectedMcpGeneration, expectedPreferenceRevision }` (desktop
/// `SetExternalMcpServerDecisionRequest`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SetExternalMcpServerDecisionRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    candidate_id: String,
    decision_key: String,
    approved: bool,
    expected_mcp_generation: u64,
    expected_preference_revision: u64,
}

/// `{ workspaceId?, workspacePath?, decisions, enabled,
/// expectedMcpGeneration, expectedPreferenceRevision }` (desktop
/// `SetExternalMcpServersEnabledRequest`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SetExternalMcpServersEnabledRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    decisions: Vec<ExternalCandidateDecisionRef>,
    enabled: bool,
    expected_mcp_generation: u64,
    expected_preference_revision: u64,
}

/// `{ workspaceId?, workspacePath?, conflictKey, candidateId,
/// approveExternal, expectedMcpGeneration, expectedPreferenceRevision }`
/// (desktop `ChooseExternalMcpConflictRequest`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ChooseExternalMcpConflictRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    conflict_key: String,
    candidate_id: String,
    #[serde(default)]
    approve_external: bool,
    expected_mcp_generation: u64,
    expected_preference_revision: u64,
}

/// `{ workspaceId?, workspacePath? }` (desktop `PlanExternalMcpImportRequest`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PlanExternalMcpImportRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
}

/// `{ workspaceId?, workspacePath?, importRequest }` (desktop
/// `ApplyExternalMcpImportRequest`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ApplyExternalMcpImportRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    import_request: ExternalMcpImportApplyRequestV1,
}

/// `{ workspaceId?, workspacePath?, forceRefresh? }` (desktop
/// `ExternalHookCatalogRequest`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExternalHookCatalogRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    #[serde(default)]
    force_refresh: bool,
}

/// `{ workspaceId?, workspacePath?, refreshUpdates? }` (desktop
/// `ExternalHookImportSnapshotRequest`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExternalHookImportSnapshotRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    #[serde(default)]
    refresh_updates: bool,
}

/// `{ workspaceId?, workspacePath?, source }` (desktop
/// `PlanExternalHookImportRequest`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PlanExternalHookImportRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    source: SourceKey,
}

/// `{ workspaceId?, workspacePath?, importRequest }` (desktop
/// `ApplyExternalHookImportRequest`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ApplyExternalHookImportRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    import_request: ExternalHookImportApplyRequestV1,
}

/// `{ workspaceId?, workspacePath?, mutation }` (desktop
/// `MutateExternalHookImportRequest`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MutateExternalHookImportRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    mutation: ExternalHookImportMutationRequestV1,
}

// ---------------------------------------------------------------------------
// instruction and session sources
// ---------------------------------------------------------------------------

fn get_instruction_source_catalog(payload: &Value) -> Result<Value, String> {
    let request: ExternalSourceSnapshotRequest = parse("get_instruction_source_catalog", payload)?;
    let catalog = block_on(async move {
        let root = workspace_root(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        Ok::<_, ExternalSourceOperationError>(
            openbitfun_core::external_sources::instruction_source_catalog(root.as_deref()).await,
        )
    })?;
    match catalog {
        Ok(catalog) => to_json("get_instruction_source_catalog", catalog),
        Err(error) => Err(operation_error(error)),
    }
}

fn get_external_hook_import_snapshot(payload: &Value) -> Result<Value, String> {
    let request: ExternalHookImportSnapshotRequest =
        parse("get_external_hook_import_snapshot", payload)?;
    let outcome = block_on(async move {
        // The core hook-import service keys its catalog by workspace ID (and
        // refuses a remote workspace itself), so the reference resolves to the
        // registered ID, never to a path.
        let workspace = require_local_workspace(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        Ok::<_, ExternalSourceOperationError>(
            openbitfun_core::external_hook_import::external_hook_import_snapshot(
                workspace.as_deref(),
                request.refresh_updates,
            )
            .await,
        )
    })?;
    operation_outcome("get_external_hook_import_snapshot", outcome)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListRemovedExternalSessionsRequest {
    ecosystem_id: String,
}

fn list_removed_external_sessions(payload: &Value) -> Result<Value, String> {
    let request: ListRemovedExternalSessionsRequest =
        parse("list_removed_external_sessions", payload)?;
    let outcome = block_on(
        openbitfun_core::external_session_import::list_removed_external_sessions(
            &request.ecosystem_id,
        ),
    )?;
    operation_outcome("list_removed_external_sessions", outcome)
}

// ---------------------------------------------------------------------------
// external source catalog, control and awareness
// ---------------------------------------------------------------------------

fn get_external_source_snapshot(payload: &Value) -> Result<Value, String> {
    let request: ExternalSourceSnapshotRequest = parse("get_external_source_snapshot", payload)?;
    let outcome = block_on(async move {
        let workspace_id = require_local_workspace(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        external_source_snapshot(workspace_id.as_deref(), request.force_refresh)
            .await
            .map(|snapshot| {
                ExternalSourcePublicSnapshot::from(snapshot).into_legacy_v0_compatible()
            })
            .map_err(sanitize_external_source_operation_error)
    })?;
    operation_outcome("get_external_source_snapshot", outcome)
}

fn get_workspace_reference_snapshot(payload: &Value) -> Result<Value, String> {
    let request: WorkspaceReferenceSnapshotRequest =
        parse("get_workspace_reference_snapshot", payload)?;
    let context = require_context()?;
    let outcome = block_on(async move {
        let workspace_id = require_local_workspace(
            request.workspace_id.as_deref(),
            (!request.workspace_path.is_empty()).then_some(request.workspace_path.as_str()),
        )
        .await?
        .ok_or_else(|| ExternalSourceOperationError::invalid_request("Workspace ID is required"))?;
        let workspace = context
            .workspace_service
            .require_workspace(&workspace_id)
            .await
            .map_err(|error| ExternalSourceOperationError::invalid_request(error.to_string()))?;
        workspace_reference_snapshot(
            &workspace.id,
            &workspace.related_paths,
            request.force_refresh,
        )
        .await
        .map_err(sanitize_external_source_operation_error)
    })?;
    operation_outcome("get_workspace_reference_snapshot", outcome)
}

fn apply_external_source_control_action_command(payload: &Value) -> Result<Value, String> {
    let request: ExternalSourceControlCommandRequest =
        parse("apply_external_source_control_action_command", payload)?;
    let outcome = block_on(async move {
        let workspace_id = require_local_workspace(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        apply_external_source_control_action(workspace_id.as_deref(), request.control).await
    })?;
    operation_outcome("apply_external_source_control_action_command", outcome)
}

fn get_external_ecosystem_awareness_command(payload: &Value) -> Result<Value, String> {
    let request: ExternalEcosystemAwarenessRequest =
        parse("get_external_ecosystem_awareness_command", payload)?;
    let outcome = block_on(async move {
        let workspace_id = require_local_workspace(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        unacknowledged_external_ecosystems(workspace_id.as_deref())
            .await
            .map(
                |unacknowledged_ecosystem_ids| ExternalEcosystemAwarenessResponse {
                    unacknowledged_ecosystem_ids,
                },
            )
            .map_err(sanitize_external_source_operation_error)
    })?;
    operation_outcome("get_external_ecosystem_awareness_command", outcome)
}

fn acknowledge_external_ecosystems_command(payload: &Value) -> Result<Value, String> {
    let request: AcknowledgeExternalEcosystemsRequest =
        parse("acknowledge_external_ecosystems_command", payload)?;
    let outcome = block_on(async move {
        let workspace_id = require_local_workspace(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        acknowledge_external_ecosystems(workspace_id.as_deref(), request.ecosystem_ids)
            .await
            .map_err(sanitize_external_source_operation_error)
    })?;
    operation_outcome("acknowledge_external_ecosystems_command", outcome)
}

fn set_external_source_enabled_command(payload: &Value) -> Result<Value, String> {
    let request: SetExternalSourceEnabledRequest =
        parse("set_external_source_enabled_command", payload)?;
    let outcome = block_on(async move {
        let workspace_id = require_local_workspace(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        set_external_source_enabled(
            workspace_id.as_deref(),
            &request.source_key,
            request.enabled,
            request.expected_preference_revision,
        )
        .await
        .map(ExternalSourcePublicSnapshot::from)
        .map_err(sanitize_external_source_operation_error)
    })?;
    operation_outcome("set_external_source_enabled_command", outcome)
}

fn set_external_source_conflict_choice_command(payload: &Value) -> Result<Value, String> {
    let request: SetExternalSourceConflictChoiceRequest =
        parse("set_external_source_conflict_choice_command", payload)?;
    let outcome = block_on(async move {
        let workspace_id = require_local_workspace(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        set_external_prompt_command_conflict_choice(
            workspace_id.as_deref(),
            &request.conflict_key,
            &request.candidate_id,
            request.expected_preference_revision,
        )
        .await
        .map(ExternalSourcePublicSnapshot::from)
        .map_err(sanitize_external_source_operation_error)
    })?;
    operation_outcome("set_external_source_conflict_choice_command", outcome)
}

fn update_external_integration_policy_command(payload: &Value) -> Result<Value, String> {
    let request: UpdateExternalIntegrationPolicyRequest =
        parse("update_external_integration_policy_command", payload)?;
    let outcome = block_on(async move {
        let workspace_id = require_local_workspace(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        update_external_integration_policy(workspace_id.as_deref(), request.mutation)
            .await
            .map(ExternalSourcePublicSnapshot::from)
            .map_err(sanitize_external_source_operation_error)
    })?;
    operation_outcome("update_external_integration_policy_command", outcome)
}

// ---------------------------------------------------------------------------
// prompt commands
// ---------------------------------------------------------------------------

fn get_native_prompt_command_conflicts_command(payload: &Value) -> Result<Value, String> {
    let request: NativePromptCommandConflictsRequest =
        parse("get_native_prompt_command_conflicts_command", payload)?;
    let outcome = block_on(async move {
        let workspace_id = require_local_workspace(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        native_prompt_command_conflicts(workspace_id.as_deref(), request.native_commands)
            .await
            .map_err(sanitize_external_source_operation_error)
    })?;
    operation_outcome("get_native_prompt_command_conflicts_command", outcome)
}

fn set_native_prompt_command_conflict_choice_command(payload: &Value) -> Result<Value, String> {
    let request: SetNativePromptCommandConflictChoiceRequest =
        parse("set_native_prompt_command_conflict_choice_command", payload)?;
    let outcome = block_on(async move {
        let workspace_id = require_local_workspace(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        set_native_prompt_command_conflict_choice(
            workspace_id.as_deref(),
            request.native_commands,
            &request.selected_candidate_id,
            request.expected_preference_revision,
        )
        .await
        .map_err(sanitize_external_source_operation_error)
    })?;
    operation_outcome("set_native_prompt_command_conflict_choice_command", outcome)
}

fn expand_external_prompt_command_command(payload: &Value) -> Result<Value, String> {
    let request: ExpandExternalPromptCommandRequest =
        parse("expand_external_prompt_command_command", payload)?;
    let outcome = block_on(async move {
        let workspace_id = require_local_workspace(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        expand_external_prompt_command(
            workspace_id.as_deref(),
            &request.name,
            &request.arguments,
            request.native_commands,
            Some(&request.candidate_id),
            Some(&request.expected_content_version),
            request.expected_native_conflict_key.as_deref(),
            request.expected_preference_revision,
            request.shell_review_decision.as_ref(),
        )
        .await
        .map_err(sanitize_external_source_operation_error)
    })?;
    operation_outcome("expand_external_prompt_command_command", outcome)
}

// ---------------------------------------------------------------------------
// tool targets
// ---------------------------------------------------------------------------

fn set_external_tool_target_decision_command(payload: &Value) -> Result<Value, String> {
    let request: SetExternalToolTargetDecisionRequest =
        parse("set_external_tool_target_decision_command", payload)?;
    let outcome = block_on(async move {
        let workspace_id = require_local_workspace(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        set_external_tool_target_decision(
            workspace_id.as_deref(),
            &request.approval_key,
            &request.decision_key,
            request.approved,
            request.expected_preference_revision,
        )
        .await
        .map(ExternalSourcePublicSnapshot::from)
        .map_err(sanitize_external_source_operation_error)
    })?;
    operation_outcome("set_external_tool_target_decision_command", outcome)
}

fn set_external_tool_targets_enabled_command(payload: &Value) -> Result<Value, String> {
    let request: SetExternalToolTargetsEnabledRequest =
        parse("set_external_tool_targets_enabled_command", payload)?;
    let outcome = block_on(async move {
        let workspace_id = require_local_workspace(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        set_external_tool_targets_enabled(
            workspace_id.as_deref(),
            request
                .decisions
                .into_iter()
                .map(|decision| (decision.approval_key, decision.decision_key))
                .collect(),
            request.enabled,
            request.expected_catalog_generation,
            request.expected_preference_revision,
        )
        .await
        .map(ExternalSourcePublicSnapshot::from)
        .map_err(sanitize_external_source_operation_error)
    })?;
    operation_outcome("set_external_tool_targets_enabled_command", outcome)
}

fn set_external_tool_conflict_choice_command(payload: &Value) -> Result<Value, String> {
    let request: SetExternalToolConflictChoiceRequest =
        parse("set_external_tool_conflict_choice_command", payload)?;
    let outcome = block_on(async move {
        let workspace_id = require_local_workspace(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        set_external_tool_conflict_choice(
            workspace_id.as_deref(),
            &request.conflict_key,
            &request.candidate_id,
            request.expected_preference_revision,
        )
        .await
        .map(ExternalSourcePublicSnapshot::from)
        .map_err(sanitize_external_source_operation_error)
    })?;
    operation_outcome("set_external_tool_conflict_choice_command", outcome)
}

// ---------------------------------------------------------------------------
// subagents
// ---------------------------------------------------------------------------

fn set_external_subagent_activation_command(payload: &Value) -> Result<Value, String> {
    let request: SetExternalSubagentActivationRequest =
        parse("set_external_subagent_activation_command", payload)?;
    let outcome = block_on(async move {
        let workspace_id = require_local_workspace(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        set_external_subagent_activation(
            workspace_id.as_deref(),
            &request.candidate_id,
            request.approved,
            request.expected_subagent_generation,
            request.expected_preference_revision,
            &request.decision_key,
        )
        .await
        .map(ExternalSourcePublicSnapshot::from)
        .map_err(sanitize_external_source_operation_error)
    })?;
    operation_outcome("set_external_subagent_activation_command", outcome)
}

fn set_external_subagents_enabled_command(payload: &Value) -> Result<Value, String> {
    let request: SetExternalSubagentsEnabledRequest =
        parse("set_external_subagents_enabled_command", payload)?;
    let outcome = block_on(async move {
        let workspace_id = require_local_workspace(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        set_external_subagents_enabled(
            workspace_id.as_deref(),
            request
                .decisions
                .into_iter()
                .map(|decision| (decision.candidate_id, decision.decision_key))
                .collect(),
            request.enabled,
            request.expected_subagent_generation,
            request.expected_preference_revision,
        )
        .await
        .map(ExternalSourcePublicSnapshot::from)
        .map_err(sanitize_external_source_operation_error)
    })?;
    operation_outcome("set_external_subagents_enabled_command", outcome)
}

fn set_external_subagent_model_binding_command(payload: &Value) -> Result<Value, String> {
    let request: SetExternalSubagentModelBindingRequest =
        parse("set_external_subagent_model_binding_command", payload)?;
    let outcome = block_on(async move {
        let workspace_id = require_local_workspace(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        set_external_subagent_model_binding(
            workspace_id.as_deref(),
            &request.binding_key,
            request.target,
            request.expected_subagent_generation,
            request.expected_preference_revision,
        )
        .await
        .map(ExternalSourcePublicSnapshot::from)
        .map_err(sanitize_external_source_operation_error)
    })?;
    operation_outcome("set_external_subagent_model_binding_command", outcome)
}

fn choose_external_subagent_conflict_command(payload: &Value) -> Result<Value, String> {
    let request: ChooseExternalSubagentConflictRequest =
        parse("choose_external_subagent_conflict_command", payload)?;
    let outcome = block_on(async move {
        let workspace_id = require_local_workspace(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        choose_external_subagent_conflict(
            workspace_id.as_deref(),
            &request.conflict_key,
            &request.candidate_id,
            request.approve_external,
            request.expected_subagent_generation,
            request.expected_preference_revision,
        )
        .await
        .map(ExternalSourcePublicSnapshot::from)
        .map_err(sanitize_external_source_operation_error)
    })?;
    operation_outcome("choose_external_subagent_conflict_command", outcome)
}

// ---------------------------------------------------------------------------
// MCP servers and MCP import
// ---------------------------------------------------------------------------

fn set_external_mcp_server_decision_command(payload: &Value) -> Result<Value, String> {
    let request: SetExternalMcpServerDecisionRequest =
        parse("set_external_mcp_server_decision_command", payload)?;
    let outcome = block_on(async move {
        let workspace_id = require_local_workspace(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        set_external_mcp_server_decision(
            workspace_id.as_deref(),
            &request.candidate_id,
            &request.decision_key,
            request.approved,
            request.expected_mcp_generation,
            request.expected_preference_revision,
        )
        .await
        .map(ExternalSourcePublicSnapshot::from)
        .map_err(sanitize_external_source_operation_error)
    })?;
    operation_outcome("set_external_mcp_server_decision_command", outcome)
}

fn set_external_mcp_servers_enabled_command(payload: &Value) -> Result<Value, String> {
    let request: SetExternalMcpServersEnabledRequest =
        parse("set_external_mcp_servers_enabled_command", payload)?;
    let outcome = block_on(async move {
        let workspace_id = require_local_workspace(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        set_external_mcp_servers_enabled(
            workspace_id.as_deref(),
            request
                .decisions
                .into_iter()
                .map(|decision| (decision.candidate_id, decision.decision_key))
                .collect(),
            request.enabled,
            request.expected_mcp_generation,
            request.expected_preference_revision,
        )
        .await
        .map(ExternalSourcePublicSnapshot::from)
        .map_err(sanitize_external_source_operation_error)
    })?;
    operation_outcome("set_external_mcp_servers_enabled_command", outcome)
}

fn choose_external_mcp_conflict_command(payload: &Value) -> Result<Value, String> {
    let request: ChooseExternalMcpConflictRequest =
        parse("choose_external_mcp_conflict_command", payload)?;
    let outcome = block_on(async move {
        let workspace_id = require_local_workspace(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        choose_external_mcp_conflict(
            workspace_id.as_deref(),
            &request.conflict_key,
            &request.candidate_id,
            request.approve_external,
            request.expected_mcp_generation,
            request.expected_preference_revision,
        )
        .await
        .map(ExternalSourcePublicSnapshot::from)
        .map_err(sanitize_external_source_operation_error)
    })?;
    operation_outcome("choose_external_mcp_conflict_command", outcome)
}

fn plan_external_mcp_import_command(payload: &Value) -> Result<Value, String> {
    let request: PlanExternalMcpImportRequest = parse("plan_external_mcp_import_command", payload)?;
    let outcome = block_on(async move {
        let workspace_id = require_local_workspace(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        openbitfun_core::external_mcp_import::plan_external_mcp_import(workspace_id).await
    })?;
    operation_outcome("plan_external_mcp_import_command", outcome)
}

fn apply_external_mcp_import_command(payload: &Value) -> Result<Value, String> {
    let request: ApplyExternalMcpImportRequest =
        parse("apply_external_mcp_import_command", payload)?;
    let outcome = block_on(async move {
        let workspace_id = require_local_workspace(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        openbitfun_core::external_mcp_import::apply_external_mcp_import(
            workspace_id,
            request.import_request,
        )
        .await
    })?;
    operation_outcome("apply_external_mcp_import_command", outcome)
}

// ---------------------------------------------------------------------------
// hook catalog and hook import
// ---------------------------------------------------------------------------

fn get_external_hook_catalog(payload: &Value) -> Result<Value, String> {
    let request: ExternalHookCatalogRequest = parse("get_external_hook_catalog", payload)?;
    let outcome = block_on(async move {
        let workspace_id = require_local_workspace(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        openbitfun_core::external_hooks::local_external_hook_catalog_snapshot(
            workspace_id.as_deref(),
            request.force_refresh,
        )
        .await
    })?;
    operation_outcome("get_external_hook_catalog", outcome)
}

fn plan_external_hook_import_command(payload: &Value) -> Result<Value, String> {
    let request: PlanExternalHookImportRequest =
        parse("plan_external_hook_import_command", payload)?;
    let outcome = block_on(async move {
        let workspace_id = require_local_workspace(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        openbitfun_core::external_hook_import::plan_external_hook_import(
            workspace_id.as_deref(),
            request.source,
        )
        .await
    })?;
    operation_outcome("plan_external_hook_import_command", outcome)
}

fn apply_external_hook_import_command(payload: &Value) -> Result<Value, String> {
    let request: ApplyExternalHookImportRequest =
        parse("apply_external_hook_import_command", payload)?;
    let outcome = block_on(async move {
        let workspace_id = require_local_workspace(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        openbitfun_core::external_hook_import::apply_external_hook_import(
            workspace_id.as_deref(),
            request.import_request,
        )
        .await
    })?;
    operation_outcome("apply_external_hook_import_command", outcome)
}

fn mutate_external_hook_import_command(payload: &Value) -> Result<Value, String> {
    let request: MutateExternalHookImportRequest =
        parse("mutate_external_hook_import_command", payload)?;
    let outcome = block_on(async move {
        let workspace_id = require_local_workspace(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        openbitfun_core::external_hook_import::mutate_external_hook_import(
            workspace_id.as_deref(),
            request.mutation,
        )
        .await
    })?;
    operation_outcome("mutate_external_hook_import_command", outcome)
}

fn restore_removed_external_session(payload: &Value) -> Result<Value, String> {
    let request: openbitfun_product_domains::session_import::RestoreRemovedExternalSessionRequest =
        parse("restore_removed_external_session", payload)?;
    let outcome = block_on(
        openbitfun_core::external_session_import::restore_removed_external_session(request),
    )?;
    match outcome {
        Ok(()) => Ok(Value::Null),
        Err(error) => Err(operation_error(error)),
    }
}

/// `reveal_external_source_location` (desktop external_sources_api.rs): open
/// the configured source's directory in the host's file manager.
///
/// Opening a path needs the GPUI platform API, so this one runs on the UI
/// thread through `commands::dispatch_with_cx`; it is deliberately not part of
/// [`COMMANDS`] (the deferred table).
pub(crate) fn reveal_external_source_location(
    args: &Value,
    cx: &mut gpui_kit::App,
) -> Result<Value, String> {
    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct RevealExternalSourceLocationRequest {
        #[serde(default)]
        workspace_id: Option<String>,
        /// Upgrade-only input for pre-ID clients.
        workspace_path: Option<String>,
        source_key: String,
    }
    let request: RevealExternalSourceLocationRequest =
        parse("reveal_external_source_location", request(args))?;
    let path = block_on(async move {
        let workspace = require_local_workspace(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
        )
        .await?;
        openbitfun_core::external_sources::external_source_location_for_host_action(
            workspace.as_deref(),
            &request.source_key,
        )
        .await
        .map_err(openbitfun_core::external_sources::sanitize_external_source_operation_error)
    })?
    .map_err(operation_error)?;
    cx.reveal_path(&path);
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORKSPACE_ID: &str = "workspace-1";
    const SESSION: &str = "session-1";
    /// What an assembled runtime would need; the test process never has one.
    const UNASSEMBLED: &str = "the product command context is not assembled yet";
    /// The commands this file served before the desktop parity port.
    const PRE_EXISTING: [&str; 3] = [
        "get_external_hook_import_snapshot",
        "get_instruction_source_catalog",
        "list_removed_external_sessions",
    ];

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
        assert!(dispatch("external_sources_telemetry", &Value::Null).is_none());
        // The reveal command needs the GPUI opener and is not served here.
        assert!(dispatch("reveal_external_source_location", &Value::Null).is_none());
    }

    #[test]
    fn the_structured_error_survives_as_json_text() {
        let error = ExternalSourceOperationError::invalid_request("Unknown workspace reference");
        let text = operation_error(error);
        let value: Value = serde_json::from_str(&text).expect("JSON text");
        // The page's `parseOperationError` keys on `code` and `detail`.
        assert!(value["code"].is_string(), "{value}");
        assert_eq!(value["detail"], "Unknown workspace reference");
        assert!(value["retryable"].is_boolean(), "{value}");
    }

    /// The page wraps every command body as `{ request: {...} }`
    /// (`invokeExternalSourceCommand`, ExternalSourcesAPI.ts /
    /// ExternalHooksAPI.ts).
    fn wrapped(body: Value) -> Value {
        serde_json::json!({ "request": body })
    }

    fn native_command() -> Value {
        serde_json::json!({
            "commandName": "review",
            "candidateId": "openbitfun.desktop:action:review",
            "behaviorVersion": "action:review:v1"
        })
    }

    /// The request bodies the page really sends, per newly ported command.
    fn page_bodies(cmd: &str) -> Vec<Value> {
        match cmd {
            "restore_removed_external_session" => vec![serde_json::json!({
                "sessionId": "session-1",
                "targetWorkspaceId": WORKSPACE_ID,
                "ecosystemId": "opencode",
            })],
            "acknowledge_external_ecosystems_command" => vec![
                serde_json::json!({ "workspaceId": WORKSPACE_ID, "ecosystemIds": ["opencode"] }),
                serde_json::json!({ "ecosystemIds": [] }),
            ],
            "apply_external_hook_import_command" => vec![serde_json::json!({
                "workspaceId": WORKSPACE_ID,
                "importRequest": {
                    "schemaVersion": 1,
                    "source": { "providerId": "codex.hooks", "sourceId": "user" },
                    "planFingerprint": "sha256:abc"
                }
            })],
            "apply_external_mcp_import_command" => vec![serde_json::json!({
                "workspaceId": WORKSPACE_ID,
                "importRequest": {
                    "schemaVersion": 1,
                    "planFingerprint": "sha256:plan-v1",
                    "selections": [{
                        "candidateId": "external_mcp:opencode:docs",
                        "requestedNativeId": "docs"
                    }]
                }
            })],
            "apply_external_source_control_action_command" => vec![
                serde_json::json!({
                    "workspaceId": WORKSPACE_ID,
                    "control": {
                        "schemaVersion": 1,
                        "operationId": "web-set_source_enabled-1",
                        "expectedPreferenceRevision": 7,
                        "action": {
                            "type": "set_source_enabled",
                            "sourceKey": "opencode:global",
                            "enabled": true
                        }
                    }
                }),
                serde_json::json!({
                    "control": {
                        "schemaVersion": 1,
                        "operationId": "web-set_safe_mode-2",
                        "action": { "type": "set_safe_mode", "enabled": true }
                    }
                }),
            ],
            "choose_external_mcp_conflict_command" => vec![serde_json::json!({
                "workspaceId": WORKSPACE_ID,
                "conflictKey": "mcp:docs",
                "candidateId": "external_mcp:opencode:docs",
                "approveExternal": true,
                "expectedMcpGeneration": 3,
                "expectedPreferenceRevision": 8
            })],
            "choose_external_subagent_conflict_command" => vec![serde_json::json!({
                "workspaceId": WORKSPACE_ID,
                "conflictKey": "subagent:review",
                "candidateId": "opencode.subagents:project:review",
                "approveExternal": false,
                "expectedSubagentGeneration": 4,
                "expectedPreferenceRevision": 9
            })],
            "expand_external_prompt_command_command" => vec![
                serde_json::json!({
                    "workspaceId": WORKSPACE_ID,
                    "name": "review",
                    "arguments": "focus on auth",
                    "nativeCommands": [native_command()],
                    "candidateId": "claude-code.commands:project:review",
                    "expectedContentVersion": "behavior-v1"
                }),
                serde_json::json!({
                    "workspaceId": WORKSPACE_ID,
                    "name": "review",
                    "arguments": "",
                    "nativeCommands": [],
                    "candidateId": "opencode.commands:project:review",
                    "expectedContentVersion": "behavior-v2",
                    "expectedNativeConflictKey": "conflict:review",
                    "expectedPreferenceRevision": 9,
                    "shellReviewDecision": {
                        "planFingerprint": "sha256:plan-v2",
                        "mode": "run_once",
                        "expectedPreferenceRevision": 9
                    }
                }),
            ],
            "get_external_ecosystem_awareness_command" => vec![
                serde_json::json!({ "workspaceId": WORKSPACE_ID }),
                serde_json::json!({}),
            ],
            "get_external_hook_catalog" => vec![
                serde_json::json!({ "workspaceId": WORKSPACE_ID, "forceRefresh": true }),
                serde_json::json!({ "forceRefresh": false }),
            ],
            "get_external_source_snapshot" => vec![
                serde_json::json!({ "workspaceId": WORKSPACE_ID, "forceRefresh": true }),
                serde_json::json!({}),
            ],
            "get_native_prompt_command_conflicts_command" => vec![serde_json::json!({
                "workspaceId": WORKSPACE_ID,
                "nativeCommands": [native_command()]
            })],
            "get_workspace_reference_snapshot" => vec![
                serde_json::json!({ "workspaceId": WORKSPACE_ID, "forceRefresh": true }),
                serde_json::json!({ "workspacePath": "/srv/project" }),
            ],
            "mutate_external_hook_import_command" => vec![serde_json::json!({
                "workspaceId": WORKSPACE_ID,
                "mutation": {
                    "schemaVersion": 1,
                    "expectedRevision": "sha256:abc",
                    "action": { "kind": "set_enabled", "importId": "hook-source", "enabled": false }
                }
            })],
            "plan_external_hook_import_command" => vec![serde_json::json!({
                "workspaceId": WORKSPACE_ID,
                "source": { "providerId": "codex.hooks", "sourceId": "user" }
            })],
            "plan_external_mcp_import_command" => vec![
                serde_json::json!({ "workspaceId": WORKSPACE_ID }),
                serde_json::json!({}),
            ],
            "set_external_mcp_server_decision_command" => vec![serde_json::json!({
                "workspaceId": WORKSPACE_ID,
                "candidateId": "external_mcp:opencode:docs",
                "decisionKey": "mcp:docs",
                "approved": true,
                "expectedMcpGeneration": 3,
                "expectedPreferenceRevision": 8
            })],
            "set_external_mcp_servers_enabled_command" => vec![serde_json::json!({
                "workspaceId": WORKSPACE_ID,
                "decisions": [{ "candidateId": "external_mcp:opencode:docs", "decisionKey": "mcp:docs" }],
                "enabled": true,
                "expectedMcpGeneration": 3,
                "expectedPreferenceRevision": 8
            })],
            "set_external_source_conflict_choice_command" => vec![serde_json::json!({
                "workspaceId": WORKSPACE_ID,
                "conflictKey": "command:review",
                "candidateId": "opencode.commands:project:review",
                "expectedPreferenceRevision": 7
            })],
            "set_external_source_enabled_command" => vec![serde_json::json!({
                "workspaceId": WORKSPACE_ID,
                "sourceKey": "opencode:global",
                "enabled": true,
                "expectedPreferenceRevision": 7
            })],
            "set_external_subagent_activation_command" => vec![serde_json::json!({
                "workspaceId": WORKSPACE_ID,
                "candidateId": "opencode.subagents:project:review",
                "approved": true,
                "expectedSubagentGeneration": 4,
                "expectedPreferenceRevision": 9,
                "decisionKey": "subagent:review"
            })],
            "set_external_subagent_model_binding_command" => vec![
                serde_json::json!({
                    "workspaceId": WORKSPACE_ID,
                    "bindingKey": "external_subagent_model_binding:review",
                    "target": { "kind": "model", "modelId": "glm-project" },
                    "expectedSubagentGeneration": 5,
                    "expectedPreferenceRevision": 8
                }),
                // `target: undefined` is dropped by JSON serialization.
                serde_json::json!({
                    "workspaceId": WORKSPACE_ID,
                    "bindingKey": "external_subagent_model_binding:review",
                    "expectedSubagentGeneration": 5,
                    "expectedPreferenceRevision": 8
                }),
            ],
            "set_external_subagents_enabled_command" => vec![serde_json::json!({
                "workspaceId": WORKSPACE_ID,
                "decisions": [{ "candidateId": "opencode.subagents:project:review", "decisionKey": "subagent:review" }],
                "enabled": true,
                "expectedSubagentGeneration": 4,
                "expectedPreferenceRevision": 9
            })],
            "set_external_tool_conflict_choice_command" => vec![serde_json::json!({
                "workspaceId": WORKSPACE_ID,
                "conflictKey": "tool:bash",
                "candidateId": "opencode.tools:project:bash",
                "expectedPreferenceRevision": 6
            })],
            "set_external_tool_target_decision_command" => vec![serde_json::json!({
                "workspaceId": WORKSPACE_ID,
                "approvalKey": "tool:bash",
                "decisionKey": "tool:bash:allow",
                "approved": true,
                "expectedPreferenceRevision": 6
            })],
            "set_external_tool_targets_enabled_command" => vec![serde_json::json!({
                "workspaceId": WORKSPACE_ID,
                "decisions": [{ "approvalKey": "tool:bash", "decisionKey": "tool:bash:allow" }],
                "enabled": true,
                "expectedCatalogGeneration": 2,
                "expectedPreferenceRevision": 6
            })],
            "set_native_prompt_command_conflict_choice_command" => vec![serde_json::json!({
                "workspaceId": WORKSPACE_ID,
                "nativeCommands": [native_command()],
                "selectedCandidateId": "opencode.commands:project:review",
                "expectedPreferenceRevision": 7
            })],
            "update_external_integration_policy_command" => vec![serde_json::json!({
                "workspaceId": WORKSPACE_ID,
                "mutation": {
                    "expectedPreferenceRevision": 3,
                    "scope": "workspace",
                    "change": { "operation": "set_automatic_discovery", "enabled": true }
                }
            })],
            other => panic!("no page body is pinned for `{other}`"),
        }
    }

    #[test]
    fn every_ported_command_accepts_the_payload_the_page_sends() {
        for cmd in COMMANDS.iter().filter(|cmd| !PRE_EXISTING.contains(cmd)) {
            for body in page_bodies(cmd) {
                assert_eq!(
                    dispatch(cmd, &wrapped(body.clone())),
                    Some(Err(UNASSEMBLED.to_string())),
                    "`{cmd}` must accept `{body}`"
                );
            }
        }
    }

    #[test]
    fn every_ported_command_rejects_a_malformed_payload() {
        // (command, request body, what the invalid-request message names).
        let cases: Vec<(&str, Value, &str)> = vec![
            (
                "acknowledge_external_ecosystems_command",
                serde_json::json!({ "ecosystemIds": "opencode" }),
                "invalid type",
            ),
            (
                "apply_external_hook_import_command",
                serde_json::json!({}),
                "importRequest",
            ),
            (
                "apply_external_mcp_import_command",
                serde_json::json!({}),
                "importRequest",
            ),
            (
                "apply_external_source_control_action_command",
                serde_json::json!({}),
                "control",
            ),
            (
                "choose_external_mcp_conflict_command",
                serde_json::json!({}),
                "conflictKey",
            ),
            (
                "choose_external_subagent_conflict_command",
                serde_json::json!({}),
                "conflictKey",
            ),
            (
                "expand_external_prompt_command_command",
                serde_json::json!({}),
                "name",
            ),
            (
                "get_external_ecosystem_awareness_command",
                serde_json::json!({ "workspacePath": 7 }),
                "invalid type",
            ),
            (
                "get_external_hook_catalog",
                serde_json::json!({ "forceRefresh": "yes" }),
                "invalid type",
            ),
            (
                "get_external_source_snapshot",
                serde_json::json!({ "forceRefresh": "yes" }),
                "invalid type",
            ),
            (
                "get_native_prompt_command_conflicts_command",
                serde_json::json!({}),
                "nativeCommands",
            ),
            (
                "get_workspace_reference_snapshot",
                serde_json::json!({ "workspacePath": 7 }),
                "invalid type",
            ),
            (
                "mutate_external_hook_import_command",
                serde_json::json!({}),
                "mutation",
            ),
            (
                "plan_external_hook_import_command",
                serde_json::json!({}),
                "source",
            ),
            (
                "plan_external_mcp_import_command",
                serde_json::json!({ "workspaceId": 7 }),
                "invalid type",
            ),
            (
                "set_external_mcp_server_decision_command",
                serde_json::json!({}),
                "candidateId",
            ),
            (
                "set_external_mcp_servers_enabled_command",
                serde_json::json!({}),
                "decisions",
            ),
            (
                "set_external_source_conflict_choice_command",
                serde_json::json!({}),
                "conflictKey",
            ),
            (
                "set_external_source_enabled_command",
                serde_json::json!({}),
                "sourceKey",
            ),
            (
                "set_external_subagent_activation_command",
                serde_json::json!({}),
                "candidateId",
            ),
            (
                "set_external_subagent_model_binding_command",
                serde_json::json!({}),
                "bindingKey",
            ),
            (
                "set_external_subagents_enabled_command",
                serde_json::json!({}),
                "decisions",
            ),
            (
                "set_external_tool_conflict_choice_command",
                serde_json::json!({}),
                "conflictKey",
            ),
            (
                "set_external_tool_target_decision_command",
                serde_json::json!({}),
                "approvalKey",
            ),
            (
                "set_external_tool_targets_enabled_command",
                serde_json::json!({}),
                "decisions",
            ),
            (
                "set_native_prompt_command_conflict_choice_command",
                serde_json::json!({}),
                "nativeCommands",
            ),
            (
                "update_external_integration_policy_command",
                serde_json::json!({}),
                "mutation",
            ),
            (
                "restore_removed_external_session",
                serde_json::json!({ "sessionId": 7 }),
                "invalid type",
            ),
        ];
        let mut covered = Vec::new();
        for (cmd, body, named) in cases {
            covered.push(cmd);
            let message = dispatch(cmd, &wrapped(body))
                .unwrap_or_else(|| panic!("`{cmd}` is owned by this table"))
                .expect_err("a malformed request is a failure");
            assert!(
                message.starts_with(&format!("{cmd}: invalid request: ")),
                "{cmd}: {message}"
            );
            assert!(message.contains(named), "{cmd}: {message}");
        }
        covered.sort_unstable();
        let mut expected: Vec<&str> = COMMANDS
            .iter()
            .copied()
            .filter(|cmd| !PRE_EXISTING.contains(cmd))
            .collect();
        expected.sort_unstable();
        assert_eq!(
            covered, expected,
            "every ported command pins a malformed payload"
        );
    }

    #[test]
    fn the_request_structs_keep_the_desktop_deny_unknown_fields() {
        // The desktop structs reject unknown fields; the port must not widen
        // that wire.
        let error = parse::<SetExternalSourceEnabledRequest>(
            "set_external_source_enabled_command",
            &serde_json::json!({
                "sourceKey": "opencode:global",
                "enabled": true,
                "expectedPreferenceRevision": 7,
                "unexpected": true
            }),
        )
        .expect_err("unknown fields are rejected");
        assert!(error.contains("unknown field"), "{error}");
    }

    #[test]
    fn the_workspace_reference_request_keeps_the_desktop_defaults() {
        let request: WorkspaceReferenceSnapshotRequest =
            parse("get_workspace_reference_snapshot", &serde_json::json!({}))
                .expect("all fields default");
        assert!(request.workspace_path.is_empty());
        assert_eq!(request.workspace_id, None);
        assert!(!request.force_refresh);
    }

    #[test]
    fn the_subagent_model_binding_target_stays_typed_and_nullable() {
        let set: SetExternalSubagentModelBindingRequest = parse(
            "set_external_subagent_model_binding_command",
            &serde_json::json!({
                "bindingKey": "external_subagent_model_binding:review",
                "target": { "kind": "model", "modelId": "glm-project" },
                "expectedSubagentGeneration": 5,
                "expectedPreferenceRevision": 8
            }),
        )
        .expect("typed target");
        assert_eq!(
            set.target,
            Some(ExternalSubagentModelBindingTarget::Model {
                model_id: "glm-project".to_string(),
            })
        );
        let clear: SetExternalSubagentModelBindingRequest = parse(
            "set_external_subagent_model_binding_command",
            &serde_json::json!({
                "bindingKey": "external_subagent_model_binding:review",
                "target": null,
                "expectedSubagentGeneration": 5,
                "expectedPreferenceRevision": 8
            }),
        )
        .expect("null target");
        assert_eq!(clear.target, None);
    }

    #[test]
    fn the_expand_request_requires_the_guarded_candidate_identity() {
        let request: ExpandExternalPromptCommandRequest = parse(
            "expand_external_prompt_command_command",
            &serde_json::json!({
                "name": "review",
                "arguments": "",
                "nativeCommands": [native_command()],
                "candidateId": "claude-code.commands:project:review",
                "expectedContentVersion": "behavior-v1"
            }),
        )
        .expect("guarded request");
        assert_eq!(request.native_commands.len(), 1);
        assert!(request.shell_review_decision.is_none());

        let error = parse::<ExpandExternalPromptCommandRequest>(
            "expand_external_prompt_command_command",
            &serde_json::json!({
                "name": "review",
                "arguments": "",
                "candidateId": "claude-code.commands:project:review",
                "expectedContentVersion": "behavior-v1"
            }),
        )
        .expect_err("nativeCommands is required");
        assert!(error.contains("nativeCommands"), "{error}");
    }

    #[test]
    fn the_mcp_import_apply_request_keeps_the_structured_shape() {
        let apply: ApplyExternalMcpImportRequest = parse(
            "apply_external_mcp_import_command",
            &serde_json::json!({
                "workspacePath": null,
                "importRequest": {
                    "schemaVersion": 1,
                    "planFingerprint": "sha256:plan-v1",
                    "selections": [{
                        "candidateId": "external_mcp:opencode:docs",
                        "requestedNativeId": "docs"
                    }]
                }
            }),
        )
        .expect("structured import request");
        assert_eq!(apply.import_request.selections.len(), 1);

        let error = parse::<ApplyExternalMcpImportRequest>(
            "apply_external_mcp_import_command",
            &serde_json::json!({
                "workspacePath": null,
                "rawSource": { "args": ["secret"] }
            }),
        )
        .expect_err("raw sources are not this wire");
        assert!(error.contains("importRequest"), "{error}");
    }

    #[test]
    fn the_hook_import_requests_keep_core_requests_nested() {
        let plan: PlanExternalHookImportRequest = parse(
            "plan_external_hook_import_command",
            &serde_json::json!({
                "workspacePath": "/srv/project",
                "source": { "providerId": "codex.hooks", "sourceId": "user" }
            }),
        )
        .expect("plan request");
        assert_eq!(plan.source.source_id.as_str(), "user");

        let apply = serde_json::json!({
            "workspacePath": "/srv/project",
            "importRequest": {
                "schemaVersion": 1,
                "source": { "providerId": "codex.hooks", "sourceId": "user" },
                "planFingerprint": "sha256:abc"
            }
        });
        assert!(parse::<ApplyExternalHookImportRequest>(
            "apply_external_hook_import_command",
            &apply
        )
        .is_ok());
        let mut invalid_apply = apply;
        invalid_apply["unexpected"] = serde_json::json!(true);
        assert!(parse::<ApplyExternalHookImportRequest>(
            "apply_external_hook_import_command",
            &invalid_apply
        )
        .is_err());

        let mutation: MutateExternalHookImportRequest = parse(
            "mutate_external_hook_import_command",
            &serde_json::json!({
                "workspacePath": null,
                "mutation": {
                    "schemaVersion": 1,
                    "expectedRevision": "sha256:abc",
                    "action": { "kind": "set_enabled", "importId": "hook-source", "enabled": false }
                }
            }),
        )
        .expect("mutation request");
        assert_eq!(mutation.mutation.expected_revision, "sha256:abc");
    }

    #[test]
    fn the_control_request_deserializes_the_shared_action() {
        let request: ExternalSourceControlCommandRequest = parse(
            "apply_external_source_control_action_command",
            &serde_json::json!({
                "workspacePath": null,
                "control": {
                    "schemaVersion": 1,
                    "operationId": "desktop-safe-mode",
                    "expectedPreferenceRevision": 7,
                    "action": { "type": "set_safe_mode", "enabled": true }
                }
            }),
        )
        .expect("control request");
        assert!(matches!(
            request.control.action,
            openbitfun_core::external_sources::ExternalSourceControlActionV1::SetSafeMode {
                enabled: true
            }
        ));
    }

    #[test]
    fn a_workspace_reference_without_local_metadata_fails_closed() {
        // Mirrors the desktop
        // `workspace_references_fail_closed_without_registered_local_metadata`.
        let missing = ensure_registered_workspace_reference_kind(None).unwrap_err();
        assert_eq!(missing.code, ExternalSourceOperationErrorCode::NotFound);

        let remote =
            ensure_registered_workspace_reference_kind(Some(&WorkspaceKind::Remote)).unwrap_err();
        assert_eq!(
            remote.code,
            ExternalSourceOperationErrorCode::HostUnavailable
        );

        assert!(ensure_registered_workspace_reference_kind(Some(&WorkspaceKind::Normal)).is_ok());
        assert!(
            ensure_registered_workspace_reference_kind(Some(&WorkspaceKind::Assistant)).is_ok()
        );
    }

    #[test]
    fn the_session_listing_request_keeps_its_desktop_key() {
        let request: ListRemovedExternalSessionsRequest = parse(
            "list_removed_external_sessions",
            &serde_json::json!({ "ecosystemId": "opencode" }),
        )
        .expect("camelCase ecosystem id");
        assert_eq!(request.ecosystem_id, "opencode");
        let error = parse::<ListRemovedExternalSessionsRequest>(
            "list_removed_external_sessions",
            &serde_json::json!({ "ecosystem_id": SESSION }),
        )
        .expect_err("snake_case is not this struct's wire");
        assert!(error.contains("ecosystemId"), "{error}");
    }
}
