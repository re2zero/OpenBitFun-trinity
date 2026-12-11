//! r7-webview T19: the MiniApp domain over the shared command projection.
//!
//! The app catalog, drafts, JS workers, host primitives and the AI bridge run
//! on `openbitfun_product_commands::commands::miniapp` — the same bodies the
//! desktop Tauri commands call. This module is the web-face adapter: it parses
//! the page wire shapes (camelCase args, `{request}` envelopes), drives the
//! async bodies on the process tokio runtime, and answers the presentation
//! commands against a host-owned instance registry.
//!
//! Presentation: the in-product `tab` view is the face this host can present;
//! an independent `window` (and system launcher install/uninstall) needs the
//! MiniApp Shell executable, which this build does not ship, so those
//! operations answer an explicit unsupported instead of faking a surface. The
//! market client and the MiniApp Agent bridge keep their desktop owners; the
//! web face answers the missing-service error for them.
//!
//! Events keep the desktop names. The shared bodies publish through the
//! process-global backend bus, which the shell forwards onto the face hop
//! (`ShellBackendEmitter`); the instance snapshot is pushed directly onto the
//! same hop.

use std::sync::{Arc, OnceLock};

use openbitfun_core::service::config::ConfigService;
use openbitfun_product_commands::commands::miniapp as shared;
use openbitfun_product_domains::miniapp::instances::{
    MiniAppContentActionRequest, MiniAppInstance, MiniAppViewKind,
};
use openbitfun_services_integrations::miniapp::instances::MiniAppInstances;
use serde::Deserialize;
use serde_json::{json, Value};

use super::commands::{block_on, parse, request, to_json};

/// The MiniApp presentation event the desktop host emits after every registry
/// mutation; the web page's `miniapp-instances-changed` listener consumes the
/// same snapshot.
pub(crate) const INSTANCES_CHANGED_EVENT: &str = "miniapp-instances-changed";

/// The desktop AI stream event name; the page bridge listens for it directly.
pub(crate) const AI_STREAM_EVENT: &str = "miniapp://ai-stream";

pub(crate) struct MiniAppHostState {
    pub(crate) services: shared::MiniAppCommandServices,
    pub(crate) config_service: Arc<ConfigService>,
    /// Host-owned presentation registry (tabs in the product window).
    pub(crate) instances: MiniAppInstances,
}

static STATE: OnceLock<MiniAppHostState> = OnceLock::new();

/// Install the assembled state. One installation per process; later calls
/// keep the first (the runtime bootstrap runs once).
pub(crate) fn install(
    services: shared::MiniAppCommandServices,
    config_service: Arc<ConfigService>,
) -> bool {
    STATE
        .set(MiniAppHostState {
            services,
            config_service,
            instances: MiniAppInstances::default(),
        })
        .is_ok()
}

pub(crate) fn state() -> Option<&'static MiniAppHostState> {
    STATE.get()
}

fn require_state() -> Result<&'static MiniAppHostState, String> {
    state().ok_or_else(|| "MiniApp services are not initialized yet".to_string())
}

/// Desktop `Ticket` shape: the committed/prepared instance and the view the
/// page must acknowledge with `ready`.
fn ticket(
    instance: MiniAppInstance,
    view: openbitfun_product_domains::miniapp::instances::MiniAppView,
) -> Value {
    json!({ "instance": instance, "view": view })
}

fn push_instances_changed(host: &MiniAppHostState) {
    let snapshot = host.instances.snapshot();
    match serde_json::to_value(snapshot) {
        Ok(payload) => {
            if !super::event_pump::push_frontend_event(INSTANCES_CHANGED_EVENT, payload) {
                tracing::debug!(target: "web_host", "dropping miniapp-instances-changed before the face hop is wired");
            }
        }
        Err(error) => {
            tracing::warn!(target: "web_host", "failed to serialize the MiniApp instance snapshot: {error}")
        }
    }
}

// ============== Presentation ==============

#[derive(Deserialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "operation"
)]
enum PresentationRequest {
    Snapshot,
    ContentAction {
        request: MiniAppContentActionRequest,
    },
    Open {
        app_id: String,
        #[serde(default)]
        workspace_path: Option<String>,
        kind: MiniAppViewKind,
        #[serde(default)]
        icon_svg: Option<String>,
    },
    Install {
        app_id: String,
        #[serde(default)]
        workspace_path: Option<String>,
        #[serde(default)]
        icon_svg: Option<String>,
    },
    Installation {
        app_id: String,
    },
    Uninstall {
        app_id: String,
    },
    Ready {
        instance_id: String,
        view_id: String,
    },
    Heartbeat {
        instance_id: String,
        view_id: String,
    },
    Detach {
        instance_id: String,
        view_id: String,
    },
    Stop {
        instance_id: String,
    },
}

fn presentation(args: &Value) -> Result<Value, String> {
    let host = require_state()?;
    let request: PresentationRequest = parse("miniapp_presentation", request(args))?;
    let result = match request {
        PresentationRequest::Snapshot => {
            to_json("miniapp_presentation", host.instances.snapshot())?
        }
        PresentationRequest::ContentAction { .. } => {
            return Err(
                "MiniApp semantic content actions are not supported by this host".to_string(),
            );
        }
        PresentationRequest::Open {
            app_id,
            workspace_path,
            kind,
            icon_svg,
        } => {
            let _ = icon_svg;
            if kind != MiniAppViewKind::Tab {
                return Err(
                    "Independent MiniApp windows are unavailable on this host; open the MiniApp tab instead"
                        .to_string(),
                );
            }
            // Reject an unknown app before presenting it; the page then loads
            // the same catalog entry it just asked for.
            block_on(host.services.manager.get_meta(&app_id))?
                .map_err(|error| error.to_string())?;
            let (instance, view) = host.instances.prepare(app_id, workspace_path, kind)?;
            ticket(instance, view)
        }
        PresentationRequest::Install { .. } | PresentationRequest::Uninstall { .. } => {
            return Err(
                "System launcher install/uninstall is unavailable on this host".to_string(),
            );
        }
        PresentationRequest::Installation { app_id } => {
            let _ = app_id;
            return Err(
                "System launcher install/uninstall is unavailable on this host".to_string(),
            );
        }
        PresentationRequest::Ready {
            instance_id,
            view_id,
        } => {
            host.instances.ready(&instance_id, &view_id)?;
            Value::Null
        }
        PresentationRequest::Heartbeat {
            instance_id,
            view_id,
        } => to_json(
            "miniapp_presentation",
            host.instances.touch(&instance_id, &view_id)?,
        )?,
        PresentationRequest::Detach {
            instance_id,
            view_id,
        } => {
            if host.instances.detach(&instance_id, &view_id).is_some() {
                stop_instance(host, &instance_id)?;
            }
            to_json("miniapp_presentation", host.instances.snapshot())?
        }
        PresentationRequest::Stop { instance_id } => {
            stop_instance(host, &instance_id)?;
            Value::Null
        }
    };
    push_instances_changed(host);
    Ok(result)
}

/// The last view left: stop the app-owned work before retiring the instance,
/// matching the desktop `stop_instance` path.
fn stop_instance(host: &MiniAppHostState, instance_id: &str) -> Result<(), String> {
    let Ok(instance) = host.instances.get(instance_id) else {
        return Ok(());
    };
    shared::cancel_miniapp_streams(&instance.app_id);
    block_on(shared::miniapp_worker_stop(
        &host.services,
        &instance.app_id,
    ))??;
    host.instances.retire(instance_id);
    Ok(())
}

// ============== Command dispatch ==============

fn app_id(args: &Value) -> Result<String, String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct AppIdArgs {
        app_id: String,
    }
    parse::<AppIdArgs>("miniapp", args).map(|args| args.app_id)
}

fn app_id_and_version(args: &Value) -> Result<(String, u32), String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct RollbackArgs {
        app_id: String,
        version: u32,
    }
    parse::<RollbackArgs>("rollback_miniapp", args).map(|args| (args.app_id, args.version))
}

fn app_id_and_key(args: &Value) -> Result<(String, String), String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct StorageArgs {
        app_id: String,
        key: String,
    }
    parse::<StorageArgs>("miniapp_storage", args).map(|args| (args.app_id, args.key))
}

fn app_id_key_and_value(args: &Value) -> Result<(String, String, Value), String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct StorageSetArgs {
        app_id: String,
        key: String,
        value: Value,
    }
    parse::<StorageSetArgs>("set_miniapp_storage", args)
        .map(|args| (args.app_id, args.key, args.value))
}

fn app_id_and_path(args: &Value) -> Result<(String, String), String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct GrantPathArgs {
        app_id: String,
        path: String,
    }
    parse::<GrantPathArgs>("grant_miniapp_path", args).map(|args| (args.app_id, args.path))
}

/// The web-face AI stream sink: chunk payloads are `miniapp://ai-stream`
/// frontend events, byte-for-byte the desktop payload shape.
struct WebAiStreamSink;

impl shared::MiniAppAiStreamSink for WebAiStreamSink {
    fn emit_stream(&self, payload: &Value) {
        if !super::event_pump::push_frontend_event(AI_STREAM_EVENT, payload.clone()) {
            tracing::debug!(target: "web_host", "dropping a MiniApp AI stream chunk before the face hop is wired");
        }
    }
}

/// The command names this module owns. Kept separate so a missing state does
/// not claim (and fail) commands from other domains.
fn is_miniapp_command(cmd: &str) -> bool {
    matches!(
        cmd,
        "list_miniapps"
            | "get_miniapp"
            | "create_miniapp"
            | "update_miniapp"
            | "delete_miniapp"
            | "get_miniapp_versions"
            | "rollback_miniapp"
            | "get_miniapp_storage"
            | "set_miniapp_storage"
            | "grant_miniapp_workspace"
            | "grant_miniapp_path"
            | "miniapp_runtime_status"
            | "miniapp_worker_call"
            | "miniapp_host_call"
            | "miniapp_worker_stop"
            | "miniapp_worker_list_running"
            | "miniapp_install_deps"
            | "miniapp_recompile"
            | "miniapp_dialog_message"
            | "miniapp_import_from_path"
            | "miniapp_sync_from_fs"
            | "miniapp_create_draft"
            | "miniapp_get_draft"
            | "miniapp_sync_draft_from_fs"
            | "miniapp_set_draft_permissions"
            | "miniapp_permission_diff_for_draft"
            | "miniapp_apply_draft"
            | "miniapp_discard_draft"
            | "get_miniapp_draft_storage"
            | "set_miniapp_draft_storage"
            | "miniapp_draft_worker_call"
            | "miniapp_draft_host_call"
            | "miniapp_draft_worker_stop"
            | "miniapp_get_customization_metadata"
            | "miniapp_decline_builtin_update"
            | "miniapp_ai_complete"
            | "miniapp_ai_chat"
            | "miniapp_ai_cancel"
            | "miniapp_ai_list_models"
            | "miniapp_presentation"
            | "mark_miniapp_web_surface_ready"
            | "report_miniapp_web_result"
            | "miniapp_shell_call"
    ) || cmd.starts_with("miniapp_market_")
        || cmd.starts_with("miniapp_agent_")
}

pub(crate) fn dispatch(cmd: &str, args: &Value) -> Option<Result<Value, String>> {
    if !is_miniapp_command(cmd) {
        return None;
    }
    Some(dispatch_known(cmd, args))
}

fn dispatch_known(cmd: &str, args: &Value) -> Result<Value, String> {
    let host = require_state()?;
    let services = &host.services;
    match cmd {
        // App management.
        "list_miniapps" => {
            block_on(shared::list_miniapps(services)).and_then(|value| to_json(cmd, value?))
        }
        "get_miniapp" => {
            let request: shared::GetMiniAppRequest = parse(cmd, request(args))?;
            block_on(shared::get_miniapp(services, request)).and_then(|value| to_json(cmd, value?))
        }
        "create_miniapp" => {
            let request: shared::CreateMiniAppRequest = parse(cmd, request(args))?;
            block_on(shared::create_miniapp(services, request))
                .and_then(|value| to_json(cmd, value?))
        }
        "update_miniapp" => {
            let app_id = app_id(args)?;
            let request: shared::UpdateMiniAppRequest = parse(cmd, request(args))?;
            block_on(shared::update_miniapp(services, app_id, request))
                .and_then(|value| to_json(cmd, value?))
        }
        "delete_miniapp" => {
            let app_id = app_id(args)?;
            block_on(shared::delete_miniapp(services, &app_id)).map(|_| Value::Null)
        }
        "get_miniapp_versions" => {
            let app_id = app_id(args)?;
            block_on(shared::get_miniapp_versions(services, &app_id))
                .and_then(|value| to_json(cmd, value?))
        }
        "rollback_miniapp" => {
            let (app_id, version) = app_id_and_version(args)?;
            block_on(shared::rollback_miniapp(services, &app_id, version))
                .and_then(|value| to_json(cmd, value?))
        }
        "get_miniapp_storage" => {
            let (app_id, key) = app_id_and_key(args)?;
            block_on(shared::get_miniapp_storage(services, &app_id, &key))
                .and_then(|value| to_json(cmd, value?))
        }
        "set_miniapp_storage" => {
            let (app_id, key, value) = app_id_key_and_value(args)?;
            block_on(shared::set_miniapp_storage(services, &app_id, &key, value))
                .map(|_| Value::Null)
        }
        "grant_miniapp_workspace" => {
            let app_id = app_id(args)?;
            block_on(shared::grant_miniapp_workspace(services, &app_id)).map(|_| Value::Null)
        }
        "grant_miniapp_path" => {
            let (app_id, path) = app_id_and_path(args)?;
            block_on(shared::grant_miniapp_path(services, &app_id, path.into()))
                .map(|_| Value::Null)
        }
        // JS worker/runtime.
        "miniapp_runtime_status" => block_on(shared::miniapp_runtime_status(services))
            .and_then(|value| to_json(cmd, value?)),
        "miniapp_worker_call" => {
            let request: shared::MiniAppWorkerCallRequest = parse(cmd, request(args))?;
            block_on(shared::miniapp_worker_call(services, request))
                .and_then(|value| to_json(cmd, value?))
        }
        "miniapp_host_call" => {
            let request: shared::MiniAppHostCallRequest = parse(cmd, request(args))?;
            block_on(shared::miniapp_host_call(services, request))
                .and_then(|value| to_json(cmd, value?))
        }
        "miniapp_worker_stop" => {
            let app_id = app_id(args)?;
            block_on(shared::miniapp_worker_stop(services, &app_id)).map(|_| Value::Null)
        }
        "miniapp_worker_list_running" => block_on(shared::miniapp_worker_list_running(services))
            .and_then(|value| to_json(cmd, value?)),
        "miniapp_install_deps" => {
            let app_id = app_id(args)?;
            block_on(shared::miniapp_install_deps(services, &app_id))
                .and_then(|value| to_json(cmd, value?))
        }
        "miniapp_recompile" => {
            let request: shared::MiniAppRecompileRequest = parse(cmd, request(args))?;
            block_on(shared::miniapp_recompile(services, request))
                .and_then(|value| to_json(cmd, value?))
        }
        "miniapp_dialog_message" => Err("Use dialog from frontend bridge".to_string()),
        "miniapp_import_from_path" => {
            let request: shared::MiniAppImportFromPathRequest = parse(cmd, request(args))?;
            block_on(shared::miniapp_import_from_path(services, request))
                .and_then(|value| to_json(cmd, value?))
        }
        "miniapp_sync_from_fs" => {
            let request: shared::MiniAppSyncFromFsRequest = parse(cmd, request(args))?;
            block_on(shared::miniapp_sync_from_fs(services, request))
                .and_then(|value| to_json(cmd, value?))
        }
        // Drafts.
        "miniapp_create_draft" => {
            let request: shared::MiniAppDraftCreateRequest = parse(cmd, request(args))?;
            block_on(shared::miniapp_create_draft(services, request))
                .and_then(|value| to_json(cmd, value?))
        }
        "miniapp_get_draft" => {
            let request: shared::MiniAppDraftRequest = parse(cmd, request(args))?;
            block_on(shared::miniapp_get_draft(services, request))
                .and_then(|value| to_json(cmd, value?))
        }
        "miniapp_sync_draft_from_fs" => {
            let request: shared::MiniAppDraftRequest = parse(cmd, request(args))?;
            block_on(shared::miniapp_sync_draft_from_fs(services, request))
                .and_then(|value| to_json(cmd, value?))
        }
        "miniapp_set_draft_permissions" => {
            let request: shared::MiniAppDraftPermissionsRequest = parse(cmd, request(args))?;
            block_on(shared::miniapp_set_draft_permissions(services, request))
                .and_then(|value| to_json(cmd, value?))
        }
        "miniapp_permission_diff_for_draft" => {
            let request: shared::MiniAppDraftRequest = parse(cmd, request(args))?;
            block_on(shared::miniapp_permission_diff_for_draft(services, request))
                .and_then(|value| to_json(cmd, value?))
        }
        "miniapp_apply_draft" => {
            let request: shared::MiniAppDraftRequest = parse(cmd, request(args))?;
            block_on(shared::miniapp_apply_draft(services, request))
                .and_then(|value| to_json(cmd, value?))
        }
        "miniapp_discard_draft" => {
            let request: shared::MiniAppDraftRequest = parse(cmd, request(args))?;
            block_on(shared::miniapp_discard_draft(services, request)).map(|_| Value::Null)
        }
        "get_miniapp_draft_storage" => {
            let request: shared::MiniAppDraftStorageRequest = parse(cmd, request(args))?;
            block_on(shared::get_miniapp_draft_storage(services, request))
                .and_then(|value| to_json(cmd, value?))
        }
        "set_miniapp_draft_storage" => {
            let request: shared::MiniAppDraftStorageSetRequest = parse(cmd, request(args))?;
            block_on(shared::set_miniapp_draft_storage(services, request)).map(|_| Value::Null)
        }
        "miniapp_draft_worker_call" => {
            let request: shared::MiniAppDraftWorkerCallRequest = parse(cmd, request(args))?;
            block_on(shared::miniapp_draft_worker_call(services, request))
                .and_then(|value| to_json(cmd, value?))
        }
        "miniapp_draft_host_call" => {
            let request: shared::MiniAppDraftHostCallRequest = parse(cmd, request(args))?;
            block_on(shared::miniapp_draft_host_call(services, request))
                .and_then(|value| to_json(cmd, value?))
        }
        "miniapp_draft_worker_stop" => {
            let request: shared::MiniAppDraftRequest = parse(cmd, request(args))?;
            block_on(shared::miniapp_draft_worker_stop(services, request)).map(|_| Value::Null)
        }
        // Customization.
        "miniapp_get_customization_metadata" => {
            let app_id = app_id(args)?;
            block_on(shared::miniapp_get_customization_metadata(
                services, &app_id,
            ))
            .and_then(|value| to_json(cmd, value?))
        }
        "miniapp_decline_builtin_update" => {
            let request: shared::MiniAppDeclineBuiltinUpdateRequest = parse(cmd, request(args))?;
            block_on(shared::miniapp_decline_builtin_update(services, request))
                .and_then(|value| to_json(cmd, value?))
        }
        // AI bridge.
        "miniapp_ai_complete" => {
            let request: shared::MiniAppAiCompleteRequest = parse(cmd, request(args))?;
            block_on(shared::miniapp_ai_complete(services, request))
                .and_then(|value| to_json(cmd, value?))
        }
        "miniapp_ai_chat" => {
            let request: shared::MiniAppAiChatRequest = parse(cmd, request(args))?;
            block_on(shared::miniapp_ai_chat(
                services,
                Arc::new(WebAiStreamSink),
                request,
            ))
            .and_then(|value| to_json(cmd, value?))
        }
        "miniapp_ai_cancel" => {
            let request: shared::MiniAppAiCancelRequest = parse(cmd, request(args))?;
            block_on(shared::miniapp_ai_cancel(request)).map(|_| Value::Null)
        }
        "miniapp_ai_list_models" => {
            let request: shared::MiniAppAiListModelsRequest = parse(cmd, request(args))?;
            block_on(shared::miniapp_ai_list_models(
                services,
                &host.config_service,
                request,
            ))
            .and_then(|value| to_json(cmd, value?))
        }
        // Presentation registry.
        "miniapp_presentation" => presentation(args),
        // MiniApp Web agent surface (T19 transport, desktop protocol parity).
        "mark_miniapp_web_surface_ready" => {
            let request: Option<super::miniapp_surface::MiniAppWebSurfaceReadyRequest> =
                parse(cmd, request(args))?;
            super::miniapp_surface::mark_miniapp_web_surface_ready(request);
            Ok(Value::Null)
        }
        "report_miniapp_web_result" => {
            let request: super::miniapp_surface::ReportMiniAppWebResultRequest =
                parse(cmd, request(args))?;
            super::miniapp_surface::report_miniapp_web_result(request).map(|_| Value::Null)
        }
        // Host-only surfaces answer explicitly instead of faking a result.
        "miniapp_shell_call" => {
            Err("MiniApp Shell command is unavailable on this surface".to_string())
        }
        // r8: no market client is wired on this host, so no market origin is
        // installed here — an empty list is the factual answer, not a fake.
        "miniapp_market_installed_origins" => Ok(Value::Array(Vec::new())),
        other if other.starts_with("miniapp_market_") => Err(format!(
            "{other}: the MiniApp market client is not wired on this host"
        )),
        other if other.starts_with("miniapp_agent_") => Err(format!(
            "{other}: the MiniApp Agent bridge is not wired on this host"
        )),
        other => Err(format!("{other}: unhandled MiniApp command")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presentation_wire_shapes_match_the_page_adapter() {
        // The adapter sends `{ request: { operation, appId, kind, ... } }`.
        let request: PresentationRequest = serde_json::from_value(json!({
            "operation": "open",
            "appId": "notes",
            "kind": "tab",
            "workspacePath": Value::Null,
            "iconSvg": Value::Null,
        }))
        .unwrap();
        match request {
            PresentationRequest::Open { app_id, kind, .. } => {
                assert_eq!(app_id, "notes");
                assert_eq!(kind, MiniAppViewKind::Tab);
            }
            _ => panic!("expected an open operation"),
        }
        let request: PresentationRequest = serde_json::from_value(
            json!({ "operation": "heartbeat", "instanceId": "i", "viewId": "v" }),
        )
        .unwrap();
        match request {
            PresentationRequest::Heartbeat {
                instance_id,
                view_id,
            } => {
                assert_eq!(instance_id, "i");
                assert_eq!(view_id, "v");
            }
            _ => panic!("expected a heartbeat operation"),
        }
    }

    #[test]
    fn miniapp_command_names_are_owned_and_market_agent_stay_explicit() {
        assert!(is_miniapp_command("list_miniapps"));
        assert!(is_miniapp_command("mark_miniapp_web_surface_ready"));
        assert!(is_miniapp_command("report_miniapp_web_result"));
        assert!(is_miniapp_command("miniapp_market_browse"));
        assert!(is_miniapp_command("miniapp_agent_run"));
        assert!(!is_miniapp_command("list_sessions"));
        assert!(!is_miniapp_command("remote_connect_status"));
    }

    #[test]
    fn camel_case_arguments_parse_like_tauri() {
        assert_eq!(app_id(&json!({ "appId": "notes" })).unwrap(), "notes");
        assert_eq!(
            app_id_and_version(&json!({ "appId": "notes", "version": 3 })).unwrap(),
            ("notes".into(), 3)
        );
        assert_eq!(
            app_id_and_key(&json!({ "appId": "notes", "key": "k" })).unwrap(),
            ("notes".into(), "k".into())
        );
        assert!(app_id(&json!({})).is_err());
    }
}
