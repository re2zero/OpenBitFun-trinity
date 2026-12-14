//! Changes / operations panel: desktop parity over the shared services.
//!
//! Mirrors the desktop handlers in src/apps/desktop/src/api/snapshot_service.rs.
//! Every command runs deferred ([`super::deferred`]): the bodies call
//! services only and never touch the GPUI `App`.
//!
//! The scope model is the desktop's, unchanged. A request names its workspace
//! by ID (the pre-ID wire may still send `workspacePath` with the SSH facts),
//! the shared workspace service resolves it, and the host-resolved kind alone
//! decides whether the snapshot runtime may be touched. Reads hold the same
//! session read permit the desktop takes, so a staged Session undo bounds what
//! the panel sees; mutations take the same maintenance and mutation permits.
//!
//! Nothing here opens an SSH connection. A remote workspace answers the
//! desktop's explicit refusal for every mutation, and the two operation reads
//! see only the history recorded in controller storage. The six outcome events
//! ride the face hop under the desktop's wire names.

use std::collections::BTreeSet;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use openbitfun_core::agentic::session::CoreSessionStorePort;
use openbitfun_core::agentic::workspace::WorkspaceBinding;
use openbitfun_core::product_runtime::{
    CoreSessionMaintenancePermit, CoreSessionMutationPermit, CoreSessionReadPermit,
};
use openbitfun_core::service::snapshot::{
    ensure_snapshot_manager_for_workspace, get_snapshot_manager_for_workspace,
    initialize_snapshot_manager_for_workspace, open_snapshot_history_for_workspace,
    open_snapshot_manager_for_view, FileChangeEntry, OperationType, SnapshotManager,
};
use openbitfun_core::service::workspace::WorkspaceKind;
use openbitfun_product_commands::runtime::{DesktopRuntimeContext, DesktopSessionScopeRequest};
use openbitfun_runtime_ports::{AgentSessionWorkspaceLocation, SessionStorePort};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::commands::{block_on, parse, request, require_context, to_json};
use super::event_pump::push_frontend_event;

/// The commands this domain owns; [`super::parity`] mounts the table by this
/// list and checks it against [`dispatch`].
pub(crate) const COMMANDS: &[&str] = &[
    "accept_file",
    "accept_operation",
    "accept_session",
    "get_all_modified_files",
    "get_baseline_snapshot_diff",
    "get_file_change_history",
    "get_operation_diff",
    "get_operation_summary",
    "get_session_file_diff_stats",
    "get_session_files",
    "get_session_operations",
    "get_session_stats",
    "get_session_turns",
    "get_snapshot_sessions",
    "get_snapshot_system_stats",
    "get_turn_files",
    "reject_file",
    "reject_operation",
    "rollback_session",
];

pub(crate) fn dispatch(cmd: &str, args: &Value) -> Option<Result<Value, String>> {
    let payload = request(args);
    let outcome = match cmd {
        "accept_file" => drive(cmd, payload, accept_file),
        "accept_operation" => drive(cmd, payload, accept_operation),
        "accept_session" => drive(cmd, payload, accept_session),
        "get_all_modified_files" => drive(cmd, payload, get_all_modified_files),
        "get_baseline_snapshot_diff" => drive(cmd, payload, get_baseline_snapshot_diff),
        "get_file_change_history" => drive(cmd, payload, get_file_change_history),
        "get_operation_diff" => drive(cmd, payload, get_operation_diff),
        "get_operation_summary" => drive(cmd, payload, get_operation_summary),
        "get_session_file_diff_stats" => drive(cmd, payload, get_session_file_diff_stats),
        "get_session_files" => drive(cmd, payload, get_session_files),
        "get_session_operations" => drive(cmd, payload, get_session_operations),
        "get_session_stats" => drive(cmd, payload, get_session_stats),
        "get_session_turns" => drive(cmd, payload, get_session_turns),
        "get_snapshot_sessions" => drive(cmd, payload, get_snapshot_sessions),
        "get_snapshot_system_stats" => drive(cmd, payload, get_snapshot_system_stats),
        "get_turn_files" => drive(cmd, payload, get_turn_files),
        "reject_file" => drive(cmd, payload, reject_file),
        "reject_operation" => drive(cmd, payload, reject_operation),
        "rollback_session" => drive(cmd, payload, rollback_session),
        _ => return None,
    };
    Some(outcome)
}

/// Parse one request and drive its body on the process runtime, the way the
/// desktop runs one handler as one task: a session permit the body takes is
/// held until the whole command has finished. A request that does not parse
/// is reported before anything is assembled.
fn drive<T, F>(cmd: &str, payload: &Value, body: impl FnOnce(T) -> F) -> Result<Value, String>
where
    T: DeserializeOwned,
    F: Future<Output = Result<Value, String>>,
{
    let parsed: T = parse(cmd, payload)?;
    block_on(body(parsed))?
}

/// The desktop `State<'_, DesktopRuntimeContext>`: the runtime this host
/// assembled.
fn runtime() -> Result<Arc<DesktopRuntimeContext>, String> {
    Ok(require_context()?.runtime.clone())
}

// ---------------------------------------------------------------------------
// outcome events
// ---------------------------------------------------------------------------

/// The events the desktop emits after a successful mutation. The desktop
/// spells them as string literals on `app_handle.emit`; no
/// `openbitfun_events` constant exists for them, so they keep the desktop
/// wire names here.
const SESSION_ROLLED_BACK_EVENT: &str = "session_rolled_back";
const SESSION_ACCEPTED_EVENT: &str = "session_accepted";
const FILE_ACCEPTED_EVENT: &str = "file_accepted";
const FILE_REJECTED_EVENT: &str = "file_rejected";
const OPERATION_ACCEPTED_EVENT: &str = "operation_accepted";
const OPERATION_REJECTED_EVENT: &str = "operation_rejected";

/// The desktop `app_handle.emit`: the event rides the face hop, and a hop
/// that is not wired does not fail the command.
fn emit(name: &str, payload: Value) {
    if !push_frontend_event(name, payload) {
        tracing::debug!(
            target: "web_host",
            "Dropping a snapshot outcome event before the face hop is wired: {name}"
        );
    }
}

// ---------------------------------------------------------------------------
// request types (the desktop wire contract, unchanged)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct SnapshotRemoteScope {
    #[serde(default, alias = "workspaceId")]
    workspace_id: Option<String>,
    /// Host-resolved fact. Never accept a client-supplied classification.
    #[serde(skip)]
    workspace_kind: Option<WorkspaceKind>,
    #[serde(default, alias = "remoteConnectionId")]
    remote_connection_id: Option<String>,
    #[serde(default, alias = "remoteSshHost")]
    remote_ssh_host: Option<String>,
}

impl SnapshotRemoteScope {
    fn declares_remote(&self) -> Result<bool, String> {
        self.workspace_kind
            .as_ref()
            .map(|kind| *kind == WorkspaceKind::Remote)
            .ok_or_else(|| "Snapshot workspace must be resolved by ID before use".into())
    }

    fn id(&self) -> Result<&str, String> {
        self.workspace_id
            .as_deref()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| "Snapshot workspace ID is required".into())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RollbackSessionRequest {
    #[serde(alias = "sessionId")]
    session_id: String,
    #[serde(default)]
    #[serde(alias = "deleteSession")]
    delete_session: bool, // Whether to also delete the session (default false)
    #[serde(default, alias = "workspacePath")]
    workspace_path: String,
    #[serde(flatten)]
    remote_scope: SnapshotRemoteScope,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AcceptSessionRequest {
    #[serde(alias = "sessionId")]
    session_id: String,
    #[serde(default, alias = "workspacePath")]
    workspace_path: String,
    #[serde(flatten)]
    remote_scope: SnapshotRemoteScope,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AcceptFileRequest {
    #[serde(alias = "sessionId")]
    session_id: String,
    #[serde(alias = "filePath")]
    file_path: String,
    #[serde(default, alias = "workspacePath")]
    workspace_path: String,
    #[serde(flatten)]
    remote_scope: SnapshotRemoteScope,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GetSessionFilesRequest {
    #[serde(alias = "sessionId")]
    session_id: String,
    #[serde(default, alias = "workspacePath")]
    workspace_path: String,
    #[serde(flatten)]
    remote_scope: SnapshotRemoteScope,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GetSessionTurnsRequest {
    #[serde(alias = "sessionId")]
    session_id: String,
    #[serde(default, alias = "workspacePath")]
    workspace_path: String,
    #[serde(flatten)]
    remote_scope: SnapshotRemoteScope,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GetTurnFilesRequest {
    #[serde(alias = "sessionId")]
    session_id: String,
    #[serde(alias = "turnIndex")]
    turn_index: usize,
    #[serde(default, alias = "workspacePath")]
    workspace_path: String,
    #[serde(flatten)]
    remote_scope: SnapshotRemoteScope,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GetBaselineSnapshotDiffRequest {
    #[serde(rename = "filePath")]
    file_path: String,
    #[serde(default, alias = "workspacePath")]
    workspace_path: String,
    #[serde(flatten)]
    remote_scope: SnapshotRemoteScope,
}

/// The desktop names these fields in camelCase without `rename`, so the
/// identifiers are the wire keys (the desktop crate allows the style lint
/// crate-wide, `src/apps/desktop/src/lib.rs`).
#[allow(non_snake_case)]
#[derive(Debug, Clone, Serialize, Deserialize)]
struct GetOperationDiffRequest {
    sessionId: String,
    filePath: String,
    #[serde(default)]
    operationId: Option<String>,
    #[serde(default, alias = "workspacePath")]
    workspace_path: String,
    #[serde(flatten)]
    remote_scope: SnapshotRemoteScope,
}

/// Same camelCase wire keys as [`GetOperationDiffRequest`].
#[allow(non_snake_case)]
#[derive(Debug, Clone, Serialize, Deserialize)]
struct GetSessionFileDiffStatsRequest {
    sessionId: String,
    filePath: String,
    #[serde(default, alias = "workspacePath")]
    workspace_path: String,
    #[serde(flatten)]
    remote_scope: SnapshotRemoteScope,
}

/// Same camelCase wire keys as [`GetOperationDiffRequest`].
#[allow(non_snake_case)]
#[derive(Debug, Clone, Serialize, Deserialize)]
struct GetOperationSummaryRequest {
    sessionId: String,
    operationId: String,
    #[serde(default, alias = "workspacePath")]
    workspace_path: String,
    #[serde(flatten)]
    remote_scope: SnapshotRemoteScope,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GetSessionStatsRequest {
    #[serde(alias = "sessionId")]
    session_id: String,
    #[serde(default, alias = "workspacePath")]
    workspace_path: String,
    #[serde(flatten)]
    remote_scope: SnapshotRemoteScope,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GetFileChangeHistoryRequest {
    #[serde(alias = "filePath")]
    file_path: String,
    #[serde(default, alias = "workspacePath")]
    workspace_path: String,
    #[serde(flatten)]
    remote_scope: SnapshotRemoteScope,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GetAllModifiedFilesRequest {
    #[serde(default, alias = "workspacePath")]
    workspace_path: String,
    #[serde(flatten)]
    remote_scope: SnapshotRemoteScope,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SnapshotWorkspaceRequest {
    #[serde(default, alias = "workspacePath")]
    workspace_path: String,
    #[serde(flatten)]
    remote_scope: SnapshotRemoteScope,
}

// ---------------------------------------------------------------------------
// scope resolution (the desktop private helpers)
// ---------------------------------------------------------------------------

async fn resolve_workspace_dir(workspace_path: &str) -> Result<PathBuf, String> {
    if workspace_path.trim().is_empty() {
        return Err("workspacePath is required".to_string());
    }

    let workspace_dir = PathBuf::from(workspace_path);
    // This helper only receives a resolved local workspace IO root.
    if !workspace_dir.exists() {
        return Err(format!(
            "Workspace directory does not exist: {}",
            workspace_path
        ));
    }

    Ok(workspace_dir)
}

async fn resolve_snapshot_scope(
    path: &mut String,
    scope: &mut SnapshotRemoteScope,
) -> Result<(), String> {
    let service = openbitfun_core::service::workspace::get_global_workspace_service()
        .ok_or("Workspace service is unavailable")?;
    let workspace = if let Some(id) = scope.workspace_id.as_deref() {
        service
            .require_workspace(id)
            .await
            .map_err(|e| e.to_string())?
    } else {
        // Temporary 1.0.0 wire upgrade boundary. Business logic never keys by path.
        service
            .resolve_legacy_workspace_reference(
                None,
                path,
                scope.remote_connection_id.as_deref(),
                scope.remote_ssh_host.as_deref(),
            )
            .await
            .map_err(|e| e.to_string())?
            .ok_or("Legacy snapshot workspace cannot be resolved")?
    };
    *path = workspace.root_path.to_string_lossy().into_owned();
    scope.workspace_kind = Some(workspace.workspace_kind);
    scope.workspace_id = Some(workspace.id);
    Ok(())
}

async fn ensure_local_runtime_ownership(
    runtime: &DesktopRuntimeContext,
    scope: &SnapshotRemoteScope,
) -> Result<(), String> {
    runtime
        .session_application()
        .ensure_workspace_runtime_ownership(DesktopSessionScopeRequest {
            workspace_id: Some(scope.id()?.to_owned()),
            workspace_path: String::new(),
            remote_connection_id: None,
            remote_ssh_host: None,
        })
        .await
        .map_err(|error| error.to_string())
}

async fn ensure_snapshot_manager_ready_for(
    workspace_id: &str,
    caller: &str,
) -> Result<Arc<SnapshotManager>, String> {
    let started_at = std::time::Instant::now();
    let binding = WorkspaceBinding::resolve(workspace_id)
        .await
        .map_err(|e| e.to_string())?;
    if binding.is_remote() {
        return Err("Local snapshot manager requires a local workspace".into());
    }
    let workspace_dir = resolve_workspace_dir(&binding.root_path_string()).await?;

    if let Some(manager) = get_snapshot_manager_for_workspace(workspace_id) {
        let duration_ms = started_at.elapsed().as_millis();
        if duration_ms >= 20 {
            tracing::debug!(
                target: "web_host",
                "Snapshot manager ready: caller={}, workspace={}, source=cache, duration_ms={}",
                caller,
                workspace_dir.display(),
                duration_ms
            );
        }
        return Ok(manager);
    }

    tracing::info!(
        target: "web_host",
        "Snapshot manager missing, initializing lazily: caller={}, workspace={}",
        caller,
        workspace_dir.display()
    );

    initialize_snapshot_manager_for_workspace(workspace_id, None)
        .await
        .map_err(|e| {
            format!(
                "Failed to initialize snapshot system for workspace {}: {}",
                workspace_dir.display(),
                e
            )
        })?;

    let manager = ensure_snapshot_manager_for_workspace(workspace_id)
        .map_err(|e| format!("Failed to get snapshot manager: {}", e))?;
    tracing::debug!(
        target: "web_host",
        "Snapshot manager ready: caller={}, workspace={}, source=lazy_init, duration_ms={}",
        caller,
        workspace_dir.display(),
        started_at.elapsed().as_millis()
    );
    Ok(manager)
}

async fn ensure_local_snapshot_mutation_path(
    workspace_path: &str,
    remote_scope: &SnapshotRemoteScope,
) -> Result<(), String> {
    if remote_scope.declares_remote()? {
        return Err(format!(
            "Snapshot system not supported for remote workspace: {}",
            workspace_path
        ));
    }
    Ok(())
}

async fn ensure_complete_rollback_supported(
    workspace_path: &str,
    remote_scope: &SnapshotRemoteScope,
    explicit_location: Option<AgentSessionWorkspaceLocation>,
) -> Result<(), String> {
    let is_remote = remote_scope.declares_remote()?
        || explicit_location == Some(AgentSessionWorkspaceLocation::Remote);
    if is_remote {
        return Err(format!(
            "Complete rollback is not supported for remote workspaces because complete file snapshot coverage is unavailable. No workspace files or session messages were changed: {workspace_path}"
        ));
    }
    Ok(())
}

async fn snapshot_manager_for_view(
    workspace_path: &str,
    remote_scope: &SnapshotRemoteScope,
) -> Result<Arc<SnapshotManager>, String> {
    if remote_scope.declares_remote()? {
        return Err(format!(
            "Snapshot view unavailable (snapshot_remote_workspace_unavailable): remote workspace {} has no local snapshot runtime",
            workspace_path
        ));
    }
    open_snapshot_manager_for_view(remote_scope.id()?)
        .await
        .map_err(|error| format!("Failed to open snapshot view: {error}"))
}

/// Only immutable, persisted operation facts are available without a live
/// workspace. The full Session rollback and current-file view keep their own
/// coverage requirements.
async fn snapshot_manager_for_recorded_operation(
    workspace_path: &str,
    remote_scope: &SnapshotRemoteScope,
) -> Result<Arc<SnapshotManager>, String> {
    if !remote_scope.declares_remote()? {
        return snapshot_manager_for_view(workspace_path, remote_scope).await;
    }
    open_snapshot_history_for_workspace(remote_scope.id()?)
        .await
        .map_err(|error| format!("Snapshot operation view unavailable: {error}"))
}

struct SnapshotHistoryMutation {
    _maintenance: CoreSessionMaintenancePermit,
    _mutation: CoreSessionMutationPermit,
    _storage_path: PathBuf,
}

async fn begin_snapshot_history_read_for_scope(
    runtime: &DesktopRuntimeContext,
    workspace_path: &str,
    session_id: &str,
    remote_scope: &SnapshotRemoteScope,
) -> Result<CoreSessionReadPermit, String> {
    // Warm the snapshot view before taking the exclusive session read permit.
    // The first view open for a workspace loads the entire snapshot index from
    // disk; holding the session mutation lock across that load stalls every
    // waiter on the same session, including the next dialog-turn start. After
    // warming, the caller's in-permit view lookup is a cache hit.
    if remote_scope.declares_remote()? {
        snapshot_manager_for_recorded_operation(workspace_path, remote_scope).await?;
    } else {
        open_snapshot_manager_for_view(remote_scope.id()?)
            .await
            .map_err(|error| format!("Failed to open snapshot view: {error}"))?;
    }
    let compatibility = runtime.session_application().compatibility();
    let storage_path = CoreSessionStorePort::default()
        .resolve_workspace_storage(remote_scope.id()?)
        .await
        .map_err(|e| e.to_string())?
        .effective_storage_path;
    let read = if remote_scope.declares_remote()? {
        let identity = WorkspaceBinding::resolve(remote_scope.id()?)
            .await
            .map_err(|e| e.to_string())?
            .session_identity;
        compatibility
            .begin_persisted_session_read_for_workspace(&storage_path, session_id, &identity)
            .await
    } else {
        compatibility
            .begin_persisted_session_read(&storage_path, session_id)
            .await
    };
    read.map_err(|error| format!("Failed to open a consistent snapshot view: {error}"))
}

async fn begin_snapshot_history_mutation(
    runtime: &DesktopRuntimeContext,
    remote_scope: &SnapshotRemoteScope,
    session_id: &str,
) -> Result<SnapshotHistoryMutation, String> {
    let compatibility = runtime.session_application().compatibility();
    let storage_path = CoreSessionStorePort::default()
        .resolve_workspace_storage(remote_scope.id()?)
        .await
        .map_err(|e| e.to_string())?
        .effective_storage_path;
    compatibility
        .ensure_session_loaded_from_storage_path(&storage_path, session_id, false)
        .await
        .map_err(|error| format!("Failed to load session before snapshot mutation: {error}"))?;
    let maintenance = compatibility
        .begin_session_maintenance(&storage_path, session_id, 2_000)
        .await
        .map_err(|error| format!("Failed to quiesce session before snapshot mutation: {error}"))?;
    let mutation = compatibility
        .begin_persisted_session_mutation(&storage_path, session_id)
        .await
        .map_err(|error| format!("Failed to lock snapshot mutation: {error}"))?;
    compatibility
        .commit_session_revert_before_snapshot_mutation(&mutation)
        .await
        .map_err(|error| {
            format!("Failed to commit the staged Session undo before snapshot mutation: {error}")
        })?;
    Ok(SnapshotHistoryMutation {
        _maintenance: maintenance,
        _mutation: mutation,
        _storage_path: storage_path,
    })
}

// ---------------------------------------------------------------------------
// mutations
// ---------------------------------------------------------------------------

async fn rollback_session(mut request: RollbackSessionRequest) -> Result<Value, String> {
    let runtime = runtime()?;
    resolve_snapshot_scope(&mut request.workspace_path, &mut request.remote_scope).await?;
    ensure_complete_rollback_supported(&request.workspace_path, &request.remote_scope, None)
        .await?;
    ensure_local_runtime_ownership(&runtime, &request.remote_scope).await?;
    let _history_mutation =
        begin_snapshot_history_mutation(&runtime, &request.remote_scope, &request.session_id)
            .await?;

    let manager =
        ensure_snapshot_manager_ready_for(request.remote_scope.id()?, "rollback_session").await?;

    let restored_files = manager
        .rollback_session(&request.session_id)
        .await
        .map_err(|e| format!("Failed to rollback session: {}", e))?;

    let restored_files_str: Vec<String> = restored_files
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect();

    emit(
        SESSION_ROLLED_BACK_EVENT,
        json!({
            "session_id": request.session_id,
            "files_count": restored_files_str.len(),
            "session_deleted": request.delete_session,
        }),
    );

    to_json("rollback_session", restored_files_str)
}

async fn accept_session(mut request: AcceptSessionRequest) -> Result<Value, String> {
    let runtime = runtime()?;
    resolve_snapshot_scope(&mut request.workspace_path, &mut request.remote_scope).await?;
    ensure_local_snapshot_mutation_path(&request.workspace_path, &request.remote_scope).await?;
    ensure_local_runtime_ownership(&runtime, &request.remote_scope).await?;
    let _history_mutation =
        begin_snapshot_history_mutation(&runtime, &request.remote_scope, &request.session_id)
            .await?;
    let manager =
        ensure_snapshot_manager_ready_for(request.remote_scope.id()?, "accept_session").await?;

    manager
        .accept_session(&request.session_id)
        .await
        .map_err(|e| format!("Failed to accept session: {}", e))?;

    emit(
        SESSION_ACCEPTED_EVENT,
        json!({
            "session_id": request.session_id,
        }),
    );

    Ok(json!({
        "success": true,
        "message": "Session changes accepted"
    }))
}

async fn accept_file(mut request: AcceptFileRequest) -> Result<Value, String> {
    let runtime = runtime()?;
    resolve_snapshot_scope(&mut request.workspace_path, &mut request.remote_scope).await?;
    ensure_local_snapshot_mutation_path(&request.workspace_path, &request.remote_scope).await?;
    ensure_local_runtime_ownership(&runtime, &request.remote_scope).await?;
    let _history_mutation =
        begin_snapshot_history_mutation(&runtime, &request.remote_scope, &request.session_id)
            .await?;
    let manager =
        ensure_snapshot_manager_ready_for(request.remote_scope.id()?, "accept_file").await?;

    manager
        .accept_file(&request.session_id, &request.file_path)
        .await
        .map_err(|e| format!("Failed to accept file: {}", e))?;

    emit(
        FILE_ACCEPTED_EVENT,
        json!({
            "session_id": request.session_id,
            "file_path": request.file_path,
        }),
    );

    Ok(json!({
        "success": true,
        "message": "File changes accepted"
    }))
}

async fn reject_file(mut request: AcceptFileRequest) -> Result<Value, String> {
    let runtime = runtime()?;
    resolve_snapshot_scope(&mut request.workspace_path, &mut request.remote_scope).await?;
    ensure_local_snapshot_mutation_path(&request.workspace_path, &request.remote_scope).await?;
    ensure_local_runtime_ownership(&runtime, &request.remote_scope).await?;
    let _history_mutation =
        begin_snapshot_history_mutation(&runtime, &request.remote_scope, &request.session_id)
            .await?;
    let manager =
        ensure_snapshot_manager_ready_for(request.remote_scope.id()?, "reject_file").await?;

    let restored_files = manager
        .reject_file(&request.session_id, &request.file_path)
        .await
        .map_err(|e| format!("Failed to reject file: {}", e))?;

    let restored_files_str: Vec<String> = restored_files
        .iter()
        .map(|path| path.to_string_lossy().to_string())
        .collect();

    emit(
        FILE_REJECTED_EVENT,
        json!({
            "session_id": request.session_id,
            "file_path": request.file_path,
            "restored_files": restored_files_str,
        }),
    );

    Ok(json!({
        "success": true,
        "message": "File changes rejected"
    }))
}

async fn accept_operation(mut request: GetOperationSummaryRequest) -> Result<Value, String> {
    let runtime = runtime()?;
    resolve_snapshot_scope(&mut request.workspace_path, &mut request.remote_scope).await?;
    ensure_local_snapshot_mutation_path(&request.workspace_path, &request.remote_scope).await?;
    ensure_local_runtime_ownership(&runtime, &request.remote_scope).await?;
    let _history_mutation =
        begin_snapshot_history_mutation(&runtime, &request.remote_scope, &request.sessionId)
            .await?;
    let manager =
        ensure_snapshot_manager_ready_for(request.remote_scope.id()?, "accept_operation").await?;

    let summary = manager
        .get_operation_summary(&request.sessionId, &request.operationId)
        .await
        .map_err(|e| format!("Failed to accept operation: {}", e))?;
    let file_path = summary
        .get("file_path")
        .and_then(|value| value.as_str())
        .ok_or_else(|| "Operation file path not found".to_string())?;

    manager
        .accept_file(&request.sessionId, file_path)
        .await
        .map_err(|e| format!("Failed to accept operation: {}", e))?;

    emit(
        OPERATION_ACCEPTED_EVENT,
        json!({
            "session_id": request.sessionId,
            "operation_id": request.operationId,
            "file_path": file_path,
        }),
    );

    Ok(json!({
        "success": true,
        "message": "Operation accepted"
    }))
}

async fn reject_operation(mut request: GetOperationSummaryRequest) -> Result<Value, String> {
    let runtime = runtime()?;
    resolve_snapshot_scope(&mut request.workspace_path, &mut request.remote_scope).await?;
    ensure_local_snapshot_mutation_path(&request.workspace_path, &request.remote_scope).await?;
    ensure_local_runtime_ownership(&runtime, &request.remote_scope).await?;
    let _history_mutation =
        begin_snapshot_history_mutation(&runtime, &request.remote_scope, &request.sessionId)
            .await?;
    let manager =
        ensure_snapshot_manager_ready_for(request.remote_scope.id()?, "reject_operation").await?;

    let summary = manager
        .get_operation_summary(&request.sessionId, &request.operationId)
        .await
        .map_err(|e| format!("Failed to reject operation: {}", e))?;
    let file_path = summary
        .get("file_path")
        .and_then(|value| value.as_str())
        .ok_or_else(|| "Operation file path not found".to_string())?;

    let restored_files = manager
        .reject_file(&request.sessionId, file_path)
        .await
        .map_err(|e| format!("Failed to reject operation: {}", e))?;

    let restored_files_str: Vec<String> = restored_files
        .iter()
        .map(|path| path.to_string_lossy().to_string())
        .collect();

    emit(
        OPERATION_REJECTED_EVENT,
        json!({
            "session_id": request.sessionId,
            "operation_id": request.operationId,
            "file_path": file_path,
            "restored_files": restored_files_str,
        }),
    );

    Ok(json!({
        "success": true,
        "message": "Operation rejected"
    }))
}

// ---------------------------------------------------------------------------
// reads
// ---------------------------------------------------------------------------

async fn get_session_files(mut request: GetSessionFilesRequest) -> Result<Value, String> {
    let runtime = runtime()?;
    resolve_snapshot_scope(&mut request.workspace_path, &mut request.remote_scope).await?;
    ensure_local_snapshot_mutation_path(&request.workspace_path, &request.remote_scope).await?;
    let read = begin_snapshot_history_read_for_scope(
        &runtime,
        &request.workspace_path,
        &request.session_id,
        &request.remote_scope,
    )
    .await?;
    let manager = snapshot_manager_for_view(&request.workspace_path, &request.remote_scope).await?;
    let files = manager
        .get_session_files_before(&request.session_id, read.visible_turn_end())
        .await
        .map_err(|error| format!("Failed to get session files: {error}"))?;
    let files: Vec<String> = files
        .into_iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    to_json("get_session_files", files)
}

async fn get_session_turns(mut request: GetSessionTurnsRequest) -> Result<Value, String> {
    let runtime = runtime()?;
    resolve_snapshot_scope(&mut request.workspace_path, &mut request.remote_scope).await?;
    ensure_local_snapshot_mutation_path(&request.workspace_path, &request.remote_scope).await?;
    let read = begin_snapshot_history_read_for_scope(
        &runtime,
        &request.workspace_path,
        &request.session_id,
        &request.remote_scope,
    )
    .await?;
    let manager = snapshot_manager_for_view(&request.workspace_path, &request.remote_scope).await?;
    let turns = manager
        .get_session_turns_before(&request.session_id, read.visible_turn_end())
        .await
        .map_err(|error| format!("Failed to get session turns: {error}"))?;
    to_json("get_session_turns", turns)
}

async fn get_turn_files(mut request: GetTurnFilesRequest) -> Result<Value, String> {
    let runtime = runtime()?;
    resolve_snapshot_scope(&mut request.workspace_path, &mut request.remote_scope).await?;
    ensure_local_snapshot_mutation_path(&request.workspace_path, &request.remote_scope).await?;
    let read = begin_snapshot_history_read_for_scope(
        &runtime,
        &request.workspace_path,
        &request.session_id,
        &request.remote_scope,
    )
    .await?;
    let manager = snapshot_manager_for_view(&request.workspace_path, &request.remote_scope).await?;
    let files = manager
        .get_turn_files_before(
            &request.session_id,
            request.turn_index,
            read.visible_turn_end(),
        )
        .await
        .map_err(|e| format!("Failed to get turn files: {}", e))?;
    let files: Vec<String> = files
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect();
    to_json("get_turn_files", files)
}

async fn get_operation_diff(mut request: GetOperationDiffRequest) -> Result<Value, String> {
    let runtime = runtime()?;
    resolve_snapshot_scope(&mut request.workspace_path, &mut request.remote_scope).await?;
    if request.remote_scope.declares_remote()?
        && request
            .operationId
            .as_deref()
            .is_none_or(|id| id.trim().is_empty())
    {
        return Err("Remote snapshot views require a recorded operationId; a current-workspace diff is not available offline".into());
    }
    let read = begin_snapshot_history_read_for_scope(
        &runtime,
        &request.workspace_path,
        &request.sessionId,
        &request.remote_scope,
    )
    .await?;
    let manager =
        snapshot_manager_for_recorded_operation(&request.workspace_path, &request.remote_scope)
            .await?;

    let diff = match request.operationId.as_deref() {
        Some(operation_id) => {
            manager
                .get_operation_diff_before(
                    &request.sessionId,
                    &request.filePath,
                    operation_id,
                    read.visible_turn_end(),
                )
                .await
        }
        None => {
            manager
                .get_file_diff_before(
                    &request.sessionId,
                    &request.filePath,
                    None,
                    read.visible_turn_end(),
                )
                .await
        }
    }
    .map_err(|error| format!("Failed to get operation diff: {error}"))?;

    let original = diff
        .get("original_content")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let modified = diff
        .get("modified_content")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    tracing::debug!(
        target: "web_host",
        "get_operation_diff: session_id={} file_path={} operation_id={:?} original_len={} modified_len={} identical={}",
        request.sessionId,
        request.filePath,
        request.operationId,
        original.len(),
        modified.len(),
        original == modified
    );

    Ok(json!({
        "filePath": diff.get("file_path").and_then(|v| v.as_str()).unwrap_or(&request.filePath),
        "originalContent": original.to_string(),
        "modifiedContent": modified.to_string(),
        "anchorLine": diff.get("anchor_line").and_then(|v| v.as_u64()),
    }))
}

async fn get_session_file_diff_stats(
    mut request: GetSessionFileDiffStatsRequest,
) -> Result<Value, String> {
    let runtime = runtime()?;
    resolve_snapshot_scope(&mut request.workspace_path, &mut request.remote_scope).await?;
    ensure_local_snapshot_mutation_path(&request.workspace_path, &request.remote_scope).await?;
    let read = begin_snapshot_history_read_for_scope(
        &runtime,
        &request.workspace_path,
        &request.sessionId,
        &request.remote_scope,
    )
    .await?;
    let manager = snapshot_manager_for_view(&request.workspace_path, &request.remote_scope).await?;

    let stats = manager
        .get_session_file_diff_stats_before(
            &request.sessionId,
            &request.filePath,
            read.visible_turn_end(),
        )
        .await
        .map_err(|e| format!("Failed to get session file diff stats: {}", e))?;

    serde_json::to_value(&stats).map_err(|e| e.to_string())
}

async fn get_operation_summary(mut request: GetOperationSummaryRequest) -> Result<Value, String> {
    let runtime = runtime()?;
    resolve_snapshot_scope(&mut request.workspace_path, &mut request.remote_scope).await?;
    let read = begin_snapshot_history_read_for_scope(
        &runtime,
        &request.workspace_path,
        &request.sessionId,
        &request.remote_scope,
    )
    .await?;
    let manager =
        snapshot_manager_for_recorded_operation(&request.workspace_path, &request.remote_scope)
            .await?;

    let summary = manager
        .get_operation_summary_before(
            &request.sessionId,
            &request.operationId,
            read.visible_turn_end(),
        )
        .await
        .map_err(|e| format!("Failed to get operation summary: {}", e))?;

    Ok(json!({
        "operationId": summary.get("operation_id").and_then(|v| v.as_str()).unwrap_or(&request.operationId),
        "sessionId": summary.get("session_id").and_then(|v| v.as_str()).unwrap_or(&request.sessionId),
        "turnIndex": summary.get("turn_index").and_then(|v| v.as_u64()),
        "seqInTurn": summary.get("seq_in_turn").and_then(|v| v.as_u64()),
        "filePath": summary.get("file_path").and_then(|v| v.as_str()),
        "operationType": summary.get("operation_type").and_then(|v| v.as_str()),
        "toolName": summary.get("tool_name").and_then(|v| v.as_str()),
        "linesAdded": summary.get("lines_added").and_then(|v| v.as_u64()),
        "linesRemoved": summary.get("lines_removed").and_then(|v| v.as_u64()),
    }))
}

async fn get_session_operations(mut request: GetSessionFilesRequest) -> Result<Value, String> {
    let runtime = runtime()?;
    resolve_snapshot_scope(&mut request.workspace_path, &mut request.remote_scope).await?;
    ensure_local_snapshot_mutation_path(&request.workspace_path, &request.remote_scope).await?;
    let read = begin_snapshot_history_read_for_scope(
        &runtime,
        &request.workspace_path,
        &request.session_id,
        &request.remote_scope,
    )
    .await?;
    let manager = snapshot_manager_for_view(&request.workspace_path, &request.remote_scope).await?;
    let session = manager
        .get_session_before(&request.session_id, read.visible_turn_end())
        .await
        .map_err(|e| format!("Failed to get session operations: {}", e))?;

    let operations: Vec<Value> = session
        .operations
        .into_iter()
        .map(|operation| {
            let operation_type = match operation.operation_type {
                OperationType::Create => "create",
                OperationType::Modify => "modify",
                OperationType::Delete => "delete",
                OperationType::Rename => "rename",
            };

            json!({
                "operation_id": operation.operation_id,
                "session_id": operation.session_id,
                "turn_index": operation.turn_index,
                "seq_in_turn": operation.seq_in_turn,
                "file_path": operation.file_path.to_string_lossy().to_string(),
                "tool_name": operation.tool_context.tool_name,
                "operation_type": operation_type,
                "status": "applied",
                "timestamp": chrono::DateTime::<chrono::Utc>::from(operation.timestamp).to_rfc3339(),
                "diff_summary": {
                    "lines_added": operation.diff_summary.lines_added,
                    "lines_removed": operation.diff_summary.lines_removed,
                    "blocks_changed": operation.diff_summary.lines_modified,
                }
            })
        })
        .collect();

    Ok(Value::Array(operations))
}

async fn get_session_stats(mut request: GetSessionStatsRequest) -> Result<Value, String> {
    let runtime = runtime()?;
    resolve_snapshot_scope(&mut request.workspace_path, &mut request.remote_scope).await?;
    ensure_local_snapshot_mutation_path(&request.workspace_path, &request.remote_scope).await?;
    let read = begin_snapshot_history_read_for_scope(
        &runtime,
        &request.workspace_path,
        &request.session_id,
        &request.remote_scope,
    )
    .await?;
    let manager = snapshot_manager_for_view(&request.workspace_path, &request.remote_scope).await?;
    manager
        .get_session_stats_before(&request.session_id, read.visible_turn_end())
        .await
        .map_err(|error| format!("Failed to get session stats: {error}"))
}

async fn get_snapshot_system_stats(mut request: SnapshotWorkspaceRequest) -> Result<Value, String> {
    resolve_snapshot_scope(&mut request.workspace_path, &mut request.remote_scope).await?;
    let manager = snapshot_manager_for_view(&request.workspace_path, &request.remote_scope).await?;

    let stats = manager
        .get_system_stats()
        .await
        .map_err(|e| format!("Failed to get system stats: {}", e))?;

    Ok(stats)
}

async fn get_snapshot_sessions(mut request: SnapshotWorkspaceRequest) -> Result<Value, String> {
    resolve_snapshot_scope(&mut request.workspace_path, &mut request.remote_scope).await?;
    ensure_local_snapshot_mutation_path(&request.workspace_path, &request.remote_scope).await?;
    let manager = snapshot_manager_for_view(&request.workspace_path, &request.remote_scope).await?;

    let sessions = manager
        .list_sessions()
        .await
        .map_err(|e| format!("Failed to list snapshot sessions: {}", e))?;
    to_json("get_snapshot_sessions", sessions)
}

async fn get_file_change_history(
    mut request: GetFileChangeHistoryRequest,
) -> Result<Value, String> {
    let runtime = runtime()?;
    resolve_snapshot_scope(&mut request.workspace_path, &mut request.remote_scope).await?;
    ensure_local_snapshot_mutation_path(&request.workspace_path, &request.remote_scope).await?;
    let manager = snapshot_manager_for_view(&request.workspace_path, &request.remote_scope).await?;

    let file_path = PathBuf::from(&request.file_path);
    let session_ids = manager
        .list_sessions()
        .await
        .map_err(|error| format!("Failed to list snapshot sessions: {error}"))?;
    let mut changes = Vec::new();
    for session_id in session_ids {
        let read = begin_snapshot_history_read_for_scope(
            &runtime,
            &request.workspace_path,
            &session_id,
            &request.remote_scope,
        )
        .await?;
        let session = manager
            .get_session_before(&session_id, read.visible_turn_end())
            .await
            .map_err(|error| format!("Failed to get file change history: {error}"))?;
        changes.extend(
            session
                .operations
                .into_iter()
                .filter(|operation| operation.file_path == file_path)
                .map(|operation| FileChangeEntry {
                    session_id: operation.session_id,
                    turn_index: operation.turn_index,
                    snapshot_id: operation
                        .before_snapshot_id
                        .unwrap_or_else(|| format!("empty_snapshot_{}", operation.operation_id)),
                    timestamp: operation.timestamp,
                    operation_type: operation.operation_type,
                    tool_name: operation.tool_context.tool_name,
                }),
        );
        drop(read);
    }
    changes.sort_by_key(|entry| (entry.session_id.clone(), entry.turn_index, entry.timestamp));

    serde_json::to_value(changes).map_err(|e| format!("Serialization failed: {}", e))
}

async fn get_all_modified_files(mut request: GetAllModifiedFilesRequest) -> Result<Value, String> {
    let runtime = runtime()?;
    resolve_snapshot_scope(&mut request.workspace_path, &mut request.remote_scope).await?;
    ensure_local_snapshot_mutation_path(&request.workspace_path, &request.remote_scope).await?;
    let manager = snapshot_manager_for_view(&request.workspace_path, &request.remote_scope).await?;

    let session_ids = manager
        .list_sessions()
        .await
        .map_err(|error| format!("Failed to list snapshot sessions: {error}"))?;
    let mut files = BTreeSet::new();
    for session_id in session_ids {
        let read = begin_snapshot_history_read_for_scope(
            &runtime,
            &request.workspace_path,
            &session_id,
            &request.remote_scope,
        )
        .await?;
        files.extend(
            manager
                .get_session_files_before(&session_id, read.visible_turn_end())
                .await
                .map_err(|error| format!("Failed to get modified files: {error}"))?,
        );
        drop(read);
    }

    let files: Vec<String> = files
        .into_iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    to_json("get_all_modified_files", files)
}

async fn get_baseline_snapshot_diff(
    mut request: GetBaselineSnapshotDiffRequest,
) -> Result<Value, String> {
    resolve_snapshot_scope(&mut request.workspace_path, &mut request.remote_scope).await?;
    let manager = snapshot_manager_for_view(&request.workspace_path, &request.remote_scope).await?;

    let file_path = PathBuf::from(&request.file_path);

    let (baseline_content, current_content) = {
        let snapshot_service = manager.get_snapshot_service();
        let snapshot_service = snapshot_service.read().await;

        match snapshot_service
            .get_baseline_snapshot_diff(&file_path)
            .await
        {
            Ok(diff) => diff,
            Err(e) => {
                tracing::warn!(
                    target: "web_host",
                    "Failed to get baseline diff: file_path={}, error={}",
                    request.file_path,
                    e
                );
                (String::new(), String::new())
            }
        }
    };

    Ok(json!({
        "filePath": request.file_path,
        "originalContent": baseline_content,
        "modifiedContent": current_content,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "session-1";
    const WORKSPACE_ID: &str = "workspace-1";
    /// What an assembled runtime would need; the test process never has one.
    const UNASSEMBLED: &str = "the product command context is not assembled yet";
    const SOURCE: &str = include_str!("snapshot_commands.rs");

    const MUTATORS: [&str; 6] = [
        "rollback_session",
        "accept_session",
        "accept_file",
        "reject_file",
        "accept_operation",
        "reject_operation",
    ];

    /// `SnapshotAPI.ts` wraps every command's body as `{ request: {...} }` and
    /// spreads `workspaceIdRequest(workspaceId)` into it; the local surface
    /// answers `{ workspaceId }`.
    fn wrapped(body: Value) -> Value {
        let mut fields = body;
        fields
            .as_object_mut()
            .expect("request body fields")
            .insert("workspaceId".into(), Value::String(WORKSPACE_ID.into()));
        json!({ "request": fields })
    }

    /// The request bodies the page really sends, per command.
    fn page_bodies(cmd: &str) -> Vec<Value> {
        match cmd {
            "accept_file" | "reject_file" => {
                vec![json!({ "sessionId": SESSION, "filePath": "/src/main.rs" })]
            }
            "accept_operation" | "reject_operation" | "get_operation_summary" => {
                vec![json!({ "sessionId": SESSION, "operationId": "operation-1" })]
            }
            "accept_session" => vec![json!({ "sessionId": SESSION })],
            "get_all_modified_files" | "get_snapshot_sessions" | "get_snapshot_system_stats" => {
                vec![json!({})]
            }
            "get_baseline_snapshot_diff" => vec![json!({ "filePath": "/src/main.rs" })],
            "get_file_change_history" => vec![json!({ "file_path": "/src/main.rs" })],
            // `getOperationDiff` passes `operationId: undefined` when absent,
            // which JSON serialization drops.
            "get_operation_diff" => vec![
                json!({
                    "sessionId": SESSION,
                    "filePath": "/src/main.rs",
                    "operationId": "operation-1"
                }),
                json!({ "sessionId": SESSION, "filePath": "/src/main.rs" }),
            ],
            "get_session_file_diff_stats" => {
                vec![json!({ "sessionId": SESSION, "filePath": "/src/main.rs" })]
            }
            "get_session_files" | "get_session_stats" | "get_session_turns" => {
                vec![json!({ "session_id": SESSION })]
            }
            "get_session_operations" => vec![json!({ "sessionId": SESSION })],
            "get_turn_files" => vec![json!({ "session_id": SESSION, "turn_index": 3 })],
            // `rollbackSession` sends no flag, `rejectSessionModifications`
            // sends the camelCase one and `rollbackEntireSession` the
            // snake_case one.
            "rollback_session" => vec![
                json!({ "sessionId": SESSION }),
                json!({ "sessionId": SESSION, "deleteSession": true }),
                json!({ "session_id": SESSION, "delete_session": true }),
            ],
            other => panic!("no page body is pinned for `{other}`"),
        }
    }

    /// Drive a helper that needs no product context on a private runtime.
    fn local<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a test runtime")
            .block_on(future)
    }

    fn resolved_scope(kind: WorkspaceKind) -> SnapshotRemoteScope {
        SnapshotRemoteScope {
            workspace_id: Some("opaque-workspace-id".into()),
            workspace_kind: Some(kind),
            ..Default::default()
        }
    }

    /// The source of one command body: from its `async fn` up to the next
    /// top-level one or the test module (the bodies sit together, after the
    /// helpers).
    fn body_of(command: &str) -> &str {
        let start = SOURCE
            .find(&format!("\nasync fn {command}("))
            .unwrap_or_else(|| panic!("{command} remains present"));
        let rest = &SOURCE[start + 1..];
        let end = ["\nasync fn ", "\n#[cfg(test)]"]
            .iter()
            .filter_map(|marker| rest[1..].find(marker).map(|offset| offset + 1))
            .min()
            .unwrap_or(rest.len());
        &rest[..end]
    }

    /// Every `"..."` literal in `text` (the dispatch arms carry no escapes).
    fn quoted(text: &str) -> Vec<&str> {
        let mut rest = text;
        let mut literals = Vec::new();
        while let Some(open) = rest.find('"') {
            let after = &rest[open + 1..];
            let Some(close) = after.find('"') else {
                break;
            };
            literals.push(&after[..close]);
            rest = &after[close + 1..];
        }
        literals
    }

    #[test]
    fn the_table_is_sorted_unique_and_names_the_assignment() {
        let mut sorted = COMMANDS.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted, COMMANDS);
        assert_eq!(COMMANDS.len(), 19);
        // Desktop snapshot commands that were not assigned to this table.
        for cmd in [
            "get_file_diff",
            "check_git_isolation",
            "rollback_session_to_turn",
        ] {
            assert!(!COMMANDS.contains(&cmd), "{cmd} is not owned here");
        }
    }

    #[test]
    fn every_listed_command_is_answered_for_any_argument_shape() {
        for cmd in COMMANDS {
            for args in [Value::Null, json!({}), json!({ "request": {} })] {
                let outcome = dispatch(cmd, &args)
                    .unwrap_or_else(|| panic!("`{cmd}` must stay owned for {args}"));
                assert!(
                    outcome.is_err(),
                    "`{cmd}` has nothing to answer in a bare test process"
                );
            }
        }
    }

    #[test]
    fn an_unlisted_command_is_not_owned() {
        for cmd in ["definitely_not_a_command", "inspect_snapshot_storage"] {
            assert!(dispatch(cmd, &Value::Null).is_none(), "{cmd} is not owned");
            assert!(dispatch(cmd, &json!({ "request": {} })).is_none());
        }
    }

    #[test]
    fn the_dispatch_arms_and_the_table_name_the_same_commands() {
        let dispatch_source = SOURCE
            .split_once("pub(crate) fn dispatch(")
            .expect("dispatch remains present")
            .1
            .split_once("\n}\n")
            .expect("dispatch ends")
            .0;
        let mut arms = quoted(dispatch_source);
        arms.sort_unstable();
        arms.dedup();
        // No arm for a command the table does not list, and no listed command
        // without an arm.
        assert_eq!(arms, COMMANDS);
    }

    #[test]
    fn every_command_accepts_the_payload_the_page_sends() {
        // A request that parses gets as far as the missing product context; one
        // that does not parse is reported before anything is assembled.
        for cmd in COMMANDS {
            for body in page_bodies(cmd) {
                assert_eq!(
                    dispatch(cmd, &wrapped(body.clone())),
                    Some(Err(UNASSEMBLED.to_string())),
                    "`{cmd}` must accept `{body}`"
                );
            }
        }
        // A bare payload (no `request` wrapper) is accepted like the host's
        // other tables.
        assert_eq!(
            dispatch(
                "get_snapshot_sessions",
                &json!({ "workspaceId": WORKSPACE_ID })
            ),
            Some(Err(UNASSEMBLED.to_string()))
        );
    }

    #[test]
    fn every_command_rejects_a_malformed_payload() {
        // (command, request body, what the invalid-request message names). A
        // missing field is reported under its Rust identifier (an alias is not
        // the field name) and a mistyped one without the field name.
        let cases: [(&str, Value, &str); 19] = [
            ("accept_file", json!({ "sessionId": SESSION }), "file_path"),
            (
                "accept_operation",
                json!({ "sessionId": SESSION }),
                "operationId",
            ),
            ("accept_session", json!({}), "session_id"),
            (
                "get_all_modified_files",
                json!({ "workspacePath": 7 }),
                "invalid type",
            ),
            ("get_baseline_snapshot_diff", json!({}), "filePath"),
            ("get_file_change_history", json!({}), "file_path"),
            (
                "get_operation_diff",
                json!({ "sessionId": SESSION }),
                "filePath",
            ),
            (
                "get_operation_summary",
                json!({ "sessionId": SESSION }),
                "operationId",
            ),
            (
                "get_session_file_diff_stats",
                json!({ "sessionId": SESSION }),
                "filePath",
            ),
            ("get_session_files", json!({}), "session_id"),
            ("get_session_operations", json!({}), "session_id"),
            ("get_session_stats", json!({}), "session_id"),
            ("get_session_turns", json!({}), "session_id"),
            (
                "get_snapshot_sessions",
                json!({ "workspacePath": 7 }),
                "invalid type",
            ),
            (
                "get_snapshot_system_stats",
                json!({ "workspacePath": 7 }),
                "invalid type",
            ),
            (
                "get_turn_files",
                json!({ "session_id": SESSION, "turn_index": -1 }),
                "invalid value",
            ),
            ("reject_file", json!({ "sessionId": SESSION }), "file_path"),
            (
                "reject_operation",
                json!({ "sessionId": SESSION }),
                "operationId",
            ),
            ("rollback_session", json!({}), "session_id"),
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
        assert_eq!(covered, COMMANDS, "every command pins a malformed payload");
    }

    #[test]
    fn the_pre_id_wire_keeps_its_placeholders_and_round_trips() {
        // Mirrors the desktop
        // `operation_scope_keeps_legacy_payload_compatibility_and_round_trips_identity`.
        let legacy: GetOperationSummaryRequest = parse(
            "get_operation_summary",
            &json!({
                "sessionId": "session-1",
                "operationId": "operation-1",
                "workspacePath": "/srv/project",
            }),
        )
        .expect("legacy payload");
        assert!(legacy.remote_scope.declares_remote().is_err());

        let remote: GetOperationSummaryRequest = parse(
            "get_operation_summary",
            &json!({
                "sessionId": "session-1",
                "operationId": "operation-1",
                "workspacePath": "/srv/project",
                "remoteConnectionId": "ssh:user@host:22",
                "remoteSshHost": "host",
            }),
        )
        .expect("remote payload");
        let restored: GetOperationSummaryRequest = parse(
            "get_operation_summary",
            &serde_json::to_value(&remote).unwrap(),
        )
        .expect("round trip");
        assert_eq!(
            restored.remote_scope.remote_connection_id.as_deref(),
            Some("ssh:user@host:22")
        );
        assert_eq!(
            restored.remote_scope.remote_ssh_host.as_deref(),
            Some("host")
        );
        assert_eq!(restored.workspace_path, "/srv/project");
        // The host, not the wire, supplies the classification.
        assert!(restored.remote_scope.declares_remote().is_err());

        // The snake_case request family carries the same flattened scope.
        let files: GetSessionFilesRequest = parse(
            "get_session_files",
            &json!({
                "session_id": "session-1", "workspacePath": "/srv/project",
                "remoteConnectionId": "ssh:user@host:22", "remoteSshHost": "host",
            }),
        )
        .expect("legacy file list");
        assert_eq!(files.remote_scope.workspace_id, None);
        assert_eq!(files.workspace_path, "/srv/project");
        assert_eq!(
            files.remote_scope.remote_connection_id.as_deref(),
            Some("ssh:user@host:22")
        );
    }

    #[test]
    fn id_only_wire_round_trip_cannot_supply_the_authoritative_kind() {
        // Mirrors the desktop test of the same name.
        let request: GetSessionFilesRequest = parse(
            "get_session_files",
            &json!({
                "sessionId": "session-1", "workspaceId": "opaque-id", "workspaceKind": "remote",
            }),
        )
        .expect("id-only payload");
        assert_eq!(
            request.remote_scope.workspace_id.as_deref(),
            Some("opaque-id")
        );
        assert!(request.workspace_path.is_empty());
        assert!(request.remote_scope.declares_remote().is_err());
        let restored: GetSessionFilesRequest = parse(
            "get_session_files",
            &serde_json::to_value(&request).unwrap(),
        )
        .expect("round trip");
        assert_eq!(
            restored.remote_scope.workspace_id.as_deref(),
            Some("opaque-id")
        );
    }

    #[test]
    fn the_request_keys_match_the_desktop_structs() {
        // The `session_id` family accepts its camelCase alias ...
        let stats: GetSessionStatsRequest = parse(
            "get_session_stats",
            &json!({ "sessionId": SESSION, "workspacePath": "/w" }),
        )
        .expect("alias");
        assert_eq!(stats.session_id, SESSION);
        assert_eq!(stats.remote_scope.workspace_id, None);
        // ... and `delete_session` is optional on either spelling.
        let rollback: RollbackSessionRequest = parse(
            "rollback_session",
            &json!({ "sessionId": SESSION, "deleteSession": true }),
        )
        .expect("camelCase flag");
        assert!(rollback.delete_session);
        let plain: RollbackSessionRequest =
            parse("rollback_session", &json!({ "sessionId": SESSION })).expect("no flag");
        assert!(!plain.delete_session);
        // The desktop's camelCase-only structs stay exactly that: the port
        // does not widen a wire the desktop rejects.
        let error = parse::<GetOperationSummaryRequest>(
            "get_operation_summary",
            &json!({ "session_id": SESSION, "operationId": "operation-1" }),
        )
        .expect_err("snake_case keys are not this struct's wire");
        assert!(error.contains("invalid request"), "{error}");
    }

    #[test]
    fn an_unresolved_scope_never_claims_a_kind_nor_an_id() {
        let scope = SnapshotRemoteScope::default();
        assert_eq!(
            scope.declares_remote(),
            Err("Snapshot workspace must be resolved by ID before use".to_string())
        );
        assert_eq!(
            scope.id(),
            Err("Snapshot workspace ID is required".to_string())
        );
        // A blank id is no id.
        let blank = SnapshotRemoteScope {
            workspace_id: Some(String::new()),
            ..Default::default()
        };
        assert_eq!(
            blank.id(),
            Err("Snapshot workspace ID is required".to_string())
        );
        let local = resolved_scope(WorkspaceKind::Normal);
        assert_eq!(local.id(), Ok("opaque-workspace-id"));
        assert_eq!(local.declares_remote(), Ok(false));
        assert_eq!(
            resolved_scope(WorkspaceKind::Remote).declares_remote(),
            Ok(true)
        );
    }

    #[test]
    fn an_empty_workspace_root_is_refused() {
        let error = local(resolve_workspace_dir("  ")).expect_err("a root is required");
        assert_eq!(error, "workspacePath is required");
    }

    #[test]
    fn remote_scope_mutation_is_rejected_before_local_side_effects() {
        // Mirrors the desktop test of the same name: nothing below needs a
        // snapshot manager, so a remote scope is refused before one exists.
        let scope = resolved_scope(WorkspaceKind::Remote);
        let error = local(ensure_local_snapshot_mutation_path("/srv/project", &scope))
            .expect_err("remote mutation");
        assert!(
            error.contains("not supported for remote workspace"),
            "{error}"
        );
        let error = local(ensure_complete_rollback_supported(
            "/srv/project",
            &scope,
            None,
        ))
        .expect_err("remote rollback");
        assert!(
            error.contains("complete file snapshot coverage is unavailable"),
            "{error}"
        );
        assert!(error.contains("No workspace files or session messages were changed"));
        // The explicit location outranks a local workspace kind.
        let error = local(ensure_complete_rollback_supported(
            "/srv/project",
            &resolved_scope(WorkspaceKind::Normal),
            Some(AgentSessionWorkspaceLocation::Remote),
        ))
        .expect_err("a remote session cannot roll back completely");
        assert!(error.contains("complete file snapshot coverage is unavailable"));
    }

    #[test]
    fn local_kind_ignores_stale_ssh_metadata() {
        // Mirrors the desktop test of the same name.
        let mut scope = resolved_scope(WorkspaceKind::Normal);
        scope.remote_connection_id = Some("old-connection".into());
        scope.remote_ssh_host = Some("old-host".into());
        local(ensure_complete_rollback_supported(
            "/srv/shared",
            &scope,
            None,
        ))
        .unwrap();
        local(ensure_local_snapshot_mutation_path("/srv/shared", &scope)).unwrap();
    }

    #[test]
    fn every_body_resolves_its_scope_before_touching_the_snapshot_runtime() {
        // An unresolved scope must never open a colliding local history, so
        // the resolution is the first scope step of every body.
        let steps = [
            "resolve_snapshot_scope",
            "ensure_local_snapshot_mutation_path",
            "ensure_complete_rollback_supported",
            "ensure_local_runtime_ownership",
            "begin_snapshot_history_mutation",
            "ensure_snapshot_manager_ready_for",
            "snapshot_manager_for_view",
            "snapshot_manager_for_recorded_operation",
            "begin_snapshot_history_read_for_scope",
        ];
        for cmd in COMMANDS {
            let body = body_of(cmd);
            let first = steps
                .iter()
                .filter_map(|step| body.find(step).map(|at| (at, *step)))
                .min_by_key(|(at, _)| *at)
                .map(|(_, step)| step);
            assert_eq!(
                first,
                Some("resolve_snapshot_scope"),
                "{cmd} must resolve its scope first"
            );
        }
    }

    #[test]
    fn snapshot_mutators_share_session_revert_admission() {
        // Mirrors the desktop test of the same name: every mutation commits a
        // staged Session undo under the shared mutation owner, and refuses a
        // remote scope before any local side effect. A complete rollback has
        // the stricter guard.
        for cmd in MUTATORS {
            let body = body_of(cmd);
            let guard = if cmd == "rollback_session" {
                "ensure_complete_rollback_supported"
            } else {
                "ensure_local_snapshot_mutation_path"
            };
            let guard_at = body
                .find(guard)
                .unwrap_or_else(|| panic!("{cmd} must refuse a remote scope"));
            for step in [
                "ensure_local_runtime_ownership",
                "begin_snapshot_history_mutation",
                "ensure_snapshot_manager_ready_for",
            ] {
                let at = body
                    .find(step)
                    .unwrap_or_else(|| panic!("{cmd} must call {step}"));
                assert!(guard_at < at, "{cmd}: the remote guard must precede {step}");
            }
        }
    }

    #[test]
    fn the_complete_rollback_guard_precedes_the_side_effects() {
        // Mirrors the desktop
        // `rollback_commands_reject_remote_workspaces_before_local_side_effects`.
        let body = body_of("rollback_session");
        let guard = body
            .find("ensure_complete_rollback_supported")
            .expect("complete rollback guard");
        for side_effect in [
            "ensure_local_runtime_ownership",
            "begin_snapshot_history_mutation",
            "ensure_snapshot_manager_ready_for",
            ".rollback_session(",
        ] {
            let at = body
                .find(side_effect)
                .unwrap_or_else(|| panic!("side effect remains present: {side_effect}"));
            assert!(guard < at, "the remote guard must precede {side_effect}");
        }
    }

    #[test]
    fn reads_never_open_a_writer_nor_take_the_mutation_permit() {
        for cmd in COMMANDS.iter().filter(|cmd| !MUTATORS.contains(cmd)) {
            let body = body_of(cmd);
            for forbidden in [
                "ensure_snapshot_manager_ready_for",
                "begin_snapshot_history_mutation",
                "ensure_local_runtime_ownership",
                "initialize_snapshot_manager_for_workspace",
            ] {
                assert!(
                    !body.contains(forbidden),
                    "{cmd} is a read and must not call {forbidden}"
                );
            }
        }
        // The reads that follow a staged Session undo see only the visible turns.
        for cmd in [
            "get_session_files",
            "get_session_turns",
            "get_turn_files",
            "get_operation_diff",
            "get_session_file_diff_stats",
            "get_operation_summary",
            "get_session_operations",
            "get_session_stats",
            "get_file_change_history",
            "get_all_modified_files",
        ] {
            let body = body_of(cmd);
            assert!(
                body.contains("begin_snapshot_history_read_for_scope"),
                "{cmd}"
            );
            assert!(body.contains("read.visible_turn_end()"), "{cmd}");
        }
    }

    #[test]
    fn outcome_events_keep_the_desktop_wire_names() {
        assert_eq!(SESSION_ROLLED_BACK_EVENT, "session_rolled_back");
        assert_eq!(SESSION_ACCEPTED_EVENT, "session_accepted");
        assert_eq!(FILE_ACCEPTED_EVENT, "file_accepted");
        assert_eq!(FILE_REJECTED_EVENT, "file_rejected");
        assert_eq!(OPERATION_ACCEPTED_EVENT, "operation_accepted");
        assert_eq!(OPERATION_REJECTED_EVENT, "operation_rejected");
    }
}
