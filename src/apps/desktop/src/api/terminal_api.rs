//! Terminal API — desktop transport wrappers over the neutral command
//! projection.
//!
//! r7 T13 moved the session bodies (DTOs, workspace-target resolution, local
//! PTY lifecycle over the `terminal-core` singleton, remote-manager probes,
//! event subscription) into `openbitfun-product-commands::commands::terminal`;
//! the Tauri handlers here keep the command surface, the explicit-SSH creation
//! path that needs the host's saved-connection manager and AppState, the
//! remote-control stream notifications, and the Tauri event emission. The DTOs
//! and helpers re-export below keep every existing import path
//! (`crate::api::terminal_api::*`) resolving.

use log::warn;
use std::sync::Arc;
use tauri::{AppHandle, Emitter, State};

use openbitfun_core::service::remote_ssh::workspace_state::{
    get_remote_workspace_manager, init_remote_workspace_manager,
};
use openbitfun_core::service::terminal::TerminalApi;
use openbitfun_core::service::terminal::TerminalEvent;

use super::app_state::AppState;

pub use openbitfun_product_commands::commands::terminal;
pub use openbitfun_product_commands::commands::terminal::TerminalCommandState as TerminalState;
pub use openbitfun_product_commands::commands::terminal::{
    parse_session_source, remote_terminal_signal_bytes, resolve_terminal_workspace_target,
    AcknowledgeRequest, CloseSessionRequest, CreateSessionRequest, ExecuteCommandRequest,
    ExecuteCommandResponse, GetHistoryRequest, GetHistoryResponse, HostTerminalWorkspaceTarget,
    ResizeRequest, SendCommandRequest, SessionResponse, ShellInfo, SignalRequest, WriteRequest,
};

/// Install the desktop's Tauri emission as the shared terminal event sink.
/// The event loop subscribes through the shared state, so the desktop and the
/// GPUI web host run the same subscription and only the delivery differs.
pub fn start_terminal_event_loop(terminal_state: TerminalState, app_handle: AppHandle) {
    struct DesktopTerminalEventSink {
        app_handle: AppHandle,
    }

    impl terminal::TerminalEventSink for DesktopTerminalEventSink {
        fn emit(&self, event: &TerminalEvent) -> bool {
            emit_terminal_event(&self.app_handle, event)
        }
    }

    tokio::spawn(async move {
        terminal::run_terminal_event_loop(
            &terminal_state,
            Arc::new(DesktopTerminalEventSink { app_handle }),
        )
        .await;
    });
}

/// Coalesce PTY notifications; terminal bytes remain in the owning replay buffer.
fn notify_terminal_replay(session_id: &str) {
    use std::{
        collections::HashSet,
        sync::{Mutex as StdMutex, OnceLock},
    };
    static PENDING: OnceLock<(StdMutex<HashSet<String>>, tokio::sync::Notify)> = OnceLock::new();
    let pending =
        PENDING.get_or_init(|| (StdMutex::new(HashSet::new()), tokio::sync::Notify::new()));
    static WORKER: std::sync::Once = std::sync::Once::new();
    WORKER.call_once(|| {
        tokio::spawn(async {
            loop {
                let pending = PENDING
                    .get()
                    .expect("Terminal notification state initialized");
                pending.1.notified().await;
                tokio::time::sleep(std::time::Duration::from_millis(75)).await;
                let ids: Vec<_> = pending
                    .0
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .drain()
                    .collect();
                let hubs = super::remote_connect_api::host_stream_hubs().await;
                if hubs.is_empty() {
                    continue;
                }
                for id in ids {
                    let mut cursor = None;
                    if let Some(state) = get_remote_workspace_manager() {
                        if let Some(manager) = state.get_terminal_manager().await {
                            cursor = manager.replay_cursor(&id).await;
                        }
                    }
                    if cursor.is_none() {
                        if let Ok(api) = TerminalApi::from_singleton() {
                            cursor = api.session_manager().replay_cursor(&id).await;
                        }
                    }
                    for hub in &hubs {
                        if let Err(error) = hub
                            .append(
                                format!("terminal-{id}"),
                                "terminal-output".into(),
                                serde_json::json!({"terminal_id":id,"cursor":cursor}),
                            )
                            .await
                        {
                            warn!("Failed to publish terminal stream notification: {}", error);
                        }
                    }
                }
            }
        });
    });
    pending
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(session_id.to_string());
    pending.1.notify_one();
}

async fn register_terminal_stream(id: &str) -> Result<(), String> {
    for hub in super::remote_connect_api::host_stream_hubs().await {
        hub.append(
            format!("terminal-{id}"),
            "terminal-created".into(),
            serde_json::json!({"terminal_id":id}),
        )
        .await
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn emit_terminal_event(app_handle: &AppHandle, event: &TerminalEvent) -> bool {
    if let TerminalEvent::Data { session_id, .. } | TerminalEvent::Exit { session_id, .. } = event {
        notify_terminal_replay(session_id);
    }
    let event_name = "terminal_event";
    let local_emit_succeeded = match app_handle.emit(event_name, event) {
        Ok(()) => true,
        Err(error) => {
            warn!("Failed to emit terminal event: {}", error);
            false
        }
    };
    // Only serialize the event for peer fanout when it will actually be sent.
    if super::remote_connect_api::peer_ui_event_fanout_active(event_name) {
        if let Ok(payload) = serde_json::to_value(event) {
            super::remote_connect_api::maybe_fanout_peer_ui_event(event_name, payload);
        }
    }
    local_emit_succeeded
}

async fn spawn_remote_pty_session(
    app: &AppHandle,
    terminal_manager: &openbitfun_core::service::remote_ssh::RemoteTerminalManager,
    connection_id: &str,
    request: &CreateSessionRequest,
    initial_cwd: Option<&str>,
) -> Result<SessionResponse, String> {
    let result = terminal_manager
        .create_session(
            request.session_id.clone(),
            request.name.clone(),
            connection_id,
            request.cols.unwrap_or(80),
            request.rows.unwrap_or(24),
            initial_cwd,
            request.source.as_deref().and_then(parse_session_source),
        )
        .await
        .map_err(|e| format!("Failed to create remote session: {}", e))?;

    let mut session = result.session;
    terminal_manager
        .set_workspace_id(&session.id, request.workspace_id.clone())
        .await;
    session.workspace_id = request.workspace_id.clone();
    let mut rx = result.output_rx;
    let session_id = session.id.clone();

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
        source: terminal::format_session_source(&session.source),
    };

    let app_handle = app.clone();
    let sid = session_id.clone();
    tokio::spawn(async move {
        emit_terminal_event(
            &app_handle,
            &TerminalEvent::Ready {
                session_id: sid.clone(),
                pid: 0,
                cwd: String::new(),
            },
        );

        loop {
            match rx.recv().await {
                Ok(data) => {
                    let text = String::from_utf8_lossy(&data).to_string();
                    if !emit_terminal_event(
                        &app_handle,
                        &TerminalEvent::Data {
                            session_id: sid.clone(),
                            data: text,
                        },
                    ) {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    warn!(
                        "Remote terminal output lagged, skipped {} messages: session_id={}",
                        n, sid
                    );
                    continue;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    break;
                }
            }
        }

        emit_terminal_event(
            &app_handle,
            &TerminalEvent::Exit {
                session_id: sid,
                exit_code: Some(0),
            },
        );
    });

    register_terminal_stream(&session_id).await?;
    Ok(response)
}

#[tauri::command]
pub async fn terminal_get_shells(
    state: State<'_, TerminalState>,
) -> Result<Vec<ShellInfo>, String> {
    terminal::terminal_get_shells(&state).await
}

#[tauri::command]
pub async fn terminal_create(
    app: AppHandle,
    mut request: CreateSessionRequest,
    state: State<'_, TerminalState>,
    app_state: State<'_, AppState>,
) -> Result<SessionResponse, String> {
    let remote_connection = terminal::prepare_terminal_create_request(&mut request).await?;

    if let Some(connection_id) = remote_connection {
        // Explicit SSH connection (Relay Deploy wizard) — no remote workspace required.
        // Register AppState's RemoteTerminalManager onto the global workspace manager so
        // subsequent terminal_get/write/resize/close look up the same session store.
        let ssh = app_state.get_ssh_manager_async().await?;
        if !ssh
            .get_saved_connections()
            .await
            .iter()
            .any(|profile| profile.id == connection_id)
        {
            return Err("Remote terminal requires a connection saved on this host".into());
        }
        let terminal_manager = app_state
            .get_remote_terminal_manager_async()
            .await
            .map_err(|e| e.to_string())?;
        let workspace_manager = init_remote_workspace_manager();
        if let Ok(ssh) = app_state.get_ssh_manager_async().await {
            terminal_manager.set_ssh_manager(ssh.clone()).await;
            workspace_manager.set_ssh_manager(ssh).await;
        }
        workspace_manager
            .set_terminal_manager(terminal_manager.clone())
            .await;
        let initial_cwd = request.working_directory.as_deref();
        return spawn_remote_pty_session(
            &app,
            &terminal_manager,
            &connection_id,
            &request,
            initial_cwd,
        )
        .await;
    }

    let session = terminal::create_local_session(&state, request).await?;
    register_terminal_stream(&session.id).await?;
    Ok(session)
}

#[tauri::command]
pub async fn terminal_get(
    session_id: String,
    state: State<'_, TerminalState>,
) -> Result<SessionResponse, String> {
    terminal::terminal_get(&state, &session_id).await
}

#[tauri::command]
pub async fn terminal_list(
    state: State<'_, TerminalState>,
) -> Result<Vec<SessionResponse>, String> {
    terminal::terminal_list(&state).await
}

#[tauri::command]
pub async fn terminal_close(
    request: CloseSessionRequest,
    state: State<'_, TerminalState>,
) -> Result<(), String> {
    terminal::terminal_close(&state, request).await
}

#[tauri::command]
pub async fn terminal_write(
    request: WriteRequest,
    state: State<'_, TerminalState>,
) -> Result<(), String> {
    terminal::terminal_write(&state, request).await
}

#[tauri::command]
pub async fn terminal_resize(
    request: ResizeRequest,
    state: State<'_, TerminalState>,
) -> Result<(), String> {
    terminal::terminal_resize(&state, request).await
}

#[tauri::command]
pub async fn terminal_signal(
    request: SignalRequest,
    state: State<'_, TerminalState>,
) -> Result<(), String> {
    terminal::terminal_signal(&state, request).await
}

#[tauri::command]
pub async fn terminal_ack(
    request: AcknowledgeRequest,
    state: State<'_, TerminalState>,
) -> Result<(), String> {
    terminal::terminal_ack(&state, request).await
}

#[tauri::command]
pub async fn terminal_execute(
    request: ExecuteCommandRequest,
    state: State<'_, TerminalState>,
) -> Result<ExecuteCommandResponse, String> {
    terminal::terminal_execute(&state, request).await
}

#[tauri::command]
pub async fn terminal_send_command(
    request: SendCommandRequest,
    state: State<'_, TerminalState>,
) -> Result<(), String> {
    terminal::terminal_send_command(&state, request).await
}

#[tauri::command]
pub async fn terminal_has_shell_integration(
    session_id: String,
    state: State<'_, TerminalState>,
) -> Result<bool, String> {
    terminal::terminal_has_shell_integration(&state, &session_id).await
}

#[tauri::command]
pub async fn terminal_shutdown_all(state: State<'_, TerminalState>) -> Result<(), String> {
    terminal::terminal_shutdown_all(&state).await
}

#[tauri::command]
pub async fn terminal_get_history(
    session_id: String,
    after_offset: Option<u64>,
    state: State<'_, TerminalState>,
) -> Result<GetHistoryResponse, String> {
    terminal::terminal_get_history(
        &state,
        GetHistoryRequest {
            session_id,
            after_offset,
        },
    )
    .await
}
