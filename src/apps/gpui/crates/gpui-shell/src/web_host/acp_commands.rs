//! r7-webview T15: the ACP command domain for the web face.
//!
//! `AcpClientService` is an interface-layer client (`openbitfun-acp`), so its
//! command bodies cannot ride on the neutral product-commands crate (assembly
//! may not depend on the interfaces layer). The shell already owns the service
//! for its native ACP page; this module projects the desktop command surface
//! onto the same service and delivers the dialog stream through the web-face
//! hop with the desktop event names and payloads. ACP permission requests ride
//! the process-wide backend-event bus, which the shell emitter forwards into
//! the same hop.

use openbitfun_acp::client::AcpClientService;
use openbitfun_acp::client::{
    AcpAvailableCommand, AcpClientInfo, AcpClientPermissionResponse, AcpClientRequirementProbe,
    AcpClientStreamEvent, AcpSessionOptions, CreateAcpFlowSessionRecordResponse,
    SetAcpSessionConfigOptionRequest, SetAcpSessionModelRequest,
    SubmitAcpPermissionResponseRequest,
};
use openbitfun_core::agentic::image_analysis::ImageContextData;
use openbitfun_core::service::workspace::WorkspaceInfo;
use openbitfun_runtime_ports::SessionStorePort;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;

use super::commands::block_on;
use super::event_pump::push_frontend_event;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpClientIdRequest {
    pub client_id: String,
    #[serde(default)]
    pub remote_connection_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateAcpFlowSessionRequest {
    pub client_id: String,
    #[serde(default)]
    pub session_name: Option<String>,
    /// Workspace identity; authoritative when present.
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Legacy execution root for pre-ID clients; the record's root is used otherwise.
    #[serde(default)]
    pub workspace_path: String,
    #[serde(default)]
    pub remote_connection_id: Option<String>,
    #[serde(default)]
    pub remote_ssh_host: Option<String>,
}

pub type CreateAcpFlowSessionResponse = CreateAcpFlowSessionRecordResponse;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartAcpDialogTurnRequest {
    pub session_id: String,
    pub client_id: String,
    pub user_input: String,
    #[serde(default)]
    pub original_user_input: Option<String>,
    #[serde(default)]
    pub image_contexts: Option<Vec<ImageContextData>>,
    #[serde(default)]
    pub user_message_metadata: Option<Value>,
    pub turn_id: String,
    /// Workspace identity; authoritative when present.
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub workspace_path: Option<String>,
    #[serde(default)]
    pub remote_connection_id: Option<String>,
    #[serde(default)]
    pub remote_ssh_host: Option<String>,
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelAcpDialogTurnRequest {
    pub session_id: String,
    pub client_id: String,
    #[serde(default)]
    pub turn_id: Option<String>,
    /// Workspace identity; authoritative when present.
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub workspace_path: Option<String>,
    #[serde(default)]
    pub remote_connection_id: Option<String>,
    #[serde(default)]
    pub remote_ssh_host: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetAcpSessionOptionsRequest {
    #[serde(default)]
    pub observe_only: bool,
    pub session_id: String,
    pub client_id: String,
    /// Workspace identity; authoritative when present.
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub workspace_path: Option<String>,
    #[serde(default)]
    pub remote_connection_id: Option<String>,
    #[serde(default)]
    pub remote_ssh_host: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ProbeAcpClientRequirementsRequest {
    #[serde(default)]
    pub remote_connection_id: Option<String>,
    #[serde(default)]
    pub force_refresh: bool,
}

/// Workspace facts an ACP session command executes against, derived from the
/// authoritative workspace record rather than from caller-supplied paths.
struct AcpWorkspaceScope {
    workspace_id: String,
    /// Execution root handed to the ACP client as its cwd (IO operand).
    workspace_path: String,
    remote_connection_id: Option<String>,
    remote_ssh_host: Option<String>,
    session_storage_path: PathBuf,
}

impl AcpWorkspaceScope {
    async fn from_workspace(workspace: WorkspaceInfo) -> Result<Self, String> {
        let session_storage_path =
            openbitfun_core::agentic::session::CoreSessionStorePort::default()
                .resolve_workspace_storage(&workspace.id)
                .await
                .map(|resolution| resolution.effective_storage_path)
                .map_err(|error| error.to_string())?;
        let remote_ssh_host = workspace
            .metadata
            .get("sshHost")
            .and_then(|host| host.as_str())
            .map(str::to_string);
        Ok(Self {
            remote_connection_id: workspace.remote_ssh_connection_id().map(str::to_string),
            remote_ssh_host,
            workspace_path: workspace.root_path.to_string_lossy().into_owned(),
            workspace_id: workspace.id,
            session_storage_path,
        })
    }
}

fn require_service() -> Result<Arc<AcpClientService>, String> {
    crate::acp::acp_client_service().ok_or_else(|| "ACP client service not initialized".to_string())
}

async fn resolve_acp_workspace_scope(
    workspace_id: Option<&str>,
    workspace_path: Option<&str>,
    remote_connection_id: Option<&str>,
    remote_ssh_host: Option<&str>,
) -> Result<AcpWorkspaceScope, String> {
    let context = super::commands::require_context()?;
    let workspace_id = workspace_id.map(str::trim).filter(|id| !id.is_empty());
    let workspace = match workspace_id {
        Some(id) => context
            .workspace_service
            .require_workspace(id)
            .await
            .map_err(|error| error.to_string())?,
        None => {
            let path = workspace_path
                .map(str::trim)
                .filter(|path| !path.is_empty())
                .ok_or_else(|| "workspace_id is required for ACP session commands".to_string())?;
            context
                .workspace_service
                .resolve_legacy_workspace_reference(
                    None,
                    path,
                    remote_connection_id,
                    remote_ssh_host,
                )
                .await
                .map_err(|error| error.to_string())?
                .ok_or_else(|| "Workspace ID is unavailable".to_string())?
        }
    };
    AcpWorkspaceScope::from_workspace(workspace).await
}

async fn resolve_optional_acp_workspace_scope(
    workspace_id: Option<&str>,
    workspace_path: Option<&str>,
    remote_connection_id: Option<&str>,
    remote_ssh_host: Option<&str>,
) -> Result<Option<AcpWorkspaceScope>, String> {
    let has_id = workspace_id.map(str::trim).is_some_and(|id| !id.is_empty());
    let has_path = workspace_path
        .map(str::trim)
        .is_some_and(|path| !path.is_empty());
    if !has_id && !has_path {
        return Ok(None);
    }
    resolve_acp_workspace_scope(
        workspace_id,
        workspace_path,
        remote_connection_id,
        remote_ssh_host,
    )
    .await
    .map(Some)
}

/// The dialog-stream emitter: records each event into the ACP session log
/// (restore evidence) and publishes it through the web-face hop under the
/// desktop event name.
struct AcpWebEventEmitter {
    service: Arc<AcpClientService>,
}

impl AcpWebEventEmitter {
    fn new(service: Arc<AcpClientService>) -> Self {
        Self { service }
    }

    fn emit(
        &self,
        name: &str,
        mut payload: Value,
    ) -> Result<(), openbitfun_core::util::errors::OpenBitFunError> {
        use openbitfun_core::util::errors::OpenBitFunError;
        self.service
            .record_dialog_event(name, &mut payload)
            .map_err(OpenBitFunError::service)?;
        self.publish(name, payload)
    }

    fn publish(
        &self,
        name: &str,
        payload: Value,
    ) -> Result<(), openbitfun_core::util::errors::OpenBitFunError> {
        use openbitfun_core::util::errors::OpenBitFunError;
        if push_frontend_event(name, payload) {
            Ok(())
        } else {
            Err(OpenBitFunError::service("ACP event delivery stopped"))
        }
    }
}

fn emit_acp_model_round_completed(
    emitter: &AcpWebEventEmitter,
    session_id: &str,
    turn_id: &str,
    round_id: String,
    has_tool_calls: bool,
) -> Result<(), openbitfun_core::util::errors::OpenBitFunError> {
    emitter.emit(
        "agentic://model-round-completed",
        serde_json::json!({
            "sessionId": session_id,
            "turnId": turn_id,
            "roundId": round_id,
            "hasToolCalls": has_tool_calls,
        }),
    )
}

fn parse<T: serde::de::DeserializeOwned>(cmd: &str, args: &Value) -> Result<T, String> {
    serde_json::from_value(args.clone()).map_err(|error| format!("{cmd}: invalid request: {error}"))
}

fn request(args: &Value) -> &Value {
    match args.get("request") {
        Some(value) if !value.is_null() => value,
        _ => args,
    }
}

fn to_json<T: Serialize>(cmd: &str, value: T) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|error| format!("{cmd}: serialization failed: {error}"))
}

/// Dispatch one ACP command. `None` = not an ACP command (the caller falls
/// through to its remaining table); `Some(Err)` = handled failure.
pub(crate) fn dispatch(cmd: &str, args: &Value) -> Option<Result<Value, String>> {
    match cmd {
        "initialize_acp_clients" => Some(initialize_acp_clients()),
        "get_acp_clients" => Some(get_acp_clients()),
        "probe_acp_client_requirements" => Some(probe_acp_client_requirements(args)),
        "predownload_acp_client_adapter" => Some(predownload_acp_client_adapter(args)),
        "install_acp_client_cli" => Some(install_acp_client_cli(args)),
        "stop_acp_client" => Some(stop_acp_client(args)),
        "load_acp_json_config" => Some(load_acp_json_config()),
        "save_acp_json_config" => Some(save_acp_json_config(args)),
        "submit_acp_permission_response" => Some(submit_acp_permission_response(args)),
        "create_acp_flow_session" => Some(create_acp_flow_session(args)),
        "start_acp_dialog_turn" => Some(start_acp_dialog_turn(args)),
        "cancel_acp_dialog_turn" => Some(cancel_acp_dialog_turn(args)),
        "get_acp_session_options" => Some(get_acp_session_options(args)),
        "get_acp_session_commands" => Some(get_acp_session_commands(args)),
        "set_acp_session_model" => Some(set_acp_session_model(args)),
        "set_acp_session_config_option" => Some(set_acp_session_config_option(args)),
        _ => None,
    }
}

fn initialize_acp_clients() -> Result<Value, String> {
    let service = require_service()?;
    block_on(service.initialize_all())??;
    Ok(Value::Null)
}

fn get_acp_clients() -> Result<Value, String> {
    let service = require_service()?;
    let clients: Vec<AcpClientInfo> = block_on(service.list_clients())??;
    to_json("get_acp_clients", clients)
}

fn probe_acp_client_requirements(args: &Value) -> Result<Value, String> {
    let request: ProbeAcpClientRequirementsRequest =
        parse("probe_acp_client_requirements", request(args))?;
    let service = require_service()?;
    let probes: Vec<AcpClientRequirementProbe> = block_on(service.probe_client_requirements(
        request.remote_connection_id.as_deref(),
        request.force_refresh,
    ))??;
    to_json("probe_acp_client_requirements", probes)
}

fn predownload_acp_client_adapter(args: &Value) -> Result<Value, String> {
    let request: AcpClientIdRequest = parse("predownload_acp_client_adapter", request(args))?;
    let service = require_service()?;
    block_on(service.predownload_client_adapter(&request.client_id))??;
    Ok(Value::Null)
}

fn install_acp_client_cli(args: &Value) -> Result<Value, String> {
    let request: AcpClientIdRequest = parse("install_acp_client_cli", request(args))?;
    let service = require_service()?;
    block_on(
        service.install_client_cli(&request.client_id, request.remote_connection_id.as_deref()),
    )??;
    Ok(Value::Null)
}

fn stop_acp_client(args: &Value) -> Result<Value, String> {
    let request: AcpClientIdRequest = parse("stop_acp_client", request(args))?;
    let service = require_service()?;
    block_on(service.stop_client(&request.client_id))??;
    Ok(Value::Null)
}

fn load_acp_json_config() -> Result<Value, String> {
    let service = require_service()?;
    let json: String = block_on(service.load_json_config())??;
    to_json("load_acp_json_config", json)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveAcpJsonConfigArgs {
    json_config: String,
}

fn save_acp_json_config(args: &Value) -> Result<Value, String> {
    let request: SaveAcpJsonConfigArgs = parse("save_acp_json_config", request(args))?;
    let service = require_service()?;
    block_on(service.save_json_config(&request.json_config))??;
    Ok(Value::Null)
}

fn submit_acp_permission_response(args: &Value) -> Result<Value, String> {
    let request: SubmitAcpPermissionResponseRequest =
        parse("submit_acp_permission_response", request(args))?;
    let service = require_service()?;
    let response: AcpClientPermissionResponse =
        block_on(service.submit_permission_response(request))??;
    to_json("submit_acp_permission_response", response)
}

fn create_acp_flow_session(args: &Value) -> Result<Value, String> {
    let request: CreateAcpFlowSessionRequest = parse("create_acp_flow_session", request(args))?;
    let service = require_service()?;
    let response: CreateAcpFlowSessionResponse = block_on(async {
        let scope = resolve_acp_workspace_scope(
            request.workspace_id.as_deref(),
            Some(&request.workspace_path),
            request.remote_connection_id.as_deref(),
            request.remote_ssh_host.as_deref(),
        )
        .await?;
        let response = service
            .create_flow_session_record(
                &scope.session_storage_path,
                &scope.workspace_id,
                &scope.workspace_path,
                &request.client_id,
                request.session_name,
            )
            .await
            .map_err(|e| e.to_string())?;
        if let Err(error) = service
            .start_client_for_session(
                &request.client_id,
                &response.session_id,
                Some(&scope.workspace_path),
                scope.remote_connection_id.as_deref(),
            )
            .await
        {
            if let Err(cleanup_error) = service
                .delete_flow_session_record(&scope.session_storage_path, &response.session_id)
                .await
            {
                tracing::warn!(
                    "Failed to delete ACP session record after client start failure: session_id={}, error={}",
                    response.session_id,
                    cleanup_error
                );
            }
            return Err(error.to_string());
        }

        let payload = serde_json::json!({
            "sessionId": response.session_id.clone(),
            "sessionName": response.session_name.clone(),
            "agentType": response.agent_type.clone(),
            "workspaceId": scope.workspace_id,
            "workspacePath": scope.workspace_path,
            "remoteConnectionId": scope.remote_connection_id,
            "remoteSshHost": scope.remote_ssh_host,
        });
        if !push_frontend_event("agentic://session-created", payload) {
            tracing::warn!("ACP session-created event dropped: the web face hop is not wired");
        }
        Ok::<_, String>(response)
    })??;
    to_json("create_acp_flow_session", response)
}

fn start_acp_dialog_turn(args: &Value) -> Result<Value, String> {
    let request: StartAcpDialogTurnRequest = parse("start_acp_dialog_turn", request(args))?;
    let service = require_service()?;
    block_on(async move {
        let session_id = request.session_id.clone();
        let turn_id = request.turn_id.clone();
        let client_id = request.client_id.clone();
        let user_input = request.user_input.clone();
        let original_user_input = request
            .original_user_input
            .clone()
            .unwrap_or_else(|| request.user_input.clone());
        let scope = resolve_optional_acp_workspace_scope(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
            request.remote_connection_id.as_deref(),
            request.remote_ssh_host.as_deref(),
        )
        .await?;
        let (workspace_path, remote_connection_id, session_storage_path) = match scope {
            Some(scope) => (
                Some(scope.workspace_path),
                scope.remote_connection_id,
                Some(scope.session_storage_path),
            ),
            None => (None, None, None),
        };

        let mut user_metadata = request.user_message_metadata;
        if let Some(images) = request.image_contexts.filter(|images| !images.is_empty()) {
            let mut fields = match user_metadata {
                Some(Value::Object(metadata)) => metadata,
                Some(metadata) => {
                    serde_json::Map::from_iter([("raw_metadata".to_string(), metadata)])
                }
                None => serde_json::Map::new(),
            };
            fields.entry("images").or_insert_with(|| {
                let images = images.into_iter().map(|image| {
                    let name = image
                        .metadata
                        .as_ref()
                        .and_then(|metadata| metadata.get("name"))
                        .and_then(Value::as_str);
                    serde_json::json!({
                        "id": image.id,
                        "name": name,
                        "mime_type": image.mime_type,
                        "image_path": image.image_path,
                        "data_url": image.data_url,
                    })
                });
                Value::Array(images.collect())
            });
            fields
                .entry("original_text")
                .or_insert_with(|| original_user_input.clone().into());
            user_metadata = Some(fields.into());
        }
        let Some(start) = service
            .admit_dialog_turn(
                &session_id,
                &turn_id,
                &client_id,
                &user_input,
                &original_user_input,
                user_metadata,
                session_storage_path.as_deref(),
            )
            .await?
        else {
            return Ok::<Value, String>(Value::Null);
        };
        let emitter = Arc::new(AcpWebEventEmitter::new(service.clone()));
        let start = serde_json::to_value(start).map_err(|error| error.to_string())?;
        emitter
            .publish("agentic://dialog-turn-started", start)
            .map_err(|e| e.to_string())?;

        let timeout_seconds = request.timeout_seconds;
        tokio::spawn(async move {
            let mut current_round_id: Option<String> = None;
            let mut current_round_has_tool_calls = false;
            let mut terminal = None;
            let result = service
                .prompt_agent_stream(
                    &client_id,
                    user_input,
                    workspace_path,
                    remote_connection_id,
                    session_id.clone(),
                    Some(&turn_id),
                    session_storage_path.clone(),
                    timeout_seconds,
                    |event| {
                        match event {
                            AcpClientStreamEvent::ModelRoundStarted {
                                round_id,
                                round_index,
                                disable_explore_grouping,
                            } => {
                                if let Some(previous_round_id) = current_round_id.take() {
                                    emit_acp_model_round_completed(
                                        &emitter,
                                        &session_id,
                                        &turn_id,
                                        previous_round_id,
                                        current_round_has_tool_calls,
                                    )?;
                                }
                                current_round_id = Some(round_id.clone());
                                current_round_has_tool_calls = false;
                                emitter
                                    .emit(
                                        "agentic://model-round-started",
                                        serde_json::json!({
                                            "sessionId": session_id,
                                            "turnId": turn_id,
                                            "roundId": round_id,
                                            "roundIndex": round_index,
                                            "renderHints": {
                                                "disableExploreGrouping": disable_explore_grouping,
                                            },
                                            "subagentParentInfo": null,
                                        }),
                                    )
                                    .map_err(|e| {
                                        openbitfun_core::util::errors::OpenBitFunError::service(
                                            e.to_string(),
                                        )
                                    })?;
                            }
                            AcpClientStreamEvent::AgentText(text) => {
                                let round_id = current_round_id.clone().ok_or_else(|| {
                                    openbitfun_core::util::errors::OpenBitFunError::service(
                                        "ACP text arrived before model round start".to_string(),
                                    )
                                })?;
                                emitter
                                    .emit(
                                        "agentic://text-chunk",
                                        serde_json::json!({
                                            "sessionId": session_id,
                                            "turnId": turn_id,
                                            "roundId": round_id,
                                            "text": text,
                                            "subagentParentInfo": null,
                                        }),
                                    )
                                    .map_err(|e| {
                                        openbitfun_core::util::errors::OpenBitFunError::service(
                                            e.to_string(),
                                        )
                                    })?;
                            }
                            AcpClientStreamEvent::AgentThought(text) => {
                                let round_id = current_round_id.clone().ok_or_else(|| {
                                    openbitfun_core::util::errors::OpenBitFunError::service(
                                        "ACP thought arrived before model round start".to_string(),
                                    )
                                })?;
                                emitter
                                    .emit(
                                        "agentic://text-chunk",
                                        serde_json::json!({
                                            "sessionId": session_id,
                                            "turnId": turn_id,
                                            "roundId": round_id,
                                            "text": text,
                                            "contentType": "thinking",
                                            "isThinkingEnd": false,
                                            "subagentParentInfo": null,
                                        }),
                                    )
                                    .map_err(|e| {
                                        openbitfun_core::util::errors::OpenBitFunError::service(
                                            e.to_string(),
                                        )
                                    })?;
                            }
                            AcpClientStreamEvent::ToolEvent(tool_event) => {
                                let round_id = current_round_id.clone().ok_or_else(|| {
                                    openbitfun_core::util::errors::OpenBitFunError::service(
                                        "ACP tool event arrived before model round start"
                                            .to_string(),
                                    )
                                })?;
                                current_round_has_tool_calls = true;
                                emitter
                                    .emit(
                                        "agentic://tool-event",
                                        serde_json::json!({
                                            "sessionId": session_id,
                                            "turnId": turn_id,
                                            "roundId": round_id,
                                            "toolEvent": tool_event,
                                            "subagentParentInfo": null,
                                        }),
                                    )
                                    .map_err(|e| {
                                        openbitfun_core::util::errors::OpenBitFunError::service(
                                            e.to_string(),
                                        )
                                    })?;
                            }
                            AcpClientStreamEvent::ContextUsageUpdated(usage) => {
                                emitter
                                    .emit(
                                        "agentic://acp-context-usage-updated",
                                        serde_json::json!({
                                            "sessionId": session_id,
                                            "turnId": turn_id,
                                            "clientId": client_id,
                                            "used": usage.used,
                                            "size": usage.size,
                                            "cost": usage.cost,
                                            "subagentParentInfo": null,
                                        }),
                                    )
                                    .map_err(|e| {
                                        openbitfun_core::util::errors::OpenBitFunError::service(
                                            e.to_string(),
                                        )
                                    })?;
                            }
                            AcpClientStreamEvent::AvailableCommandsUpdated(commands) => {
                                emitter
                                    .emit(
                                        "agentic://acp-available-commands-updated",
                                        serde_json::json!({
                                            "sessionId": session_id,
                                            "clientId": client_id,
                                            "commands": commands,
                                        }),
                                    )
                                    .map_err(|e| {
                                        openbitfun_core::util::errors::OpenBitFunError::service(
                                            e.to_string(),
                                        )
                                    })?;
                            }
                            AcpClientStreamEvent::PlanUpdated(entries) => {
                                emitter
                                    .emit(
                                        "agentic://acp-plan-updated",
                                        serde_json::json!({
                                            "sessionId": session_id,
                                            "turnId": turn_id,
                                            "clientId": client_id,
                                            "entries": entries,
                                        }),
                                    )
                                    .map_err(|e| {
                                        openbitfun_core::util::errors::OpenBitFunError::service(
                                            e.to_string(),
                                        )
                                    })?;
                            }
                            AcpClientStreamEvent::ConfigOptionsUpdated(_) => {
                                emitter
                                    .emit(
                                        "agentic://acp-session-options-changed",
                                        serde_json::json!({
                                            "sessionId": session_id,
                                            "clientId": client_id,
                                        }),
                                    )
                                    .map_err(|e| {
                                        openbitfun_core::util::errors::OpenBitFunError::service(
                                            e.to_string(),
                                        )
                                    })?;
                            }
                            AcpClientStreamEvent::Completed | AcpClientStreamEvent::Cancelled => {
                                if let Some(round_id) = current_round_id.take() {
                                    emit_acp_model_round_completed(
                                        &emitter,
                                        &session_id,
                                        &turn_id,
                                        round_id,
                                        current_round_has_tool_calls,
                                    )?;
                                }
                                let name = if matches!(event, AcpClientStreamEvent::Cancelled) {
                                    "agentic://dialog-turn-cancelled"
                                } else {
                                    "agentic://dialog-turn-completed"
                                };
                                terminal = Some((
                                    name,
                                    serde_json::json!({
                                        "sessionId": session_id,
                                        "turnId": turn_id,
                                        "subagentParentInfo": null,
                                        "partialRecoveryReason": null,
                                    }),
                                ));
                            }
                        }
                        Ok(())
                    },
                )
                .await;

            if let Err(error) = result {
                use openbitfun_core::util::errors::OpenBitFunError;
                let mut detail = error.error_detail();
                let detail = match &error {
                    OpenBitFunError::OutcomeUnknown(_) => {
                        detail.recovery_constraint = Some("acp_stop_unconfirmed".into());
                        detail.retryable = Some(false);
                        detail.action_hints = vec!["copy_diagnostics".into()];
                        Some(detail)
                    }
                    OpenBitFunError::Session(reason) => {
                        detail.provider = Some(format!("acp:{}", client_id));
                        detail.provider_message = Some(reason.clone());
                        Some(detail)
                    }
                    OpenBitFunError::AIProvider(_) => Some(detail),
                    _ => None,
                };
                terminal = Some((
                    "agentic://dialog-turn-failed",
                    serde_json::json!({
                        "sessionId": session_id,
                        "turnId": turn_id,
                        "error": error.to_string(),
                        "errorCategory": detail.as_ref().map(|detail| &detail.category),
                        "errorDetail": detail,
                        "subagentParentInfo": null,
                    }),
                ));
            }
            if let Some((name, mut payload)) = terminal {
                match service
                    .finish_dialog_turn(
                        &session_id,
                        session_storage_path.as_deref(),
                        name,
                        &mut payload,
                    )
                    .await
                {
                    Ok(()) => {
                        let _ = emitter.publish(name, payload);
                    }
                    Err(error) => {
                        tracing::error!("Failed to commit ACP turn {turn_id}: {error}");
                        // A retired turn belongs to a newer execution and is
                        // dropped. A released session has no execution left, so
                        // settle the mounted view with the confirmed outcome as
                        // an uncursored event.
                        if service.execution_snapshot(&session_id).is_none() {
                            let _ = emitter.publish(name, payload);
                        }
                    }
                }
            }
        });

        Ok(Value::Null)
    })?
}

fn cancel_acp_dialog_turn(args: &Value) -> Result<Value, String> {
    let request: CancelAcpDialogTurnRequest = parse("cancel_acp_dialog_turn", request(args))?;
    let service = require_service()?;
    block_on(async move {
        let scope = resolve_optional_acp_workspace_scope(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
            request.remote_connection_id.as_deref(),
            request.remote_ssh_host.as_deref(),
        )
        .await?;
        service
            .cancel_agent_session(
                &request.client_id,
                scope.map(|scope| scope.workspace_path),
                request.session_id,
                request.turn_id.as_deref(),
            )
            .await
            .map_err(|e| e.to_string())?;
        Ok::<Value, String>(Value::Null)
    })?
}

fn get_acp_session_options(args: &Value) -> Result<Value, String> {
    let request: GetAcpSessionOptionsRequest = parse("get_acp_session_options", request(args))?;
    let service = require_service()?;
    let options: AcpSessionOptions = block_on(async move {
        let scope = resolve_optional_acp_workspace_scope(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
            request.remote_connection_id.as_deref(),
            request.remote_ssh_host.as_deref(),
        )
        .await?;
        let (workspace_path, remote_connection_id, session_storage_path) = match scope {
            Some(scope) => (
                Some(scope.workspace_path),
                scope.remote_connection_id,
                Some(scope.session_storage_path),
            ),
            None => (None, None, None),
        };
        if request.observe_only {
            return service
                .observe_session_options(
                    &request.client_id,
                    &request.session_id,
                    workspace_path.as_deref(),
                    session_storage_path.as_deref(),
                )
                .await
                .map_err(|e| e.to_string());
        }
        service
            .get_session_options(
                &request.client_id,
                workspace_path,
                remote_connection_id,
                session_storage_path,
                request.session_id,
            )
            .await
            .map_err(|e| e.to_string())
    })??;
    to_json("get_acp_session_options", options)
}

fn get_acp_session_commands(args: &Value) -> Result<Value, String> {
    let request: GetAcpSessionOptionsRequest = parse("get_acp_session_commands", request(args))?;
    let service = require_service()?;
    let commands: Vec<AcpAvailableCommand> = block_on(async move {
        let scope = resolve_optional_acp_workspace_scope(
            request.workspace_id.as_deref(),
            request.workspace_path.as_deref(),
            request.remote_connection_id.as_deref(),
            request.remote_ssh_host.as_deref(),
        )
        .await?;
        let (workspace_path, remote_connection_id, session_storage_path) = match scope {
            Some(scope) => (
                Some(scope.workspace_path),
                scope.remote_connection_id,
                Some(scope.session_storage_path),
            ),
            None => (None, None, None),
        };
        if request.observe_only {
            return service
                .observe_session_options(
                    &request.client_id,
                    &request.session_id,
                    workspace_path.as_deref(),
                    session_storage_path.as_deref(),
                )
                .await
                .map(|options| options.available_commands.unwrap_or_default())
                .map_err(|e| e.to_string());
        }
        service
            .get_session_commands(
                &request.client_id,
                workspace_path,
                remote_connection_id,
                session_storage_path,
                request.session_id,
            )
            .await
            .map_err(|e| e.to_string())
    })??;
    to_json("get_acp_session_commands", commands)
}

fn set_acp_session_model(args: &Value) -> Result<Value, String> {
    let request: SetAcpSessionModelRequest = parse("set_acp_session_model", request(args))?;
    let service = require_service()?;
    let options: AcpSessionOptions = block_on(async move {
        let workspace_id = request.workspace_id.clone();
        let mut request = request;
        let scope = resolve_optional_acp_workspace_scope(
            workspace_id.as_deref(),
            request.workspace_path.as_deref(),
            request.remote_connection_id.as_deref(),
            request.remote_ssh_host.as_deref(),
        )
        .await?;
        let session_storage_path = scope.map(|scope| {
            request.workspace_path = Some(scope.workspace_path);
            request.remote_connection_id = scope.remote_connection_id;
            scope.session_storage_path
        });
        service
            .set_session_model(request, session_storage_path)
            .await
            .map_err(|e| e.to_string())
    })??;
    to_json("set_acp_session_model", options)
}

fn set_acp_session_config_option(args: &Value) -> Result<Value, String> {
    let request: SetAcpSessionConfigOptionRequest =
        parse("set_acp_session_config_option", request(args))?;
    let service = require_service()?;
    let options: AcpSessionOptions = block_on(async move {
        let workspace_id = request.workspace_id.clone();
        let mut request = request;
        let scope = resolve_optional_acp_workspace_scope(
            workspace_id.as_deref(),
            request.workspace_path.as_deref(),
            request.remote_connection_id.as_deref(),
            request.remote_ssh_host.as_deref(),
        )
        .await?;
        let session_storage_path = scope.map(|scope| {
            request.workspace_path = Some(scope.workspace_path);
            request.remote_connection_id = scope.remote_connection_id;
            scope.session_storage_path
        });
        service
            .set_session_config_option(request, session_storage_path)
            .await
            .map_err(|e| e.to_string())
    })??;
    to_json("set_acp_session_config_option", options)
}
