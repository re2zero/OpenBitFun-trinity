//! Session control: the desktop `agentic_api.rs` handlers that steer, cancel,
//! compact and recover dialog turns, control background commands and deep
//! review, manage project permission rules and grants, and page the session
//! trajectory.
//!
//! Every command runs deferred ([`super::deferred`]): the bodies call the
//! product runtime, the coordinator and core services only, never the GPUI
//! `App`.
//!
//! One branch stays local-only: project permission rules of a remote SSH
//! workspace. The desktop reads and writes them through its
//! `RemoteFileService`; this host projects remote file IO only inside the
//! files command domain, so the remote branch answers an explicit error while
//! the local branch keeps the exact desktop behavior.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha1::{Digest, Sha1};

use openbitfun_agent_runtime::sdk::{
    AgentDialogSteerRequest, AgentDialogTurnRecoveryRequest, AgentInputAttachment,
    AgentSubmissionSource, AgentTurnCancellationRequest, DialogSteerOutcome, PermissionGrantKey,
};
use openbitfun_core::agentic::coordination::{
    AssistantBootstrapBlockReason, AssistantBootstrapEnsureOutcome, AssistantBootstrapSkipReason,
    DialogSubmissionPolicy, DialogTriggerSource, SubagentTimeoutAction,
};
use openbitfun_core::agentic::deep_review_policy::{
    apply_deep_review_queue_control, DeepReviewQueueControlAction,
};
use openbitfun_core::agentic::image_analysis::ImageContextData;
use openbitfun_core::agentic::tools::implementations::exec_command::{
    control_exec_command_session, send_exec_command_input, ExecCommandControlAction,
    ExecCommandControlOrigin, ExecCommandControlRequest, ExecCommandInputRequest,
};
use openbitfun_core::agentic::tools::pipeline::permission_project_id_for_workspace_identity;
use openbitfun_core::agentic::workspace::WorkspaceBinding;
use openbitfun_core::service::config::project_permission_store::{
    deserialize_project_permission_config, project_permission_file_path,
    project_permission_file_path_for_remote, ProjectPermissionConfig,
};
use openbitfun_core::service::workspace::WorkspaceKind;
use openbitfun_product_commands::commands::session;
use openbitfun_product_commands::runtime::{
    DesktopRuntimeContext, DesktopSessionApplicationError, DesktopSessionScopeRequest,
};
use openbitfun_product_domains::tool_permissions::PermissionRule;

use super::commands::{block_on, parse, request, require_context, to_json};

/// The commands this domain owns; [`super::parity`] mounts the table by this
/// list and checks it against [`dispatch`].
pub(crate) const COMMANDS: &[&str] = &[
    "cancel_session",
    "cancel_tool",
    "clear_project_permission_grants",
    "compact_session",
    "control_background_command",
    "control_deep_review_queue",
    "create_control_conversation",
    "ensure_assistant_bootstrap",
    "ensure_control_conversation",
    "generate_session_title",
    "get_project_permission_rules",
    "list_project_permission_audit",
    "list_project_permission_grants",
    "load_session_trajectory",
    "read_background_command_output",
    "record_voice_exchange",
    "recover_interrupted_dialog_turn",
    "remove_project_permission_grant",
    "run_init_agents_md",
    "save_project_permission_rules",
    "send_background_command_input",
    "set_subagent_timeout",
    "steer_dialog_turn",
    "update_active_turn_permission_mode",
];

pub(crate) fn dispatch(cmd: &str, args: &Value) -> Option<Result<Value, String>> {
    let payload = request(args);
    let outcome = match cmd {
        "cancel_session" => drive(cmd, payload, cancel_session),
        "cancel_tool" => drive(cmd, payload, cancel_tool),
        "clear_project_permission_grants" => drive(cmd, payload, clear_project_permission_grants),
        "compact_session" => drive(cmd, payload, compact_session),
        "control_background_command" => drive(cmd, payload, control_background_command),
        "control_deep_review_queue" => drive(cmd, payload, control_deep_review_queue),
        "create_control_conversation" => drive(cmd, payload, create_control_conversation),
        "ensure_assistant_bootstrap" => drive(cmd, payload, ensure_assistant_bootstrap),
        "ensure_control_conversation" => drive(cmd, payload, ensure_control_conversation),
        "generate_session_title" => drive(cmd, payload, generate_session_title),
        "get_project_permission_rules" => drive(cmd, payload, get_project_permission_rules),
        "list_project_permission_audit" => drive(cmd, payload, list_project_permission_audit),
        "list_project_permission_grants" => drive(cmd, payload, list_project_permission_grants),
        "load_session_trajectory" => drive(cmd, payload, load_session_trajectory),
        "read_background_command_output" => drive(cmd, payload, read_background_command_output),
        "record_voice_exchange" => drive(cmd, payload, record_voice_exchange),
        "recover_interrupted_dialog_turn" => drive(cmd, payload, recover_interrupted_dialog_turn),
        "remove_project_permission_grant" => drive(cmd, payload, remove_project_permission_grant),
        "run_init_agents_md" => drive(cmd, payload, run_init_agents_md),
        "save_project_permission_rules" => drive(cmd, payload, save_project_permission_rules),
        "send_background_command_input" => drive(cmd, payload, send_background_command_input),
        "set_subagent_timeout" => drive(cmd, payload, set_subagent_timeout),
        "steer_dialog_turn" => drive(cmd, payload, steer_dialog_turn),
        "update_active_turn_permission_mode" => {
            drive(cmd, payload, update_active_turn_permission_mode)
        }
        _ => return None,
    };
    Some(outcome)
}

/// Parse one request and drive its body, the way the desktop runs one handler
/// as one task.
fn drive<T, F>(cmd: &str, payload: &Value, body: impl FnOnce(T) -> F) -> Result<Value, String>
where
    T: serde::de::DeserializeOwned,
    F: std::future::Future<Output = Result<Value, String>>,
{
    let parsed: T = parse(cmd, payload)?;
    block_on(body(parsed))?
}

// ---------------------------------------------------------------------------
// shared access
// ---------------------------------------------------------------------------

fn runtime() -> Result<Arc<DesktopRuntimeContext>, String> {
    Ok(require_context()?.runtime.clone())
}

fn coordinator(
) -> Result<Arc<openbitfun_core::agentic::coordination::ConversationCoordinator>, String> {
    Ok(runtime()?.coordinator().clone())
}

fn scheduler() -> Result<Arc<openbitfun_core::agentic::coordination::DialogScheduler>, String> {
    Ok(require_context()?
        .runtime
        .session_application()
        .compatibility()
        .scheduler()
        .clone())
}

// ---------------------------------------------------------------------------
// session turn control
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CancelSessionRequest {
    session_id: String,
    /// Tree cancellation opts out so a parent session does not stop its children.
    #[serde(default = "default_cancel_descendants")]
    cancel_descendants: bool,
}

fn default_cancel_descendants() -> bool {
    true
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CancelSessionResponse {
    cancelled: bool,
    dialog_turn_id: Option<String>,
}

async fn cancel_session(request: CancelSessionRequest) -> Result<Value, String> {
    let result = runtime()?
        .agent_runtime()
        .cancel_turn(AgentTurnCancellationRequest {
            session_id: request.session_id.clone(),
            turn_id: None,
            source: Some(AgentSubmissionSource::DesktopUi),
            requester_session_id: None,
            reason: Some("user_cancelled".to_string()),
            wait_timeout_ms: Some(5_000),
            cancel_descendants: request.cancel_descendants,
        })
        .await
        .map_err(|error| {
            tracing::error!(
                target: "web_host",
                "Failed to cancel session: session_id={}, error={}",
                request.session_id,
                error
            );
            format!("Failed to cancel session: {}", error.into_message())
        })?;
    to_json(
        "cancel_session",
        CancelSessionResponse {
            cancelled: result.requested,
            dialog_turn_id: result.turn_id,
        },
    )
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CancelToolRequest {
    tool_use_id: String,
    reason: Option<String>,
}

async fn cancel_tool(request: CancelToolRequest) -> Result<Value, String> {
    let reason = request
        .reason
        .unwrap_or_else(|| "User cancelled".to_string());
    coordinator()?
        .cancel_tool(&request.tool_use_id, reason)
        .await
        .map_err(|error| {
            tracing::error!(
                target: "web_host",
                "Failed to cancel tool execution: tool_use_id={}, error={}",
                request.tool_use_id,
                error
            );
            format!("Failed to cancel tool execution: {error}")
        })?;
    Ok(Value::Null)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CompactSessionRequest {
    session_id: String,
    /// Stable caller id makes a retry after a lost response safe to correlate.
    #[serde(default)]
    turn_id: Option<String>,
    /// Owning workspace ID; `workspacePath` and SSH fields are an upgrade-only projection.
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    #[serde(default)]
    remote_connection_id: Option<String>,
    #[serde(default)]
    remote_ssh_host: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CompactSessionResponse {
    success: bool,
    message: String,
    turn_id: String,
}

async fn compact_session(request: CompactSessionRequest) -> Result<Value, String> {
    let coordinator = coordinator()?;
    let session_id = request.session_id.trim();
    if session_id.is_empty() {
        return Err("session_id is required".to_string());
    }
    if coordinator
        .get_session_manager()
        .get_session(session_id)
        .is_none()
    {
        let effective = session_storage_root(
            &coordinator,
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
            request.remote_connection_id.as_deref(),
            request.remote_ssh_host.as_deref(),
        )
        .await?;
        coordinator
            .restore_session_from_storage_path(&effective, session_id)
            .await
            .map_err(|error| format!("Failed to restore session before compacting: {error}"))?;
    }
    let turn_id = coordinator
        .start_manual_compaction_detached(session_id.to_string(), request.turn_id)
        .await
        .map_err(|error| format!("Failed to compact session: {error}"))?;
    to_json(
        "compact_session",
        CompactSessionResponse {
            success: true,
            message: "Session compaction accepted".to_string(),
            turn_id,
        },
    )
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecoverInterruptedDialogTurnRequest {
    session_id: String,
    dialog_turn_id: String,
    execution_generation: u32,
    /// Owning workspace ID; `workspacePath` and SSH fields are an upgrade-only projection.
    #[serde(default)]
    workspace_id: Option<String>,
    #[serde(default)]
    workspace_path: Option<String>,
    #[serde(default)]
    remote_connection_id: Option<String>,
    #[serde(default)]
    remote_ssh_host: Option<String>,
}

async fn recover_interrupted_dialog_turn(
    request: RecoverInterruptedDialogTurnRequest,
) -> Result<Value, String> {
    let outcome = runtime()?
        .agent_runtime()
        .recover_interrupted_turn(AgentDialogTurnRecoveryRequest {
            session_id: request.session_id.clone(),
            turn_id: request.dialog_turn_id.clone(),
            execution_generation: request.execution_generation,
            workspace_path: request.workspace_path,
            workspace_id: request.workspace_id,
            remote_connection_id: request.remote_connection_id,
            remote_ssh_host: request.remote_ssh_host,
        })
        .await
        .map_err(|error| {
            tracing::error!(
                target: "web_host",
                "Failed to recover interrupted dialog turn: session_id={}, dialog_turn_id={}, error={}",
                request.session_id,
                request.dialog_turn_id,
                error
            );
            format!(
                "Failed to recover interrupted dialog turn: {}",
                error.into_message()
            )
        })?;
    to_json("recover_interrupted_dialog_turn", outcome)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SteerDialogTurnRequest {
    session_id: String,
    dialog_turn_id: String,
    /// Rendered content delivered to the model. When omitted by the caller this
    /// equals the displayed user text.
    content: String,
    /// Original user text for UI rendering (defaults to `content`).
    #[serde(default)]
    display_content: Option<String>,
    /// Images attached to the steering message. Same shape the composer sends
    /// when it starts a turn.
    #[serde(default)]
    image_contexts: Option<Vec<ImageContextData>>,
    /// Structured metadata carried with the steering message.
    #[serde(default)]
    user_message_metadata: Option<Value>,
}

async fn steer_dialog_turn(request: SteerDialogTurnRequest) -> Result<Value, String> {
    let SteerDialogTurnRequest {
        session_id,
        dialog_turn_id,
        content,
        display_content,
        image_contexts,
        user_message_metadata,
    } = request;
    let attachments: Vec<AgentInputAttachment> = image_contexts
        .unwrap_or_default()
        .into_iter()
        .map(image_attachment)
        .collect();
    // An image-only steering message is a real message; only a message with
    // neither text nor attachments is empty.
    if content.trim().is_empty() && attachments.is_empty() {
        return Err("Steering content cannot be empty".to_string());
    }
    let metadata = metadata_map(user_message_metadata);
    let outcome = runtime()?
        .agent_runtime()
        .steer_dialog_turn(AgentDialogSteerRequest {
            session_id,
            turn_id: dialog_turn_id,
            content,
            display_content,
            attachments,
            metadata,
        })
        .await
        .map_err(|error| format!("Failed to steer dialog turn: {}", error.into_message()))?;
    let steering_id = match outcome {
        DialogSteerOutcome::Buffered { steering_id, .. } => steering_id,
    };
    to_json(
        "steer_dialog_turn",
        json!({ "success": true, "steeringId": steering_id }),
    )
}

fn image_attachment(image: ImageContextData) -> AgentInputAttachment {
    let mut metadata = serde_json::Map::new();
    if let Some(image_path) = image.image_path {
        metadata.insert("imagePath".to_string(), Value::String(image_path));
    }
    if let Some(data_url) = image.data_url {
        metadata.insert("dataUrl".to_string(), Value::String(data_url));
    }
    metadata.insert("mimeType".to_string(), Value::String(image.mime_type));
    if let Some(image_metadata) = image.metadata {
        metadata.insert("metadata".to_string(), image_metadata);
    }
    AgentInputAttachment {
        kind: "remote_image".to_string(),
        id: image.id,
        metadata,
    }
}

fn metadata_map(metadata: Option<Value>) -> serde_json::Map<String, Value> {
    match metadata {
        Some(Value::Object(metadata)) => metadata,
        Some(metadata) => serde_json::Map::from_iter([("raw_metadata".to_string(), metadata)]),
        None => serde_json::Map::new(),
    }
}

// ---------------------------------------------------------------------------
// background commands and deep review
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ControlBackgroundCommandRequest {
    exec_session_id: i32,
    action: BackgroundCommandControlActionDto,
    remote: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
enum BackgroundCommandControlActionDto {
    Interrupt,
    Kill,
}

impl From<BackgroundCommandControlActionDto> for ExecCommandControlAction {
    fn from(action: BackgroundCommandControlActionDto) -> Self {
        match action {
            BackgroundCommandControlActionDto::Interrupt => ExecCommandControlAction::Interrupt,
            BackgroundCommandControlActionDto::Kill => ExecCommandControlAction::Kill,
        }
    }
}

async fn control_background_command(
    request: ControlBackgroundCommandRequest,
) -> Result<Value, String> {
    let coordinator = coordinator()?;
    let tokio = require_context()?.tokio.clone();
    let session_id = request.exec_session_id;
    let remote = request.remote;
    let action: ExecCommandControlAction = request.action.into();
    let terminal_port = if remote {
        None
    } else {
        coordinator.terminal_port()
    };
    let remote_exec_port = if remote {
        coordinator.remote_exec_port()
    } else {
        None
    };
    control_exec_command_session(
        ExecCommandControlRequest {
            session_id,
            action,
            origin: ExecCommandControlOrigin::OutOfBand,
            remote,
            yield_time_ms: Some(250),
        },
        terminal_port.as_ref(),
        remote_exec_port.as_ref(),
    )
    .await
    .map(|response| {
        if response.session_id.is_none() {
            use openbitfun_core::agentic::tools::implementations::exec_command::{
                background_command_output_capture, BackgroundCommandOutputStatus,
                ExecCommandCompletionStatus,
            };
            let status = match response.completion.map(|completion| completion.status) {
                Some(ExecCommandCompletionStatus::Interrupted) => {
                    BackgroundCommandOutputStatus::Interrupted
                }
                Some(ExecCommandCompletionStatus::Killed) => BackgroundCommandOutputStatus::Killed,
                Some(ExecCommandCompletionStatus::Pruned) => BackgroundCommandOutputStatus::Pruned,
                _ => BackgroundCommandOutputStatus::Exited,
            };
            let capture = background_command_output_capture();
            tokio.spawn(async move {
                capture
                    .finish_by_session(remote, session_id, status, response.exit_code)
                    .await;
            });
        }
        Value::Null
    })
    .map_err(|error| {
        tracing::error!(
            target: "web_host",
            "Failed to control background command: exec_session_id={}, remote={}, error={}",
            session_id,
            remote,
            error
        );
        format!("Failed to control background command: {error}")
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ControlDeepReviewQueueRequest {
    session_id: String,
    dialog_turn_id: String,
    tool_id: String,
    action: ControlDeepReviewQueueActionDto,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ControlDeepReviewQueueActionDto {
    Pause,
    Continue,
    Cancel,
    SkipOptional,
}

impl From<ControlDeepReviewQueueActionDto> for DeepReviewQueueControlAction {
    fn from(value: ControlDeepReviewQueueActionDto) -> Self {
        match value {
            ControlDeepReviewQueueActionDto::Pause => DeepReviewQueueControlAction::Pause,
            ControlDeepReviewQueueActionDto::Continue => DeepReviewQueueControlAction::Continue,
            ControlDeepReviewQueueActionDto::Cancel => DeepReviewQueueControlAction::Cancel,
            ControlDeepReviewQueueActionDto::SkipOptional => {
                DeepReviewQueueControlAction::SkipOptional
            }
        }
    }
}

async fn control_deep_review_queue(
    request: ControlDeepReviewQueueRequest,
) -> Result<Value, String> {
    if request.session_id.trim().is_empty() {
        return Err("Missing session_id".to_string());
    }
    if request.dialog_turn_id.trim().is_empty() {
        return Err("Missing dialog_turn_id".to_string());
    }
    if request.tool_id.trim().is_empty() {
        return Err("Missing tool_id".to_string());
    }
    apply_deep_review_queue_control(
        &request.dialog_turn_id,
        &request.tool_id,
        request.action.into(),
    );
    Ok(Value::Null)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SendBackgroundCommandInputRequest {
    exec_session_id: i32,
    remote: bool,
    chars: String,
    append_enter: bool,
}

async fn send_background_command_input(
    request: SendBackgroundCommandInputRequest,
) -> Result<Value, String> {
    if request.chars.is_empty() && !request.append_enter {
        return Err("chars or append_enter is required".to_string());
    }
    let coordinator = coordinator()?;
    let session_id = request.exec_session_id;
    let remote = request.remote;
    let chars = request.chars;
    let append_enter = request.append_enter;
    let terminal_port = if remote {
        None
    } else {
        coordinator.terminal_port()
    };
    let remote_exec_port = if remote {
        coordinator.remote_exec_port()
    } else {
        None
    };
    send_exec_command_input(
        ExecCommandInputRequest {
            session_id,
            chars,
            append_enter,
            remote,
        },
        terminal_port.as_ref(),
        remote_exec_port.as_ref(),
    )
    .await
    .map_err(|error| {
        tracing::error!(
            target: "web_host",
            "Failed to send input to background command: exec_session_id={}, remote={}, error={}",
            session_id,
            remote,
            error
        );
        format!("Failed to send input to background command: {error}")
    })?;
    Ok(Value::Null)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadBackgroundCommandOutputRequest {
    exec_session_id: i32,
    remote: bool,
    cursor: Option<u64>,
}

async fn read_background_command_output(
    request: ReadBackgroundCommandOutputRequest,
) -> Result<Value, String> {
    use openbitfun_core::agentic::tools::implementations::exec_command::{
        background_command_output_capture, ReadBackgroundCommandOutputRequest as CoreReadRequest,
    };
    let response = background_command_output_capture()
        .read(CoreReadRequest {
            exec_session_id: request.exec_session_id,
            remote: request.remote,
            cursor: request.cursor,
        })
        .await
        .ok_or_else(|| {
            format!(
                "Background command output not found: exec_session_id={}, remote={}",
                request.exec_session_id, request.remote
            )
        })?;
    to_json("read_background_command_output", response)
}

// ---------------------------------------------------------------------------
// control conversations and assistant bootstrap
// ---------------------------------------------------------------------------

async fn create_control_conversation(
    request: openbitfun_core::agentic::coordination::CreateControlConversationRequest,
) -> Result<Value, String> {
    let conversation = coordinator()?
        .create_control_conversation(request)
        .await
        .map_err(|error| error.to_string())?;
    to_json("create_control_conversation", conversation)
}

async fn ensure_control_conversation(_request: Option<Value>) -> Result<Value, String> {
    let conversation = coordinator()?
        .ensure_control_conversation()
        .await
        .map_err(|error| error.to_string())?;
    to_json("ensure_control_conversation", conversation)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EnsureAssistantBootstrapRequest {
    session_id: String,
    /// Owning workspace ID; `workspacePath` and SSH fields are an upgrade-only projection.
    #[serde(default)]
    workspace_id: Option<String>,
    #[serde(default)]
    workspace_path: String,
}

async fn ensure_assistant_bootstrap(
    request: EnsureAssistantBootstrapRequest,
) -> Result<Value, String> {
    let context = require_context()?;
    let workspace = if let Some(id) = request
        .workspace_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        context
            .workspace_service
            .require_workspace(id)
            .await
            .map_err(|error| error.to_string())?
    } else {
        context
            .workspace_service
            .resolve_legacy_workspace_reference(None, &request.workspace_path, None, None)
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "Assistant workspace ID is unavailable".to_string())?
    };
    if workspace.workspace_kind != WorkspaceKind::Assistant {
        return Err(format!(
            "Workspace {} is not an assistant workspace",
            workspace.id
        ));
    }
    let outcome = context
        .runtime
        .coordinator()
        .ensure_assistant_bootstrap(
            request.session_id,
            workspace.root_path.to_string_lossy().into_owned(),
        )
        .await
        .map_err(|error| format!("Failed to ensure assistant bootstrap: {error}"))?;
    to_json(
        "ensure_assistant_bootstrap",
        assistant_bootstrap_outcome_to_response(outcome),
    )
}

fn assistant_bootstrap_outcome_to_response(outcome: AssistantBootstrapEnsureOutcome) -> Value {
    match outcome {
        AssistantBootstrapEnsureOutcome::Started {
            session_id,
            turn_id,
        } => json!({
            "status": "started",
            "reason": "bootstrap_started",
            "sessionId": session_id,
            "turnId": turn_id,
            "detail": Value::Null,
        }),
        AssistantBootstrapEnsureOutcome::Skipped { session_id, reason } => json!({
            "status": "skipped",
            "reason": assistant_bootstrap_skip_reason_to_str(reason),
            "sessionId": session_id,
            "turnId": Value::Null,
            "detail": Value::Null,
        }),
        AssistantBootstrapEnsureOutcome::Blocked {
            session_id,
            reason,
            detail,
        } => json!({
            "status": "blocked",
            "reason": assistant_bootstrap_block_reason_to_str(reason),
            "sessionId": session_id,
            "turnId": Value::Null,
            "detail": detail,
        }),
    }
}

fn assistant_bootstrap_skip_reason_to_str(reason: AssistantBootstrapSkipReason) -> &'static str {
    match reason {
        AssistantBootstrapSkipReason::BootstrapNotRequired => "bootstrap_not_required",
        AssistantBootstrapSkipReason::SessionHasExistingTurns => "session_has_existing_turns",
        AssistantBootstrapSkipReason::SessionNotIdle => "session_not_idle",
    }
}

fn assistant_bootstrap_block_reason_to_str(reason: AssistantBootstrapBlockReason) -> &'static str {
    match reason {
        AssistantBootstrapBlockReason::ModelUnavailable => "model_unavailable",
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GenerateSessionTitleRequest {
    session_id: String,
    user_message: String,
    max_length: Option<usize>,
}

async fn generate_session_title(request: GenerateSessionTitleRequest) -> Result<Value, String> {
    let title = coordinator()?
        .generate_session_title(
            &request.session_id,
            &request.user_message,
            request.max_length,
        )
        .await
        .map_err(|error| format!("Failed to generate session title: {error}"))?;
    to_json("generate_session_title", title)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetSubagentTimeoutRequest {
    session_id: String,
    action: SetSubagentTimeoutActionDto,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", content = "payload")]
enum SetSubagentTimeoutActionDto {
    Disable,
    Restore,
    Extend { seconds: u64 },
}

impl From<SetSubagentTimeoutActionDto> for SubagentTimeoutAction {
    fn from(dto: SetSubagentTimeoutActionDto) -> Self {
        match dto {
            SetSubagentTimeoutActionDto::Disable => SubagentTimeoutAction::Disable,
            SetSubagentTimeoutActionDto::Restore => SubagentTimeoutAction::Restore,
            SetSubagentTimeoutActionDto::Extend { seconds } => {
                SubagentTimeoutAction::Extend { seconds }
            }
        }
    }
}

async fn set_subagent_timeout(request: SetSubagentTimeoutRequest) -> Result<Value, String> {
    let action: SubagentTimeoutAction = request.action.into();
    coordinator()?
        .set_subagent_timeout(&request.session_id, action)
        .await
        .map_err(|error| {
            tracing::error!(
                target: "web_host",
                "Failed to set subagent timeout: session_id={}, error={}",
                request.session_id,
                error
            );
            format!("Failed to set subagent timeout: {error}")
        })?;
    Ok(Value::Null)
}

async fn record_voice_exchange(
    request: openbitfun_core::agentic::coordination::VoiceExchangeRequest,
) -> Result<Value, String> {
    coordinator()?
        .record_voice_exchange(request)
        .await
        .map_err(|error| error.to_string())?;
    Ok(Value::Null)
}

// ---------------------------------------------------------------------------
// project permissions
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PermissionProjectRequest {
    workspace_id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PermissionAuditRequest {
    workspace_id: String,
    #[serde(default)]
    page: usize,
    #[serde(default = "default_permission_audit_page_size")]
    page_size: usize,
}

fn default_permission_audit_page_size() -> usize {
    50
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemovePermissionGrantRequest {
    workspace_id: String,
    action: String,
    resource: String,
}

#[derive(Debug, Clone)]
struct ProjectPermissionConfigTarget {
    path: String,
    remote_connection_id: Option<String>,
}

async fn permission_project_id_for_workspace(workspace_id: &str) -> Result<String, String> {
    let context = require_context()?;
    let workspace = context
        .workspace_service
        .get_workspace(workspace_id)
        .await
        .ok_or_else(|| format!("Workspace not found: {workspace_id}"))?;
    let remote = workspace.workspace_kind == WorkspaceKind::Remote;
    // The record already names the workspace; its persistence identity is a
    // projection of that record, never a path lookup.
    let binding = WorkspaceBinding::resolve(&workspace.id)
        .await
        .map_err(|error| format!("Workspace identity is unavailable: {workspace_id}: {error}"))?;
    permission_project_id_for_workspace_identity(&binding.session_identity, remote)
        .map_err(|error| error.to_string())
}

async fn project_permission_config_target_for_workspace(
    workspace_id: &str,
) -> Result<ProjectPermissionConfigTarget, String> {
    let context = require_context()?;
    let workspace = context
        .workspace_service
        .get_workspace(workspace_id)
        .await
        .ok_or_else(|| format!("Workspace not found: {workspace_id}"))?;
    if workspace.workspace_kind == WorkspaceKind::Remote {
        let remote_connection_id = workspace
            .metadata
            .get("connectionId")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                format!(
                    "Remote workspace is missing a connection ID: {}",
                    workspace.id
                )
            })?
            .to_string();
        return Ok(ProjectPermissionConfigTarget {
            path: project_permission_file_path_for_remote(&workspace.root_path.to_string_lossy()),
            remote_connection_id: Some(remote_connection_id),
        });
    }
    Ok(ProjectPermissionConfigTarget {
        path: project_permission_file_path(&workspace.root_path)
            .to_string_lossy()
            .to_string(),
        remote_connection_id: None,
    })
}

fn remote_permission_rules_unsupported() -> String {
    "Project permission rules for a remote workspace are not available on this host yet".to_string()
}

/// Local reads are the desktop behavior; a remote target needs the desktop's
/// RemoteFileService, which this host only projects inside the files domain.
async fn read_project_permission_config_content(
    target: &ProjectPermissionConfigTarget,
) -> Result<Option<String>, String> {
    if target.remote_connection_id.is_some() {
        return Err(remote_permission_rules_unsupported());
    }
    match tokio::fs::read_to_string(&target.path).await {
        Ok(content) => Ok(Some(content)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!(
            "Failed to read project permission rules '{}': {error}",
            target.path
        )),
    }
}

async fn write_project_permission_config_content(
    target: &ProjectPermissionConfigTarget,
    content: &str,
) -> Result<(), String> {
    if target.remote_connection_id.is_some() {
        return Err(remote_permission_rules_unsupported());
    }
    let parent = Path::new(&target.path).parent().ok_or_else(|| {
        format!(
            "Project permission rules path has no parent directory: {}",
            target.path
        )
    })?;
    tokio::fs::create_dir_all(parent).await.map_err(|error| {
        format!(
            "Failed to create project permission rules directory '{}': {error}",
            parent.display()
        )
    })?;
    tokio::fs::write(&target.path, content)
        .await
        .map_err(|error| {
            format!(
                "Failed to write project permission rules '{}': {error}",
                target.path
            )
        })
}

fn project_permission_rules_revision(content: Option<&str>) -> String {
    let mut hasher = Sha1::new();
    match content {
        Some(content) => {
            hasher.update(b"present\0");
            hasher.update(content.as_bytes());
        }
        None => hasher.update(b"missing\0"),
    }
    format!("{:x}", hasher.finalize())
}

async fn get_project_permission_rules(request: PermissionProjectRequest) -> Result<Value, String> {
    let target = project_permission_config_target_for_workspace(&request.workspace_id).await?;
    let content = read_project_permission_config_content(&target).await?;
    let rules = content
        .as_deref()
        .map(deserialize_project_permission_config)
        .transpose()
        .map_err(|error| error.to_string())?
        .unwrap_or_default()
        .rules;
    to_json(
        "get_project_permission_rules",
        json!({
            "rules": rules,
            "revision": project_permission_rules_revision(content.as_deref()),
        }),
    )
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveProjectPermissionRulesRequest {
    workspace_id: String,
    rules: Vec<PermissionRule>,
    revision: String,
}

fn validate_project_permission_rules(rules: &[PermissionRule]) -> Result<(), String> {
    if rules
        .iter()
        .any(|rule| rule.action.trim().is_empty() || rule.resource.trim().is_empty())
    {
        return Err("Project permission rule action and resource must be non-empty".to_string());
    }
    Ok(())
}

async fn save_project_permission_rules(
    request: SaveProjectPermissionRulesRequest,
) -> Result<Value, String> {
    validate_project_permission_rules(&request.rules)?;
    let target = project_permission_config_target_for_workspace(&request.workspace_id).await?;
    let current_content = read_project_permission_config_content(&target).await?;
    let current_revision = project_permission_rules_revision(current_content.as_deref());
    if request.revision != current_revision {
        return Err(
            "Project permission rules changed outside OpenBitFun. Reload before saving."
                .to_string(),
        );
    }
    let content = format!(
        "{}\n",
        serde_json::to_string_pretty(&ProjectPermissionConfig {
            rules: request.rules.clone(),
        })
        .map_err(|error| format!("Failed to serialize project permission rules: {error}"))?
    );
    write_project_permission_config_content(&target, &content).await?;
    to_json(
        "save_project_permission_rules",
        json!({
            "rules": request.rules,
            "revision": project_permission_rules_revision(Some(&content)),
        }),
    )
}

async fn clear_project_permission_grants(
    request: PermissionProjectRequest,
) -> Result<Value, String> {
    let project_id = permission_project_id_for_workspace(&request.workspace_id).await?;
    let cleared = runtime()?
        .agent_runtime()
        .clear_project_permission_grants(&project_id)
        .await
        .map_err(|error| error.into_message())?;
    to_json("clear_project_permission_grants", cleared)
}

async fn list_project_permission_grants(
    request: PermissionProjectRequest,
) -> Result<Value, String> {
    let project_id = permission_project_id_for_workspace(&request.workspace_id).await?;
    let grants = runtime()?
        .agent_runtime()
        .list_project_permission_grants(&project_id)
        .await
        .map_err(|error| error.into_message())?;
    to_json("list_project_permission_grants", grants)
}

async fn list_project_permission_audit(request: PermissionAuditRequest) -> Result<Value, String> {
    let project_id = permission_project_id_for_workspace(&request.workspace_id).await?;
    let mut records = runtime()?
        .agent_runtime()
        .list_project_permission_audit(&project_id)
        .await
        .map_err(|error| error.into_message())?;
    records.sort_by(|left, right| {
        right
            .timestamp_ms
            .cmp(&left.timestamp_ms)
            .then_with(|| right.audit_id.cmp(&left.audit_id))
    });
    let total = records.len();
    let page_size = request.page_size.clamp(1, 100);
    let offset = request.page.saturating_mul(page_size).min(total);
    let records: Vec<_> = records.into_iter().skip(offset).take(page_size).collect();
    to_json(
        "list_project_permission_audit",
        json!({
            "projectId": project_id,
            "records": records,
            "page": request.page,
            "pageSize": page_size,
            "total": total,
        }),
    )
}

async fn remove_project_permission_grant(
    request: RemovePermissionGrantRequest,
) -> Result<Value, String> {
    let project_id = permission_project_id_for_workspace(&request.workspace_id).await?;
    let removed = runtime()?
        .agent_runtime()
        .remove_project_permission_grant(PermissionGrantKey {
            project_id,
            action: request.action,
            resource: request.resource,
        })
        .await
        .map_err(|error| error.into_message())?;
    to_json("remove_project_permission_grant", removed)
}

// ---------------------------------------------------------------------------
// session trajectory
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoadSessionTurnWindowRequest {
    session_id: String,
    /// Owning workspace ID; `workspacePath` and SSH fields are an upgrade-only projection.
    #[serde(default)]
    workspace_id: Option<String>,
    #[serde(default)]
    workspace_path: String,
    #[serde(default)]
    include_internal: bool,
    target_storage_turn_index: usize,
    #[serde(default)]
    expected_turn_id: Option<String>,
    #[serde(default)]
    expected_catalog_revision: Option<String>,
    #[serde(default)]
    before: Option<usize>,
    #[serde(default)]
    after: Option<usize>,
    #[serde(default)]
    remote_connection_id: Option<String>,
    #[serde(default)]
    remote_ssh_host: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoadSessionTrajectoryRequest {
    #[serde(default)]
    catalog_only: bool,
    #[serde(flatten)]
    window: LoadSessionTurnWindowRequest,
    #[serde(default)]
    query: String,
    #[serde(default)]
    node_offset: usize,
}

async fn load_session_trajectory(request: LoadSessionTrajectoryRequest) -> Result<Value, String> {
    use openbitfun_runtime_ports::SessionTurnWindowRequest;
    use openbitfun_services_core::session::trajectory::{
        project_session_trajectory, SessionTrajectoryPage,
    };
    use openbitfun_services_core::session::types::SessionTurnWindowResponse;
    let window = request.window;
    let response = runtime()?
        .session_application()
        .load_session_turn_window(
            scope(
                window.workspace_id,
                window.workspace_path.clone(),
                window.remote_connection_id,
                window.remote_ssh_host,
            ),
            SessionTurnWindowRequest {
                workspace_path: PathBuf::from(window.workspace_path),
                session_id: window.session_id,
                include_internal: window.include_internal,
                target_storage_turn_index: if request.catalog_only {
                    usize::MAX
                } else {
                    window.target_storage_turn_index
                },
                expected_turn_id: window.expected_turn_id,
                expected_catalog_revision: window.expected_catalog_revision,
                before: 0,
                after: window.after.unwrap_or(8).clamp(1, 8),
            },
        )
        .await
        .map_err(|error| error.to_string())?;
    if request.catalog_only {
        if let SessionTurnWindowResponse::NotFound { catalog }
        | SessionTurnWindowResponse::Stale { catalog } = response
        {
            return to_json(
                "load_session_trajectory",
                SessionTrajectoryPage::Catalog { catalog },
            );
        }
        return Err("Unexpected trajectory catalog response".into());
    }
    to_json(
        "load_session_trajectory",
        project_session_trajectory(response, &request.query, request.node_offset),
    )
}

// ---------------------------------------------------------------------------
// /init
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunInitAgentsMdRequest {
    session_id: String,
    /// Owning workspace ID; `workspacePath` and SSH fields are an upgrade-only projection.
    #[serde(default)]
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    #[serde(default)]
    remote_connection_id: Option<String>,
    #[serde(default)]
    remote_ssh_host: Option<String>,
}

async fn run_init_agents_md(request: RunInitAgentsMdRequest) -> Result<Value, String> {
    let coordinator = coordinator()?;
    let session_id = request.session_id.trim();
    if session_id.is_empty() {
        return Err("session_id is required".to_string());
    }
    if coordinator
        .get_session_manager()
        .get_session(session_id)
        .is_none()
    {
        let effective = session_storage_root(
            &coordinator,
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
            request.remote_connection_id.as_deref(),
            request.remote_ssh_host.as_deref(),
        )
        .await?;
        coordinator
            .restore_session_from_storage_path(&effective, session_id)
            .await
            .map_err(|error| format!("Failed to restore session before running /init: {error}"))?;
    }
    // The session is loaded and bound by ID above; an omitted path locator makes
    // the scheduler reuse that binding. Only pre-ID clients still pass a path.
    let workspace_path = if request.workspace_id.is_some() {
        None
    } else {
        request
            .workspace_path
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    scheduler()?
        .submit_init_agents_md(
            session_id.to_string(),
            workspace_path,
            request.remote_connection_id.clone(),
            request.remote_ssh_host.clone(),
            DialogSubmissionPolicy::for_source(DialogTriggerSource::DesktopUi),
        )
        .await
        .map_err(|error| format!("Failed to run /init: {error}"))?;
    to_json(
        "run_init_agents_md",
        session::StartDialogTurnResponse {
            success: true,
            message: "Init dialog turn started".to_string(),
        },
    )
}

// ---------------------------------------------------------------------------
// active-turn permission mode
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateActiveTurnPermissionModeRequest {
    session_id: String,
    turn_id: String,
    /// `None` clears the one-off override and returns the active turn to its
    /// session mode at the next model-round boundary.
    #[serde(default)]
    mode: Option<String>,
    /// Owning workspace ID; `workspacePath` and SSH fields are an upgrade-only projection.
    #[serde(default)]
    workspace_id: Option<String>,
    #[serde(default)]
    workspace_path: Option<String>,
    #[serde(default)]
    remote_connection_id: Option<String>,
    #[serde(default)]
    remote_ssh_host: Option<String>,
    #[serde(default)]
    include_internal: bool,
}

/// Replaces or clears the temporary mode for one exact active turn.
///
/// This is intentionally a distinct command from the session setter: a new
/// frontend talking to an older backend must fail loudly instead of having an
/// unknown scope field ignored and accidentally persisting a one-off choice.
async fn update_active_turn_permission_mode(
    request: UpdateActiveTurnPermissionModeRequest,
) -> Result<Value, String> {
    use openbitfun_agent_runtime::session_state::SessionState;
    use openbitfun_runtime_ports::PermissionMode;

    let runtime = runtime()?;
    let session_id = request.session_id.trim().to_string();
    let turn_id = request.turn_id.trim().to_string();
    if session_id.is_empty() {
        return Err("session_id is required".to_string());
    }
    if turn_id.is_empty() {
        return Err("turn_id is required".to_string());
    }
    let mode = match request.mode.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(value) => Some(
            PermissionMode::parse(value)
                .ok_or_else(|| format!("unsupported permission mode: {value}"))?,
        ),
    };
    ensure_session_loaded_for_selector_update(
        &runtime,
        &session_id,
        request.workspace_id,
        request.workspace_path,
        request.remote_connection_id,
        request.remote_ssh_host,
        request.include_internal,
    )
    .await?;
    let session_manager = runtime.coordinator().get_session_manager();
    let is_active = match mode {
        Some(turn_mode) => {
            session_manager.set_active_turn_permission_mode(&session_id, &turn_id, turn_mode)
        }
        None => {
            let is_active = session_manager
                .get_session(&session_id)
                .is_some_and(|session| {
                    matches!(
                        &session.state,
                        SessionState::Processing { current_turn_id, .. }
                            if current_turn_id == &turn_id
                    )
                });
            if is_active {
                session_manager.clear_active_turn_permission_mode(&session_id, &turn_id);
            }
            is_active
        }
    };
    if !is_active {
        return Err(format!(
            "Turn is no longer active for this session: session_id={session_id}, turn_id={turn_id}"
        ));
    }
    to_json(
        "update_active_turn_permission_mode",
        json!({
            "mode": session_manager.session_permission_mode(&session_id),
            "turnMode": session_manager.active_turn_permission_mode(&session_id, &turn_id),
            "activeTurnId": turn_id,
        }),
    )
}

async fn ensure_session_loaded_for_selector_update(
    runtime: &DesktopRuntimeContext,
    session_id: &str,
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    remote_connection_id: Option<String>,
    remote_ssh_host: Option<String>,
    include_internal: bool,
) -> Result<(), String> {
    let workspace_id = workspace_id
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty());
    let workspace_path = workspace_path
        .map(|path| path.trim().to_string())
        .filter(|path| !path.is_empty());
    if workspace_id.is_none() && workspace_path.is_none() {
        return Ok(());
    }
    runtime
        .session_application()
        .ensure_session_loaded(
            scope(
                workspace_id,
                workspace_path.unwrap_or_default(),
                remote_connection_id,
                remote_ssh_host,
            ),
            session_id,
            include_internal,
        )
        .await
        .map_err(selector_update_restore_error)?;
    Ok(())
}

/// Keeps a Session restore failure readable without burying its stable code.
///
/// Callers recognize `session_in_use` and `outcome_unknown` by the message
/// prefix, so wrapping those two in prose would make a recognizable state look
/// like a generic failure. Every other reason keeps the selector-update
/// context.
fn selector_update_restore_error(error: DesktopSessionApplicationError) -> String {
    let carries_stable_code = matches!(
        error,
        DesktopSessionApplicationError::SessionInUse(_)
            | DesktopSessionApplicationError::OutcomeUnknown(_)
    );
    let message = error.to_string();
    if carries_stable_code {
        return message;
    }
    format!("Failed to restore session before selector update: {message}")
}

// ---------------------------------------------------------------------------
// storage locator (upgrade-only pre-ID projection)
// ---------------------------------------------------------------------------

/// Builds the session scope carried by the session commands. The ID is the
/// workspace identity; the path and SSH fields are only consulted for pre-ID
/// clients and are otherwise IO projections.
fn scope(
    workspace_id: Option<String>,
    workspace_path: String,
    remote_connection_id: Option<String>,
    remote_ssh_host: Option<String>,
) -> DesktopSessionScopeRequest {
    DesktopSessionScopeRequest {
        workspace_id: workspace_id
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty()),
        workspace_path,
        remote_connection_id,
        remote_ssh_host,
    }
}

/// ID-first session storage resolution (desktop `desktop_session_storage_root`):
/// it also takes runtime ownership of the owning workspace. `workspace_path`
/// and the SSH fields are consulted only when the caller sent no
/// `workspace_id`.
async fn session_storage_root(
    coordinator: &openbitfun_core::agentic::coordination::ConversationCoordinator,
    workspace_id: Option<&str>,
    workspace_path: Option<&str>,
    remote_connection_id: Option<&str>,
    remote_ssh_host: Option<&str>,
) -> Result<PathBuf, String> {
    let workspace_id = workspace_id.map(str::trim).filter(|id| !id.is_empty());
    let workspace_path = workspace_path
        .map(str::trim)
        .filter(|path| !path.is_empty());
    if workspace_id.is_none() && workspace_path.is_none() {
        return Err("workspace_id is required when the session is not loaded".to_string());
    }
    coordinator
        .session_storage_for_reference(
            workspace_id,
            workspace_path.unwrap_or(""),
            remote_connection_id,
            remote_ssh_host,
        )
        .await
        .map_err(|error| error.to_string())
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
        assert_eq!(COMMANDS.len(), 24);
    }

    #[test]
    fn every_listed_command_is_owned_for_any_argument_shape() {
        for cmd in COMMANDS {
            for args in [Value::Null, json!({}), json!({ "request": {} })] {
                assert!(dispatch(cmd, &args).is_some(), "{cmd}: {args}");
            }
        }
    }

    #[test]
    fn an_unlisted_command_is_not_owned() {
        assert!(dispatch("session_control_telemetry", &Value::Null).is_none());
    }

    #[test]
    fn the_request_keys_match_the_desktop_structs() {
        let cancel: CancelSessionRequest =
            serde_json::from_value(json!({ "sessionId": "s-1" })).expect("cancel");
        assert!(
            cancel.cancel_descendants,
            "the desktop default cancels descendants"
        );
        assert_eq!(cancel.session_id, "s-1");
        let steer: SteerDialogTurnRequest = serde_json::from_value(json!({
            "sessionId": "s-1",
            "dialogTurnId": "t-1",
            "content": "go left",
        }))
        .expect("steer");
        assert_eq!(steer.content, "go left");
        let timeout: SetSubagentTimeoutRequest = serde_json::from_value(json!({
            "sessionId": "s-1",
            "action": { "type": "Extend", "payload": { "seconds": 30 } },
        }))
        .expect("timeout");
        assert!(matches!(
            timeout.action,
            SetSubagentTimeoutActionDto::Extend { seconds: 30 }
        ));
        let audit: PermissionAuditRequest =
            serde_json::from_value(json!({ "workspaceId": "w-1" })).expect("audit");
        assert_eq!(audit.page_size, 50, "the desktop default page size");
    }

    #[test]
    fn a_malformed_request_is_reported_before_any_service() {
        let cases = [
            ("cancel_session", json!({ "sessionId": 7 })),
            ("cancel_tool", json!({})),
            (
                "steer_dialog_turn",
                json!({ "sessionId": "s", "dialogTurnId": "t", "content": 5 }),
            ),
            (
                "list_project_permission_audit",
                json!({ "workspaceId": "w", "pageSize": -1 }),
            ),
        ];
        for (cmd, body) in cases {
            let outcome = dispatch(cmd, &json!({ "request": body.clone() }));
            assert!(outcome.is_some(), "{cmd} is owned");
            assert!(outcome.unwrap().is_err(), "{cmd} must reject {body}");
        }
    }
}
