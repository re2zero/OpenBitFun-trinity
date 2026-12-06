//! Terminal command projections (r7 T13).
//!
//! The desktop Tauri handlers and the GPUI web host share one body per
//! command: the request DTOs keep the desktop wire shapes, the session store is
//! the process-wide `terminal-core` singleton, and the remote-manager probe is
//! the shared `remote_ssh` workspace state. A host without an SSH surface (the
//! web face today) still answers remote sessions found in the shared manager,
//! but rejects remote *creation*: that path needs the host's saved-connection
//! manager, which the web face does not own (r7 D-degrade: explicit
//! unsupported instead of silently spawning a local shell).
//!
//! Events stay on the desktop name/shape (`terminal_event` carrying the
//! `terminal-core` `{type, payload}` enum). Each host supplies a
//! [`TerminalEventSink`]: the desktop emits through its Tauri handle, the web
//! face pushes onto its event hop.

use std::path::PathBuf;
use std::sync::Arc;

use dirs::config_dir;
use log::warn;
use openbitfun_core::infrastructure::try_get_path_manager_arc;
use openbitfun_core::service::remote_ssh::{
    get_remote_workspace_manager, RemoteTerminalManager, RemoteTerminalSession,
};
use openbitfun_core::service::runtime::RuntimeManager;
use openbitfun_core::service::terminal::session::OwnerType;
use openbitfun_core::service::terminal::session::SessionOwner;
use openbitfun_core::service::terminal::{
    AcknowledgeRequest as CoreAcknowledgeRequest, CloseSessionRequest as CoreCloseSessionRequest,
    CommandCompletionReason as CoreCommandCompletionReason,
    CreateSessionRequest as CoreCreateSessionRequest,
    ExecuteCommandRequest as CoreExecuteCommandRequest,
    ExecuteCommandResponse as CoreExecuteCommandResponse,
    GetHistoryResponse as CoreGetHistoryResponse, ResizeRequest as CoreResizeRequest,
    SendCommandRequest as CoreSendCommandRequest, SessionResponse as CoreSessionResponse,
    SessionSource as CoreSessionSource, ShellInfo as CoreShellInfo, ShellType,
    SignalRequest as CoreSignalRequest, TerminalApi, TerminalConfig, TerminalEvent,
    WriteRequest as CoreWriteRequest,
};
use openbitfun_core::service::workspace::{get_global_workspace_service, WorkspaceKind};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

/// The Tauri wire name for terminal events. The web face's `terminal_event`
/// listeners parse the same `{type, payload}` enum shape.
pub const TERMINAL_EVENT_NAME: &str = "terminal_event";

/// Process-lifetime holder for the terminal API over the `terminal-core`
/// singleton. Initialization is lazy and idempotent: the first command (or the
/// host's event loop) installs the shared `SessionManager` with this host's
/// scripts/transcript/PATH configuration.
#[derive(Clone)]
pub struct TerminalCommandState {
    api: Arc<Mutex<Option<TerminalApi>>>,
    initialized: Arc<Mutex<bool>>,
}

impl TerminalCommandState {
    pub fn new() -> Self {
        Self {
            api: Arc::new(Mutex::new(None)),
            initialized: Arc::new(Mutex::new(false)),
        }
    }

    pub async fn get_or_init_api(&self) -> Result<TerminalApi, String> {
        let mut initialized = self.initialized.lock().await;
        let mut api_guard = self.api.lock().await;

        if !*initialized {
            let mut config = TerminalConfig::default();

            // Set scripts directory to app data dir: {config_dir}/openbitfun/temp/scripts
            let scripts_dir = Self::get_scripts_dir();
            config.shell_integration.scripts_dir = Some(scripts_dir);

            match try_get_path_manager_arc() {
                Ok(path_manager) => {
                    config.transcript.root_dir =
                        Some(path_manager.user_data_dir().join("terminals"));
                }
                Err(error) => {
                    warn!(
                        "Failed to configure terminal transcript storage; recording is disabled: {}",
                        error
                    );
                }
            }

            // Prepend OpenBitFun-managed runtime dirs to PATH so Bash/Skill commands can
            // run on machines without preinstalled dev tools.
            if let Ok(runtime_manager) = RuntimeManager::new() {
                let current_path = std::env::var("PATH").ok();
                if let Some(merged_path) = runtime_manager.merged_path_env(current_path.as_deref())
                {
                    config.env.insert("PATH".to_string(), merged_path.clone());
                    #[cfg(windows)]
                    {
                        config.env.insert("Path".to_string(), merged_path);
                    }
                }
            }

            let api = TerminalApi::new(config).await;
            *api_guard = Some(api);
            *initialized = true;
        }

        TerminalApi::from_singleton().map_err(|e| format!("Terminal API not initialized: {}", e))
    }

    /// Get the scripts directory path for shell integration
    /// Uses the same path structure as PathManager
    fn get_scripts_dir() -> PathBuf {
        config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(openbitfun_core_types::product_identity::data_namespace())
            .join("temp")
            .join("scripts")
    }
}

impl Default for TerminalCommandState {
    fn default() -> Self {
        Self::new()
    }
}

/// Where one host delivers terminal events. The desktop emits the Tauri event;
/// the web face pushes onto its hop channel. Returning `false` reports a
/// delivery that could not be made (the desktop's remote pump stops there).
pub trait TerminalEventSink: Send + Sync + 'static {
    fn emit(&self, event: &TerminalEvent) -> bool;
}

/// Subscribe the shared session manager's event stream and forward every
/// event to `sink`. Runs until the event channel closes; hosts spawn it on
/// their tokio runtime.
pub async fn run_terminal_event_loop(
    state: &TerminalCommandState,
    sink: Arc<dyn TerminalEventSink>,
) {
    let api = match state.get_or_init_api().await {
        Ok(api) => api,
        Err(e) => {
            log::error!("Failed to start terminal event loop: {}", e);
            return;
        }
    };

    let mut rx = api.subscribe_events();

    while let Some(event) = rx.recv().await {
        sink.emit(&event);
    }
}

// ---------------------------------------------------------------------------
// Request/response DTOs (the desktop wire shapes, kept verbatim)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostTerminalWorkspaceTarget {
    pub root_path: String,
    pub connection_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSessionRequest {
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// A workspace snapshot to validate before opening a PTY on the host itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_workspace_target: Option<HostTerminalWorkspaceTarget>,
    pub session_id: Option<String>,
    pub name: Option<String>,
    pub shell_type: Option<String>,
    pub shell_id: Option<String>,
    pub working_directory: Option<String>,
    /// Explicit SSH connection without a workspace, or an empty string for the host.
    pub connection_id: Option<String>,
    pub env: Option<std::collections::HashMap<String, String>>,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
    pub source: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    pub id: String,
    pub name: String,
    pub shell_type: String,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_cwd: Option<String>,
    pub pid: Option<u32>,
    pub status: String,
    pub cols: u16,
    pub rows: u16,
    /// For remote terminals: the SSH connection ID that owns this session.
    /// None/null for local terminals.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
    pub source: String,
}

impl From<CoreSessionResponse> for SessionResponse {
    fn from(resp: CoreSessionResponse) -> Self {
        Self {
            workspace_id: resp.workspace_id,
            id: resp.id,
            name: resp.name,
            shell_type: format!("{:?}", resp.shell_type),
            cwd: resp.cwd,
            initial_cwd: resp.initial_cwd,
            pid: resp.pid,
            status: resp.status,
            cols: resp.cols,
            rows: resp.rows,
            connection_id: None,
            source: format_session_source(&resp.source),
        }
    }
}

fn remote_session_response(session: RemoteTerminalSession) -> SessionResponse {
    SessionResponse {
        workspace_id: session.workspace_id,
        id: session.id,
        name: session.name,
        shell_type: "Remote".to_string(),
        initial_cwd: Some(session.cwd.clone()),
        cwd: session.cwd,
        pid: session.pid,
        status: format!("{:?}", session.status),
        cols: session.cols,
        rows: session.rows,
        connection_id: Some(session.connection_id),
        source: format_session_source(&session.source),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellInfo {
    pub shell_type: String,
    pub name: String,
    pub path: String,
    pub version: Option<String>,
    pub available: bool,
}

impl From<CoreShellInfo> for ShellInfo {
    fn from(info: CoreShellInfo) -> Self {
        Self {
            shell_type: format!("{:?}", info.shell_type),
            name: info.name,
            path: info.path,
            version: info.version,
            available: info.available,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteRequest {
    pub session_id: String,
    pub data: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResizeRequest {
    pub session_id: String,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloseSessionRequest {
    pub session_id: String,
    pub immediate: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignalRequest {
    pub session_id: String,
    pub signal: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcknowledgeRequest {
    pub session_id: String,
    pub char_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecuteCommandRequest {
    pub session_id: String,
    pub command: String,
    pub timeout_ms: Option<u64>,
    pub prevent_history: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecuteCommandResponse {
    pub command: String,
    pub command_id: String,
    pub output: String,
    pub exit_code: Option<i32>,
    pub completion_reason: String,
}

impl From<CoreExecuteCommandResponse> for ExecuteCommandResponse {
    fn from(resp: CoreExecuteCommandResponse) -> Self {
        Self {
            command: resp.command,
            command_id: resp.command_id,
            output: resp.output,
            exit_code: resp.exit_code,
            completion_reason: match resp.completion_reason {
                CoreCommandCompletionReason::Completed => "completed".to_string(),
                CoreCommandCompletionReason::TimedOut => "timedOut".to_string(),
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendCommandRequest {
    pub session_id: String,
    pub command: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetHistoryRequest {
    pub session_id: String,
    pub after_offset: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetHistoryResponse {
    pub session_id: String,
    pub data: String,
    pub history_size: usize,
    pub next_offset: u64,
    pub cursor: u64,
    pub truncated: bool,
    /// PTY column count at the time history was captured.
    pub cols: u16,
    /// PTY row count at the time history was captured.
    pub rows: u16,
}

impl From<CoreGetHistoryResponse> for GetHistoryResponse {
    fn from(resp: CoreGetHistoryResponse) -> Self {
        Self {
            session_id: resp.session_id,
            data: resp.data,
            history_size: resp.history_size,
            next_offset: resp.history_size as u64,
            cursor: resp.history_size as u64,
            truncated: false,
            cols: resp.cols,
            rows: resp.rows,
        }
    }
}

fn parse_shell_type(s: &str) -> Option<ShellType> {
    match s.to_lowercase().as_str() {
        "powershell" => Some(ShellType::PowerShell),
        "powershellcore" | "pwsh" => Some(ShellType::PowerShellCore),
        "cmd" => Some(ShellType::Cmd),
        "bash" => Some(ShellType::Bash),
        "zsh" => Some(ShellType::Zsh),
        "fish" => Some(ShellType::Fish),
        "sh" => Some(ShellType::Sh),
        "ksh" => Some(ShellType::Ksh),
        "csh" | "tcsh" => Some(ShellType::Csh),
        _ => None,
    }
}

/// Parse the wire source string. Shared with the desktop's remote creation
/// path, which keeps its own host-side PTY spawn.
pub fn parse_session_source(source: &str) -> Option<CoreSessionSource> {
    match source.to_lowercase().as_str() {
        "manual" => Some(CoreSessionSource::Manual),
        "agent" => Some(CoreSessionSource::Agent),
        _ => None,
    }
}

/// Format the wire source string for a session this host created.
pub fn format_session_source(source: &CoreSessionSource) -> String {
    match source {
        CoreSessionSource::Manual => "manual".to_string(),
        CoreSessionSource::Agent => "agent".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Remote-manager probe (shared SSH workspace state)
// ---------------------------------------------------------------------------

/// The remote terminal manager when this process registered one. Hosts without
/// a remote surface keep the shared state empty and every probe answers `None`.
pub async fn remote_terminal_manager() -> Option<RemoteTerminalManager> {
    get_remote_workspace_manager()?.get_terminal_manager().await
}

async fn is_remote_session(session_id: &str) -> bool {
    if let Some(manager) = remote_terminal_manager().await {
        return manager.get_session(session_id).await.is_some();
    }
    false
}

/// Map the control signals a remote PTY accepts. A remote session has no
/// signal API, so the manager writes the same control bytes a terminal emulator
/// sends.
pub fn remote_terminal_signal_bytes(signal: &str) -> Option<&'static [u8]> {
    match signal.trim().to_ascii_uppercase().as_str() {
        "SIGINT" | "INT" => Some(&[0x03]),
        "SIGTSTP" | "TSTP" => Some(&[0x1a]),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Workspace resolution and local session creation
// ---------------------------------------------------------------------------

/// Validate the request against the owning workspace and fold the workspace's
/// target into `connection_id`/`working_directory`.
///
/// An SSH workspace's authenticated terminal still runs on the host, so the
/// snapshot sets an empty connection ID and drops the remote directory.
pub fn resolve_terminal_workspace_target(
    request: &mut CreateSessionRequest,
    root_path: &std::path::Path,
    connection_id: Option<&str>,
) -> Result<(), String> {
    if let Some(expected) = &request.host_workspace_target {
        if expected.root_path != root_path.to_string_lossy()
            || expected.connection_id.as_deref() != connection_id
        {
            return Err("Terminal owner workspace changed".into());
        }
        request.connection_id = Some(String::new());
        if connection_id.is_some() {
            // The workspace's directory is on SSH. Use the host shell's default directory.
            request.working_directory = None;
            return Ok(());
        }
    } else {
        request.connection_id = Some(connection_id.unwrap_or_default().to_owned());
    }
    request
        .working_directory
        .get_or_insert_with(|| root_path.to_string_lossy().into_owned());
    Ok(())
}

/// Resolve the request's owning workspace and report the explicit SSH
/// connection the PTY has to run over, if any.
///
/// `Ok(Some(connection_id))` = a remote session creation the host must serve
/// through its saved-connection manager (the desktop path). `Ok(None)` = a
/// local host shell the shared [`create_local_session`] can open.
pub async fn prepare_terminal_create_request(
    request: &mut CreateSessionRequest,
) -> Result<Option<String>, String> {
    if let Some(id) = request.workspace_id.as_deref() {
        let service = get_global_workspace_service().ok_or("Workspace service is unavailable")?;
        let workspace = service
            .require_workspace(id)
            .await
            .map_err(|e| e.to_string())?;
        let connection_id = match workspace.workspace_kind {
            WorkspaceKind::Remote => Some(
                workspace
                    .remote_ssh_connection_id()
                    .ok_or("Remote workspace is missing its saved SSH connection ID")?
                    .to_owned(),
            ),
            _ => None,
        };
        resolve_terminal_workspace_target(request, &workspace.root_path, connection_id.as_deref())?;
    } else if request.host_workspace_target.is_some() {
        return Err("Host terminal workspace ID is required".into());
    } else if request.connection_id.is_none() {
        // Upgrade-only pre-ID terminal payload. Never infer a target from cwd.
        let service = get_global_workspace_service().ok_or("Workspace service is unavailable")?;
        let workspace = service
            .resolve_legacy_workspace_reference(
                None,
                request.working_directory.as_deref().unwrap_or_default(),
                None,
                None,
            )
            .await
            .map_err(|e| e.to_string())?
            .ok_or("Terminal workspace ID is unavailable")?;
        request.workspace_id = Some(workspace.id.clone());
        request.connection_id = match workspace.workspace_kind {
            WorkspaceKind::Remote => Some(
                workspace
                    .remote_ssh_connection_id()
                    .ok_or("Remote workspace is missing its saved SSH connection ID")?
                    .to_owned(),
            ),
            _ => Some(String::new()),
        };
    }

    Ok(request
        .connection_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned))
}

/// One remote PTY session and its output stream.
pub struct RemoteTerminalSpawn {
    pub session: SessionResponse,
    pub output: tokio::sync::broadcast::Receiver<Vec<u8>>,
}

/// Open one remote PTY session on an established SSH connection.
///
/// Shared by every host with a saved-connection manager: the host keeps only
/// the projection loop that forwards `output` onto its own event surface (the
/// desktop Tauri bus, the GPUI face hop), using the same `terminal_event` wire
/// name both already serve for local PTYs.
pub async fn create_remote_session(
    manager: &RemoteTerminalManager,
    connection_id: &str,
    request: &CreateSessionRequest,
) -> Result<RemoteTerminalSpawn, String> {
    let result = manager
        .create_session(
            request.session_id.clone(),
            request.name.clone(),
            connection_id,
            request.cols.unwrap_or(80),
            request.rows.unwrap_or(24),
            request.working_directory.as_deref(),
            request.source.as_deref().and_then(parse_session_source),
        )
        .await
        .map_err(|e| format!("Failed to create remote session: {}", e))?;

    let mut session = result.session;
    manager
        .set_workspace_id(&session.id, request.workspace_id.clone())
        .await;
    session.workspace_id = request.workspace_id.clone();

    let response = SessionResponse {
        workspace_id: session.workspace_id,
        id: session.id,
        name: session.name,
        shell_type: "Remote".to_string(),
        cwd: session.cwd.clone(),
        initial_cwd: Some(session.cwd.clone()),
        pid: session.pid,
        status: format!("{:?}", session.status),
        cols: session.cols,
        rows: session.rows,
        connection_id: Some(connection_id.to_string()),
        source: format_session_source(&session.source),
    };
    Ok(RemoteTerminalSpawn {
        session: response,
        output: result.output_rx,
    })
}

/// Open one local PTY and claim it for its workspace. The remote branch never
/// reaches here: hosts route [`prepare_terminal_create_request`]'s connection
/// result through their own SSH surface first.
pub async fn create_local_session(
    state: &TerminalCommandState,
    request: CreateSessionRequest,
) -> Result<SessionResponse, String> {
    let api = state.get_or_init_api().await?;

    let parsed_shell_type = request.shell_type.and_then(|s| parse_shell_type(&s));
    let core_request = CoreCreateSessionRequest {
        session_id: request.session_id,
        name: request.name,
        shell_type: parsed_shell_type,
        shell_id: request.shell_id,
        working_directory: request.working_directory,
        env: request.env,
        cols: request.cols,
        rows: request.rows,
        remote_connection_id: None,
        source: request.source.as_deref().and_then(parse_session_source),
    };

    let mut session = api
        .create_session(core_request)
        .await
        .map_err(|e| format!("Failed to create session: {}", e))?;

    if let Some(workspace_id) = request.workspace_id {
        api.session_manager()
            .set_owner(
                &session.id,
                SessionOwner {
                    id: workspace_id.clone(),
                    owner_type: OwnerType::Workspace,
                },
            )
            .await
            .map_err(|e| e.to_string())?;
        session.workspace_id = Some(workspace_id);
    }
    Ok(SessionResponse::from(session))
}

// ---------------------------------------------------------------------------
// Session commands
// ---------------------------------------------------------------------------

pub async fn terminal_get_shells(state: &TerminalCommandState) -> Result<Vec<ShellInfo>, String> {
    let api = state.get_or_init_api().await?;
    let shells = api.get_available_shells();
    Ok(shells.into_iter().map(ShellInfo::from).collect())
}

pub async fn terminal_get(
    state: &TerminalCommandState,
    session_id: &str,
) -> Result<SessionResponse, String> {
    // Try remote first (by session_id lookup, not global flag)
    if let Some(terminal_manager) = remote_terminal_manager().await {
        if let Some(session) = terminal_manager.get_session(session_id).await {
            return Ok(remote_session_response(session));
        }
    }

    let api = state.get_or_init_api().await?;

    let session = api
        .get_session(session_id)
        .await
        .map_err(|e| format!("Failed to get session: {}", e))?;

    Ok(SessionResponse::from(session))
}

pub async fn terminal_list(state: &TerminalCommandState) -> Result<Vec<SessionResponse>, String> {
    let mut all_sessions: Vec<SessionResponse> = Vec::new();

    // Collect remote sessions
    if let Some(terminal_manager) = remote_terminal_manager().await {
        let remote_sessions = terminal_manager.list_sessions().await;
        all_sessions.extend(remote_sessions.into_iter().map(remote_session_response));
    }

    // Collect local sessions
    let api = state.get_or_init_api().await?;
    let local_sessions = api
        .list_sessions()
        .await
        .map_err(|e| format!("Failed to list sessions: {}", e))?;
    all_sessions.extend(local_sessions.into_iter().map(SessionResponse::from));

    Ok(all_sessions)
}

pub async fn terminal_close(
    state: &TerminalCommandState,
    request: CloseSessionRequest,
) -> Result<(), String> {
    if is_remote_session(&request.session_id).await {
        if let Some(terminal_manager) = remote_terminal_manager().await {
            terminal_manager
                .close_session(&request.session_id)
                .await
                .map_err(|e| format!("Failed to close session: {}", e))?;

            return Ok(());
        }
    }

    let api = state.get_or_init_api().await?;

    let core_request = CoreCloseSessionRequest {
        session_id: request.session_id.clone(),
        immediate: request.immediate,
    };

    api.close_session(core_request)
        .await
        .map_err(|e| format!("Failed to close session: {}", e))?;

    Ok(())
}

pub async fn terminal_write(
    state: &TerminalCommandState,
    request: WriteRequest,
) -> Result<(), String> {
    if is_remote_session(&request.session_id).await {
        if let Some(terminal_manager) = remote_terminal_manager().await {
            terminal_manager
                .write(&request.session_id, request.data.as_bytes())
                .await
                .map_err(|e| format!("Failed to write: {}", e))?;

            return Ok(());
        }
    }

    let api = state.get_or_init_api().await?;

    let core_request = CoreWriteRequest {
        session_id: request.session_id,
        data: request.data,
    };

    api.write(core_request)
        .await
        .map_err(|e| format!("Failed to write: {}", e))?;

    Ok(())
}

pub async fn terminal_resize(
    state: &TerminalCommandState,
    request: ResizeRequest,
) -> Result<(), String> {
    if is_remote_session(&request.session_id).await {
        if let Some(terminal_manager) = remote_terminal_manager().await {
            terminal_manager
                .resize(&request.session_id, request.cols, request.rows)
                .await
                .map_err(|e| format!("Failed to resize: {}", e))?;

            return Ok(());
        }
    }

    let api = state.get_or_init_api().await?;

    let core_request = CoreResizeRequest {
        session_id: request.session_id,
        cols: request.cols,
        rows: request.rows,
    };

    api.resize(core_request)
        .await
        .map_err(|e| format!("Failed to resize: {}", e))?;

    Ok(())
}

pub async fn terminal_signal(
    state: &TerminalCommandState,
    request: SignalRequest,
) -> Result<(), String> {
    if is_remote_session(&request.session_id).await {
        let signal_data = remote_terminal_signal_bytes(&request.signal).ok_or_else(|| {
            format!(
                "Unsupported remote terminal signal: {}",
                request.signal.trim()
            )
        })?;
        let terminal_manager = remote_terminal_manager()
            .await
            .ok_or("Remote terminal manager not available")?;
        terminal_manager
            .write(&request.session_id, signal_data)
            .await
            .map_err(|e| format!("Failed to send remote terminal signal: {}", e))?;
        return Ok(());
    }

    let api = state.get_or_init_api().await?;

    let core_request = CoreSignalRequest {
        session_id: request.session_id,
        signal: request.signal,
    };

    api.signal(core_request)
        .await
        .map_err(|e| format!("Failed to send signal: {}", e))?;

    Ok(())
}

pub async fn terminal_ack(
    state: &TerminalCommandState,
    request: AcknowledgeRequest,
) -> Result<(), String> {
    if is_remote_session(&request.session_id).await {
        // Remote terminals don't use flow control ack
        return Ok(());
    }

    let api = state.get_or_init_api().await?;

    let core_request = CoreAcknowledgeRequest {
        session_id: request.session_id,
        char_count: request.char_count,
    };

    api.acknowledge_data(core_request)
        .await
        .map_err(|e| format!("Failed to acknowledge data: {}", e))?;

    Ok(())
}

pub async fn terminal_execute(
    state: &TerminalCommandState,
    request: ExecuteCommandRequest,
) -> Result<ExecuteCommandResponse, String> {
    if is_remote_session(&request.session_id).await {
        if let Some(terminal_manager) = remote_terminal_manager().await {
            let result = terminal_manager
                .execute(&request.session_id, &request.command, request.timeout_ms)
                .await
                .map_err(|e| e.to_string())?;
            return Ok(ExecuteCommandResponse::from(result));
        }
    }

    let api = state.get_or_init_api().await?;

    let core_request = CoreExecuteCommandRequest {
        session_id: request.session_id,
        command: request.command,
        timeout_ms: request.timeout_ms,
        prevent_history: request.prevent_history,
    };

    let result = api
        .execute_command(core_request)
        .await
        .map_err(|e| format!("Failed to execute command: {}", e))?;

    Ok(ExecuteCommandResponse::from(result))
}

pub async fn terminal_send_command(
    state: &TerminalCommandState,
    request: SendCommandRequest,
) -> Result<(), String> {
    if is_remote_session(&request.session_id).await {
        if let Some(terminal_manager) = remote_terminal_manager().await {
            terminal_manager
                .write(
                    &request.session_id,
                    format!("{}\n", request.command).as_bytes(),
                )
                .await
                .map_err(|e| format!("Failed to send command: {}", e))?;

            return Ok(());
        }
    }

    let api = state.get_or_init_api().await?;

    let core_request = CoreSendCommandRequest {
        session_id: request.session_id,
        command: request.command,
    };

    api.send_command(core_request)
        .await
        .map_err(|e| format!("Failed to send command: {}", e))?;

    Ok(())
}

pub async fn terminal_has_shell_integration(
    state: &TerminalCommandState,
    session_id: &str,
) -> Result<bool, String> {
    if is_remote_session(session_id).await {
        return Ok(false);
    }

    let api = state.get_or_init_api().await?;
    Ok(api.has_shell_integration(session_id).await)
}

/// Shuts down every PTY this host owns, on the controller and on any connected SSH host.
///
/// Remote sessions live in the remote terminal manager, so stopping only the local API would leave
/// shells running on the host after the caller was told everything was shut down.
pub async fn terminal_shutdown_all(state: &TerminalCommandState) -> Result<(), String> {
    if let Some(terminal_manager) = remote_terminal_manager().await {
        for session in terminal_manager.list_sessions().await {
            if let Err(error) = terminal_manager.close_session(&session.id).await {
                warn!(
                    "Failed to close remote terminal session during shutdown_all: session_id={}, error={}",
                    session.id, error
                );
            }
        }
    }

    let api = state.get_or_init_api().await?;
    api.shutdown_all().await;

    Ok(())
}

pub async fn terminal_get_history(
    state: &TerminalCommandState,
    request: GetHistoryRequest,
) -> Result<GetHistoryResponse, String> {
    let after = request.after_offset.unwrap_or(0);
    let limit = if request.after_offset.is_some() {
        64 * 1024
    } else {
        usize::MAX
    };
    let mut page = None;
    if let Some(terminal_manager) = remote_terminal_manager().await {
        page = terminal_manager
            .replay_page(&request.session_id, after, limit)
            .await;
    }
    let page = if let Some(page) = page {
        page
    } else {
        state
            .get_or_init_api()
            .await?
            .session_manager()
            .replay_page(&request.session_id, after, limit)
            .await
            .ok_or("Terminal session is unavailable")?
    };
    Ok(GetHistoryResponse {
        session_id: request.session_id,
        data: page.data,
        history_size: page.history_size,
        next_offset: page.next_offset,
        cursor: page.cursor,
        truncated: page.truncated,
        cols: page.cols,
        rows: page.rows,
    })
}

#[cfg(test)]
mod tests {
    use super::{
        remote_terminal_signal_bytes, resolve_terminal_workspace_target, CreateSessionRequest,
        SessionResponse,
    };
    use serde_json::json;
    use std::path::Path;

    #[test]
    fn terminal_workspace_target_rejects_rebound_connection_or_root() {
        for (root, connection) in [
            ("/repo", Some("ssh-b")),
            ("/new-repo", Some("ssh-a")),
            ("/repo", None),
        ] {
            let mut request: CreateSessionRequest = serde_json::from_value(json!({
                "workspaceId": "workspace-1",
                "hostWorkspaceTarget": { "rootPath": "/repo", "connectionId": "ssh-a" },
            }))
            .unwrap();
            let error =
                resolve_terminal_workspace_target(&mut request, Path::new(root), connection)
                    .unwrap_err();
            assert_eq!(error, "Terminal owner workspace changed");
        }
    }

    #[test]
    fn ssh_workspace_auth_terminal_uses_the_host_and_discards_the_remote_directory() {
        let mut request: CreateSessionRequest = serde_json::from_value(json!({
            "workspaceId": "workspace-1",
            "hostWorkspaceTarget": { "rootPath": "/repo", "connectionId": "ssh-a" },
            "workingDirectory": "/repo/src",
        }))
        .unwrap();
        resolve_terminal_workspace_target(&mut request, Path::new("/repo"), Some("ssh-a")).unwrap();
        assert_eq!(request.connection_id.as_deref(), Some(""));
        assert!(request.working_directory.is_none());
        assert_eq!(request.workspace_id.as_deref(), Some("workspace-1"));
    }

    #[test]
    fn legacy_workspace_terminal_still_routes_over_ssh() {
        let mut request: CreateSessionRequest = serde_json::from_value(json!({
            "workspaceId": "workspace-1",
        }))
        .unwrap();
        assert!(serde_json::to_value(&request)
            .unwrap()
            .get("hostWorkspaceTarget")
            .is_none());
        resolve_terminal_workspace_target(&mut request, Path::new("/repo"), Some("ssh-a")).unwrap();
        assert_eq!(request.connection_id.as_deref(), Some("ssh-a"));
        assert_eq!(request.working_directory.as_deref(), Some("/repo"));
    }

    #[test]
    fn maps_supported_remote_terminal_signals_to_control_bytes() {
        assert_eq!(remote_terminal_signal_bytes("SIGINT"), Some(&[0x03][..]));
        assert_eq!(remote_terminal_signal_bytes("int"), Some(&[0x03][..]));
        assert_eq!(remote_terminal_signal_bytes("SIGTSTP"), Some(&[0x1a][..]));
        assert_eq!(remote_terminal_signal_bytes("tstp"), Some(&[0x1a][..]));
        assert_eq!(remote_terminal_signal_bytes("SIGTERM"), None);
    }

    #[test]
    fn session_response_keeps_the_desktop_wire_shape() {
        // The web face sends the same payloads as the Tauri desktop; the
        // camelCase names and omission rules are the contract.
        let response = SessionResponse {
            workspace_id: Some("ws-1".into()),
            id: "t-1".into(),
            name: "Shell 1".into(),
            shell_type: "Bash".into(),
            cwd: "/repo".into(),
            initial_cwd: Some("/repo".into()),
            pid: Some(42),
            status: "Running".into(),
            cols: 80,
            rows: 24,
            connection_id: None,
            source: "manual".into(),
        };
        let value = serde_json::to_value(&response).unwrap();
        assert_eq!(value["workspaceId"], "ws-1");
        assert_eq!(value["initialCwd"], "/repo");
        assert!(value.get("connectionId").is_none());
        assert_eq!(value["source"], "manual");

        let legacy = json!({
            "id": "t-2", "name": "Old", "shellType": "Bash", "cwd": "/repo",
            "pid": null, "status": "Running", "cols": 80, "rows": 24,
            "source": "manual",
        });
        let restored: SessionResponse = serde_json::from_value(legacy.clone()).unwrap();
        assert!(restored.workspace_id.is_none());
        assert!(restored.initial_cwd.is_none());
        assert_eq!(serde_json::to_value(restored).unwrap(), legacy);
    }

    #[test]
    fn create_request_round_trips_the_workspace_target_fields() {
        // Persisted frontend payloads (upgrade path) carry the camelCase
        // snapshot; the host target and connection id survive a round trip.
        let value = json!({
            "workspaceId": "ws-1",
            "hostWorkspaceTarget": { "rootPath": "/repo", "connectionId": "" },
            "sessionId": "t-1",
            "shellType": "Bash",
            "workingDirectory": "/repo",
            "connectionId": "",
            "cols": 120,
            "rows": 30,
            "source": "manual",
        });
        let request: CreateSessionRequest = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(
            request
                .host_workspace_target
                .as_ref()
                .and_then(|target| target.connection_id.as_deref()),
            Some("")
        );
        let serialized = serde_json::to_value(&request).unwrap();
        assert_eq!(serialized["workspaceId"], "ws-1");
        assert_eq!(serialized["hostWorkspaceTarget"]["rootPath"], "/repo");
    }
}
