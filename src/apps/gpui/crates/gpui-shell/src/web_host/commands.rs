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
    config, files, git, i18n, permissions, session, settings, terminal, workspace,
};
use openbitfun_product_commands::dto::WorkspaceKindDto;
use openbitfun_product_commands::runtime::{DesktopRuntimeContext, DesktopSessionHostEffects};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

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

fn require_context() -> Result<&'static WebCommandContext, String> {
    context().ok_or_else(|| "the product command context is not assembled yet".to_string())
}

/// Drive one async command body on the process runtime. The ipc hook runs on
/// the GPUI main thread (never a tokio worker); refuse the call from inside a
/// runtime instead of panicking.
pub(crate) fn block_on<F: Future>(future: F) -> Result<F::Output, String> {
    let context = require_context()?;
    if tokio::runtime::Handle::try_current().is_ok() {
        return Err("web command dispatch must not run inside a tokio runtime".to_string());
    }
    Ok(context.tokio.block_on(future))
}

/// The request payload of one `invoke {cmd, args}` call. Product service APIs
/// send `{ request: ... }`; a bare payload is accepted too.
fn request(args: &Value) -> &Value {
    match args.get("request") {
        Some(value) if !value.is_null() => value,
        _ => args,
    }
}

fn parse<T: DeserializeOwned>(cmd: &str, value: &Value) -> Result<T, String> {
    serde_json::from_value(value.clone())
        .map_err(|error| format!("{cmd}: invalid request: {error}"))
}

fn to_json<T: Serialize>(cmd: &str, value: T) -> Result<Value, String> {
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
/// runtime to it (ownership check, per-workspace git port, native catalogs).
/// Fire-and-forget: the web face drives its own reads by workspace id and the
/// switch reports failures through the runtime event channel.
fn activate_host_workspace(root_path: &str) {
    let Some(sender) = crate::runtime::shell_event_sender() else {
        tracing::warn!("Workspace activated before the shell event pump was wired");
        return;
    };
    let Some(handle) = crate::runtime::runtime_handle() else {
        tracing::warn!("Workspace activated before the runtime handle was installed");
        return;
    };
    handle.switch_workspace(std::path::PathBuf::from(root_path), sender);
}

fn reject_remote_workspace(
    cmd: &str,
    workspace: &openbitfun_product_commands::dto::WorkspaceInfoDto,
) -> Result<(), String> {
    if matches!(workspace.workspace_kind, WorkspaceKindDto::Remote) {
        return Err(format!(
            "{cmd}: remote workspaces are not supported by this host yet"
        ));
    }
    Ok(())
}

/// Dispatch one core command. `None` = the command belongs to another domain
/// (the caller falls through to its remaining table); `Some(Err)` = handled
/// failure (the caller logs it and answers the bridge error path).
pub(crate) fn dispatch(cmd: &str, args: &Value) -> Option<Result<Value, String>> {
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
    block_on(files::retry_file_watch())?;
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
/// connection needs the host's saved-connection manager (this host owns none),
/// so it reports the unsupported path instead of spawning a local shell.
fn terminal_create(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let mut request: terminal::CreateSessionRequest = parse("terminal_create", request(args))?;
    let remote_connection = block_on(terminal::prepare_terminal_create_request(&mut request))??;
    if let Some(connection_id) = remote_connection {
        return Err(format!(
            "Remote terminal sessions are unavailable on this host (connection {connection_id})"
        ));
    }
    let session = block_on(terminal::create_local_session(&context.terminal, request))??;
    to_json("terminal_create", session)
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
    reject_remote_workspace("open_workspace", &opened)?;
    activate_host_workspace(&opened.root_path);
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
    reject_remote_workspace("set_active_workspace", &active)?;
    activate_host_workspace(&active.root_path);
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
        // A command owned by a later (T14+) domain stays unhandled here.
        assert!(dispatch("get_mcp_servers", &Value::Null).is_none());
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
