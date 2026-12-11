//! Session main-loop command projections (r7 T9).
//!
//! The desktop Tauri handlers and the GPUI web host share these request
//! shapes and the neutral session application (list/page/load/create) plus the
//! Agent Runtime SDK turn/mailbox facade (submit/cancel/interaction snapshot).
//! ACP cancellation and worktree/remote execution targets stay on the desktop
//! host; the neutral projection rejects those inputs loudly instead of
//! pretending they work.

use openbitfun_agent_runtime::sdk::{
    AgentDialogTurnExecution, AgentDialogTurnRequest, AgentInputAttachment, AgentRuntime,
    AgentSubmissionSource, AgentTurnCancellationRequest, RuntimeError, SessionEventBackfill,
    SessionInteractionSnapshot,
};
use openbitfun_core::agentic::coordination::{DialogSubmissionPolicy, DialogTriggerSource};
use openbitfun_core::service::session::{DialogTurnData, SessionMetadata};
use openbitfun_services_core::session::page::SessionMetadataPage;
use serde::{Deserialize, Serialize};

use crate::runtime::session_application::{
    DesktopSessionApplication, DesktopSessionCreateConfig, DesktopSessionCreateRequest,
    DesktopSessionScopeRequest, UiSessionMetadataField,
};

fn runtime_error(error: RuntimeError) -> String {
    error.into_message()
}

/// Resolve the session scope the frontend sends: `workspaceId` is authoritative
/// when present; `workspacePath` and the SSH fields are the upgrade-only
/// projection.
fn scope(request: SessionScopeFields) -> DesktopSessionScopeRequest {
    DesktopSessionScopeRequest {
        workspace_id: request
            .workspace_id
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty()),
        workspace_path: request.workspace_path,
        remote_connection_id: request.remote_connection_id,
        remote_ssh_host: request.remote_ssh_host,
    }
}

/// Fields every session-scoped command accepts.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SessionScopeFields {
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub workspace_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_connection_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_ssh_host: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSessionRequest {
    pub session_id: Option<String>,
    pub session_name: String,
    pub agent_type: String,
    pub workspace_path: String,
    pub project_workspace_path: Option<String>,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub remote_connection_id: Option<String>,
    #[serde(default)]
    pub remote_ssh_host: Option<String>,
    pub config: Option<SessionConfigRequest>,
}

/// Frontend session config subset (model + context policy). Unknown fields
/// from newer clients are ignored at this projection boundary.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionConfigRequest {
    pub max_context_tokens: Option<usize>,
    pub auto_compact: Option<bool>,
    pub enable_tools: Option<bool>,
    pub safe_mode: Option<bool>,
    pub max_turns: Option<usize>,
    pub enable_context_compression: Option<bool>,
    pub model_name: Option<String>,
    #[serde(default)]
    pub reasoning_preset: Option<String>,
}

impl From<SessionConfigRequest> for DesktopSessionCreateConfig {
    fn from(request: SessionConfigRequest) -> Self {
        Self {
            max_context_tokens: request.max_context_tokens,
            auto_compact: request.auto_compact,
            enable_tools: request.enable_tools,
            safe_mode: request.safe_mode,
            max_turns: request.max_turns,
            enable_context_compression: request.enable_context_compression,
            model_name: request.model_name,
            reasoning_preset: request.reasoning_preset,
        }
    }
}

impl CreateSessionRequest {
    pub fn into_application_request(self) -> DesktopSessionCreateRequest {
        DesktopSessionCreateRequest {
            session_id: self.session_id,
            session_name: self.session_name,
            agent_type: self.agent_type,
            workspace_path: self.workspace_path,
            project_workspace_path: self.project_workspace_path,
            workspace_id: self.workspace_id,
            remote_connection_id: self.remote_connection_id,
            remote_ssh_host: self.remote_ssh_host,
            config: self.config.map(|config| config.into()),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartDialogTurnRequest {
    pub session_id: String,
    pub user_input: String,
    pub original_user_input: Option<String>,
    pub agent_type: String,
    #[serde(default)]
    pub workspace_id: Option<String>,
    pub workspace_path: Option<String>,
    #[serde(default)]
    pub project_workspace_path: Option<String>,
    pub remote_connection_id: Option<String>,
    pub remote_ssh_host: Option<String>,
    pub turn_id: Option<String>,
    #[serde(default)]
    pub execution: AgentDialogTurnExecution,
    /// Multimodal images are rejected by this host until payload plumbing
    /// lands (r7 M2); the field must parse so a text turn still works.
    #[serde(default)]
    pub image_contexts: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    pub user_message_metadata: Option<serde_json::Value>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartDialogTurnResponse {
    pub success: bool,
    pub message: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelDialogTurnRequest {
    pub session_id: String,
    pub dialog_turn_id: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ListPersistedSessionsPageRequest {
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub workspace_path: String,
    pub limit: usize,
    #[serde(default, alias = "sessionIds")]
    pub session_ids: Option<Vec<String>>,
    #[serde(default)]
    pub query: Option<openbitfun_services_core::session::page::SessionCatalogQuery>,
    #[serde(default)]
    pub refresh_external_discovery: Option<bool>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub remote_connection_id: Option<String>,
    #[serde(default)]
    pub remote_ssh_host: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LoadSessionTurnsRequest {
    pub session_id: String,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub workspace_path: String,
    #[serde(default)]
    pub remote_connection_id: Option<String>,
    #[serde(default)]
    pub remote_ssh_host: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInteractionMailboxRequest {
    pub session_id: String,
}

fn dialog_turn_request(request: StartDialogTurnRequest) -> Result<AgentDialogTurnRequest, String> {
    if request
        .image_contexts
        .as_ref()
        .is_some_and(|images| !images.is_empty())
    {
        return Err("Image input is not supported by this host yet".to_string());
    }
    let metadata = match request.user_message_metadata {
        Some(serde_json::Value::Object(metadata)) => metadata,
        Some(value) => serde_json::Map::from_iter([("raw_metadata".to_string(), value)]),
        None => serde_json::Map::new(),
    };
    Ok(AgentDialogTurnRequest {
        session_id: request.session_id,
        message: request.user_input,
        output_schema: None,
        original_message: request.original_user_input,
        turn_id: request.turn_id,
        execution: request.execution,
        agent_type: request.agent_type,
        workspace_path: request.project_workspace_path.or(request.workspace_path),
        workspace_id: request
            .workspace_id
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty()),
        remote_connection_id: request.remote_connection_id,
        remote_ssh_host: request.remote_ssh_host,
        // The web face is a desktop product surface: same policy source as
        // the Tauri desktop.
        policy: DialogSubmissionPolicy::for_source(DialogTriggerSource::DesktopUi),
        reply_route: None,
        prepended_reminders: Vec::new(),
        attachments: Vec::<AgentInputAttachment>::new(),
        metadata,
    })
}

/// Create one durable session for the requested workspace (`create_session`).
pub async fn create_session(
    application: &DesktopSessionApplication,
    request: CreateSessionRequest,
) -> Result<openbitfun_agent_runtime::sdk::AgentSessionCreateResult, String> {
    application
        .create_session(request.into_application_request())
        .await
        .map_err(|error| error.to_string())
}

/// Load one persisted session into the coordinator when it is not in memory
/// (`ensure_coordinator_session`). Same remote→local scope mapping as the
/// desktop `restore_session` path.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnsureCoordinatorSessionRequest {
    pub session_id: String,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub workspace_path: String,
    #[serde(default)]
    pub remote_connection_id: Option<String>,
    #[serde(default)]
    pub remote_ssh_host: Option<String>,
    #[serde(default)]
    pub include_internal: bool,
}

pub async fn ensure_coordinator_session(
    application: &DesktopSessionApplication,
    request: EnsureCoordinatorSessionRequest,
) -> Result<(), String> {
    let session_id = request.session_id.trim();
    if session_id.is_empty() {
        return Err("session_id is required".to_string());
    }
    application
        .ensure_session_loaded(
            scope(SessionScopeFields {
                workspace_id: request.workspace_id,
                workspace_path: request.workspace_path,
                remote_connection_id: request.remote_connection_id,
                remote_ssh_host: request.remote_ssh_host,
            }),
            session_id,
            request.include_internal,
        )
        .await
        .map_err(|error| error.to_string())
}

/// Persist one completed dialog turn (`save_session_turn`). The page sends the
/// turn payload in snake_case (the desktop wire shape for this command).
#[derive(Debug, Clone, Deserialize)]
pub struct SaveSessionTurnRequest {
    pub turn_data: DialogTurnData,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub workspace_path: String,
    #[serde(default)]
    pub remote_connection_id: Option<String>,
    #[serde(default)]
    pub remote_ssh_host: Option<String>,
}

pub async fn save_session_turn(
    application: &DesktopSessionApplication,
    request: SaveSessionTurnRequest,
) -> Result<(), String> {
    application
        .save_session_turn(
            scope(SessionScopeFields {
                workspace_id: request.workspace_id,
                workspace_path: request.workspace_path,
                remote_connection_id: request.remote_connection_id,
                remote_ssh_host: request.remote_ssh_host,
            }),
            &request.turn_data,
        )
        .await
        .map_err(|error| format!("Failed to save session turn: {error}"))
}

/// Persist selected UI metadata fields for one session (`save_session_metadata`).
#[derive(Debug, Clone, Deserialize)]
pub struct SaveSessionMetadataRequest {
    pub metadata: SessionMetadata,
    pub fields: Vec<UiSessionMetadataField>,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub workspace_path: String,
    #[serde(default)]
    pub remote_connection_id: Option<String>,
    #[serde(default)]
    pub remote_ssh_host: Option<String>,
}

pub async fn save_session_metadata(
    application: &DesktopSessionApplication,
    request: SaveSessionMetadataRequest,
) -> Result<(), String> {
    application
        .save_ui_metadata(
            scope(SessionScopeFields {
                workspace_id: request.workspace_id,
                workspace_path: request.workspace_path,
                remote_connection_id: request.remote_connection_id,
                remote_ssh_host: request.remote_ssh_host,
            }),
            request.metadata,
            request.fields,
        )
        .await
        .map_err(|error| format!("Failed to save session metadata: {error}"))
}

/// Bump one session's persisted activity timestamp (`touch_session_activity`).
#[derive(Debug, Clone, Deserialize)]
pub struct TouchSessionActivityRequest {
    pub session_id: String,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub workspace_path: String,
    #[serde(default)]
    pub remote_connection_id: Option<String>,
    #[serde(default)]
    pub remote_ssh_host: Option<String>,
}

pub async fn touch_session_activity(
    application: &DesktopSessionApplication,
    request: TouchSessionActivityRequest,
) -> Result<(), String> {
    application
        .touch_session(
            scope(SessionScopeFields {
                workspace_id: request.workspace_id,
                workspace_path: request.workspace_path,
                remote_connection_id: request.remote_connection_id,
                remote_ssh_host: request.remote_ssh_host,
            }),
            &request.session_id,
        )
        .await
        .map_err(|error| format!("Failed to update session activity: {error}"))
}

/// Read one persisted session's metadata (`load_persisted_session_metadata`).
#[derive(Debug, Clone, Deserialize)]
pub struct LoadPersistedSessionMetadataRequest {
    pub session_id: String,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub workspace_path: String,
    #[serde(default)]
    pub remote_connection_id: Option<String>,
    #[serde(default)]
    pub remote_ssh_host: Option<String>,
}

pub async fn load_persisted_session_metadata(
    application: &DesktopSessionApplication,
    request: LoadPersistedSessionMetadataRequest,
) -> Result<Option<SessionMetadata>, String> {
    application
        .load_session_metadata(
            scope(SessionScopeFields {
                workspace_id: request.workspace_id,
                workspace_path: request.workspace_path,
                remote_connection_id: request.remote_connection_id,
                remote_ssh_host: request.remote_ssh_host,
            }),
            &request.session_id,
        )
        .await
        .map_err(|error| format!("Failed to load persisted session metadata: {error}"))
}

/// Submit one dialog turn (`start_dialog_turn`). The reply streams through the
/// host's event pump; this call only acknowledges the submission.
pub async fn start_dialog_turn(
    runtime: &AgentRuntime,
    request: StartDialogTurnRequest,
) -> Result<StartDialogTurnResponse, String> {
    let runtime_request = dialog_turn_request(request)?;
    runtime
        .submit_dialog_turn(runtime_request)
        .await
        .map_err(|error| format!("Failed to start dialog turn: {}", runtime_error(error)))?;
    Ok(StartDialogTurnResponse {
        success: true,
        message: "Dialog turn started".to_string(),
    })
}

/// Cancel one running dialog turn (`cancel_dialog_turn`).
pub async fn cancel_dialog_turn(
    runtime: &AgentRuntime,
    request: CancelDialogTurnRequest,
) -> Result<(), String> {
    runtime
        .cancel_turn(AgentTurnCancellationRequest {
            session_id: request.session_id.clone(),
            turn_id: Some(request.dialog_turn_id.clone()),
            source: Some(AgentSubmissionSource::DesktopUi),
            requester_session_id: None,
            reason: None,
            wait_timeout_ms: None,
            cancel_descendants: true,
        })
        .await
        .map(|_| ())
        .map_err(|error| format!("Failed to cancel dialog turn: {}", runtime_error(error)))
}

/// Persisted session page (`list_persisted_sessions_page`).
pub async fn list_persisted_sessions_page(
    application: &DesktopSessionApplication,
    request: ListPersistedSessionsPageRequest,
) -> Result<SessionMetadataPage, String> {
    application
        .list_persisted_sessions_page(
            scope(SessionScopeFields {
                workspace_id: request.workspace_id,
                workspace_path: request.workspace_path,
                remote_connection_id: request.remote_connection_id,
                remote_ssh_host: request.remote_ssh_host,
            }),
            request.cursor.as_deref(),
            request.limit,
            request.session_ids.as_deref(),
            request.query.as_ref(),
            request.refresh_external_discovery.unwrap_or(false),
        )
        .await
        .map_err(|error| format!("Failed to list persisted session page: {error}"))
}

/// Persisted session list (`list_persisted_sessions`).
pub async fn list_persisted_sessions(
    application: &DesktopSessionApplication,
    request: SessionScopeFields,
) -> Result<Vec<SessionMetadata>, String> {
    application
        .list_persisted_sessions(scope(request))
        .await
        .map_err(|error| format!("Failed to list persisted sessions: {error}"))
}

/// Session selector request fields shared by the permission-mode and model
/// target reads (the frontend sends camelCase; the scope fields are the
/// upgrade-only projection).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSelectorRequest {
    pub session_id: String,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub workspace_path: Option<String>,
    #[serde(default)]
    pub remote_connection_id: Option<String>,
    #[serde(default)]
    pub remote_ssh_host: Option<String>,
    #[serde(default)]
    pub include_internal: bool,
}

impl SessionSelectorRequest {
    fn scope(&self) -> DesktopSessionScopeRequest {
        DesktopSessionScopeRequest {
            workspace_id: self
                .workspace_id
                .clone()
                .map(|id| id.trim().to_string())
                .filter(|id| !id.is_empty()),
            workspace_path: self.workspace_path.clone().unwrap_or_default(),
            remote_connection_id: self.remote_connection_id.clone(),
            remote_ssh_host: self.remote_ssh_host.clone(),
        }
    }
}

/// Session permission-mode projection (`get_session_permission_mode`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionPermissionModeResponse {
    /// The session's own selection, or `null` when it follows the default.
    pub mode: Option<openbitfun_runtime_ports::PermissionMode>,
    /// Ephemeral override for the requested active turn, when one exists.
    pub turn_mode: Option<openbitfun_runtime_ports::PermissionMode>,
    pub active_turn_id: Option<String>,
}

/// Request for `get_session_permission_mode`; `turnId` is optional.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetSessionPermissionModeRequest {
    #[serde(flatten)]
    pub selector: SessionSelectorRequest,
    #[serde(default)]
    pub turn_id: Option<String>,
}

/// Read one session's permission-mode selection (session value plus the
/// ephemeral active-turn override). Served from the persisted header and the
/// shared runtime owners, matching the desktop contract.
pub async fn get_session_permission_mode(
    application: &DesktopSessionApplication,
    request: GetSessionPermissionModeRequest,
) -> Result<SessionPermissionModeResponse, String> {
    let session_id = request.selector.session_id.trim().to_string();
    if session_id.is_empty() {
        return Err("session_id is required".to_string());
    }
    let session = application
        .read_session_header(
            request.selector.scope(),
            &session_id,
            request.selector.include_internal,
        )
        .await
        .map_err(|error| error.to_string())?;
    let requested_turn_id = request
        .turn_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let active_turn_id = requested_turn_id.and_then(|turn_id| {
        matches!(
            &session.state,
            openbitfun_core::agentic::core::SessionState::Processing { current_turn_id, .. }
                if current_turn_id == turn_id
        )
        .then(|| turn_id.to_string())
    });
    Ok(SessionPermissionModeResponse {
        mode: session.config.permission_mode,
        turn_mode: active_turn_id.as_deref().and_then(|turn_id| {
            application
                .compatibility()
                .active_turn_permission_mode(&session_id, turn_id)
        }),
        active_turn_id,
    })
}

/// Read one session's model target (`get_session_model_target`).
pub async fn get_session_model_target(
    application: &DesktopSessionApplication,
    request: SessionSelectorRequest,
) -> Result<openbitfun_core_types::model_pool::SessionModelTarget, String> {
    let session = application
        .read_session_header(
            request.scope(),
            &request.session_id,
            request.include_internal,
        )
        .await
        .map_err(|error| error.to_string())?;
    Ok(openbitfun_core::agentic::session::session_model_target(
        session,
    ))
}

/// Queue control (`manage_dialog_queue`): the request/snapshot types are the
/// runtime-port contracts, so this is a straight passthrough.
pub async fn manage_dialog_queue(
    runtime: &AgentRuntime,
    request: openbitfun_runtime_ports::DialogQueueRequest,
) -> Result<openbitfun_runtime_ports::DialogQueueSnapshot, String> {
    runtime
        .manage_dialog_queue(request)
        .await
        .map_err(runtime_error)
}

/// Session transcript (`load_session_turns`).
pub async fn load_session_turns(
    application: &DesktopSessionApplication,
    request: LoadSessionTurnsRequest,
) -> Result<Vec<DialogTurnData>, String> {
    application
        .load_session_turns(
            scope(SessionScopeFields {
                workspace_id: request.workspace_id,
                workspace_path: request.workspace_path,
                remote_connection_id: request.remote_connection_id,
                remote_ssh_host: request.remote_ssh_host,
            }),
            &request.session_id,
            request.limit,
        )
        .await
        .map_err(|error| format!("Failed to load session turns: {error}"))
}

/// Blocking-interaction mailbox snapshot
/// (`get_session_interaction_mailbox`): pending permissions and user questions
/// for one session, served from the shared runtime owners.
pub fn session_interaction_mailbox(
    runtime: &AgentRuntime,
    request: SessionInteractionMailboxRequest,
) -> Result<SessionInteractionSnapshot, String> {
    Ok(runtime.session_interaction_snapshot(&request.session_id))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadSessionEventBackfillRequest {
    pub session_id: String,
    pub stream_id: String,
    #[serde(default)]
    pub cursor: u64,
}

/// One projected frontend event in the backfill answer (the same shape the
/// live event pump dispatches).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontendProjectedAgenticEvent {
    pub event_name: String,
    pub payload: serde_json::Value,
}

/// Incremental catch-up answer; `snapshotRequired` means the journal cannot
/// prove contiguity from the client's cursor.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum FrontendSessionEventBackfill {
    Delta {
        stream_id: String,
        cursor: u64,
        events: Vec<FrontendProjectedAgenticEvent>,
        /// Replaying events rebuilds a blocking interaction's card; only the
        /// mailbox makes it answerable.
        interaction_snapshot: SessionInteractionSnapshot,
    },
    SnapshotRequired,
}

/// Serve everything a client missed after the cursor it already applied
/// (`load_session_event_backfill`). Workspace-agnostic: the journal belongs to
/// the runtime host, not to a workspace filesystem.
pub fn load_session_event_backfill(
    application: &DesktopSessionApplication,
    request: LoadSessionEventBackfillRequest,
) -> FrontendSessionEventBackfill {
    let interaction_snapshot = application.session_interaction_snapshot(&request.session_id);
    match application.session_events_since(&request.session_id, &request.stream_id, request.cursor)
    {
        Some(SessionEventBackfill::Delta {
            stream_id,
            cursor,
            events,
        }) => FrontendSessionEventBackfill::Delta {
            stream_id,
            cursor,
            interaction_snapshot,
            events: events
                .into_iter()
                .filter_map(openbitfun_events::project_agentic_frontend_event)
                .map(|event| FrontendProjectedAgenticEvent {
                    event_name: event.event_name,
                    payload: event.payload,
                })
                .collect(),
        },
        Some(SessionEventBackfill::SnapshotRequired) | None => {
            FrontendSessionEventBackfill::SnapshotRequired
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn start_turn_accepts_the_frontend_wire_shape() {
        let request: StartDialogTurnRequest = serde_json::from_value(json!({
            "sessionId": "s-1",
            "userInput": "hello",
            "agentType": "agent",
            "workspaceId": "ws-1",
            "workspacePath": "/tmp/project",
            "execution": { "kind": "standard" },
            "userMessageMetadata": { "source": "web" }
        }))
        .expect("deserializes");
        let runtime_request = dialog_turn_request(request).expect("converts");
        assert_eq!(runtime_request.session_id, "s-1");
        assert_eq!(runtime_request.message, "hello");
        assert_eq!(runtime_request.workspace_id.as_deref(), Some("ws-1"));
        assert_eq!(runtime_request.metadata.get("source").unwrap(), "web");
    }

    #[test]
    fn image_contexts_are_rejected_loudly() {
        let request: StartDialogTurnRequest = serde_json::from_value(json!({
            "sessionId": "s-1",
            "userInput": "look",
            "agentType": "agent",
            "imageContexts": [{ "id": "img-1" }]
        }))
        .expect("deserializes");
        let error = dialog_turn_request(request).expect_err("unsupported");
        assert!(error.contains("Image input"), "{error}");
    }

    #[test]
    fn cancel_turn_accepts_the_frontend_camel_case_shape() {
        let request: CancelDialogTurnRequest = serde_json::from_value(json!({
            "sessionId": "s-1",
            "dialogTurnId": "t-1"
        }))
        .expect("deserializes");
        assert_eq!(request.session_id, "s-1");
        assert_eq!(request.dialog_turn_id, "t-1");
    }

    #[test]
    fn scope_prefers_the_workspace_id() {
        let resolved = scope(SessionScopeFields {
            workspace_id: Some("  ws-1 ".to_string()),
            workspace_path: "/tmp/project".to_string(),
            remote_connection_id: None,
            remote_ssh_host: None,
        });
        assert_eq!(resolved.workspace_id.as_deref(), Some("ws-1"));
        assert_eq!(resolved.workspace_path, "/tmp/project");
    }

    #[test]
    fn session_list_page_accepts_snake_scope_and_camel_alias() {
        let request: ListPersistedSessionsPageRequest = serde_json::from_value(json!({
            "workspace_id": "ws-1",
            "workspace_path": "",
            "limit": 20,
            "sessionIds": ["s-1"]
        }))
        .expect("deserializes");
        assert_eq!(request.workspace_id.as_deref(), Some("ws-1"));
        assert_eq!(
            request.session_ids.as_deref(),
            Some(&["s-1".to_string()][..])
        );
    }
}
