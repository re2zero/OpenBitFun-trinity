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
//! mailbox), and the permission mailbox. The command payloads stay identical
//! to the Tauri desktop (r7 D9: operation ids transfer unchanged).

use std::future::Future;
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use openbitfun_core::service::config::ConfigService;
use openbitfun_core::service::workspace::manager::WorkspaceInfo;
use openbitfun_core::service::workspace::WorkspaceService;
use openbitfun_product_commands::commands::{config, permissions, session, workspace};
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
fn block_on<F: Future>(future: F) -> Result<F::Output, String> {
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
        "set_config" => Some(set_config(args)),
        "reset_config" => Some(reset_config(args)),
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
        _ => None,
    }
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

fn set_config(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: config::SetConfigRequest = parse("set_config", request(args))?;
    let message = block_on(config::set_config(&context.config_service, request))??;
    to_json("set_config", message)
}

fn reset_config(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: config::ResetConfigRequest = parse("reset_config", request(args))?;
    let message = block_on(config::reset_config(&context.config_service, request))??;
    to_json("reset_config", message)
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
        // A command owned by another (M2) domain stays unhandled here.
        assert!(dispatch("git_status", &Value::Null).is_none());
        // A T9 command without an assembled context answers the handled error
        // path instead of falling through (visible degradation, not a fallback).
        let outcome = dispatch("list_pending_permission_requests", &Value::Null);
        assert!(matches!(outcome, Some(Err(_))));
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
