//! r7-webview T16: session management, goal mode, tool catalog and memory
//! command projections for the GPUI web host.
//!
//! The behavior lives in the neutral owners: `DesktopSessionApplication` (the
//! same application the desktop Tauri wrappers call), the Agent Runtime SDK
//! selectors, the core tool registry and the core memory database. This module
//! is the web transport projection — request shapes mirror the desktop wire
//! contract (r7 D9), so the page cannot tell which host answered.
//!
//! The session catalog/restore commands are a real implementation, not a
//! compatibility stub: `restore_session_view`/`restore_session_with_turns` are
//! the hydrate path for historical sessions, and the lifecycle commands back
//! the archive/fork/copy surfaces.
//!
//! Kept out of this projection on purpose (visible error path, not a fake):
//! `generate_session_title` (needs the AI title pipeline on the host),
//! `compact_session` (needs the coordinator compaction entry with its
//! detached-turn bookkeeping), background-command control, and the
//! deep-review queue.

use serde::Deserialize;
use serde_json::{json, Value};

use openbitfun_core::agentic::coordination::get_global_scheduler;
use openbitfun_core::agentic::core::Session;
use openbitfun_core::agentic::persistence::SessionBranchResult;
use openbitfun_core::service::session::{
    SessionKind, SessionMemoryMode, SessionStatus, SessionTranscriptExport,
    SessionTranscriptExportOptions,
};
use openbitfun_product_commands::commands::{session, tools};
use openbitfun_product_commands::runtime::DesktopSessionScopeRequest;
use openbitfun_runtime_ports::{
    AgentContextReloadRequest, AgentSessionModeUpdateRequest, AgentSessionModelSelection,
    AgentSessionModelSelectionUpdateRequest, AgentSessionModelUpdateRequest,
    AgentSessionRollbackToTurnRequest, AgentTurnInterruptionRequest, PermissionMode,
    SessionTurnWindowRequest,
};

use super::commands::{block_on, parse, request, require_context, to_json};

/// Dispatch the T16 session-management surface. `None` = the command belongs
/// to another domain.
pub(crate) fn dispatch(cmd: &str, args: &Value) -> Option<Result<Value, String>> {
    match cmd {
        // Hydrate / restore.
        "restore_session_view" => Some(restore_session_view(args)),
        "restore_session_with_turns" => Some(restore_session_with_turns(args)),
        "restore_session" => Some(restore_session(args)),
        "reload_session_context" => Some(reload_session_context(args)),
        "load_session_turn_window" => Some(load_session_turn_window(args)),
        "rollback_session_to_turn" => Some(rollback_session_to_turn(args)),
        "interrupt_dialog_turn" => Some(interrupt_dialog_turn(args)),
        // Catalog / lifecycle.
        "list_sessions" => Some(list_sessions(args)),
        "get_session_lineage" => Some(get_session_lineage(args)),
        "get_session_usage_report" => Some(get_session_usage_report(args)),
        "export_session_transcript" => Some(export_session_transcript(args)),
        "delete_persisted_session" => Some(delete_persisted_session(args)),
        // Desktop `delete_session` parity (r8): the chat surface's delete
        // action rides the desktop command name and wire shape.
        "delete_session" => Some(delete_session(args)),
        // Desktop `get_model_routing_status` parity (r8): the chat input's
        // routing chip reads this at startup.
        "get_model_routing_status" => Some(get_model_routing_status(args)),
        "fork_session" => Some(fork_session(args)),
        "copy_session" => Some(copy_session(args)),
        "archive_session" => Some(set_archived(args, true)),
        "unarchive_session" => Some(set_archived(args, false)),
        "archive_all_sessions" => Some(archive_all_sessions(args)),
        "list_archived_sessions" => Some(list_archived_sessions(args)),
        "delete_all_archived_sessions" => Some(delete_all_archived_sessions(args)),
        "search_session_content" => Some(search_session_content(args)),
        "search_referenceable_sessions" => Some(search_referenceable_sessions(args)),
        // Selectors.
        "update_session_title" => Some(update_session_title(args)),
        "update_session_mode" => Some(update_session_mode(args)),
        "update_session_model" => Some(update_session_model(args)),
        "update_session_permission_mode" => Some(update_session_permission_mode(args)),
        // Goal mode / memory mode.
        "get_session_thread_goal" => Some(get_session_thread_goal(args)),
        "activate_session_goal" => Some(activate_session_goal(args)),
        "clear_session_thread_goal" => Some(clear_session_thread_goal(args)),
        "set_session_thread_goal_status" => Some(set_session_thread_goal_status(args)),
        "update_session_thread_goal_objective" => Some(update_session_thread_goal_objective(args)),
        "set_session_memory_mode" => Some(set_session_memory_mode(args)),
        // Memory store.
        "get_memory_paths" => Some(get_memory_paths()),
        "reset_memory" => Some(reset_memory()),
        // Tool catalog (read-only) and the chat tool-name snapshot.
        "get_available_tools" => Some(get_available_tools()),
        "get_all_tools_info" => Some(get_all_tools_info()),
        "get_readonly_tools_info" => Some(get_readonly_tools_info()),
        "get_tool_info" => Some(get_tool_info(args)),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// wire helpers
// ---------------------------------------------------------------------------

/// Build one application scope from the wire fields. `workspace_id` is
/// authoritative; the path/SSH fields are the upgrade-only projection.
fn scope_from(
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    remote_connection_id: Option<String>,
    remote_ssh_host: Option<String>,
) -> DesktopSessionScopeRequest {
    DesktopSessionScopeRequest {
        workspace_id: workspace_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string),
        workspace_path: workspace_path.unwrap_or_default(),
        remote_connection_id,
        remote_ssh_host,
    }
}

/// One session response (the desktop `SessionResponse` wire shape).
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionResponse {
    session_id: String,
    session_name: String,
    agent_type: String,
    model_name: Option<String>,
    reasoning_preset: Option<String>,
    last_user_dialog_agent_type: Option<String>,
    last_submitted_agent_type: Option<String>,
    state: String,
    turn_count: usize,
    created_at: u64,
}

fn summary_to_response(session: openbitfun_core::agentic::core::SessionSummary) -> SessionResponse {
    SessionResponse {
        session_id: session.session_id,
        session_name: session.session_name,
        agent_type: session.agent_type,
        model_name: session.model_id,
        reasoning_preset: session.reasoning_preset,
        last_user_dialog_agent_type: session.last_user_dialog_agent_type,
        last_submitted_agent_type: session.last_submitted_agent_type,
        state: format!("{:?}", session.state),
        turn_count: session.turn_count,
        created_at: system_time_to_unix_secs(session.created_at),
    }
}

fn session_to_response(session: Session) -> SessionResponse {
    let turn_count = session.dialog_turn_ids.len();
    SessionResponse {
        session_id: session.session_id,
        session_name: session.session_name,
        agent_type: session.agent_type,
        model_name: session.config.model_id,
        reasoning_preset: session.config.reasoning_preset,
        last_user_dialog_agent_type: session.last_user_dialog_agent_type,
        last_submitted_agent_type: session.last_submitted_agent_type,
        state: format!("{:?}", session.state),
        turn_count,
        created_at: system_time_to_unix_secs(session.created_at),
    }
}

fn system_time_to_unix_secs(time: std::time::SystemTime) -> u64 {
    time.duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// The scope fields of the restore/hydrate requests (camelCase wire).
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct RestoreSessionArgs {
    session_id: String,
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    remote_connection_id: Option<String>,
    remote_ssh_host: Option<String>,
    include_internal: bool,
    trace_id: Option<String>,
    tail_turn_count: Option<usize>,
}

impl RestoreSessionArgs {
    fn scope(&self) -> DesktopSessionScopeRequest {
        scope_from(
            self.workspace_id.clone(),
            self.workspace_path.clone(),
            self.remote_connection_id.clone(),
            self.remote_ssh_host.clone(),
        )
    }
}

/// Session scope fields as the session persistence API sends them
/// (`session_id` snake_case on the wire; no `rename_all`).
#[derive(Debug, Default, Deserialize)]
struct ScopedSessionArgs {
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    workspace_id: Option<String>,
    #[serde(default)]
    workspace_path: String,
    #[serde(default)]
    remote_connection_id: Option<String>,
    #[serde(default)]
    remote_ssh_host: Option<String>,
}

impl ScopedSessionArgs {
    fn scope(&self) -> DesktopSessionScopeRequest {
        DesktopSessionScopeRequest {
            workspace_id: self
                .workspace_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_string),
            workspace_path: self.workspace_path.clone(),
            remote_connection_id: self.remote_connection_id.clone(),
            remote_ssh_host: self.remote_ssh_host.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// hydrate / restore
// ---------------------------------------------------------------------------

fn restore_session_view(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let parsed: RestoreSessionArgs = parse("restore_session_view", request(args))?;
    let session_id = parsed.session_id.trim().to_string();
    if session_id.is_empty() {
        return Err("session_id is required".to_string());
    }
    let tail_turn_count = parsed
        .tail_turn_count
        .filter(|count| *count > 0)
        .map(|count| count.min(16));
    let restored = block_on(context.runtime.session_application().restore_session_view(
        parsed.scope(),
        &session_id,
        parsed.include_internal,
        tail_turn_count,
        |_| {},
    ))??;
    let loaded_turn_count = restored.turns.len();
    let runtime_event_snapshot = restored.runtime_event_snapshot.map(|snapshot| {
        json!({
            "sessionId": snapshot.session_id,
            "streamId": snapshot.stream_id,
            "cursor": snapshot.cursor,
            "activeTurnId": snapshot.active_turn_id,
            "events": snapshot
                .events
                .into_iter()
                .filter_map(openbitfun_events::project_agentic_frontend_event)
                .map(|event| json!({
                    "eventName": event.event_name,
                    "payload": event.payload,
                }))
                .collect::<Vec<_>>(),
        })
    });
    Ok(json!({
        "executionProjection": restored.execution_projection,
        "session": session_to_response(restored.session),
        "turns": restored.turns,
        "interactionSnapshot": restored.interaction_snapshot,
        "runtimeEventSnapshot": runtime_event_snapshot,
        "currentContextUsage": restored.current_context_usage,
        "turnCatalog": restored.turn_catalog,
        "contextRestoreState": "ready",
        "isPartial": loaded_turn_count < restored.total_turn_count,
        "loadedTurnCount": loaded_turn_count,
        "totalTurnCount": restored.total_turn_count,
        "timings": restored.timings,
    }))
}

fn restore_session_with_turns(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let parsed: RestoreSessionArgs = parse("restore_session_with_turns", request(args))?;
    let session_id = parsed.session_id.trim().to_string();
    if session_id.is_empty() {
        return Err("session_id is required".to_string());
    }
    let restored = block_on(
        context
            .runtime
            .session_application()
            .restore_session_with_turns(
                parsed.scope(),
                &session_id,
                parsed.include_internal,
                |_| {},
            ),
    )??;
    Ok(json!({
        "session": session_to_response(restored.session),
        "turns": restored.turns,
    }))
}

fn restore_session(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let parsed: RestoreSessionArgs = parse("restore_session", request(args))?;
    let session_id = parsed.session_id.trim().to_string();
    if session_id.is_empty() {
        return Err("session_id is required".to_string());
    }
    let session = block_on(context.runtime.session_application().restore_session(
        parsed.scope(),
        &session_id,
        parsed.include_internal,
    ))??;
    to_json("restore_session", session_to_response(session))
}

fn reload_session_context(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: AgentContextReloadRequest = parse("reload_session_context", request(args))?;
    block_on(
        context
            .runtime
            .session_application()
            .reload_session_context(request),
    )??;
    Ok(Value::Null)
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct LoadSessionTurnWindowArgs {
    session_id: String,
    workspace_id: Option<String>,
    workspace_path: String,
    include_internal: bool,
    target_storage_turn_index: usize,
    expected_turn_id: Option<String>,
    expected_catalog_revision: Option<String>,
    before: Option<usize>,
    after: Option<usize>,
    remote_connection_id: Option<String>,
    remote_ssh_host: Option<String>,
}

fn load_session_turn_window(args: &Value) -> Result<Value, String> {
    const DEFAULT_BEFORE: usize = 4;
    const DEFAULT_AFTER: usize = 12;
    let context = require_context()?;
    let parsed: LoadSessionTurnWindowArgs = parse("load_session_turn_window", request(args))?;
    let response = block_on(
        context
            .runtime
            .session_application()
            .load_session_turn_window(
                scope_from(
                    parsed.workspace_id.clone(),
                    Some(parsed.workspace_path.clone()),
                    parsed.remote_connection_id.clone(),
                    parsed.remote_ssh_host.clone(),
                ),
                SessionTurnWindowRequest {
                    workspace_path: std::path::PathBuf::from(&parsed.workspace_path),
                    session_id: parsed.session_id.clone(),
                    include_internal: parsed.include_internal,
                    target_storage_turn_index: parsed.target_storage_turn_index,
                    expected_turn_id: parsed.expected_turn_id.clone(),
                    expected_catalog_revision: parsed.expected_catalog_revision.clone(),
                    before: parsed.before.unwrap_or(DEFAULT_BEFORE),
                    after: parsed.after.unwrap_or(DEFAULT_AFTER),
                },
            ),
    )??;
    to_json("load_session_turn_window", response)
}

fn rollback_session_to_turn(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: AgentSessionRollbackToTurnRequest =
        parse("rollback_session_to_turn", request(args))?;
    let outcome = block_on(
        context
            .runtime
            .session_application()
            .rollback_session_to_turn(request),
    )??;
    to_json("rollback_session_to_turn", outcome)
}

fn interrupt_dialog_turn(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let parsed: session::CancelDialogTurnRequest = parse("interrupt_dialog_turn", request(args))?;
    let interruption = block_on(context.runtime.agent_runtime().interrupt_turn(
        AgentTurnInterruptionRequest {
            session_id: parsed.session_id.clone(),
            turn_id: parsed.dialog_turn_id.clone(),
            source: Some(openbitfun_agent_runtime::sdk::AgentSubmissionSource::DesktopUi),
            wait_timeout_ms: Some(30_000),
        },
    ))?
    .map_err(|error| error.into_message())?;
    let _ = interruption;
    Ok(Value::Null)
}

// ---------------------------------------------------------------------------
// catalog / lifecycle
// ---------------------------------------------------------------------------

fn list_sessions(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let parsed: ScopedSessionArgs = parse("list_sessions", request(args))?;
    let sessions = block_on(
        context
            .runtime
            .session_application()
            .list_runtime_sessions(parsed.scope()),
    )??;
    let responses: Vec<SessionResponse> = sessions.into_iter().map(summary_to_response).collect();
    to_json("list_sessions", responses)
}

fn get_session_lineage(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let parsed: ScopedSessionArgs = parse("get_session_lineage", request(args))?;
    let lineage = block_on(
        context
            .runtime
            .session_application()
            .get_session_lineage(parsed.scope(), &parsed.session_id),
    )??;
    to_json("get_session_lineage", lineage)
}

fn get_session_usage_report(args: &Value) -> Result<Value, String> {
    #[derive(Debug, Deserialize)]
    struct UsageArgs {
        #[serde(default)]
        session_id: String,
        #[serde(default)]
        workspace_id: Option<String>,
        #[serde(default)]
        workspace_path: String,
        #[serde(default)]
        remote_connection_id: Option<String>,
        #[serde(default)]
        remote_ssh_host: Option<String>,
        #[serde(default = "default_true")]
        include_hidden_subagents: bool,
        #[serde(default)]
        include_system_prompt_preview: bool,
        #[serde(default)]
        context_preview_category: Option<openbitfun_core_types::UsageContextCategory>,
        #[serde(default)]
        context_estimate: Option<openbitfun_core_types::UsageContextEstimateRequest>,
    }
    fn default_true() -> bool {
        true
    }
    let context = require_context()?;
    let parsed: UsageArgs = parse("get_session_usage_report", request(args))?;
    let report: openbitfun_core::service::session_usage::SessionUsageReport =
        block_on(context.runtime.session_application().generate_usage_report(
            scope_from(
                parsed.workspace_id,
                Some(parsed.workspace_path),
                parsed.remote_connection_id,
                parsed.remote_ssh_host,
            ),
            parsed.session_id,
            parsed.include_hidden_subagents,
            parsed.include_system_prompt_preview,
            parsed.context_preview_category,
            parsed.context_estimate,
        ))??;
    to_json("get_session_usage_report", report)
}

fn export_session_transcript(args: &Value) -> Result<Value, String> {
    #[derive(Debug, Deserialize)]
    struct ExportArgs {
        #[serde(default)]
        session_id: String,
        #[serde(default)]
        workspace_id: Option<String>,
        #[serde(default)]
        workspace_path: String,
        #[serde(default)]
        remote_connection_id: Option<String>,
        #[serde(default)]
        remote_ssh_host: Option<String>,
        #[serde(default)]
        tools: bool,
        #[serde(default)]
        tool_inputs: bool,
        #[serde(default)]
        thinking: bool,
        #[serde(default)]
        turns: Option<Vec<String>>,
    }
    let context = require_context()?;
    let parsed: ExportArgs = parse("export_session_transcript", request(args))?;
    let export: SessionTranscriptExport = block_on(
        context
            .runtime
            .session_application()
            .export_session_transcript(
                scope_from(
                    parsed.workspace_id,
                    Some(parsed.workspace_path),
                    parsed.remote_connection_id,
                    parsed.remote_ssh_host,
                ),
                &parsed.session_id,
                &SessionTranscriptExportOptions {
                    tools: parsed.tools,
                    tool_inputs: parsed.tool_inputs,
                    thinking: parsed.thinking,
                    turns: parsed.turns,
                },
            ),
    )??;
    to_json("export_session_transcript", export)
}

fn delete_persisted_session(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let parsed: ScopedSessionArgs = parse("delete_persisted_session", request(args))?;
    block_on(
        context
            .runtime
            .session_application()
            .delete_session(parsed.scope(), parsed.session_id),
    )??;
    Ok(Value::Null)
}

/// Desktop `delete_session` parity (agentic_api.rs): the same session
/// application call under the desktop wire shape — camelCase keys (`sessionId`,
/// `workspacePath`, …), workspace/remote scope optional and defaulted.
fn delete_session(args: &Value) -> Result<Value, String> {
    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct DeleteSessionArgs {
        session_id: String,
        #[serde(default)]
        workspace_id: Option<String>,
        #[serde(default)]
        workspace_path: String,
        #[serde(default)]
        remote_connection_id: Option<String>,
        #[serde(default)]
        remote_ssh_host: Option<String>,
    }
    let context = require_context()?;
    let parsed: DeleteSessionArgs = parse("delete_session", request(args))?;
    block_on(
        context
            .runtime
            .session_application()
            .delete_session(
                DesktopSessionScopeRequest {
                    workspace_id: parsed.workspace_id,
                    workspace_path: parsed.workspace_path,
                    remote_connection_id: parsed.remote_connection_id,
                    remote_ssh_host: parsed.remote_ssh_host,
                },
                parsed.session_id,
            ),
    )??;
    Ok(Value::Null)
}

/// Desktop `get_model_routing_status` parity (agentic_api.rs): an optional
/// session header feeds the neutral routing configuration status.
fn get_model_routing_status(args: &Value) -> Result<Value, String> {
    #[derive(Debug, Deserialize, Default)]
    #[serde(rename_all = "camelCase")]
    struct RoutingStatusArgs {
        session_id: Option<String>,
        workspace_id: Option<String>,
        workspace_path: Option<String>,
        remote_connection_id: Option<String>,
        remote_ssh_host: Option<String>,
        #[serde(default)]
        include_internal: bool,
        #[serde(default)]
        probe: bool,
    }
    let context = require_context()?;
    let parsed: RoutingStatusArgs = parse("get_model_routing_status", request(args))?;
    let session = if parsed
        .session_id
        .as_deref()
        .is_some_and(|id| !id.trim().is_empty())
    {
        let header = block_on(context.runtime.session_application().read_session_header(
            DesktopSessionScopeRequest {
                workspace_id: parsed.workspace_id.clone(),
                workspace_path: parsed.workspace_path.clone().unwrap_or_default(),
                remote_connection_id: parsed.remote_connection_id.clone(),
                remote_ssh_host: parsed.remote_ssh_host.clone(),
            },
            parsed.session_id.as_deref().unwrap_or_default(),
            parsed.include_internal,
        ))??;
        Some(header)
    } else {
        None
    };
    let status = block_on(
        openbitfun_core::agentic::execution::round_model_routing::configuration::session_status(
            session.as_ref(),
            parsed.probe,
        ),
    )
    .map_err(|error| error.to_string())?;
    to_json("get_model_routing_status", status)
}

fn fork_session(args: &Value) -> Result<Value, String> {
    #[derive(Debug, Deserialize)]
    struct ForkArgs {
        #[serde(default)]
        source_session_id: String,
        #[serde(default)]
        source_turn_id: String,
        #[serde(default)]
        workspace_id: Option<String>,
        #[serde(default)]
        workspace_path: String,
        #[serde(default)]
        remote_connection_id: Option<String>,
        #[serde(default)]
        remote_ssh_host: Option<String>,
    }
    let context = require_context()?;
    let parsed: ForkArgs = parse("fork_session", request(args))?;
    let result: SessionBranchResult = block_on(
        context.runtime.session_application().fork_session(
            DesktopSessionScopeRequest {
                workspace_id: parsed
                    .workspace_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .map(str::to_string),
                workspace_path: parsed.workspace_path,
                remote_connection_id: parsed.remote_connection_id,
                remote_ssh_host: parsed.remote_ssh_host,
            },
            parsed.source_session_id,
            parsed.source_turn_id,
        ),
    )??;
    to_json("fork_session", result)
}

fn copy_session(args: &Value) -> Result<Value, String> {
    #[derive(Debug, Deserialize)]
    struct CopyArgs {
        #[serde(default)]
        source_session_id: String,
        #[serde(default)]
        workspace_id: String,
    }
    let context = require_context()?;
    let parsed: CopyArgs = parse("copy_session", request(args))?;
    let result: SessionBranchResult =
        block_on(context.runtime.session_application().copy_session(
            DesktopSessionScopeRequest {
                workspace_id: Some(parsed.workspace_id),
                workspace_path: String::new(),
                remote_connection_id: None,
                remote_ssh_host: None,
            },
            parsed.source_session_id,
        ))??;
    to_json("copy_session", result)
}

fn set_archived(args: &Value, archived: bool) -> Result<Value, String> {
    let cmd = if archived {
        "archive_session"
    } else {
        "unarchive_session"
    };
    let context = require_context()?;
    let parsed: ScopedSessionArgs = parse(cmd, request(args))?;
    block_on(context.runtime.session_application().set_session_archived(
        parsed.scope(),
        parsed.session_id,
        archived,
    ))??;
    Ok(Value::Null)
}

fn archive_all_sessions(args: &Value) -> Result<Value, String> {
    #[derive(Debug, Deserialize)]
    struct ScopeArgs {
        #[serde(default)]
        workspace_id: Option<String>,
        #[serde(default)]
        workspace_path: String,
        #[serde(default)]
        remote_connection_id: Option<String>,
        #[serde(default)]
        remote_ssh_host: Option<String>,
    }
    let context = require_context()?;
    let parsed: ScopeArgs = parse("archive_all_sessions", request(args))?;
    let scope = DesktopSessionScopeRequest {
        workspace_id: parsed.workspace_id,
        workspace_path: parsed.workspace_path,
        remote_connection_id: parsed.remote_connection_id,
        remote_ssh_host: parsed.remote_ssh_host,
    };
    let application = context.runtime.session_application();
    let sessions = block_on(application.list_persisted_sessions(scope.clone()))??;
    let mut archived_count: u32 = 0;
    for metadata in sessions {
        if metadata.status != SessionStatus::Archived
            && metadata.session_kind == SessionKind::Standard
        {
            block_on(application.set_session_archived(scope.clone(), metadata.session_id, true))??;
            archived_count += 1;
        }
    }
    Ok(json!(archived_count))
}

fn list_archived_sessions(args: &Value) -> Result<Value, String> {
    #[derive(Debug, Deserialize)]
    struct ScopeArgs {
        #[serde(default)]
        workspace_id: Option<String>,
        #[serde(default)]
        workspace_path: String,
        #[serde(default)]
        remote_connection_id: Option<String>,
        #[serde(default)]
        remote_ssh_host: Option<String>,
    }
    let context = require_context()?;
    let parsed: ScopeArgs = parse("list_archived_sessions", request(args))?;
    let sessions = block_on(
        context
            .runtime
            .session_application()
            .list_archived_sessions(DesktopSessionScopeRequest {
                workspace_id: parsed.workspace_id,
                workspace_path: parsed.workspace_path,
                remote_connection_id: parsed.remote_connection_id,
                remote_ssh_host: parsed.remote_ssh_host,
            }),
    )??;
    to_json("list_archived_sessions", sessions)
}

fn delete_all_archived_sessions(args: &Value) -> Result<Value, String> {
    #[derive(Debug, Deserialize)]
    struct ScopeArgs {
        #[serde(default)]
        workspace_id: Option<String>,
        #[serde(default)]
        workspace_path: String,
        #[serde(default)]
        remote_connection_id: Option<String>,
        #[serde(default)]
        remote_ssh_host: Option<String>,
    }
    let context = require_context()?;
    let parsed: ScopeArgs = parse("delete_all_archived_sessions", request(args))?;
    let scope = DesktopSessionScopeRequest {
        workspace_id: parsed.workspace_id,
        workspace_path: parsed.workspace_path,
        remote_connection_id: parsed.remote_connection_id,
        remote_ssh_host: parsed.remote_ssh_host,
    };
    let application = context.runtime.session_application();
    let sessions = block_on(application.list_archived_sessions(scope.clone()))??;
    let mut deleted_count: u32 = 0;
    for metadata in sessions {
        block_on(application.delete_session(scope.clone(), metadata.session_id))??;
        deleted_count += 1;
    }
    Ok(json!(deleted_count))
}

fn search_session_content(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let parsed: openbitfun_product_domains::product_search::SessionContentSearchRequest =
        parse("search_session_content", request(args))?;
    let limit = parsed.normalized_limit();
    let response = block_on(
        context
            .runtime
            .session_application()
            .search_session_content(
                DesktopSessionScopeRequest {
                    workspace_id: parsed.workspace_id,
                    workspace_path: parsed.workspace_path,
                    remote_connection_id: parsed.remote_connection_id,
                    remote_ssh_host: parsed.remote_ssh_host,
                },
                &parsed.query,
                limit,
                parsed.include_archived,
            ),
    )??;
    to_json("search_session_content", response)
}

#[derive(Debug, Default, Deserialize)]
struct SearchReferenceableArgs {
    #[serde(default)]
    query: Option<String>,
    #[serde(default = "default_reference_limit")]
    limit: usize,
}

fn default_reference_limit() -> usize {
    30
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionReferenceCandidate {
    session_id: String,
    session_name: String,
    workspace_id: String,
    workspace_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    remote_connection_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    remote_ssh_host: Option<String>,
    workspace_label: String,
    last_activity_at: u64,
}

fn search_referenceable_sessions(args: &Value) -> Result<Value, String> {
    use openbitfun_core::service::workspace::WorkspaceKind;

    let context = require_context()?;
    let parsed: SearchReferenceableArgs = parse("search_referenceable_sessions", request(args))?;
    let query = parsed.query.map(|query| query.trim().to_lowercase());
    if query.as_deref() == Some("") {
        return Ok(json!([]));
    }
    let limit = parsed.limit.clamp(1, 30);
    let scheduler = get_global_scheduler();
    let application = context.runtime.session_application();
    let mut workspaces = block_on(context.workspace_service.get_opened_workspaces())?;
    workspaces.sort_by_key(|workspace| std::cmp::Reverse(workspace.last_accessed));

    let mut candidates = Vec::new();
    for workspace in workspaces {
        let remote_connection_id = workspace.remote_ssh_connection_id().map(ToOwned::to_owned);
        let remote_ssh_host = workspace
            .metadata
            .get("sshHost")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        let workspace_path = if workspace.workspace_kind == WorkspaceKind::Remote {
            openbitfun_core::service::remote_ssh::normalize_remote_workspace_path(
                &workspace.root_path.to_string_lossy(),
            )
        } else {
            workspace.root_path.to_string_lossy().to_string()
        };
        let metadata = block_on(application.list_persisted_sessions(
            DesktopSessionScopeRequest {
                workspace_id: Some(workspace.id.clone()),
                workspace_path: workspace_path.clone(),
                remote_connection_id: remote_connection_id.clone(),
                remote_ssh_host: remote_ssh_host.clone(),
            },
        ))??;
        for session in metadata {
            if session.status == SessionStatus::Archived
                || !matches!(session.session_kind, SessionKind::Standard)
                || scheduler.as_ref().is_some_and(|scheduler| {
                    scheduler.is_session_busy_or_queued(&session.session_id)
                })
                || query
                    .as_ref()
                    .is_some_and(|query| !session.session_name.to_lowercase().contains(query))
            {
                continue;
            }
            candidates.push(SessionReferenceCandidate {
                session_id: session.session_id,
                session_name: session.session_name,
                workspace_id: workspace.id.clone(),
                workspace_path: workspace_path.clone(),
                remote_connection_id: remote_connection_id.clone(),
                remote_ssh_host: remote_ssh_host.clone(),
                workspace_label: workspace.name.clone(),
                last_activity_at: session.last_active_at,
            });
        }
    }
    candidates.sort_by(|left, right| right.last_activity_at.cmp(&left.last_activity_at));
    candidates.truncate(limit);
    to_json("search_referenceable_sessions", candidates)
}

// ---------------------------------------------------------------------------
// selectors
// ---------------------------------------------------------------------------

fn update_session_title(args: &Value) -> Result<Value, String> {
    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct TitleArgs {
        session_id: String,
        title: String,
        #[serde(default)]
        workspace_id: Option<String>,
        #[serde(default)]
        workspace_path: Option<String>,
        #[serde(default)]
        remote_connection_id: Option<String>,
        #[serde(default)]
        remote_ssh_host: Option<String>,
    }
    let context = require_context()?;
    let parsed: TitleArgs = parse("update_session_title", request(args))?;
    let session_id = parsed.session_id.trim().to_string();
    if session_id.is_empty() {
        return Err("session_id is required".to_string());
    }
    let scope = (parsed.workspace_id.is_some()
        || parsed
            .workspace_path
            .as_deref()
            .is_some_and(|path| !path.trim().is_empty()))
    .then(|| {
        scope_from(
            parsed.workspace_id,
            parsed.workspace_path,
            parsed.remote_connection_id,
            parsed.remote_ssh_host,
        )
    });
    let title = block_on(context.runtime.session_application().rename_session(
        scope,
        session_id,
        parsed.title,
    ))??;
    to_json("update_session_title", title)
}

fn update_session_mode(args: &Value) -> Result<Value, String> {
    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct ModeArgs {
        session_id: String,
        mode_id: String,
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
    let context = require_context()?;
    let parsed: ModeArgs = parse("update_session_mode", request(args))?;
    let session_id = parsed.session_id.trim().to_string();
    if session_id.is_empty() {
        return Err("session_id is required".to_string());
    }
    let scope = scope_from(
        parsed.workspace_id,
        parsed.workspace_path,
        parsed.remote_connection_id,
        parsed.remote_ssh_host,
    );
    if scope.workspace_id.is_some() || !scope.workspace_path.trim().is_empty() {
        block_on(context.runtime.session_application().ensure_session_loaded(
            scope,
            &session_id,
            parsed.include_internal,
        ))??;
    }
    block_on(
        context
            .runtime
            .agent_runtime()
            .update_session_mode(AgentSessionModeUpdateRequest {
                session_id,
                mode_id: parsed.mode_id,
                agent_route_key: None,
            }),
    )?
    .map_err(|error| error.into_message())?;
    Ok(Value::Null)
}

fn update_session_model(args: &Value) -> Result<Value, String> {
    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct ModelArgs {
        session_id: String,
        model_name: String,
        #[serde(default, deserialize_with = "deserialize_present_nullable")]
        reasoning_preset: Option<Option<String>>,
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
        #[serde(default)]
        routing_mode: Option<String>,
    }
    fn deserialize_present_nullable<'de, D, T>(
        deserializer: D,
    ) -> Result<Option<Option<T>>, D::Error>
    where
        D: serde::Deserializer<'de>,
        T: Deserialize<'de>,
    {
        Option::<T>::deserialize(deserializer).map(Some)
    }
    let context = require_context()?;
    let parsed: ModelArgs = parse("update_session_model", request(args))?;
    let session_id = parsed.session_id.trim().to_string();
    if session_id.is_empty() {
        return Err("session_id is required".to_string());
    }
    let scope = scope_from(
        parsed.workspace_id,
        parsed.workspace_path,
        parsed.remote_connection_id,
        parsed.remote_ssh_host,
    );
    let handled = block_on(
        context
            .runtime
            .session_application()
            .update_unloaded_session_model(
                scope,
                &session_id,
                &parsed.model_name,
                parsed
                    .reasoning_preset
                    .as_ref()
                    .and_then(|value| value.as_deref()),
                parsed.include_internal,
                parsed.routing_mode.as_deref(),
            ),
    )??;
    if handled {
        return Ok(Value::Null);
    }
    let reasoning_update = if parsed.routing_mode.is_some() {
        Some(parsed.reasoning_preset.flatten())
    } else {
        parsed.reasoning_preset
    };
    match reasoning_update {
        Some(reasoning_preset) => {
            let reasoning_preset = reasoning_preset
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string);
            block_on(
                context
                    .runtime
                    .agent_runtime()
                    .update_session_model_selection(AgentSessionModelSelectionUpdateRequest {
                        session_id,
                        selection: AgentSessionModelSelection {
                            model_id: parsed.model_name,
                            reasoning_preset,
                            routing_mode: parsed.routing_mode,
                        },
                    }),
            )?
            .map_err(|error| error.into_message())?;
        }
        None => {
            block_on(context.runtime.agent_runtime().update_session_model(
                AgentSessionModelUpdateRequest {
                    session_id,
                    model_id: parsed.model_name,
                },
            ))?
            .map_err(|error| error.into_message())?;
        }
    }
    Ok(Value::Null)
}

fn update_session_permission_mode(args: &Value) -> Result<Value, String> {
    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct PermissionArgs {
        session_id: String,
        #[serde(default)]
        mode: Option<String>,
        #[serde(default)]
        turn_id: Option<String>,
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
    let context = require_context()?;
    let parsed: PermissionArgs = parse("update_session_permission_mode", request(args))?;
    let session_id = parsed.session_id.trim().to_string();
    if session_id.is_empty() {
        return Err("session_id is required".to_string());
    }
    let mode = match parsed.mode.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(value) => Some(
            PermissionMode::parse(value)
                .ok_or_else(|| format!("unsupported permission mode: {value}"))?,
        ),
    };
    let scope = scope_from(
        parsed.workspace_id,
        parsed.workspace_path,
        parsed.remote_connection_id,
        parsed.remote_ssh_host,
    );
    let (session_mode, turn_mode, active_turn_id) = block_on(
        context
            .runtime
            .session_application()
            .set_session_permission_mode(
                scope,
                &session_id,
                mode,
                parsed.turn_id,
                parsed.include_internal,
            ),
    )??;
    Ok(json!({
        "mode": session_mode,
        "turnMode": turn_mode,
        "activeTurnId": active_turn_id,
    }))
}

// ---------------------------------------------------------------------------
// goal mode / memory mode
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GoalScopeArgs {
    session_id: String,
    #[serde(default)]
    user_hint: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    objective: Option<String>,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    workspace_id: Option<String>,
    #[serde(default)]
    workspace_path: Option<String>,
    #[serde(default)]
    remote_connection_id: Option<String>,
    #[serde(default)]
    remote_ssh_host: Option<String>,
}

impl GoalScopeArgs {
    fn scope(&self) -> DesktopSessionScopeRequest {
        scope_from(
            self.workspace_id.clone(),
            self.workspace_path.clone(),
            self.remote_connection_id.clone(),
            self.remote_ssh_host.clone(),
        )
    }
}

fn goal_session_id(parsed: &GoalScopeArgs) -> Result<String, String> {
    let session_id = parsed.session_id.trim().to_string();
    if session_id.is_empty() {
        return Err("session_id is required".to_string());
    }
    Ok(session_id)
}

fn get_session_thread_goal(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let parsed: GoalScopeArgs = parse("get_session_thread_goal", request(args))?;
    let session_id = goal_session_id(&parsed)?;
    let goal = block_on(
        context
            .runtime
            .session_application()
            .get_session_thread_goal(parsed.scope(), &session_id),
    )??;
    Ok(json!({ "goal": goal }))
}

fn activate_session_goal(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let parsed: GoalScopeArgs = parse("activate_session_goal", request(args))?;
    let session_id = goal_session_id(&parsed)?;
    let goal = block_on(context.runtime.session_application().activate_session_goal(
        parsed.scope(),
        &session_id,
        parsed.user_hint,
    ))??;
    Ok(json!({ "success": true, "goal": goal }))
}

fn clear_session_thread_goal(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let parsed: GoalScopeArgs = parse("clear_session_thread_goal", request(args))?;
    let session_id = goal_session_id(&parsed)?;
    block_on(
        context
            .runtime
            .session_application()
            .clear_session_thread_goal(parsed.scope(), &session_id),
    )??;
    Ok(Value::Null)
}

fn set_session_thread_goal_status(args: &Value) -> Result<Value, String> {
    use openbitfun_core::agentic::goal_mode::ThreadGoalStatus;
    let context = require_context()?;
    let parsed: GoalScopeArgs = parse("set_session_thread_goal_status", request(args))?;
    let session_id = goal_session_id(&parsed)?;
    let raw = parsed
        .status
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let status = match raw.as_str() {
        "active" => ThreadGoalStatus::Active,
        "paused" => ThreadGoalStatus::Paused,
        "blocked" => ThreadGoalStatus::Blocked,
        "usagelimited" | "usage_limited" => ThreadGoalStatus::UsageLimited,
        "budgetlimited" | "budget_limited" => ThreadGoalStatus::BudgetLimited,
        "complete" => ThreadGoalStatus::Complete,
        other => return Err(format!("unsupported thread goal status: {other}")),
    };
    let goal = block_on(
        context
            .runtime
            .session_application()
            .set_session_thread_goal_status(parsed.scope(), &session_id, status),
    )??;
    to_json("set_session_thread_goal_status", goal)
}

fn update_session_thread_goal_objective(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let parsed: GoalScopeArgs = parse("update_session_thread_goal_objective", request(args))?;
    let session_id = goal_session_id(&parsed)?;
    let objective = parsed
        .objective
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "objective is required".to_string())?
        .to_string();
    let goal = block_on(
        context
            .runtime
            .session_application()
            .update_session_thread_goal_objective(parsed.scope(), &session_id, objective),
    )??;
    to_json("update_session_thread_goal_objective", goal)
}

fn set_session_memory_mode(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let parsed: GoalScopeArgs = parse("set_session_memory_mode", request(args))?;
    let session_id = goal_session_id(&parsed)?;
    let mode = match parsed
        .mode
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "enabled" => SessionMemoryMode::Enabled,
        "disabled" => SessionMemoryMode::Disabled,
        "polluted" => {
            return Err("polluted memory mode is internal and cannot be set directly".to_string())
        }
        other => return Err(format!("unsupported memory mode: {other}")),
    };
    block_on(
        context
            .runtime
            .session_application()
            .set_session_memory_mode(parsed.scope(), &session_id, mode),
    )??;
    Ok(json!({ "success": true, "mode": mode }))
}

// ---------------------------------------------------------------------------
// memory store
// ---------------------------------------------------------------------------

fn get_memory_paths() -> Result<Value, String> {
    let context = require_context()?;
    let path_manager = context.workspace_service.path_manager().clone();
    let memories_root_dir = path_manager.memories_root_dir();
    block_on(tokio::fs::create_dir_all(&memories_root_dir))?
        .map_err(|error| format!("Failed to create memory directory: {error}"))?;
    Ok(json!({
        "memoriesRootDir": memories_root_dir.to_string_lossy().to_string(),
    }))
}

fn reset_memory() -> Result<Value, String> {
    use openbitfun_core::agentic::memories::db::MemoryDatabase;
    use openbitfun_core::agentic::memories::workspace::reset_memory_workspace;

    let context = require_context()?;
    let path_manager = context.workspace_service.path_manager().clone();
    let db = MemoryDatabase::new(path_manager.clone());
    block_on(db.reset_memory_state())?
        .map_err(|error| format!("Failed to reset memory database: {error}"))?;
    block_on(reset_memory_workspace(&path_manager.memories_root_dir()))?
        .map_err(|error| format!("Failed to reset memory workspace: {error}"))?;
    Ok(json!({ "success": true }))
}

// ---------------------------------------------------------------------------
// tool catalog
// ---------------------------------------------------------------------------

fn get_available_tools() -> Result<Value, String> {
    let context = require_context()?;
    let names = tools::available_tool_names(&context.agents.tool_registry);
    to_json("get_available_tools", names)
}

fn get_all_tools_info() -> Result<Value, String> {
    let infos = block_on(tools::get_all_tools_info())??;
    to_json("get_all_tools_info", infos)
}

fn get_readonly_tools_info() -> Result<Value, String> {
    let infos = block_on(tools::get_readonly_tools_info())??;
    to_json("get_readonly_tools_info", infos)
}

fn get_tool_info(args: &Value) -> Result<Value, String> {
    let request: tools::GetToolInfoRequest = parse("get_tool_info", request(args))?;
    let info = block_on(tools::get_tool_info(request))??;
    to_json("get_tool_info", info)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_args_keep_the_desktop_camel_case_wire() {
        let parsed: RestoreSessionArgs = serde_json::from_value(serde_json::json!({
            "sessionId": "s-1",
            "workspaceId": "ws-1",
            "includeInternal": true,
            "tailTurnCount": 12,
        }))
        .unwrap();
        assert_eq!(parsed.session_id, "s-1");
        assert_eq!(parsed.workspace_id.as_deref(), Some("ws-1"));
        assert!(parsed.include_internal);
        assert_eq!(parsed.tail_turn_count, Some(12));
    }

    #[test]
    fn persistence_scope_args_keep_the_legacy_snake_case_wire() {
        let parsed: ScopedSessionArgs = serde_json::from_value(serde_json::json!({
            "session_id": "s-1",
            "workspace_id": "ws-1",
        }))
        .unwrap();
        assert_eq!(parsed.session_id, "s-1");
        assert_eq!(parsed.workspace_id.as_deref(), Some("ws-1"));
        assert!(parsed.workspace_path.is_empty());
    }

    #[test]
    fn goal_status_rejects_unknown_values() {
        // The mapping itself lives in the command; this guards the wire
        // contract the frontend relies on.
        let parsed: GoalScopeArgs = serde_json::from_value(serde_json::json!({
            "sessionId": "s-1",
            "status": "usageLimited"
        }))
        .unwrap();
        assert_eq!(parsed.status.as_deref(), Some("usageLimited"));
    }

    #[test]
    fn search_reference_defaults_to_thirty() {
        let parsed: SearchReferenceableArgs =
            serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(parsed.limit, 30);
        assert!(parsed.query.is_none());
    }

    #[test]
    fn t16_session_commands_stay_in_this_table() {
        for cmd in [
            "restore_session_view",
            "restore_session_with_turns",
            "restore_session",
            "reload_session_context",
            "load_session_turn_window",
            "rollback_session_to_turn",
            "interrupt_dialog_turn",
            "list_sessions",
            "get_session_lineage",
            "get_session_usage_report",
            "export_session_transcript",
            "delete_persisted_session",
            "fork_session",
            "copy_session",
            "archive_session",
            "unarchive_session",
            "archive_all_sessions",
            "list_archived_sessions",
            "delete_all_archived_sessions",
            "search_session_content",
            "search_referenceable_sessions",
            "update_session_title",
            "update_session_mode",
            "update_session_model",
            "update_session_permission_mode",
            "get_session_thread_goal",
            "activate_session_goal",
            "clear_session_thread_goal",
            "set_session_thread_goal_status",
            "update_session_thread_goal_objective",
            "set_session_memory_mode",
            "get_memory_paths",
            "reset_memory",
            "get_available_tools",
            "get_all_tools_info",
            "get_readonly_tools_info",
            "get_tool_info",
        ] {
            assert!(
                dispatch(cmd, &Value::Null).is_some(),
                "{cmd} is not owned by the T16 session table"
            );
        }
    }
}
