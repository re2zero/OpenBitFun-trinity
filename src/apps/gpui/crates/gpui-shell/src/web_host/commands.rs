//! r7-webview T9: the core command domains, projected through
//! `openbitfun-product-commands`.
//!
//! The dtk-gpui bridge's ipc hook is synchronous (it answers with the reply
//! script in the same main-thread turn), so async command bodies are driven on
//! the process tokio runtime from this thread. The GPUI main thread is never a
//! tokio worker, so `Handle::block_on` is the intended bridge here; a call from
//! inside a runtime context is refused instead of panicking.
//!
//! Domains wired by T9: startup snapshot, config, workspace catalog/open,
//! the session main loop (create/list/load/turn/cancel/backfill/interaction
//! mailbox), and the permission mailbox. T12 adds the git domain (local
//! repositories run the core GitService; a remote target answers the missing
//! SSH manager, since this host cannot open remote workspaces) and the files
//! domain (path-target resolution, tree/children, CRUD, watch status, the
//! reveal entry through the GPUI platform API). T13 adds the terminal domain:
//! local PTYs run on the shared `terminal-core` singleton with the desktop
//! DTOs, sessions are claimed by workspace, and a remote target answers the
//! missing saved-connection manager instead of spawning a local shell. The
//! command payloads stay identical to the Tauri desktop (r7 D9: operation ids
//! transfer unchanged).

use std::future::Future;
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use gpui_kit::App;
use openbitfun_core::service::config::ConfigService;
use openbitfun_core::service::workspace::manager::WorkspaceInfo;
use openbitfun_core::service::workspace::WorkspaceService;
use openbitfun_product_commands::commands::{
    agents, ai_models, config, cron, files, git, i18n, insights, mcp, permissions, session,
    settings, skills, terminal, workspace,
};
use openbitfun_product_commands::dto::WorkspaceKindDto;
use openbitfun_product_commands::runtime::{DesktopRuntimeContext, DesktopSessionHostEffects};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

/// Services the desktop keeps on `AppState` that ported command bodies read
/// directly (desktop `AppState::new_async` constructs the same ones). The
/// rest of the desktop state stays with the services this host already owns.
pub(crate) struct ParityServices {
    pub(crate) filesystem_service: Arc<openbitfun_core::service::filesystem::FileSystemService>,
    pub(crate) side_question_runtime:
        Arc<openbitfun_core::agentic::side_question::SideQuestionRuntime>,
    /// The chat client `initialize_ai` selected, once the page asked for one.
    pub(crate) ai_client:
        Arc<tokio::sync::RwLock<Option<openbitfun_core::infrastructure::ai::AIClient>>>,
    /// Workspace identity watcher (desktop
    /// `AppState::workspace_identity_watch_service`): the assistant-workspace
    /// and cleanup commands re-sync its registrations.
    pub(crate) workspace_identity_watch_service:
        Arc<openbitfun_core::service::workspace::WorkspaceIdentityWatchService>,
    /// When this host's command context was assembled, for the health status
    /// uptime.
    pub(crate) started: std::time::Instant,
}

/// Process-lifetime handles the core command domains need. Assembled by the
/// runtime bootstrap once the agentic system and the shared workspace/config
/// services exist; commands invoked before that answer the error path.
pub(crate) struct WebCommandContext {
    /// Neutral product command projection (desktop-shared session application
    /// + Agent Runtime facade over the same coordinator).
    pub(crate) runtime: Arc<DesktopRuntimeContext>,
    pub(crate) config_service: Arc<ConfigService>,
    pub(crate) workspace_service: Arc<WorkspaceService>,
    /// The same SSH manager slot the runtime context holds (empty on this
    /// host); the git domain's remote targets answer through it.
    pub(crate) ssh: git::SshManagerSlot,
    /// Local file services for the files command domain (remote scenarios
    /// stay closed: the slot is empty and open_workspace rejects remote
    /// records already).
    pub(crate) files: files::FilesCommandServices,
    /// Local PTY sessions over the process-wide `terminal-core` singleton
    /// (T13). Remote creation stays closed: this host owns no saved-connection
    /// manager, and the command answers that explicitly.
    pub(crate) terminal: terminal::TerminalCommandState,
    /// The Skills domain (T15). The remote file service slot stays empty on
    /// this host, so remote-workspace branches answer the missing service
    /// instead of falling back to local paths.
    pub(crate) skills: skills::SkillsCommandServices,
    /// The custom-agent / sub-agent / profile domain (T15), over the same
    /// agent registry, tool registry and config store the shell runtime uses.
    pub(crate) agents: agents::AgentsCommandServices,
    /// Local voice input and the speech model inventory (desktop
    /// `AppState::speech_service` parity), built by the bootstrap over the
    /// shared path manager's speech directories.
    pub(crate) speech: Arc<openbitfun_services_integrations::speech::SpeechService>,
    /// Desktop `AppState` services the ported command bodies read directly.
    pub(crate) parity: ParityServices,
    /// Shell workspace record chosen at bootstrap; the fallback when the
    /// shared catalog has no current selection and the runtime handle is not
    /// installed yet.
    pub(crate) initial_workspace: WorkspaceInfo,
    pub(crate) tokio: tokio::runtime::Handle,
}

static CONTEXT: OnceLock<WebCommandContext> = OnceLock::new();

/// Install the assembled context. One installation per process; later calls
/// keep the first (the bootstrap runs once).
pub(crate) fn install(context: WebCommandContext) -> bool {
    CONTEXT.set(context).is_ok()
}

pub(crate) fn context() -> Option<&'static WebCommandContext> {
    CONTEXT.get()
}

/// The host effects the neutral session application expects. This host owns no
/// ACP execution surface yet (ACP replay is the desktop/CLI projection), so a
/// released session has nothing to detach here.
struct ShellSessionHostEffects;

#[async_trait]
impl DesktopSessionHostEffects for ShellSessionHostEffects {
    async fn release_session(&self, session_id: &str) {
        tracing::debug!("Web host session released: {session_id}");
    }
}

pub(crate) fn new_session_host_effects() -> Arc<dyn DesktopSessionHostEffects> {
    Arc::new(ShellSessionHostEffects)
}

pub(crate) fn require_context() -> Result<&'static WebCommandContext, String> {
    context().ok_or_else(|| "the product command context is not assembled yet".to_string())
}

/// Drive one async command body on the process runtime. The ipc hook runs on
/// the GPUI main thread (never a tokio worker); refuse the call from inside a
/// runtime instead of panicking.
///
/// The returned `Result` only carries the transport error. A `Result` *inside*
/// the future needs its own unwrap (`block_on(...)??`): passing it on lets
/// `to_json` serialize `{"Ok": ...}` instead of the payload, which the page
/// then reads as a malformed answer (model pools and subscription accounts
/// both shipped that bug).
pub(crate) fn block_on<F: Future>(future: F) -> Result<F::Output, String> {
    let context = require_context()?;
    if tokio::runtime::Handle::try_current().is_ok() {
        return Err("web command dispatch must not run inside a tokio runtime".to_string());
    }
    Ok(context.tokio.block_on(future))
}

/// The request payload of one `invoke {cmd, args}` call. Product service APIs
/// send `{ request: ... }`; a bare payload is accepted too.
pub(crate) fn request(args: &Value) -> &Value {
    match args.get("request") {
        Some(value) if !value.is_null() => value,
        _ => args,
    }
}

pub(crate) fn parse<T: DeserializeOwned>(cmd: &str, value: &Value) -> Result<T, String> {
    serde_json::from_value(value.clone())
        .map_err(|error| format!("{cmd}: invalid request: {error}"))
}

pub(crate) fn to_json<T: Serialize>(cmd: &str, value: T) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|error| format!("{cmd}: serialization failed: {error}"))
}

/// The workspace the shell is currently bound to: the runtime handle's active
/// record once installed, otherwise the bootstrap record.
fn host_workspace() -> Option<WorkspaceInfo> {
    crate::runtime::runtime_handle()
        .map(|handle| handle.workspace())
        .or_else(|| context().map(|context| context.initial_workspace.clone()))
}

/// After a workspace becomes active in the shared catalog, bind the shell
/// runtime to it (ownership check, active workspace record). Fire-and-forget:
/// the web face drives its own reads by workspace id and a rejected switch is
/// logged by the runtime.
fn activate_host_workspace(root_path: &str) {
    let Some(handle) = crate::runtime::runtime_handle() else {
        tracing::warn!("Workspace activated before the runtime handle was installed");
        return;
    };
    handle.switch_workspace(std::path::PathBuf::from(root_path));
}

/// Apply a workspace selection made in the shared catalog (r7 T20).
///
/// A local record binds the shell runtime as before. A remote record registers
/// the remote workspace pointer (and its services) through the SSH domain and
/// leaves the shell runtime on its local workspace: the web face routes remote
/// file/terminal/session commands by workspace id and connection, exactly like
/// the desktop's remote-workspace flows.
pub(crate) fn activate_workspace(
    cmd: &str,
    workspace: &openbitfun_product_commands::dto::WorkspaceInfoDto,
) -> Result<(), String> {
    if matches!(workspace.workspace_kind, WorkspaceKindDto::Remote) {
        let connection_id = workspace.connection_id.clone().ok_or_else(|| {
            format!("{cmd}: remote workspace is missing its saved SSH connection id")
        })?;
        let services = super::remote_workspace_commands::services().ok_or_else(|| {
            format!("{cmd}: SSH remote services are not initialized on this host")
        })?;
        let remote = openbitfun_product_commands::state::RemoteWorkspace {
            connection_id,
            connection_name: workspace
                .connection_name
                .clone()
                .unwrap_or_else(|| workspace.name.clone()),
            remote_path: openbitfun_core::service::remote_ssh::normalize_remote_workspace_path(
                &workspace.root_path,
            ),
            ssh_host: workspace.ssh_host.clone().unwrap_or_default(),
        };
        block_on(services.store.set_remote_workspace(remote))??;
        return Ok(());
    }
    activate_host_workspace(&workspace.root_path);
    Ok(())
}

/// Dispatch one core command. `None` = the command belongs to another domain
/// (the caller falls through to its remaining table); `Some(Err)` = handled
/// failure (the caller logs it and answers the bridge error path).
pub(crate) fn dispatch(cmd: &str, args: &Value) -> Option<Result<Value, String>> {
    // The ACP domain is host-local (its service lives in the interfaces
    // layer); it keeps its own projection but answers through this table.
    if let Some(outcome) = super::acp_commands::dispatch(cmd, args) {
        return Some(outcome);
    }
    match cmd {
        // Startup snapshot.
        "initialize_workspace_startup_state" => Some(startup_state()),
        // Workspace catalog.
        "get_current_workspace" => Some(current_workspace()),
        "get_recent_workspaces" => Some(recent_workspaces()),
        "get_opened_workspaces" => Some(opened_workspaces()),
        "open_workspace" => Some(open_workspace(args)),
        "set_active_workspace" => Some(set_active_workspace(args)),
        // Config.
        "get_config" => Some(get_config(args)),
        "get_configs" => Some(get_configs(args)),
        "reset_config" => Some(reset_config(args)),
        // `set_config` routes through `dispatch_with_cx`: controlled paths take
        // the product-control validation/commit path and a language write
        // reloads the GPUI shell catalog.
        // Settings domain (T14): the config document lifecycle, credential
        // vault status, and realtime voice settings. Language writes need the
        // GPUI shell catalog, so they dispatch through `dispatch_with_cx`.
        "export_config" => Some(settings_export_config()),
        "import_config" => Some(settings_import_config(args)),
        "validate_config" => Some(settings_validate_config()),
        "reload_config" => Some(settings_reload_config()),
        "get_global_config_health" => Some(settings_global_config_health()),
        "save_cloud_speech_config" => Some(settings_save_cloud_speech_config(args)),
        "get_web_search_credential_status" => Some(settings_web_search_status(args)),
        "save_web_search_credential" => Some(settings_web_search_save(args)),
        "clear_web_search_credential" => Some(settings_web_search_clear(args)),
        "get_decision_model_credential_status" => Some(settings_decision_model_status()),
        "save_decision_model_credential" => Some(settings_decision_model_save(args)),
        "clear_decision_model_credential" => Some(settings_decision_model_clear()),
        "speech_get_realtime_config" => Some(settings_speech_get_realtime_config(args)),
        "speech_save_realtime_config" => Some(settings_speech_save_realtime_config(args)),
        "i18n_get_current_language" => Some(i18n_get_current_language()),
        "i18n_get_supported_languages" => Some(i18n_get_supported_languages()),
        "i18n_get_config" => Some(i18n_get_config()),
        // Session main loop.
        "create_session" => Some(create_session(args)),
        "ensure_coordinator_session" => Some(ensure_coordinator_session(args)),
        "save_session_turn" => Some(save_session_turn(args)),
        "save_session_metadata" => Some(save_session_metadata(args)),
        "touch_session_activity" => Some(touch_session_activity(args)),
        "load_persisted_session_metadata" => Some(load_persisted_session_metadata(args)),
        "list_persisted_sessions_page" => Some(list_persisted_sessions_page(args)),
        "list_persisted_sessions" => Some(list_persisted_sessions(args)),
        "load_session_turns" => Some(load_session_turns(args)),
        "load_session_event_backfill" => Some(load_session_event_backfill(args)),
        "start_dialog_turn" => Some(start_dialog_turn(args)),
        "cancel_dialog_turn" => Some(cancel_dialog_turn(args)),
        "get_session_interaction_mailbox" => Some(get_session_interaction_mailbox(args)),
        "get_session_permission_mode" => Some(get_session_permission_mode(args)),
        "get_session_model_target" => Some(get_session_model_target(args)),
        "manage_dialog_queue" => Some(manage_dialog_queue(args)),
        // User question cards (AskUserQuestion).
        "start_user_question_interaction" => Some(start_user_question_interaction(args)),
        "submit_user_answers" => Some(submit_user_answers(args)),
        // Model Settings drafts: provider model list and connection test.
        // Both wait on the network, so the ipc hook answers them deferred
        // (`web_host::deferred`).
        "list_ai_models_by_config" => Some(list_ai_models_by_config(args)),
        "test_ai_config_connection" => Some(test_ai_config_connection(args)),
        // Insights domain (T16): the core InsightsService (same reports the
        // desktop insights page reads and writes).
        "generate_insights" => Some(insights_generate(args)),
        "get_latest_insights" => Some(insights_latest()),
        "load_insights_report" => Some(insights_load_report(args)),
        "has_insights_data" => Some(insights_has_data(args)),
        "cancel_insights_generation" => Some(insights_cancel(args)),
        // Scheduled jobs / task board (T16): the host's core CronService.
        "list_cron_jobs" => Some(cron_list(args)),
        "create_cron_job" => Some(cron_create(args)),
        "update_cron_job" => Some(cron_update(args)),
        "delete_cron_job" => Some(cron_delete(args)),
        "notify_cron_host_ready" => Some(cron_host_ready()),
        // Permission mailbox.
        "list_pending_permission_requests" => Some(list_pending_permission_requests()),
        "respond_permission" => Some(respond_permission(args)),
        "respond_permission_batch" => Some(respond_permission_batch(args)),
        // Git domain (T12): local workspaces run the core GitService; a
        // remote target answers the missing SSH manager on this host.
        "git_get_repository_trust" => Some(git_command(
            "git_get_repository_trust",
            args,
            |ws, ssh, req| Box::pin(git::git_get_repository_trust(ws, ssh, req)),
        )),
        "git_trust_repository" => {
            Some(git_command("git_trust_repository", args, |ws, ssh, req| {
                Box::pin(git::git_trust_repository(ws, ssh, req))
            }))
        }
        "git_is_repository" => Some(git_command("git_is_repository", args, |ws, ssh, req| {
            Box::pin(git::git_is_repository(ws, ssh, req))
        })),
        "git_get_repository" => Some(git_command("git_get_repository", args, |ws, ssh, req| {
            Box::pin(git::git_get_repository(ws, ssh, req))
        })),
        "git_get_repository_basic" => Some(git_command(
            "git_get_repository_basic",
            args,
            |ws, ssh, req| Box::pin(git::git_get_repository_basic(ws, ssh, req)),
        )),
        "git_resolve_revision" => {
            Some(git_command("git_resolve_revision", args, |ws, ssh, req| {
                Box::pin(git::git_resolve_revision(ws, ssh, req))
            }))
        }
        "git_get_tracked_change_count" => Some(git_command(
            "git_get_tracked_change_count",
            args,
            |ws, ssh, req| Box::pin(git::git_get_tracked_change_count(ws, ssh, req)),
        )),
        "git_get_status" => Some(git_command("git_get_status", args, |ws, ssh, req| {
            Box::pin(git::git_get_status(ws, ssh, req))
        })),
        "git_get_branches" => Some(git_command("git_get_branches", args, |ws, ssh, req| {
            Box::pin(git::git_get_branches(ws, ssh, req))
        })),
        "git_get_enhanced_branches" => Some(git_command(
            "git_get_enhanced_branches",
            args,
            |ws, ssh, req| Box::pin(git::git_get_enhanced_branches(ws, ssh, req)),
        )),
        "git_get_commits" => Some(git_command("git_get_commits", args, |ws, ssh, req| {
            Box::pin(git::git_get_commits(ws, ssh, req))
        })),
        "git_add_files" => Some(git_command("git_add_files", args, |ws, ssh, req| {
            Box::pin(git::git_add_files(ws, ssh, req))
        })),
        "git_commit" => Some(git_command("git_commit", args, |ws, ssh, req| {
            Box::pin(git::git_commit(ws, ssh, req))
        })),
        "git_push" => Some(git_command("git_push", args, |ws, ssh, req| {
            Box::pin(git::git_push(ws, ssh, req))
        })),
        "git_pull" => Some(git_command("git_pull", args, |ws, ssh, req| {
            Box::pin(git::git_pull(ws, ssh, req))
        })),
        "git_checkout_branch" => Some(git_command("git_checkout_branch", args, |ws, ssh, req| {
            Box::pin(git::git_checkout_branch(ws, ssh, req))
        })),
        "git_create_branch" => Some(git_command("git_create_branch", args, |ws, ssh, req| {
            Box::pin(git::git_create_branch(ws, ssh, req))
        })),
        "git_delete_branch" => Some(git_command("git_delete_branch", args, |ws, ssh, req| {
            Box::pin(git::git_delete_branch(ws, ssh, req))
        })),
        "git_get_diff" => Some(git_command("git_get_diff", args, |ws, ssh, req| {
            Box::pin(git::git_get_diff(ws, ssh, req))
        })),
        "git_get_changed_files" => Some(git_command(
            "git_get_changed_files",
            args,
            |ws, ssh, req| Box::pin(git::git_get_changed_files(ws, ssh, req)),
        )),
        "git_reset_files" => Some(git_command("git_reset_files", args, |ws, ssh, req| {
            Box::pin(git::git_reset_files(ws, ssh, req))
        })),
        "git_get_file_content" => {
            Some(git_command("git_get_file_content", args, |ws, ssh, req| {
                Box::pin(git::git_get_file_content(ws, ssh, req))
            }))
        }
        "git_reset_to_commit" => Some(git_command("git_reset_to_commit", args, |ws, ssh, req| {
            Box::pin(git::git_reset_to_commit(ws, ssh, req))
        })),
        "git_get_graph" => Some(git_get_graph(args)),
        "git_cherry_pick" => Some(git_command("git_cherry_pick", args, |ws, ssh, req| {
            Box::pin(git::git_cherry_pick(ws, ssh, req))
        })),
        "git_cherry_pick_abort" => Some(git_command(
            "git_cherry_pick_abort",
            args,
            |ws, ssh, req| Box::pin(git::git_cherry_pick_abort(ws, ssh, req)),
        )),
        "git_cherry_pick_continue" => Some(git_command(
            "git_cherry_pick_continue",
            args,
            |ws, ssh, req| Box::pin(git::git_cherry_pick_continue(ws, ssh, req)),
        )),
        "git_list_worktrees" => Some(git_command_no_ssh("git_list_worktrees", args, |ws, req| {
            Box::pin(git::git_list_worktrees(ws, req))
        })),
        "git_add_worktree" => Some(git_command_no_ssh("git_add_worktree", args, |ws, req| {
            Box::pin(git::git_add_worktree(ws, req))
        })),
        "git_remove_worktree" => Some(git_command_no_ssh(
            "git_remove_worktree",
            args,
            |ws, req| Box::pin(git::git_remove_worktree(ws, req)),
        )),
        "save_git_repo_history" => Some(save_git_repo_history(args)),
        "load_git_repo_history" => Some(load_git_repo_history()),
        // Files domain (T12). `reveal_in_explorer` needs the GPUI platform
        // API, so it dispatches through [`dispatch_with_cx`].
        "get_file_tree" | "explorer_get_file_tree" => Some(files_get_file_tree(args)),
        "get_directory_children" | "explorer_get_children" => {
            Some(files_get_directory_children(args))
        }
        "get_directory_children_paginated" | "explorer_get_children_paginated" => {
            Some(files_get_directory_children_paginated(args))
        }
        "read_file_content" => Some(files_read_file_content(args)),
        "write_file_content" => Some(files_write_file_content(args)),
        "check_path_exists" => Some(files_check_path_exists(args)),
        "get_file_metadata" => Some(files_get_file_metadata(args)),
        "get_file_editor_sync_hash" => Some(files_get_file_editor_sync_hash(args)),
        "rename_file" => Some(files_rename_file(args)),
        "create_file" => Some(files_create_file(args)),
        "create_directory" => Some(files_create_directory(args)),
        "delete_file" => Some(files_delete_file(args)),
        "delete_directory" => Some(files_delete_directory(args)),
        "list_directory_files" => Some(files_list_directory_files(args)),
        "export_local_file_to_path" => Some(files_export_local_file_to_path(args)),
        "scan_workspace_info" => Some(files_scan_workspace_info(args)),
        "close_workspace" => Some(files_close_workspace(args)),
        "cancel_search" => Some(files_cancel_search(args)),
        "start_file_watch" => Some(files_start_file_watch(args)),
        "stop_file_watch" => Some(files_stop_file_watch(args)),
        "get_watched_paths" => Some(files_get_watched_paths()),
        "get_file_watch_status" => Some(files_get_file_watch_status()),
        "retry_file_watch" => Some(files_retry_file_watch()),
        // Terminal domain (T13): local PTYs over the shared terminal-core
        // singleton. Remote creation answers the missing saved-connection
        // manager (this host owns no SSH surface); remote sessions that the
        // shared manager already tracks stay readable.
        "terminal_get_shells" => Some(terminal_get_shells()),
        "terminal_create" => Some(terminal_create(args)),
        "terminal_get" => Some(terminal_get(args)),
        "terminal_list" => Some(terminal_list()),
        "terminal_close" => Some(terminal_command(
            "terminal_close",
            args,
            |state, request| Box::pin(terminal::terminal_close(state, request)),
        )),
        "terminal_write" => Some(terminal_command(
            "terminal_write",
            args,
            |state, request| Box::pin(terminal::terminal_write(state, request)),
        )),
        "terminal_resize" => Some(terminal_command(
            "terminal_resize",
            args,
            |state, request| Box::pin(terminal::terminal_resize(state, request)),
        )),
        "terminal_signal" => Some(terminal_command(
            "terminal_signal",
            args,
            |state, request| Box::pin(terminal::terminal_signal(state, request)),
        )),
        "terminal_ack" => Some(terminal_command("terminal_ack", args, |state, request| {
            Box::pin(terminal::terminal_ack(state, request))
        })),
        "terminal_execute" => Some(terminal_command(
            "terminal_execute",
            args,
            |state, request| Box::pin(terminal::terminal_execute(state, request)),
        )),
        "terminal_send_command" => Some(terminal_command(
            "terminal_send_command",
            args,
            |state, request| Box::pin(terminal::terminal_send_command(state, request)),
        )),
        "terminal_has_shell_integration" => Some(terminal_has_shell_integration(args)),
        "terminal_shutdown_all" => Some(terminal_shutdown_all()),
        "terminal_get_history" => Some(terminal_command(
            "terminal_get_history",
            args,
            |state, request| Box::pin(terminal::terminal_get_history(state, request)),
        )),
        // MCP domain (T15): the shell runtime initializes the process-global
        // service; every registry/config/resource command projects it.
        "initialize_mcp_servers" => Some(mcp_initialize()),
        "initialize_mcp_servers_non_destructive" => Some(mcp_initialize_non_destructive()),
        "get_mcp_servers" => Some(mcp_servers()),
        "list_mcp_resources" => Some(mcp_request_command(
            "list_mcp_resources",
            args,
            |services, request| Box::pin(mcp::list_mcp_resources(services, request)),
        )),
        "read_mcp_resource" => Some(mcp_request_command(
            "read_mcp_resource",
            args,
            |services, request| Box::pin(mcp::read_mcp_resource(services, request)),
        )),
        "list_mcp_prompts" => Some(mcp_request_command(
            "list_mcp_prompts",
            args,
            |services, request| Box::pin(mcp::list_mcp_prompts(services, request)),
        )),
        "get_mcp_prompt" => Some(mcp_request_command(
            "get_mcp_prompt",
            args,
            |services, request| Box::pin(mcp::get_mcp_prompt(services, request)),
        )),
        "start_mcp_server" => Some(mcp_server_command("start_mcp_server", args, true)),
        "stop_mcp_server" => Some(mcp_server_command("stop_mcp_server", args, false)),
        "restart_mcp_server" => Some(mcp_restart_server(args)),
        "get_mcp_server_status" => Some(mcp_server_status(args)),
        "load_mcp_json_config" => Some(mcp_load_json_config()),
        "save_mcp_json_config" => Some(mcp_save_json_config(args)),
        "get_mcp_tool_ui_uri" => Some(mcp_tool_ui_uri(args)),
        "fetch_mcp_app_resource" => Some(mcp_request_command(
            "fetch_mcp_app_resource",
            args,
            |services, request| Box::pin(mcp::fetch_mcp_app_resource(services, request)),
        )),
        "send_mcp_app_message" => Some(mcp_request_command(
            "send_mcp_app_message",
            args,
            |services, request| Box::pin(mcp::send_mcp_app_message(services, request)),
        )),
        "submit_mcp_interaction_response" => Some(mcp_request_command(
            "submit_mcp_interaction_response",
            args,
            |services, request| Box::pin(mcp::submit_mcp_interaction_response(services, request)),
        )),
        "update_mcp_remote_auth" => Some(mcp_request_command(
            "update_mcp_remote_auth",
            args,
            |services, request| Box::pin(mcp::update_mcp_remote_auth(services, request)),
        )),
        "clear_mcp_remote_auth" => Some(mcp_request_command(
            "clear_mcp_remote_auth",
            args,
            |services, request| Box::pin(mcp::clear_mcp_remote_auth(services, request)),
        )),
        "delete_mcp_server" => Some(mcp_request_command(
            "delete_mcp_server",
            args,
            |services, request| Box::pin(mcp::delete_mcp_server(services, request)),
        )),
        "start_mcp_remote_oauth" => Some(mcp_request_command(
            "start_mcp_remote_oauth",
            args,
            |services, request| Box::pin(mcp::start_mcp_remote_oauth(services, request)),
        )),
        "get_mcp_remote_oauth_session" => Some(mcp_request_command(
            "get_mcp_remote_oauth_session",
            args,
            |services, request| Box::pin(mcp::get_mcp_remote_oauth_session(services, request)),
        )),
        "cancel_mcp_remote_oauth" => Some(mcp_request_command(
            "cancel_mcp_remote_oauth",
            args,
            |services, request| Box::pin(mcp::cancel_mcp_remote_oauth(services, request)),
        )),
        // Skills domain (T15): local scans and edits over the shared registry;
        // remote branches answer the missing SSH file service.
        "get_skill_configs" => Some(skills_get_configs(args)),
        "get_global_skill_settings" => Some(skills_get_global_settings(args)),
        "set_global_skill_disabled" => Some(skills_set_global_disabled(args)),
        "get_mode_skill_configs" => Some(skills_get_mode_configs(args)),
        "set_mode_skill_disabled" => Some(skills_set_mode_disabled(args)),
        "replace_mode_skill_selection" => Some(skills_request_command(
            "replace_mode_skill_selection",
            args,
            |services, request| Box::pin(skills::replace_mode_skill_selection(services, request)),
        )),
        "reset_mode_skill_selection" => Some(skills_request_command(
            "reset_mode_skill_selection",
            args,
            |services, request| Box::pin(skills::reset_mode_skill_selection(services, request)),
        )),
        "validate_skill_path" => Some(skills_validate_path(args)),
        "add_skill" => Some(skills_add(args)),
        "delete_skill" => Some(skills_delete(args)),
        "list_skill_market" => Some(skills_request_command(
            "list_skill_market",
            args,
            |services, request| Box::pin(skills::list_skill_market(services, request)),
        )),
        "search_skill_market" => Some(skills_request_command(
            "search_skill_market",
            args,
            |services, request| Box::pin(skills::search_skill_market(services, request)),
        )),
        "download_skill_market" => Some(skills_request_command(
            "download_skill_market",
            args,
            |services, request| Box::pin(skills::download_skill_market(services, request)),
        )),
        // Agent domains (T15): custom agents, sub-agents, profiles, model
        // list, mode catalog and the default review team.
        "get_custom_agent_detail" => Some(agents_request_command(
            "get_custom_agent_detail",
            args,
            |services, request| Box::pin(agents::get_custom_agent_detail(services, request)),
        )),
        "create_custom_agent" => Some(agents_request_command(
            "create_custom_agent",
            args,
            |services, request| Box::pin(agents::create_custom_agent(services, request)),
        )),
        "update_custom_agent" => Some(agents_request_command(
            "update_custom_agent",
            args,
            |services, request| Box::pin(agents::update_custom_agent(services, request)),
        )),
        "delete_custom_agent" => Some(agents_request_command(
            "delete_custom_agent",
            args,
            |services, request| Box::pin(agents::delete_custom_agent(services, request)),
        )),
        "reload_custom_agents" => Some(agents_request_command(
            "reload_custom_agents",
            args,
            |services, request| Box::pin(agents::reload_custom_agents(services, request)),
        )),
        "list_subagents" => Some(agents_request_command(
            "list_subagents",
            args,
            |services, request| Box::pin(agents::list_subagents(services, request)),
        )),
        "list_visible_subagents" => Some(agents_request_command(
            "list_visible_subagents",
            args,
            |services, request| Box::pin(agents::list_visible_subagents(services, request)),
        )),
        "list_manageable_subagents" => Some(agents_request_command(
            "list_manageable_subagents",
            args,
            |services, request| Box::pin(agents::list_manageable_subagents(services, request)),
        )),
        "get_subagent_detail" => Some(agents_request_command(
            "get_subagent_detail",
            args,
            |services, request| Box::pin(agents::get_subagent_detail(services, request)),
        )),
        "delete_subagent" => Some(agents_request_command(
            "delete_subagent",
            args,
            |services, request| Box::pin(agents::delete_subagent(services, request)),
        )),
        "update_subagent" => Some(agents_request_command(
            "update_subagent",
            args,
            |services, request| Box::pin(agents::update_subagent(services, request)),
        )),
        "create_subagent" => Some(agents_request_command(
            "create_subagent",
            args,
            |services, request| Box::pin(agents::create_subagent(services, request)),
        )),
        "reload_subagents" => Some(agents_request_command(
            "reload_subagents",
            args,
            |services, request| Box::pin(agents::reload_subagents(services, request)),
        )),
        "update_subagent_config" => Some(agents_request_command(
            "update_subagent_config",
            args,
            |services, request| Box::pin(agents::update_subagent_config(services, request)),
        )),
        "list_agent_tool_names" => Some(agents_list_tool_names()),
        "get_agent_profile_configs" => Some(agents_get_profile_configs()),
        "get_agent_profile_config" => Some(agents_get_profile_config(args)),
        "set_agent_profile_config" => Some(agents_set_profile_config(args)),
        "reset_agent_profile_config" => Some(agents_reset_profile_config(args)),
        "canonicalize_agent_profile_configs" => Some(agents_canonicalize_profiles()),
        "get_model_configs" => Some(agents_model_configs()),
        // r8: the model-pool document is a plain config-service read; the
        // model selector reads it at startup.
        "get_model_pools" => Some(get_model_pools()),
        // r9: the Model Settings surface (run.log: "包加载错误" came from the
        // catalog read), the usage-statistics page, workspace rows and the
        // about page — all plain core reads, no desktop AppState involved.
        "get_ai_model_catalog" => Some(get_ai_model_catalog()),
        "get_models_dev_catalog_status" => Some(get_models_dev_catalog_status()),
        "get_local_models_dev_catalogs" => Some(get_local_models_dev_catalogs()),
        "list_subscription_accounts" => Some(list_subscription_accounts()),
        "get_system_info" => Some(get_system_info()),
        "get_workspace_icon" => Some(get_workspace_icon(args)),
        "get_token_usage_statistics" => Some(get_token_usage_statistics(args)),
        // Settings → Storage: file-snapshot accounting and cleanup. Local-store
        // reads/writes; cleanup stays on the workspace the runtime owns.
        "inspect_snapshot_storage" => Some(inspect_snapshot_storage(args)),
        "clean_snapshot_storage" => Some(clean_snapshot_storage(args)),
        // r9: the chat surface polls background command activities (pills under
        // the composer); the capture is a process-global in the shared agentic
        // tree.
        "list_background_command_activities" => Some(list_background_command_activities(args)),
        // r9: source-control panel snapshots for the local workspace (the gpui
        // host is a local desktop host: full capabilities).
        "get_external_source_control_snapshot" => Some(get_external_source_control_snapshot(args)),
        "get_external_source_discovery_snapshot" => {
            Some(get_external_source_discovery_snapshot(args))
        }
        "get_available_modes" => Some(agents_available_modes(args)),
        "get_default_review_team_definition" => Some(agents_review_team_definition()),
        // T16 explicit unsupported surface (visible degradation, not a fake
        // empty answer): the update install surface is an M4 release form and
        // the diagnostics bundle builder is desktop-only. Detached dispatch,
        // the SSH remote-workspace domain and — since r8 — the relay account
        // surface are served by their own modules.
        other
            if matches!(
                other,
                "check_for_updates"
                    | "cancel_app_update_download"
                    | "download_update"
                    | "get_pending_update"
                    | "install_pending_update"
                    | "install_update"
                    | "export_diagnostics_bundle"
            ) =>
        {
            Some(Err(format!(
                "{other} is not available on the gpui webview host yet"
            )))
        }
        "get_app_version" => Some(to_json("get_app_version", env!("CARGO_PKG_VERSION"))),
        _ => None,
    }
}

/// The cx-aware entry: commands that must reach the GPUI platform API resolve
/// here first, everything else falls through to the plain dispatch table.
pub(crate) fn dispatch_with_cx(
    cmd: &str,
    args: &Value,
    cx: &mut App,
) -> Option<Result<Value, String>> {
    match cmd {
        "reveal_in_explorer" => Some(reveal_in_explorer(args, cx)),
        // Language writes reload the GPUI shell catalog (tray labels included)
        // after the shared config write; the page switches its own i18n.
        "i18n_set_language" => Some(i18n_set_language(args, cx)),
        "i18n_set_config" => Some(i18n_set_config(args, cx)),
        // Settings surface control: get/configure the shared product settings,
        // with the shell's native launch-at-login / prevent-sleep providers.
        "product_control_invoke" => Some(super::product_control::invoke(args, cx)),
        // The compatibility config write validates controlled paths through
        // the same product-control catalog (T9 note: the settings domain
        // landing here owns that boundary).
        "set_config" => Some(set_config(args, cx)),
        // The external source directory opens in the file manager through the
        // GPUI platform API, so it stays on this thread.
        "reveal_external_source_location" => {
            Some(super::external_sources_commands::reveal_external_source_location(args, cx))
        }
        _ => dispatch(cmd, args),
    }
}

fn reveal_in_explorer(args: &Value, cx: &mut App) -> Result<Value, String> {
    let context = require_context()?;
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct RevealRequest {
        #[serde(default, alias = "workspace_id")]
        workspace_id: Option<String>,
        path: String,
    }
    let request: RevealRequest = parse("reveal_in_explorer", request(args))?;
    let target = block_on(files::resolve_path_target(
        &context.files,
        &request.path,
        None,
        request.workspace_id.as_deref(),
    ))??;
    let path = target
        .as_local_path()
        .ok_or_else(|| {
            format!(
                "Cannot reveal remote path in local file explorer: {}",
                request.path
            )
        })?
        .to_path_buf();
    cx.reveal_path(&path);
    Ok(Value::Null)
}

/// Desktop `open_html_file_in_browser` (system_api.rs): validate the HTML file
/// and hand it to the OS opener.
pub(crate) fn open_html_file_in_browser(args: &Value, cx: &mut App) -> Result<Value, String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Request {
        path: String,
    }
    let request: Request = parse("open_html_file_in_browser", request(args))?;
    let path = std::path::Path::new(&request.path);
    let is_html = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| {
            extension.eq_ignore_ascii_case("html") || extension.eq_ignore_ascii_case("htm")
        })
        .unwrap_or(false);
    if !is_html {
        return Err("Only HTML files can be opened in the browser".to_string());
    }
    let metadata = std::fs::metadata(path)
        .map_err(|error| format!("Failed to read HTML file metadata: {error}"))?;
    if !metadata.is_file() {
        return Err("HTML path is not a file".to_string());
    }
    cx.open_with_system(path);
    Ok(Value::Null)
}

/// Desktop `reveal_models_dev_cache_directory` (commands.rs): create the
/// models.dev cache directory and open it in the file manager.
pub(crate) fn reveal_models_dev_cache_directory(cx: &mut App) -> Result<Value, String> {
    let status = block_on(openbitfun_core::get_models_dev_catalog_status())?;
    let cache_path = std::path::PathBuf::from(&status.cache_path);
    let directory = cache_path
        .parent()
        .ok_or_else(|| "Models.dev cache directory is unavailable".to_string())?
        .to_path_buf();
    std::fs::create_dir_all(&directory)
        .map_err(|error| format!("Failed to create models.dev cache directory: {error}"))?;
    cx.reveal_path(&directory);
    Ok(Value::Null)
}

/// The desktop `prepare_storage_directory`: the sessions root, or one stored
/// session's directory (which must already exist).
async fn prepare_session_storage_directory(
    sessions_root: &std::path::Path,
    session_id: Option<&str>,
) -> Result<std::path::PathBuf, String> {
    use openbitfun_core::service::session::SessionStorageLayout;
    if let Some(session_id) = session_id {
        openbitfun_core_types::validate_session_id(session_id)?;
        let directory =
            SessionStorageLayout::new(sessions_root.to_path_buf()).session_dir(session_id);
        if !directory.is_dir() {
            return Err("The session has no stored directory in this workspace".to_string());
        }
        return Ok(directory);
    }
    // Empty workspaces still need a directory for backups and manual recovery.
    tokio::fs::create_dir_all(sessions_root)
        .await
        .map_err(|error| format!("Failed to create session storage directory: {error}"))?;
    Ok(sessions_root.to_path_buf())
}

/// Desktop `reveal_session_storage_directory` (session_storage_directory.rs):
/// the owning workspace's managed session storage, or one stored session's
/// directory, opened in the file manager.
pub(crate) fn reveal_session_storage_directory(
    args: &Value,
    cx: &mut App,
) -> Result<Value, String> {
    use openbitfun_core::agentic::session::CoreSessionStorePort;
    use openbitfun_runtime_ports::SessionStorePort;

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Request {
        workspace_id: String,
        #[serde(default)]
        session_id: Option<String>,
    }
    let request: Request = parse("reveal_session_storage_directory", request(args))?;
    let context = require_context()?;
    let workspace_id = request.workspace_id.trim();
    if workspace_id.is_empty() {
        return Err("Workspace ID is required".to_string());
    }
    // Resolve the owning project and its managed storage; execution paths and
    // controller-side paths must never be used as session-storage fallbacks.
    block_on(context.workspace_service.require_workspace(workspace_id))?
        .map_err(|error| error.to_string())?;
    let storage =
        block_on(CoreSessionStorePort::default().resolve_workspace_storage(workspace_id))?
            .map_err(|error| error.to_string())?;
    let directory = block_on(prepare_session_storage_directory(
        &storage.effective_storage_path,
        request.session_id.as_deref(),
    ))??;
    cx.reveal_path(&directory);
    Ok(Value::Null)
}

// ---------------------------------------------------------------------------
// git domain plumbing
// ---------------------------------------------------------------------------

/// Run one git projection over the shared workspace catalog and the host's
/// SSH manager slot. Without an assembled context this answers the handled
/// error path (visible degradation), like the other domains.
fn git_command<T, R, F>(cmd: &'static str, args: &Value, call: F) -> Result<Value, String>
where
    T: DeserializeOwned,
    R: Serialize,
    F: for<'a> FnOnce(
        &'a WorkspaceService,
        &'a git::SshManagerSlot,
        T,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<R, String>> + 'a>,
    >,
{
    let context = require_context()?;
    let request: T = parse(cmd, request(args))?;
    let value = block_on(call(&context.workspace_service, &context.ssh, request))??;
    to_json(cmd, value)
}

/// The worktree trio takes no SSH slot (local-only by contract).
fn git_command_no_ssh<T, R, F>(cmd: &'static str, args: &Value, call: F) -> Result<Value, String>
where
    T: DeserializeOwned,
    R: Serialize,
    F: for<'a> FnOnce(
        &'a WorkspaceService,
        T,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<R, String>> + 'a>,
    >,
{
    let context = require_context()?;
    let request: T = parse(cmd, request(args))?;
    let value = block_on(call(&context.workspace_service, request))??;
    to_json(cmd, value)
}

fn git_get_graph(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct GitGraphArgs {
        #[serde(default, alias = "repository_path")]
        repository_path: Option<String>,
        #[serde(default, alias = "workspace_id")]
        workspace_id: Option<String>,
        max_count: Option<usize>,
        branch_name: Option<String>,
    }
    let request: GitGraphArgs = parse("git_get_graph", request(args))?;
    let graph = block_on(git::git_get_graph(
        &context.workspace_service,
        request.repository_path,
        request.workspace_id,
        request.max_count,
        request.branch_name,
    ))?;
    to_json("git_get_graph", graph)
}

fn save_git_repo_history(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: git::SaveGitRepoHistoryRequest = parse("save_git_repo_history", request(args))?;
    block_on(git::save_git_repo_history(
        &context.workspace_service,
        request,
    ))??;
    Ok(Value::Null)
}

fn load_git_repo_history() -> Result<Value, String> {
    let context = require_context()?;
    let history = block_on(git::load_git_repo_history(&context.workspace_service))?;
    to_json("load_git_repo_history", history)
}

// ---------------------------------------------------------------------------
// files domain plumbing
// ---------------------------------------------------------------------------

fn files_call<T, R, F>(cmd: &str, args: &Value, call: F) -> Result<Value, String>
where
    T: DeserializeOwned,
    R: Serialize,
    F: for<'a> FnOnce(
        &'a files::FilesCommandServices,
        T,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<R, String>> + 'a>,
    >,
{
    let context = require_context()?;
    let request: T = parse(cmd, request(args))?;
    let value = block_on(call(&context.files, request))??;
    to_json(cmd, value)
}

fn files_get_file_tree(args: &Value) -> Result<Value, String> {
    files_call("get_file_tree", args, |svc, req| {
        Box::pin(files::get_file_tree(svc, req))
    })
}

fn files_get_directory_children(args: &Value) -> Result<Value, String> {
    files_call("get_directory_children", args, |svc, req| {
        Box::pin(files::get_directory_children(svc, req))
    })
}

fn files_get_directory_children_paginated(args: &Value) -> Result<Value, String> {
    files_call("get_directory_children_paginated", args, |svc, req| {
        Box::pin(files::get_directory_children_paginated(svc, req))
    })
}

fn files_read_file_content(args: &Value) -> Result<Value, String> {
    files_call("read_file_content", args, |svc, req| {
        Box::pin(files::read_file_content(svc, req))
    })
}

fn files_write_file_content(args: &Value) -> Result<Value, String> {
    files_call("write_file_content", args, |svc, req| {
        Box::pin(files::write_file_content(svc, req))
    })
}

fn files_check_path_exists(args: &Value) -> Result<Value, String> {
    files_call("check_path_exists", args, |svc, req| {
        Box::pin(files::check_path_exists(svc, req))
    })
}

fn files_get_file_metadata(args: &Value) -> Result<Value, String> {
    files_call("get_file_metadata", args, |svc, req| {
        Box::pin(files::get_file_metadata(svc, req))
    })
}

fn files_get_file_editor_sync_hash(args: &Value) -> Result<Value, String> {
    files_call("get_file_editor_sync_hash", args, |svc, req| {
        Box::pin(files::get_file_editor_sync_hash(svc, req))
    })
}

fn files_rename_file(args: &Value) -> Result<Value, String> {
    files_call("rename_file", args, |svc, req| {
        Box::pin(files::rename_file(svc, req))
    })
}

fn files_create_file(args: &Value) -> Result<Value, String> {
    files_call("create_file", args, |svc, req| {
        Box::pin(files::create_file(svc, req))
    })
}

fn files_create_directory(args: &Value) -> Result<Value, String> {
    files_call("create_directory", args, |svc, req| {
        Box::pin(files::create_directory_command(svc, req))
    })
}

fn files_delete_file(args: &Value) -> Result<Value, String> {
    files_call("delete_file", args, |svc, req| {
        Box::pin(files::delete_file_command(svc, req))
    })
}

fn files_delete_directory(args: &Value) -> Result<Value, String> {
    files_call("delete_directory", args, |svc, req| {
        Box::pin(files::delete_directory_command(svc, req))
    })
}

fn files_list_directory_files(args: &Value) -> Result<Value, String> {
    files_call("list_directory_files", args, |svc, req| {
        Box::pin(files::list_directory_files(svc, req))
    })
}

fn files_export_local_file_to_path(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    // Stateless by contract (both endpoints are controller-local); the
    // services bundle is only carried for signature symmetry.
    let _ = &context.files;
    let request: files::ExportLocalFileRequest = parse("export_local_file_to_path", request(args))?;
    block_on(files::export_local_file_to_path(request))??;
    Ok(Value::Null)
}

fn files_scan_workspace_info(args: &Value) -> Result<Value, String> {
    files_call("scan_workspace_info", args, |svc, req| {
        Box::pin(files::scan_workspace_info(svc, req))
    })
}

fn files_close_workspace(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: files::CloseWorkspaceRequest = parse("close_workspace", request(args))?;
    let closed = block_on(files::close_workspace(&context.files, request))??;
    if let Some(closed) = closed {
        tracing::info!(
            target: "web_host",
            "Workspace closed: id={}; the shell keeps its own binding until the page re-selects",
            closed.id
        );
    }
    Ok(Value::Null)
}

fn files_cancel_search(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: files::CancelSearchRequest = parse("cancel_search", request(args))?;
    files::cancel_search(&context.files, request);
    Ok(Value::Null)
}

/// The watch wire keeps the desktop's two shapes: the structured ID request
/// (`{request: {workspaceId, path, recursive}}`) and the legacy flat
/// `{path, recursive}` payload with no wrapper.
fn files_watch_parts(
    args: &Value,
) -> Result<(Option<files::WorkspaceFileWatchRequest>, Option<String>), String> {
    let watch_request = match args.get("request") {
        Some(value) if !value.is_null() => Some(
            serde_json::from_value::<files::WorkspaceFileWatchRequest>(value.clone())
                .map_err(|error| format!("start_file_watch: invalid request: {error}"))?,
        ),
        _ => None,
    };
    let legacy_path = args.get("path").and_then(Value::as_str).map(str::to_string);
    Ok((watch_request, legacy_path))
}

fn files_start_file_watch(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let (watch_request, legacy_path) = files_watch_parts(args)?;
    let recursive = args.get("recursive").and_then(Value::as_bool);
    block_on(files::start_file_watch(
        &context.files,
        watch_request,
        legacy_path,
        recursive,
    ))??;
    Ok(Value::Null)
}

fn files_stop_file_watch(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let (watch_request, legacy_path) = files_watch_parts(args)?;
    block_on(files::stop_file_watch(
        &context.files,
        watch_request,
        legacy_path,
    ))??;
    Ok(Value::Null)
}

fn files_get_watched_paths() -> Result<Value, String> {
    let _ = require_context()?;
    let paths = block_on(files::get_watched_paths())?;
    to_json("get_watched_paths", paths)
}

fn files_get_file_watch_status() -> Result<Value, String> {
    let _ = require_context()?;
    to_json("get_file_watch_status", files::get_file_watch_status())
}

fn files_retry_file_watch() -> Result<Value, String> {
    let _ = require_context()?;
    block_on(files::retry_file_watch())??;
    Ok(Value::Null)
}

// ---------------------------------------------------------------------------
// terminal domain plumbing (T13)
// ---------------------------------------------------------------------------

/// Run one terminal projection over the shared session state.
fn terminal_command<T, R, F>(cmd: &'static str, args: &Value, call: F) -> Result<Value, String>
where
    T: DeserializeOwned,
    R: Serialize,
    F: for<'a> FnOnce(
        &'a terminal::TerminalCommandState,
        T,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<R, String>> + 'a>,
    >,
{
    let context = require_context()?;
    let request: T = parse(cmd, request(args))?;
    let value = block_on(call(&context.terminal, request))??;
    to_json(cmd, value)
}

fn terminal_session_id_arg(cmd: &str, args: &Value) -> Result<String, String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct SessionIdArg {
        session_id: String,
    }
    let parsed: SessionIdArg = parse(cmd, request(args))?;
    Ok(parsed.session_id)
}

fn terminal_get_shells() -> Result<Value, String> {
    let context = require_context()?;
    let shells = block_on(terminal::terminal_get_shells(&context.terminal))??;
    to_json("terminal_get_shells", shells)
}

fn terminal_list() -> Result<Value, String> {
    let context = require_context()?;
    let sessions = block_on(terminal::terminal_list(&context.terminal))??;
    to_json("terminal_list", sessions)
}

fn terminal_get(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let session_id = terminal_session_id_arg("terminal_get", args)?;
    let session = block_on(terminal::terminal_get(&context.terminal, &session_id))??;
    to_json("terminal_get", session)
}

fn terminal_has_shell_integration(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let session_id = terminal_session_id_arg("terminal_has_shell_integration", args)?;
    let integrated = block_on(terminal::terminal_has_shell_integration(
        &context.terminal,
        &session_id,
    ))??;
    to_json("terminal_has_shell_integration", integrated)
}

fn terminal_shutdown_all() -> Result<Value, String> {
    let context = require_context()?;
    block_on(terminal::terminal_shutdown_all(&context.terminal))??;
    Ok(Value::Null)
}

/// Creation resolves the workspace target before opening a PTY. A remote
/// connection needs a saved-connection manager; T20 installs the shared SSH
/// stack, so the remote branch now opens a real remote PTY and forwards its
/// output on the same `terminal_event` hop local PTYs use.
fn terminal_create(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let mut request: terminal::CreateSessionRequest = parse("terminal_create", request(args))?;
    let remote_connection = block_on(terminal::prepare_terminal_create_request(&mut request))??;
    if let Some(connection_id) = remote_connection {
        return create_remote_terminal(context, &connection_id, request);
    }
    let session = block_on(terminal::create_local_session(&context.terminal, request))??;
    to_json("terminal_create", session)
}

/// Open a remote PTY on an established SSH connection and pump its output onto
/// the web face hop (desktop `spawn_remote_pty_session` parity).
fn create_remote_terminal(
    context: &'static WebCommandContext,
    connection_id: &str,
    request: terminal::CreateSessionRequest,
) -> Result<Value, String> {
    use openbitfun_product_commands::commands::terminal::TerminalEventSink as _;

    let services = super::remote_workspace_commands::services()
        .ok_or_else(|| "SSH remote services are not initialized on this host".to_string())?;
    let spawned = block_on(async {
        let ssh = services
            .store
            .ssh_manager()
            .await
            .map_err(|error| error.to_string())?;
        if !ssh
            .get_saved_connections()
            .await
            .iter()
            .any(|profile| profile.id == connection_id)
        {
            return Err("Remote terminal requires a connection saved on this host".to_string());
        }
        // Register the shared services before the first remote PTY: session
        // probes (`terminal_list`/`get`) resolve through the same global.
        services.register_remote_workspace_services().await?;
        let manager = services.remote_terminal_manager().await?;
        terminal::create_remote_session(&manager, connection_id, &request).await
    })??;

    let session_id = spawned.session.id.clone();
    let mut output = spawned.output;
    context.tokio.spawn(async move {
        use openbitfun_core::service::terminal::TerminalEvent;
        let sink = super::event_pump::WebTerminalEventSink;
        sink.emit(&TerminalEvent::Ready {
            session_id: session_id.clone(),
            pid: 0,
            cwd: String::new(),
        });
        loop {
            match output.recv().await {
                Ok(data) => {
                    let text = String::from_utf8_lossy(&data).to_string();
                    if !sink.emit(&TerminalEvent::Data {
                        session_id: session_id.clone(),
                        data: text,
                    }) {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
        sink.emit(&TerminalEvent::Exit {
            session_id,
            exit_code: Some(0),
        });
    });
    to_json("terminal_create", spawned.session)
}

fn startup_state() -> Result<Value, String> {
    let context = require_context()?;
    let host = host_workspace();
    let snapshot = block_on(workspace::startup_state(
        &context.workspace_service,
        host.as_ref(),
    ))?;
    to_json("initialize_workspace_startup_state", snapshot)
}

fn current_workspace() -> Result<Value, String> {
    let context = require_context()?;
    let host = host_workspace();
    let current = block_on(workspace::current_workspace(
        &context.workspace_service,
        host.as_ref(),
    ))?;
    to_json("get_current_workspace", current)
}

fn recent_workspaces() -> Result<Value, String> {
    let context = require_context()?;
    let recent = block_on(workspace::recent_workspaces(&context.workspace_service))?;
    to_json("get_recent_workspaces", recent)
}

fn opened_workspaces() -> Result<Value, String> {
    let context = require_context()?;
    let host = host_workspace();
    let opened = block_on(workspace::opened_workspaces(
        &context.workspace_service,
        host.as_ref(),
    ))?;
    to_json("get_opened_workspaces", opened)
}

fn open_workspace(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: workspace::OpenWorkspaceRequest = parse("open_workspace", request(args))?;
    let opened = block_on(workspace::open_workspace(
        &context.workspace_service,
        request,
    ))??;
    activate_workspace("open_workspace", &opened)?;
    to_json("open_workspace", opened)
}

fn set_active_workspace(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct SetActiveWorkspaceRequest {
        workspace_id: String,
    }
    let request: SetActiveWorkspaceRequest = parse("set_active_workspace", request(args))?;
    let active = block_on(workspace::set_active_workspace(
        &context.workspace_service,
        &request.workspace_id,
    ))??;
    activate_workspace("set_active_workspace", &active)?;
    to_json("set_active_workspace", active)
}

/// Whether a config error is the expected "path is not persisted" result.
///
/// The Tauri desktop returns the error text and the page's optional-config
/// reads match it (`ConfigAPI.isMissingConfigPath`); this host answers `null`
/// instead, because the dtk bridge can only carry a command failure as the
/// fixed `unhandled by host hook` text (the message itself stays in the host
/// log). The read is still optional by contract: the page normalizes a
/// missing value to the documented default.
fn optional_config_missing(error: &str, path: Option<&str>) -> bool {
    match path {
        Some(path) => error.contains(&format!("Config path '{path}' not found")),
        None => false,
    }
}

fn get_config(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: config::GetConfigRequest = parse("get_config", request(args))?;
    let path = request.path.clone();
    let skip_retry_on_not_found = request.skip_retry_on_not_found;
    match block_on(config::get_config(&context.config_service, request))? {
        Ok(value) => Ok(value),
        Err(error) => {
            if skip_retry_on_not_found && optional_config_missing(&error, path.as_deref()) {
                tracing::debug!(
                    target: "web_host",
                    "optional config path not persisted: {path:?}"
                );
                Ok(Value::Null)
            } else {
                Err(error)
            }
        }
    }
}

fn get_configs(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: config::GetConfigsRequest = parse("get_configs", request(args))?;
    let skip_retry_on_not_found = request.skip_retry_on_not_found;
    let paths = request.paths.clone();
    match block_on(config::get_configs(&context.config_service, request))? {
        Ok(configs) => to_json("get_configs", configs),
        Err(batch_error) if skip_retry_on_not_found => {
            tracing::debug!(
                target: "web_host",
                "optional config batch read split: {batch_error}"
            );
            // Older hosts fail the whole batch for one absent optional key.
            // The page splits the batch itself, but its splitter keys on the
            // same error text the bridge cannot forward, so resolve each path
            // here under the same optional-read contract.
            let mut configs = serde_json::Map::new();
            for path in paths {
                let single = config::GetConfigRequest {
                    path: Some(path.clone()),
                    skip_retry_on_not_found: true,
                };
                match block_on(config::get_config(&context.config_service, single))? {
                    Ok(value) => {
                        configs.insert(path, value);
                    }
                    Err(single_error) if optional_config_missing(&single_error, Some(&path)) => {
                        configs.insert(path, Value::Null);
                    }
                    Err(single_error) => return Err(single_error),
                }
            }
            Ok(Value::Object(configs))
        }
        Err(error) => Err(error),
    }
}

/// The compatibility config write. Controlled paths (theme, language, the
/// settings options) take the product-control validation/commit path; every
/// other path is validated and committed through the shared legacy mutation
/// exactly like the desktop's `set_config_from_gui`. A language change also
/// reloads the GPUI shell catalog.
fn set_config(args: &Value, cx: &mut App) -> Result<Value, String> {
    let context = require_context()?;
    let request: config::SetConfigRequest = parse("set_config", request(args))?;
    if request.expected_models.is_some() && request.path != "ai.models" {
        return Err("A model snapshot requires the ai.models array path".to_string());
    }

    // Host-side mirrors of shared settings the window and the log filter read
    // without a GPUI context (r7 T21: the retired native settings page used to
    // apply them; the web page writes the same config keys). Captured before
    // `request.value` moves into the commit path below.
    let close_behavior = (request.path == "app.close_button_behavior")
        .then(|| request.value.as_str().map(str::to_string))
        .flatten();
    let log_level = (request.path == "app.logging.level")
        .then(|| request.value.as_str().map(str::to_string))
        .flatten();

    let language_changed: Option<String> = if let Some((capability, option)) =
        openbitfun_core::agentic::tools::openbitfun_control_config::exact_config_binding(
            &request.path,
        )? {
        let control_request = openbitfun_product_domains::product_control::ProductControlRequest {
            action: openbitfun_product_domains::product_control::ProductControlAction::Configure,
            query: None,
            capability_id: Some(capability.id.clone()),
            item_id: None,
            operation_id: None,
            option_id: Some(option.id.clone()),
            arguments: None,
            value: Some(request.value.clone()),
            cursor: None,
            limit: None,
            source: openbitfun_product_domains::product_control::ProductControlSource::Gui,
        };
        let result = block_on(async {
            openbitfun_core::agentic::tools::openbitfun_control_config::global_shared_product_control_executor()
                .await?
                .configure(&control_request)
                .await
        })??;
        if option.id == "language" {
            result
                .get("effectiveValue")
                .and_then(Value::as_str)
                .map(str::to_string)
        } else {
            None
        }
    } else {
        let applied = block_on(
            openbitfun_core::agentic::tools::openbitfun_control_config::apply_legacy_config_mutation_with_model_snapshot(
                &context.config_service,
                &request.path,
                request.value,
                request.expected_models,
            ),
        )??;
        if applied
            .controlled_bindings
            .iter()
            .any(|binding| binding.option_id == "language")
        {
            Some(block_on(i18n::get_current_language(
                &context.config_service,
            ))??)
        } else {
            None
        }
    };

    if let Some(language) = language_changed {
        apply_shell_language_effects(&language, cx)?;
    }
    if let Some(value) = close_behavior {
        crate::shell::set_close_behavior(&value);
    }
    if let Some(value) = log_level {
        crate::shell::apply_log_level(&value);
    }
    to_json("set_config", "Configuration set successfully")
}

fn reset_config(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: config::ResetConfigRequest = parse("reset_config", request(args))?;
    let message = block_on(config::reset_config(&context.config_service, request))??;
    to_json("reset_config", message)
}

// ---------------------------------------------------------------------------
// settings domain plumbing (T14)
// ---------------------------------------------------------------------------

fn settings_export_config() -> Result<Value, String> {
    let context = require_context()?;
    block_on(settings::export_config(&context.config_service))?
}

fn settings_import_config(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: settings::ImportConfigRequest = parse("import_config", request(args))?;
    block_on(settings::import_config(&context.config_service, request))?
}

fn settings_validate_config() -> Result<Value, String> {
    let context = require_context()?;
    block_on(settings::validate_config(&context.config_service))?
}

fn settings_reload_config() -> Result<Value, String> {
    let context = require_context()?;
    let message = block_on(settings::reload_config(&context.config_service))??;
    to_json("reload_config", message)
}

fn settings_global_config_health() -> Result<Value, String> {
    to_json(
        "get_global_config_health",
        settings::get_global_config_health(),
    )
}

fn settings_save_cloud_speech_config(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: openbitfun_core::service::config::SaveCloudSpeechConfigRequest =
        parse("save_cloud_speech_config", request(args))?;
    let result = block_on(settings::save_cloud_speech_config(
        &context.config_service,
        request,
    ))??;
    to_json("save_cloud_speech_config", result)
}

fn settings_web_search_status(args: &Value) -> Result<Value, String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct ProviderRequest {
        provider: String,
    }
    let request: ProviderRequest = parse("get_web_search_credential_status", request(args))?;
    let status = block_on(settings::get_web_search_credential_status(
        &request.provider,
    ))??;
    to_json("get_web_search_credential_status", status)
}

fn settings_web_search_save(args: &Value) -> Result<Value, String> {
    let request: openbitfun_core::service::web_search::SaveWebSearchCredentialRequest =
        parse("save_web_search_credential", request(args))?;
    let status = block_on(settings::save_web_search_credential(request))??;
    to_json("save_web_search_credential", status)
}

fn settings_web_search_clear(args: &Value) -> Result<Value, String> {
    let request: openbitfun_core::service::web_search::ClearWebSearchCredentialRequest =
        parse("clear_web_search_credential", request(args))?;
    let status = block_on(settings::clear_web_search_credential(request))??;
    to_json("clear_web_search_credential", status)
}

fn settings_decision_model_status() -> Result<Value, String> {
    let status = block_on(settings::get_decision_model_credential_status())??;
    to_json("get_decision_model_credential_status", status)
}

fn settings_decision_model_save(args: &Value) -> Result<Value, String> {
    let request: openbitfun_core::service::decision_model::SaveDecisionModelCredentialRequest =
        parse("save_decision_model_credential", request(args))?;
    let status = block_on(settings::save_decision_model_credential(request))??;
    to_json("save_decision_model_credential", status)
}

fn settings_decision_model_clear() -> Result<Value, String> {
    let status = block_on(settings::clear_decision_model_credential())??;
    to_json("clear_decision_model_credential", status)
}

fn settings_speech_get_realtime_config(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: openbitfun_core_types::speech::SpeechGetRealtimeConfigRequest =
        parse("speech_get_realtime_config", request(args))?;
    let config = block_on(settings::speech_get_realtime_config(
        &context.config_service,
        request,
    ))??;
    to_json("speech_get_realtime_config", config)
}

fn settings_speech_save_realtime_config(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: openbitfun_core_types::speech::SpeechSaveRealtimeConfigRequest =
        parse("speech_save_realtime_config", request(args))?;
    let config = block_on(settings::speech_save_realtime_config(
        &context.config_service,
        request,
    ))??;
    to_json("speech_save_realtime_config", config)
}

fn i18n_get_current_language() -> Result<Value, String> {
    let context = require_context()?;
    let language = block_on(i18n::get_current_language(&context.config_service))??;
    to_json("i18n_get_current_language", language)
}

fn i18n_get_supported_languages() -> Result<Value, String> {
    to_json(
        "i18n_get_supported_languages",
        i18n::get_supported_languages(),
    )
}

fn i18n_get_config() -> Result<Value, String> {
    let context = require_context()?;
    block_on(i18n::get_config(&context.config_service))?
}

fn i18n_set_language(args: &Value, cx: &mut App) -> Result<Value, String> {
    let context = require_context()?;
    let request: i18n::SetLanguageRequest = parse("i18n_set_language", request(args))?;
    let language = block_on(i18n::set_language(
        &context.config_service,
        &request.language,
    ))??;
    apply_shell_language_effects(&language, cx)?;
    to_json(
        "i18n_set_language",
        format!("Language switched to: {language}"),
    )
}

fn i18n_set_config(args: &Value, cx: &mut App) -> Result<Value, String> {
    let context = require_context()?;
    // The desktop wire is `{ config: {...} }` (the handler parameter is named
    // `config`), not the usual `{ request: ... }` envelope.
    let config_value = args
        .get("config")
        .cloned()
        .unwrap_or_else(|| request(args).clone());
    let message = block_on(i18n::set_config(&context.config_service, &config_value))??;
    if let Some(language) = config_value.get("currentLanguage").and_then(Value::as_str) {
        apply_shell_language_effects(language, cx)?;
    }
    to_json("i18n_set_config", message)
}

/// After the shared config write: sync the core i18n runtime service and
/// reload the GPUI shell catalog (tray labels follow through the shell hook).
pub(crate) fn apply_shell_language_effects(language: &str, cx: &mut App) -> Result<(), String> {
    let Some(locale_id) = openbitfun_core::service::i18n::LocaleId::from_str(language) else {
        return Err(format!("Unsupported language: {language}"));
    };
    match block_on(openbitfun_core::service::i18n::sync_global_i18n_service_locale(locale_id))? {
        Ok(true) => {}
        Ok(false) => tracing::warn!(
            target: "web_host",
            "global i18n service not initialized after language change: {language}"
        ),
        Err(error) => {
            return Err(format!(
                "Failed to sync backend language runtime: language={language}, error={error}"
            ));
        }
    }
    gpui_foundation::i18n::load_locale(locale_id, cx);
    Ok(())
}

fn create_session(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: session::CreateSessionRequest = parse("create_session", request(args))?;
    let created = block_on(session::create_session(
        context.runtime.session_application(),
        request,
    ))??;
    to_json("create_session", created)
}

fn ensure_coordinator_session(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: session::EnsureCoordinatorSessionRequest =
        parse("ensure_coordinator_session", request(args))?;
    block_on(session::ensure_coordinator_session(
        context.runtime.session_application(),
        request,
    ))??;
    Ok(Value::Null)
}

fn save_session_turn(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: session::SaveSessionTurnRequest = parse("save_session_turn", request(args))?;
    block_on(session::save_session_turn(
        context.runtime.session_application(),
        request,
    ))??;
    Ok(Value::Null)
}

fn save_session_metadata(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: session::SaveSessionMetadataRequest =
        parse("save_session_metadata", request(args))?;
    block_on(session::save_session_metadata(
        context.runtime.session_application(),
        request,
    ))??;
    Ok(Value::Null)
}

fn touch_session_activity(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: session::TouchSessionActivityRequest =
        parse("touch_session_activity", request(args))?;
    block_on(session::touch_session_activity(
        context.runtime.session_application(),
        request,
    ))??;
    Ok(Value::Null)
}

fn load_persisted_session_metadata(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: session::LoadPersistedSessionMetadataRequest =
        parse("load_persisted_session_metadata", request(args))?;
    let metadata = block_on(session::load_persisted_session_metadata(
        context.runtime.session_application(),
        request,
    ))??;
    to_json("load_persisted_session_metadata", metadata)
}

fn list_persisted_sessions_page(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: session::ListPersistedSessionsPageRequest =
        parse("list_persisted_sessions_page", request(args))?;
    let page = block_on(session::list_persisted_sessions_page(
        context.runtime.session_application(),
        request,
    ))??;
    to_json("list_persisted_sessions_page", page)
}

fn list_persisted_sessions(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: session::SessionScopeFields = parse("list_persisted_sessions", request(args))?;
    let sessions = block_on(session::list_persisted_sessions(
        context.runtime.session_application(),
        request,
    ))??;
    to_json("list_persisted_sessions", sessions)
}

fn load_session_turns(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: session::LoadSessionTurnsRequest = parse("load_session_turns", request(args))?;
    let turns = block_on(session::load_session_turns(
        context.runtime.session_application(),
        request,
    ))??;
    to_json("load_session_turns", turns)
}

fn load_session_event_backfill(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: session::LoadSessionEventBackfillRequest =
        parse("load_session_event_backfill", request(args))?;
    to_json(
        "load_session_event_backfill",
        session::load_session_event_backfill(context.runtime.session_application(), request),
    )
}

fn start_dialog_turn(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: session::StartDialogTurnRequest = parse("start_dialog_turn", request(args))?;
    let response = block_on(session::start_dialog_turn(
        context.runtime.agent_runtime(),
        request,
    ))??;
    to_json("start_dialog_turn", response)
}

fn cancel_dialog_turn(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: session::CancelDialogTurnRequest = parse("cancel_dialog_turn", request(args))?;
    block_on(session::cancel_dialog_turn(
        context.runtime.agent_runtime(),
        request,
    ))??;
    Ok(Value::Null)
}

fn get_session_interaction_mailbox(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: session::SessionInteractionMailboxRequest =
        parse("get_session_interaction_mailbox", request(args))?;
    let snapshot = session::session_interaction_mailbox(context.runtime.agent_runtime(), request)?;
    to_json("get_session_interaction_mailbox", snapshot)
}

fn get_session_permission_mode(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: session::GetSessionPermissionModeRequest =
        parse("get_session_permission_mode", request(args))?;
    let response = block_on(session::get_session_permission_mode(
        context.runtime.session_application(),
        request,
    ))??;
    to_json("get_session_permission_mode", response)
}

fn get_session_model_target(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: session::SessionSelectorRequest =
        parse("get_session_model_target", request(args))?;
    let target = block_on(session::get_session_model_target(
        context.runtime.session_application(),
        request,
    ))??;
    to_json("get_session_model_target", target)
}

fn manage_dialog_queue(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: openbitfun_runtime_ports::DialogQueueRequest =
        parse("manage_dialog_queue", request(args))?;
    let snapshot = block_on(session::manage_dialog_queue(
        context.runtime.agent_runtime(),
        request,
    ))??;
    to_json("manage_dialog_queue", snapshot)
}

/// Desktop `start_user_question_interaction` parity (tool_api.rs): the page
/// reports that the user started answering a question card, which settles the
/// interaction countdown.
fn start_user_question_interaction(args: &Value) -> Result<Value, String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Request {
        session_id: String,
        tool_id: String,
    }
    let context = require_context()?;
    let request: Request = parse("start_user_question_interaction", request(args))?;
    context
        .runtime
        .agent_runtime()
        .start_user_question_interaction(&request.session_id, &request.tool_id)
        .map_err(|error| error.to_string())?;
    Ok(Value::Null)
}

/// Desktop `submit_user_answers` parity. The page sends its arguments flat
/// (`{toolId, answers, sessionId?}`); the session id only scopes the card and
/// the runtime stays the arbiter of which question is still pending.
fn submit_user_answers(args: &Value) -> Result<Value, String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Request {
        tool_id: String,
        answers: Value,
        #[serde(default)]
        session_id: Option<String>,
    }
    let context = require_context()?;
    let request: Request = parse("submit_user_answers", request(args))?;
    block_on(context.runtime.agent_runtime().submit_user_answers(
        openbitfun_agent_runtime::sdk::AgentUserAnswersRequest {
            tool_id: request.tool_id.clone(),
            answers: request.answers,
        },
    ))?
    .map_err(|error| {
        // The runtime prefixes tool failures; the desktop strips it before the
        // page shows the text.
        let message = error.into_message();
        let message = message
            .strip_prefix("Tool error: ")
            .unwrap_or(&message)
            .to_string();
        tracing::error!(
            target: "web_host",
            "Failed to send user answer: tool_id={}, error={}",
            request.tool_id,
            message
        );
        message
    })?;
    Ok(Value::Null)
}

/// Desktop `list_ai_models_by_config` parity: the provider's model list for a
/// draft configuration (Model Settings resolves OpenCode routes before save).
fn list_ai_models_by_config(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: ai_models::ModelConfigRequest = parse("list_ai_models_by_config", request(args))?;
    let models = block_on(ai_models::list_models_by_config(
        &context.config_service,
        request,
    ))??;
    to_json("list_ai_models_by_config", models)
}

/// Desktop `test_ai_config_connection` parity: the connection test a saved
/// model runs on its own.
fn test_ai_config_connection(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: ai_models::ModelConfigRequest = parse("test_ai_config_connection", request(args))?;
    let result = block_on(ai_models::test_config_connection(
        &context.config_service,
        request,
    ))??;
    to_json("test_ai_config_connection", result)
}

fn list_pending_permission_requests() -> Result<Value, String> {
    let context = require_context()?;
    let requests = permissions::list_pending_permission_requests(context.runtime.agent_runtime())?;
    to_json("list_pending_permission_requests", requests)
}

fn respond_permission(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: permissions::PermissionResponseRequest =
        parse("respond_permission", request(args))?;
    block_on(permissions::respond_permission(
        context.runtime.agent_runtime(),
        request,
    ))??;
    Ok(Value::Null)
}

fn respond_permission_batch(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: permissions::PermissionResponseRequest =
        parse("respond_permission_batch", request(args))?;
    let resolved = block_on(permissions::respond_permission_batch(
        context.runtime.agent_runtime(),
        request,
    ))??;
    to_json("respond_permission_batch", resolved)
}

// ---------------------------------------------------------------------------
// mcp domain (T15)
// ---------------------------------------------------------------------------

/// The process-global MCP service the shell runtime initializes, with the
/// host's external-source receipt mapping (this crate compiles core's
/// external-source module).
fn mcp_services() -> mcp::McpCommandServices {
    mcp::McpCommandServices::from_global().with_import_origin_ecosystem(
        openbitfun_core::external_sources::ecosystem_for_imported_mcp_candidate,
    )
}

fn mcp_initialize() -> Result<Value, String> {
    block_on(mcp::initialize_mcp_servers(&mcp_services()))??;
    Ok(Value::Null)
}

fn mcp_initialize_non_destructive() -> Result<Value, String> {
    block_on(mcp::initialize_mcp_servers_non_destructive(&mcp_services()))??;
    Ok(Value::Null)
}

fn mcp_servers() -> Result<Value, String> {
    let servers = block_on(mcp::get_mcp_servers(&mcp_services()))??;
    to_json("get_mcp_servers", servers)
}

fn mcp_request_command<T, R, F>(cmd: &'static str, args: &Value, call: F) -> Result<Value, String>
where
    T: DeserializeOwned,
    R: Serialize,
    F: for<'a> FnOnce(
        &'a mcp::McpCommandServices,
        T,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<R, String>> + 'a>,
    >,
{
    let request: T = parse(cmd, request(args))?;
    let services = mcp_services();
    let value = block_on(call(&services, request))??;
    to_json(cmd, value)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct McpServerIdArgs {
    server_id: String,
}

fn mcp_server_command(cmd: &'static str, args: &Value, start: bool) -> Result<Value, String> {
    let request: McpServerIdArgs = parse(cmd, request(args))?;
    let services = mcp_services();
    if start {
        block_on(mcp::start_mcp_server(&services, &request.server_id))??;
    } else {
        block_on(mcp::stop_mcp_server(&services, &request.server_id))??;
    }
    Ok(Value::Null)
}

fn mcp_restart_server(args: &Value) -> Result<Value, String> {
    let request: McpServerIdArgs = parse("restart_mcp_server", request(args))?;
    block_on(mcp::restart_mcp_server(&mcp_services(), &request.server_id))??;
    Ok(Value::Null)
}

fn mcp_server_status(args: &Value) -> Result<Value, String> {
    let request: McpServerIdArgs = parse("get_mcp_server_status", request(args))?;
    let status = block_on(mcp::get_mcp_server_status(
        &mcp_services(),
        &request.server_id,
    ))??;
    to_json("get_mcp_server_status", status)
}

fn mcp_load_json_config() -> Result<Value, String> {
    let snapshot = block_on(mcp::load_mcp_json_config(&mcp_services()))??;
    to_json("load_mcp_json_config", snapshot)
}

fn mcp_save_json_config(args: &Value) -> Result<Value, String> {
    let request: mcp::SaveMCPJsonConfigRequest = parse("save_mcp_json_config", request(args))?;
    block_on(mcp::save_mcp_json_config(&mcp_services(), request))??;
    Ok(Value::Null)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct McpToolNameArgs {
    tool_name: String,
}

fn mcp_tool_ui_uri(args: &Value) -> Result<Value, String> {
    let request: McpToolNameArgs = parse("get_mcp_tool_ui_uri", request(args))?;
    let uri = block_on(mcp::get_mcp_tool_ui_uri(
        &mcp_services(),
        &request.tool_name,
    ))??;
    to_json("get_mcp_tool_ui_uri", uri)
}

// ---------------------------------------------------------------------------
// skills domain (T15)
// ---------------------------------------------------------------------------

fn skills_services() -> Result<&'static skills::SkillsCommandServices, String> {
    Ok(&require_context()?.skills)
}

fn skills_call<T, R, F>(cmd: &'static str, args: &Value, call: F) -> Result<Value, String>
where
    T: DeserializeOwned,
    R: Serialize,
    F: for<'a> FnOnce(
        &'a skills::SkillsCommandServices,
        T,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<R, String>> + 'a>,
    >,
{
    let request: T = parse(cmd, request(args))?;
    let services = skills_services()?;
    let value = block_on(call(services, request))??;
    to_json(cmd, value)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct SkillConfigsArgs {
    force_refresh: Option<bool>,
    include_diagnostics: Option<bool>,
    workspace_id: Option<String>,
    workspace_path: Option<String>,
}

fn skills_get_configs(args: &Value) -> Result<Value, String> {
    let request: SkillConfigsArgs = parse("get_skill_configs", request(args))?;
    let services = skills_services()?;
    let value = block_on(skills::get_skill_configs(
        services,
        request.force_refresh,
        request.include_diagnostics,
        request.workspace_id,
        request.workspace_path,
    ))??;
    Ok(value)
}

fn skills_get_global_settings(args: &Value) -> Result<Value, String> {
    let request: Option<skills::GetGlobalSkillSettingsRequest> =
        serde_json::from_value(request(args).clone())
            .map_err(|error| format!("get_global_skill_settings: invalid request: {error}"))?;
    let services = skills_services()?;
    let value = block_on(skills::get_global_skill_settings(services, request))??;
    to_json("get_global_skill_settings", value)
}

fn skills_set_global_disabled(args: &Value) -> Result<Value, String> {
    let request: skills::SetGlobalSkillDisabledRequest =
        parse("set_global_skill_disabled", request(args))?;
    let services = skills_services()?;
    let value = block_on(skills::set_global_skill_disabled(services, request))??;
    to_json("set_global_skill_disabled", value)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModeSkillConfigsArgs {
    mode_id: String,
    force_refresh: Option<bool>,
    include_diagnostics: Option<bool>,
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    summary_mode_ids: Option<Vec<String>>,
}

fn skills_get_mode_configs(args: &Value) -> Result<Value, String> {
    let request: ModeSkillConfigsArgs = parse("get_mode_skill_configs", request(args))?;
    let services = skills_services()?;
    block_on(skills::get_mode_skill_configs(
        services,
        request.mode_id,
        request.force_refresh,
        request.include_diagnostics,
        request.workspace_id,
        request.workspace_path,
        request.summary_mode_ids,
    ))?
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetModeSkillDisabledArgs {
    mode_id: String,
    skill_key: String,
    disabled: bool,
    workspace_id: Option<String>,
    workspace_path: Option<String>,
}

fn skills_set_mode_disabled(args: &Value) -> Result<Value, String> {
    let request: SetModeSkillDisabledArgs = parse("set_mode_skill_disabled", request(args))?;
    let services = skills_services()?;
    let message = block_on(skills::set_mode_skill_disabled(
        services,
        request.mode_id,
        request.skill_key,
        request.disabled,
        request.workspace_id,
        request.workspace_path,
    ))??;
    to_json("set_mode_skill_disabled", message)
}

fn skills_request_command<T, R, F>(
    cmd: &'static str,
    args: &Value,
    call: F,
) -> Result<Value, String>
where
    T: DeserializeOwned,
    R: Serialize,
    F: for<'a> FnOnce(
        &'a skills::SkillsCommandServices,
        T,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<R, String>> + 'a>,
    >,
{
    skills_call(cmd, args, call)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ValidateSkillPathArgs {
    path: String,
    source_key: Option<String>,
    workspace_id: Option<String>,
    workspace_path: Option<String>,
}

fn skills_validate_path(args: &Value) -> Result<Value, String> {
    let request: ValidateSkillPathArgs = parse("validate_skill_path", request(args))?;
    let services = skills_services()?;
    let value = block_on(skills::validate_skill_path(
        services,
        request.path,
        request.source_key,
        request.workspace_id,
        request.workspace_path,
    ))??;
    to_json("validate_skill_path", value)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddSkillArgs {
    source_path: String,
    level: String,
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    source_key: Option<String>,
    target_name: Option<String>,
    expected_source_fingerprint: Option<String>,
}

fn skills_add(args: &Value) -> Result<Value, String> {
    let request: AddSkillArgs = parse("add_skill", request(args))?;
    let services = skills_services()?;
    let message = block_on(skills::add_skill(
        services,
        request.source_path,
        request.level,
        request.workspace_id,
        request.workspace_path,
        request.source_key,
        request.target_name,
        request.expected_source_fingerprint,
    ))??;
    to_json("add_skill", message)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeleteSkillArgs {
    skill_key: String,
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    expected_import_id: Option<String>,
}

fn skills_delete(args: &Value) -> Result<Value, String> {
    let request: DeleteSkillArgs = parse("delete_skill", request(args))?;
    let services = skills_services()?;
    let message = block_on(skills::delete_skill(
        services,
        request.skill_key,
        request.workspace_id,
        request.workspace_path,
        request.expected_import_id,
    ))??;
    to_json("delete_skill", message)
}

// ---------------------------------------------------------------------------
// agent domains (T15)
// ---------------------------------------------------------------------------

fn agents_services() -> Result<&'static agents::AgentsCommandServices, String> {
    Ok(&require_context()?.agents)
}

fn agents_request_command<T, R, F>(
    cmd: &'static str,
    args: &Value,
    call: F,
) -> Result<Value, String>
where
    T: DeserializeOwned,
    R: Serialize,
    F: for<'a> FnOnce(
        &'a agents::AgentsCommandServices,
        T,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<R, String>> + 'a>,
    >,
{
    let request: T = parse(cmd, request(args))?;
    let services = agents_services()?;
    let value = block_on(call(services, request))??;
    to_json(cmd, value)
}

fn agents_list_tool_names() -> Result<Value, String> {
    let names = block_on(agents::list_agent_tool_names(agents_services()?))??;
    to_json("list_agent_tool_names", names)
}

fn agents_get_profile_configs() -> Result<Value, String> {
    block_on(agents::get_agent_profile_configs(agents_services()?))?
}

fn agents_get_profile_config(args: &Value) -> Result<Value, String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct AgentIdArgs {
        agent_id: String,
    }
    let request: AgentIdArgs = parse("get_agent_profile_config", request(args))?;
    block_on(agents::get_agent_profile_config(
        agents_services()?,
        &request.agent_id,
    ))?
}

fn agents_set_profile_config(args: &Value) -> Result<Value, String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct SetProfileArgs {
        agent_id: String,
        config: Value,
    }
    let request: SetProfileArgs = parse("set_agent_profile_config", request(args))?;
    let message = block_on(agents::set_agent_profile_config(
        agents_services()?,
        &request.agent_id,
        request.config,
    ))??;
    to_json("set_agent_profile_config", message)
}

fn agents_reset_profile_config(args: &Value) -> Result<Value, String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct AgentIdArgs {
        agent_id: String,
    }
    let request: AgentIdArgs = parse("reset_agent_profile_config", request(args))?;
    let message = block_on(agents::reset_agent_profile_config(
        agents_services()?,
        &request.agent_id,
    ))??;
    to_json("reset_agent_profile_config", message)
}

fn agents_canonicalize_profiles() -> Result<Value, String> {
    block_on(agents::canonicalize_agent_profile_configs(
        agents_services()?
    ))?
}

fn agents_model_configs() -> Result<Value, String> {
    let models = block_on(agents::get_model_configs(agents_services()?))??;
    to_json("get_model_configs", models)
}

/// Desktop `get_model_pools` parity (model_pool_api.rs): the pool document is
/// a plain read of the process-global config service's pool store.
fn get_model_pools() -> Result<Value, String> {
    let document = block_on(async {
        let service = openbitfun_core::service::config::get_global_config_service()
            .await
            .map_err(|error| error.to_string())?;
        service
            .model_pool_store()
            .await
            .read()
            .await
            .map_err(|error| error.to_string())
    })??;
    to_json("get_model_pools", document)
}

/// r9: the host model catalog (Model Settings "包加载" read; desktop impl is
/// the same one-line core call).
fn get_ai_model_catalog() -> Result<Value, String> {
    let catalog = block_on(openbitfun_core::get_remote_model_catalog())??;
    to_json("get_ai_model_catalog", catalog)
}

/// r9: models.dev refresh status + this machine's projections (Model Settings).
fn get_models_dev_catalog_status() -> Result<Value, String> {
    let status = block_on(openbitfun_core::get_models_dev_catalog_status())?;
    to_json("get_models_dev_catalog_status", status)
}

fn get_local_models_dev_catalogs() -> Result<Value, String> {
    let catalogs = block_on(openbitfun_core::get_local_models_dev_catalogs())??;
    to_json("get_local_models_dev_catalogs", catalogs)
}

/// r9: the market/subscription account list (distinct from the relay account
/// surface, which lives in `account_commands`).
fn list_subscription_accounts() -> Result<Value, String> {
    let accounts = block_on(openbitfun_core::infrastructure::subscription_auth::list_accounts())?;
    to_json("list_subscription_accounts", accounts)
}

/// Desktop `inspect_snapshot_storage` parity (snapshot_service.rs): the
/// controller-local snapshot store is scanned on this machine.
fn inspect_snapshot_storage(args: &Value) -> Result<Value, String> {
    use openbitfun_core::service::snapshot::maintenance::{self, Period};

    #[derive(serde::Deserialize)]
    struct Request {
        period: Period,
    }
    let request: Request = parse("inspect_snapshot_storage", request(args))?;
    let overview =
        block_on(maintenance::inspect(request.period))?.map_err(|error| error.to_string())?;
    to_json("inspect_snapshot_storage", overview)
}

/// Desktop `clean_snapshot_storage` parity: the runtime must own the workspace
/// (the desktop's `ensure_local_runtime_ownership`), then the maintenance pass
/// deletes only the confirmed candidates.
fn clean_snapshot_storage(args: &Value) -> Result<Value, String> {
    use openbitfun_core::service::snapshot::maintenance::{self, Candidate, Period};
    use openbitfun_product_commands::runtime::DesktopSessionScopeRequest;

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Request {
        workspace_id: String,
        period: Period,
        candidates: Vec<Candidate>,
    }
    let request: Request = parse("clean_snapshot_storage", request(args))?;
    let context = require_context()?;
    block_on(
        context
            .runtime
            .session_application()
            .ensure_workspace_runtime_ownership(DesktopSessionScopeRequest {
                workspace_id: Some(request.workspace_id.clone()),
                workspace_path: String::new(),
                remote_connection_id: None,
                remote_ssh_host: None,
            }),
    )?
    .map_err(|error| error.to_string())?;
    let result = block_on(maintenance::clean(
        &request.workspace_id,
        request.period,
        request.candidates,
    ))?
    .map_err(|error| error.to_string())?;
    to_json("clean_snapshot_storage", result)
}

/// r9: about/settings system info (same field shape as the desktop response).
fn get_system_info() -> Result<Value, String> {
    let info = openbitfun_services_core::system::get_system_info();
    to_json("get_system_info", info)
}

/// r9: workspace row icon (project sidebar rows and the settings project list).
fn get_workspace_icon(args: &Value) -> Result<Value, String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Request {
        workspace_id: String,
    }
    let request: Request = parse("get_workspace_icon", request(args))?;
    let service = openbitfun_core::service::workspace::get_global_workspace_service()
        .ok_or("workspace service is not initialized on this host")?;
    let snapshot = block_on(service.get_workspace_icon(&request.workspace_id))??;
    to_json("get_workspace_icon", snapshot)
}

/// r9: usage-statistics dashboard read.
fn get_token_usage_statistics(args: &Value) -> Result<Value, String> {
    let request: openbitfun_core::service::token_usage::TokenUsageStatisticsRequest =
        parse("get_token_usage_statistics", request(args))?;
    let service = openbitfun_core::service::token_usage::get_global_token_usage_service()
        .ok_or("token usage service is not initialized on this host")?;
    let statistics = block_on(async {
        service
            .get_statistics_for_request(request)
            .await
            .map_err(|error| error.to_string())
    })??;
    to_json("get_token_usage_statistics", statistics)
}

/// r9: background command activities (chat composer pills). Same trim rule as
/// the desktop command.
fn list_background_command_activities(args: &Value) -> Result<Value, String> {
    use openbitfun_core::agentic::tools::implementations::exec_command::{
        background_command_output_capture, ListBackgroundCommandOutputRequest,
    };

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Request {
        agent_session_id: Option<String>,
    }
    let request: Request = parse("list_background_command_activities", request(args))?;
    let agent_session_id = request.agent_session_id.and_then(|value| {
        let trimmed = value.trim().to_string();
        (!trimmed.is_empty()).then_some(trimmed)
    });
    let capture = background_command_output_capture();
    let output = block_on(capture.list(ListBackgroundCommandOutputRequest { agent_session_id }))?;
    to_json("list_background_command_activities", output)
}

/// r9: workspace reference resolution for the external-source commands (the
/// desktop `require_local_workspace` helper, minus its registration-kind gate
/// — the shell only serves local workspaces).
fn resolve_workspace_reference(
    workspace_id: Option<&str>,
    workspace_path: Option<&str>,
) -> Result<Option<String>, String> {
    if workspace_id.is_none() && workspace_path.is_none() {
        return Ok(None);
    }
    let service = openbitfun_core::service::workspace::get_global_workspace_service()
        .ok_or("workspace service is not initialized on this host")?;
    let record = match block_on(service.resolve_legacy_workspace_reference(
        workspace_id,
        workspace_path.unwrap_or_default(),
        None,
        None,
    )) {
        Ok(Ok(record)) => record,
        Ok(Err(error)) => return Err(error.to_string()),
        Err(error) => return Err(error),
    };
    let id = record.ok_or("unknown workspace reference")?.id;
    Ok(Some(id))
}

fn get_external_source_control_snapshot(args: &Value) -> Result<Value, String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Request {
        workspace_id: Option<String>,
        workspace_path: Option<String>,
        #[serde(default)]
        force_refresh: bool,
    }
    let request: Request = parse("get_external_source_control_snapshot", request(args))?;
    let workspace = resolve_workspace_reference(
        request.workspace_id.as_deref(),
        request.workspace_path.as_deref(),
    )?;
    let snapshot = block_on(async {
        openbitfun_core::external_sources::get_external_source_control_snapshot(
            workspace.as_deref(),
            request.force_refresh,
            openbitfun_product_domains::external_sources::ExternalSourceHostCapabilities::local_desktop(),
        )
        .await
        .map_err(|error| error.to_string())
    })??;
    to_json("get_external_source_control_snapshot", snapshot)
}

fn get_external_source_discovery_snapshot(args: &Value) -> Result<Value, String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Request {
        workspace_id: Option<String>,
        workspace_path: Option<String>,
        #[serde(default)]
        force_refresh: bool,
    }
    let request: Request = parse("get_external_source_discovery_snapshot", request(args))?;
    let workspace = resolve_workspace_reference(
        request.workspace_id.as_deref(),
        request.workspace_path.as_deref(),
    )?;
    let snapshot = block_on(
        openbitfun_core::external_sources::external_source_discovery_snapshot(
            workspace.as_deref(),
            request.force_refresh,
            openbitfun_product_domains::external_sources::ExternalSourceHostCapabilities::local_desktop(),
        ),
    )??;
    to_json("get_external_source_discovery_snapshot", snapshot)
}

fn agents_available_modes(args: &Value) -> Result<Value, String> {
    let request: Option<agents::GetAvailableModesRequest> =
        serde_json::from_value(request(args).clone())
            .map_err(|error| format!("get_available_modes: invalid request: {error}"))?;
    let context = require_context()?;
    let modes = block_on(agents::get_available_modes(
        &context.agents,
        Some(context.runtime.as_ref()),
        request,
    ))??;
    to_json("get_available_modes", modes)
}

fn agents_review_team_definition() -> Result<Value, String> {
    to_json(
        "get_default_review_team_definition",
        agents::get_default_review_team_definition(),
    )
}

/// The mode catalog's external-source snapshot refresh (the shell compiles
/// core's external-source module).
pub(crate) fn web_external_sources_hook(
    workspace_id: Option<String>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send>> {
    Box::pin(async move {
        openbitfun_core::external_sources::ensure_external_source_workspace_snapshot(
            workspace_id.as_deref(),
        )
        .await
    })
}

// ---------------------------------------------------------------------------
// insights domain (T16)
// ---------------------------------------------------------------------------

fn insights_generate(args: &Value) -> Result<Value, String> {
    let request: insights::GenerateInsightsRequest = parse("generate_insights", request(args))?;
    let report = block_on(insights::generate_insights(request))??;
    to_json("generate_insights", report)
}

fn insights_latest() -> Result<Value, String> {
    let reports = block_on(insights::get_latest_insights())??;
    to_json("get_latest_insights", reports)
}

fn insights_load_report(args: &Value) -> Result<Value, String> {
    let request: insights::LoadInsightsReportRequest =
        parse("load_insights_report", request(args))?;
    let report = block_on(insights::load_insights_report(request))??;
    to_json("load_insights_report", report)
}

fn insights_has_data(args: &Value) -> Result<Value, String> {
    let request: insights::GenerateInsightsRequest = parse("has_insights_data", request(args))?;
    let has_data = block_on(insights::has_insights_data(request))??;
    to_json("has_insights_data", has_data)
}

fn insights_cancel(args: &Value) -> Result<Value, String> {
    let payload = request(args);
    let request = if payload.is_null() {
        None
    } else {
        Some(parse::<insights::CancelInsightsRequest>(
            "cancel_insights_generation",
            payload,
        )?)
    };
    block_on(insights::cancel_insights_generation(request))??;
    Ok(Value::Null)
}

// ---------------------------------------------------------------------------
// scheduled jobs domain (T16)
// ---------------------------------------------------------------------------

fn cron_services() -> Result<cron::CronCommandServices, String> {
    let context = require_context()?;
    Ok(cron::CronCommandServices::new(
        context.workspace_service.clone(),
    ))
}

fn cron_list(args: &Value) -> Result<Value, String> {
    let request: cron::ListCronJobsRequest = parse("list_cron_jobs", request(args))?;
    let jobs = block_on(cron::list_cron_jobs(&cron_services()?, request))??;
    to_json("list_cron_jobs", jobs)
}

fn cron_create(args: &Value) -> Result<Value, String> {
    let request: openbitfun_core::service::cron::CreateCronJobRequest =
        parse("create_cron_job", request(args))?;
    let job = block_on(cron::create_cron_job(request))??;
    to_json("create_cron_job", job)
}

fn cron_update(args: &Value) -> Result<Value, String> {
    let request: cron::UpdateCronJobCommandRequest = parse("update_cron_job", request(args))?;
    let job = block_on(cron::update_cron_job(request))??;
    to_json("update_cron_job", job)
}

fn cron_delete(args: &Value) -> Result<Value, String> {
    let request: cron::DeleteCronJobRequest = parse("delete_cron_job", request(args))?;
    let deleted = block_on(cron::delete_cron_job(request))??;
    to_json("delete_cron_job", deleted)
}

fn cron_host_ready() -> Result<Value, String> {
    block_on(cron::notify_cron_host_ready())??;
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn request_payload_prefers_the_nested_request() {
        let args = json!({ "request": { "workspaceId": "ws-1" } });
        assert_eq!(request(&args)["workspaceId"], "ws-1");
        let bare = json!({ "workspaceId": "ws-1" });
        assert_eq!(request(&bare)["workspaceId"], "ws-1");
        assert_eq!(request(&Value::Null), &Value::Null);
    }

    #[test]
    fn dispatch_keeps_out_of_other_domains() {
        // A command owned by a later (M3) domain stays unhandled here.
        assert!(dispatch("browser_webview_create", &Value::Null).is_none());
        // T16 domains are handled (the request/context error path answers,
        // never the bridge's unhandled path).
        assert!(dispatch("get_latest_insights", &Value::Null).is_some());
        assert!(dispatch("list_cron_jobs", &Value::Null).is_some());
        // A wired command without an assembled context answers the handled
        // error path instead of falling through (visible degradation, not a
        // fallback).
        let outcome = dispatch("list_pending_permission_requests", &Value::Null);
        assert!(matches!(outcome, Some(Err(_))));
        let git_outcome = dispatch("git_get_status", &Value::Null);
        assert!(matches!(git_outcome, Some(Err(_))));
    }

    #[test]
    fn terminal_domain_stays_in_this_table() {
        // The xterm face drives these from the apparatus; each must reach the
        // context guard (Some(Err)) instead of the bridge's unhandled path.
        for cmd in [
            "terminal_get_shells",
            "terminal_create",
            "terminal_get",
            "terminal_list",
            "terminal_close",
            "terminal_write",
            "terminal_resize",
            "terminal_signal",
            "terminal_ack",
            "terminal_execute",
            "terminal_send_command",
            "terminal_has_shell_integration",
            "terminal_shutdown_all",
            "terminal_get_history",
        ] {
            assert!(
                matches!(dispatch(cmd, &Value::Null), Some(Err(_))),
                "{cmd} should be owned by the web command domain"
            );
        }
    }

    #[test]
    fn git_and_files_domains_stay_in_this_table() {
        // The workspace-open git probes fire on the web face (T12); they must
        // reach the context guard instead of the bridge's unhandled path.
        for cmd in [
            "git_is_repository",
            "git_get_repository_basic",
            "git_get_status",
            "get_file_tree",
            "explorer_get_children",
            "read_file_content",
            "write_file_content",
            "get_file_watch_status",
            // `reveal_in_explorer` is owned too, but it dispatches through
            // `dispatch_with_cx` (it needs the GPUI platform API).
        ] {
            assert!(
                matches!(dispatch(cmd, &Value::Null), Some(Err(_))),
                "{cmd} should be owned by the web command domain"
            );
        }
    }

    #[test]
    fn optional_config_missing_matches_only_the_requested_path() {
        let error = "Failed to get config: Not found: Config path 'app.flow_chat.send_during_turn' not found";
        assert!(optional_config_missing(
            error,
            Some("app.flow_chat.send_during_turn")
        ));
        assert!(!optional_config_missing(error, Some("app.keybindings")));
        assert!(!optional_config_missing(
            "permission denied",
            Some("app.keybindings")
        ));
        assert!(!optional_config_missing(error, None));
    }

    #[test]
    fn settings_and_i18n_domains_stay_in_this_table() {
        // The settings scene drives these; each must reach this table instead
        // of the bridge's unhandled path. Commands that need no assembled
        // context answer `Some(Ok)`; the rest reach the context guard.
        for cmd in [
            "export_config",
            "import_config",
            "validate_config",
            "reload_config",
            "get_global_config_health",
            "save_cloud_speech_config",
            "get_web_search_credential_status",
            "save_web_search_credential",
            "clear_web_search_credential",
            "get_decision_model_credential_status",
            "save_decision_model_credential",
            "clear_decision_model_credential",
            "speech_get_realtime_config",
            "speech_save_realtime_config",
            "i18n_get_current_language",
            "i18n_get_supported_languages",
            "i18n_get_config",
        ] {
            assert!(
                dispatch(cmd, &Value::Null).is_some(),
                "{cmd} should be owned by the web command domain"
            );
        }
        // Language writes and the ProductControl surface need the GPUI App;
        // they belong to the cx-aware entry, not the plain table.
        for cmd in [
            "i18n_set_language",
            "i18n_set_config",
            "product_control_invoke",
        ] {
            assert!(
                dispatch(cmd, &Value::Null).is_none(),
                "{cmd} is dispatched through dispatch_with_cx"
            );
        }
    }

    #[test]
    fn mcp_skills_agents_and_acp_domains_stay_in_this_table() {
        // T15: the MCP/skills/agent scenes drive these; each must reach this
        // table (the context guard answers `Some(Err)` without an assembled
        // context) instead of the bridge's unhandled path. ACP commands also
        // answer `Some(Err)` because the ACP service is not installed in this
        // test process.
        for cmd in [
            "initialize_mcp_servers",
            "initialize_mcp_servers_non_destructive",
            "get_mcp_servers",
            "list_mcp_resources",
            "read_mcp_resource",
            "list_mcp_prompts",
            "get_mcp_prompt",
            "start_mcp_server",
            "stop_mcp_server",
            "restart_mcp_server",
            "get_mcp_server_status",
            "load_mcp_json_config",
            "save_mcp_json_config",
            "get_mcp_tool_ui_uri",
            "fetch_mcp_app_resource",
            "send_mcp_app_message",
            "submit_mcp_interaction_response",
            "update_mcp_remote_auth",
            "clear_mcp_remote_auth",
            "delete_mcp_server",
            "start_mcp_remote_oauth",
            "get_mcp_remote_oauth_session",
            "cancel_mcp_remote_oauth",
            "get_skill_configs",
            "get_global_skill_settings",
            "set_global_skill_disabled",
            "get_mode_skill_configs",
            "set_mode_skill_disabled",
            "replace_mode_skill_selection",
            "reset_mode_skill_selection",
            "validate_skill_path",
            "add_skill",
            "delete_skill",
            "list_skill_market",
            "search_skill_market",
            "download_skill_market",
            "get_custom_agent_detail",
            "create_custom_agent",
            "update_custom_agent",
            "delete_custom_agent",
            "reload_custom_agents",
            "list_subagents",
            "list_visible_subagents",
            "list_manageable_subagents",
            "get_subagent_detail",
            "delete_subagent",
            "update_subagent",
            "create_subagent",
            "reload_subagents",
            "update_subagent_config",
            "list_agent_tool_names",
            "get_agent_profile_configs",
            "get_agent_profile_config",
            "set_agent_profile_config",
            "reset_agent_profile_config",
            "canonicalize_agent_profile_configs",
            "get_model_configs",
            "get_available_modes",
            "initialize_acp_clients",
            "get_acp_clients",
            "probe_acp_client_requirements",
            "predownload_acp_client_adapter",
            "install_acp_client_cli",
            "stop_acp_client",
            "load_acp_json_config",
            "save_acp_json_config",
            "submit_acp_permission_response",
            "create_acp_flow_session",
            "start_acp_dialog_turn",
            "cancel_acp_dialog_turn",
            "get_acp_session_options",
            "get_acp_session_commands",
            "set_acp_session_model",
            "set_acp_session_config_option",
        ] {
            assert!(
                matches!(dispatch(cmd, &Value::Null), Some(Err(_))),
                "{cmd} should be owned by the web command domain"
            );
        }
        // The review-team definition is pure: it answers without any assembled
        // context.
        assert!(matches!(
            dispatch("get_default_review_team_definition", &Value::Null),
            Some(Ok(_))
        ));
    }

    #[test]
    fn t16_domains_answer_the_visible_unsupported_path() {
        // The update installer and the diagnostics bundle stay an explicit
        // error instead of a fake empty answer. Detached dispatch, the SSH
        // remote-workspace domain and — since r8 — the relay account surface
        // are served by their own modules and no longer fall through here.
        for cmd in [
            "check_for_updates",
            "install_pending_update",
            "export_diagnostics_bundle",
        ] {
            match dispatch(cmd, &Value::Null) {
                Some(Err(message)) => assert!(
                    message.contains("not available on the gpui webview host"),
                    "{cmd}: {message}"
                ),
                other => panic!("{cmd} should degrade loudly, got {other:?}"),
            }
        }
        // The account/remote-connect surface moved to `account_commands`
        // (r8): the table must not claim it as unsupported anymore, and the
        // projection answers even without an assembled runtime context (an
        // explicit context error, never the old unsupported line).
        for cmd in [
            "account_status",
            "account_github_start",
            "remote_connect_status",
            "remote_connect_get_form_state",
            "remote_connect_start",
            "remote_connect_stop",
            "remote_connect_set_allowed",
        ] {
            assert!(
                dispatch(cmd, &Value::Null).is_none(),
                "{cmd} should be owned by the account surface module"
            );
            match super::super::account_commands::dispatch(cmd, &Value::Null) {
                Some(Err(message)) => assert!(
                    !message.contains("not available on the gpui webview host"),
                    "{cmd}: {message}"
                ),
                Some(Ok(_)) => {}
                other => panic!("{cmd} should answer explicitly, got {other:?}"),
            }
        }
        // The app version is a real fact and answers without a context.
        assert!(matches!(
            dispatch("get_app_version", &Value::Null),
            Some(Ok(_))
        ));
    }

    #[test]
    fn relay_invitation_is_official_only() {
        // LAN and IM bot methods refuse before any Relay state is touched.
        for (cmd, args, expected) in [
            (
                "remote_connect_start",
                json!({ "request": { "method": "lan" } }),
                "LAN connection is not available",
            ),
            (
                "remote_connect_start",
                json!({ "request": { "method": "bot_telegram" } }),
                "IM bot connection is not available",
            ),
            (
                "remote_connect_start",
                json!({ "request": { "method": "nope" } }),
                "unknown connection method",
            ),
            (
                "remote_connect_stop",
                json!({ "request": { "method": "lan" } }),
                "LAN connection is not available",
            ),
            (
                "remote_connect_stop",
                json!({ "request": { "method": "nope" } }),
                "unknown Relay connection method",
            ),
        ] {
            match super::super::account_commands::dispatch(cmd, &args) {
                Some(Err(message)) => assert!(message.contains(expected), "{cmd}: {message}"),
                other => panic!("{cmd} with {args} should refuse explicitly, got {other:?}"),
            }
        }
        // The official method passes the gate and reaches the runtime guard:
        // without an assembled context it answers a context error, never the
        // bridge's unhandled path.
        for cmd in ["remote_connect_start", "remote_connect_stop"] {
            let args = json!({ "request": { "method": "openbitfun_server" } });
            match super::super::account_commands::dispatch(cmd, &args) {
                Some(Err(message)) => assert!(
                    !message.contains("not available on the gpui webview host")
                        && !message.contains("unknown"),
                    "{cmd}: {message}"
                ),
                Some(Ok(_)) => {}
                None => panic!("{cmd} should be owned by the account surface"),
            }
        }
        // The permission switch answers a missing field explicitly instead of
        // a fake success.
        match super::super::account_commands::dispatch("remote_connect_set_allowed", &Value::Null) {
            Some(Err(message)) => assert!(message.contains("allowed is required"), "{message}"),
            other => panic!("set_allowed without a field should refuse, got {other:?}"),
        }
    }

    #[test]
    fn lan_connection_methods_refuse_explicitly() {
        for cmd in [
            "remote_connect_get_lan_ip",
            "remote_connect_get_lan_network_info",
        ] {
            match super::super::account_commands::dispatch(cmd, &Value::Null) {
                Some(Err(message)) => {
                    assert!(message.contains("embedded LAN Relay"), "{cmd}: {message}")
                }
                other => panic!("{cmd} should refuse explicitly, got {other:?}"),
            }
        }
    }

    #[test]
    fn bot_connection_methods_refuse_explicitly() {
        for cmd in [
            "remote_connect_configure_bot",
            "remote_connect_stop_bot",
            "remote_connect_weixin_qr_start",
            "remote_connect_weixin_qr_poll",
            "remote_connect_get_bot_verbose_mode",
            "remote_connect_set_bot_verbose_mode",
        ] {
            match super::super::account_commands::dispatch(cmd, &Value::Null) {
                Some(Err(message)) => {
                    assert!(message.contains("IM bot control plane"), "{cmd}: {message}")
                }
                other => panic!("{cmd} should refuse explicitly, got {other:?}"),
            }
        }
    }

    #[test]
    fn main_loop_persistence_commands_stay_in_this_domain() {
        // These commands must reach the context guard (Some(Err)) instead of
        // falling through to the bridge's unhandled path.
        for cmd in [
            "ensure_coordinator_session",
            "save_session_turn",
            "save_session_metadata",
            "touch_session_activity",
            "load_persisted_session_metadata",
        ] {
            assert!(
                matches!(dispatch(cmd, &Value::Null), Some(Err(_))),
                "{cmd} should be owned by the web command domain"
            );
        }
    }
}
