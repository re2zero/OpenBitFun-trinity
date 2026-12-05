//! r7-webview T3: the M0 host bridge — IPC router skeleton over the
//! dtk-gpui `ipc_hook` passthrough.
//!
//! Method surface (wire contract fixed by the web-ui adapter
//! `src/web-ui/src/platform/gpui-host/runtime.ts`):
//! - `invoke` `{cmd, args}` — Tauri-shaped command dispatch. The M0 table is
//!   exactly the command set the dtk-gpui T9 run validated end-to-end; every
//!   command outside it answers the bridge error path (`None` →
//!   `unhandled by host hook`) and is logged with its name — visible
//!   degradation, never a null fake success (r7 design D-decision).
//! - `host.log` — page console/panic forwarding to tracing.
//! - `event.listen` / `event.emit` — intent registration; T8 turns the
//!   registry into the dispatch_event pump.
//! - `window.*` / `path.dir` — the stub probe answers the T9 run used, to be
//!   replaced by real window-handle wiring in T7.
//!
//! Command operation ids stay identical to the Tauri desktop (r7 D9: the
//! Product Operation Registry rows transfer unchanged).

use std::sync::{Arc, RwLock};

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::{prelude::*, App};
use serde_json::{json, Value};

use dtk_gpui::webview::bridge::capability::IpcRequest;
use dtk_gpui::webview::bridge::{BridgeOptions, IpcHook};

/// Page-side debug forwarder: console warn/error, uncaught errors and
/// unhandled rejections go to `host.log`; `dtk:event` echoes keep the
/// host→page channel observable in the host logs. `window.ipc` is installed
/// by lb-wry before initialization scripts run (T6 regression class: the
/// script must stay a valid IIFE or it silently no-ops).
pub(crate) const CONSOLE_FORWARD_SCRIPT: &str = r#"
(function () {
  function send(level, message) {
    try {
      if (window.ipc && window.ipc.postMessage) {
        window.ipc.postMessage(JSON.stringify({
          id: "host-log",
          method: "host.log",
          params: { level: level, message: String(message) }
        }));
      }
    } catch (_) {}
  }
  ["error", "warn"].forEach(function (level) {
    var original = console[level];
    console[level] = function () {
      try {
        var parts = Array.prototype.map.call(arguments, function (arg) {
          if (typeof arg === "string") return arg;
          try { return JSON.stringify(arg); } catch (_) { return String(arg); }
        });
        send(level, parts.join(" "));
      } catch (_) {}
      return original.apply(console, arguments);
    };
  });
  window.addEventListener("error", function (event) {
    send("error", "[uncaught] " + (event.message || "") + " @ "
      + (event.filename || "") + ":" + (event.lineno || 0));
  });
  window.addEventListener("unhandledrejection", function (event) {
    var reason = event.reason;
    send("error", "[unhandledrejection] " + String(reason && reason.stack || reason));
  });
  window.addEventListener("dtk:event", function (event) {
    var detail = event.detail || {};
    send("info", "[host-event] " + detail.event + " " + JSON.stringify(detail.payload));
  });
  send("info", "[gpui-host] init script installed; origin=" + location.origin);
})();
"#;

/// Frontend event-listen intents seen so far. M0 keeps them observable only;
/// the T8 event pump reads this registry to decide what to replay after a
/// webview reload.
fn event_subscriptions() -> &'static RwLock<Vec<String>> {
    static SUBSCRIPTIONS: std::sync::OnceLock<RwLock<Vec<String>>> = std::sync::OnceLock::new();
    SUBSCRIPTIONS.get_or_init(|| RwLock::new(Vec::new()))
}

pub fn subscribed_events() -> Vec<String> {
    event_subscriptions()
        .read()
        .map(|guard| guard.clone())
        .unwrap_or_default()
}

pub(crate) fn bridge_options() -> BridgeOptions {
    let hook: IpcHook = Arc::new(|request, cx| handle_request(request, cx));
    BridgeOptions {
        ipc_hook: Some(hook),
        notification_hook: None,
        initialization_scripts: vec![CONSOLE_FORWARD_SCRIPT.to_string()],
    }
}

/// `None` means the bridge answers `unhandled by host hook: <method>` for the
/// request (the visible error path).
fn handle_request(request: &IpcRequest, cx: &mut App) -> Option<Value> {
    match request.method.as_str() {
        "invoke" => {
            let cmd = request
                .params
                .get("cmd")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let args = request.params.get("args").cloned().unwrap_or(Value::Null);
            tracing::debug!(target: "web_host", "invoke {cmd}");
            handle_invoke(&cmd, &args, cx)
        }
        "host.log" => {
            let level = request
                .params
                .get("level")
                .and_then(Value::as_str)
                .unwrap_or("info");
            let message = request
                .params
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("");
            match level {
                "error" => tracing::error!(target: "web_ui", "{message}"),
                "warn" => tracing::warn!(target: "web_ui", "{message}"),
                _ => tracing::info!(target: "web_ui", "{message}"),
            }
            Some(Value::Null)
        }
        "event.listen" => {
            if let Some(event) = request.params.get("event").and_then(Value::as_str) {
                let mut guard = match event_subscriptions().write() {
                    Ok(guard) => guard,
                    Err(poisoned) => poisoned.into_inner(),
                };
                if !guard.iter().any(|known| known == event) {
                    guard.push(event.to_string());
                }
                tracing::debug!(target: "web_host", "event.listen {event}");
            }
            Some(json!({ "ok": true }))
        }
        "event.emit" => {
            tracing::debug!(target: "web_host", "event.emit {}", request.params);
            Some(Value::Null)
        }
        "window.scaleFactor" => Some(json!(1.0)),
        "window.theme" => Some(json!(if cx.theme().mode.is_dark() {
            "dark"
        } else {
            "light"
        })),
        "window.isMaximized" | "window.isFullscreen" => Some(json!(false)),
        "window.isVisible" => Some(json!(true)),
        "window.outerSize" | "window.innerSize" => Some(json!({ "width": 1600, "height": 1000 })),
        "window.outerPosition" | "window.innerPosition" => Some(json!({ "x": 0, "y": 0 })),
        "window.currentMonitor" => Some(json!({
            "name": Value::Null,
            "width": 1920,
            "height": 1080,
            "x": 0,
            "y": 0,
            "scaleFactor": 1.0
        })),
        "window.cursorPosition" => Some(json!({ "x": 0, "y": 0 })),
        "path.dir" => Some(path_dir(request.params.get("kind").and_then(Value::as_str))),
        other => {
            // window.hide/show/setTitle/… and every method outside the M0
            // surface: answer null without side effects and keep it visible
            // in the logs (T7 wires the window handle for real).
            tracing::debug!(target: "web_host", "method {other} -> null");
            Some(Value::Null)
        }
    }
}

fn home_dir() -> String {
    std::env::var("HOME").unwrap_or_else(|_| "/root".to_string())
}

fn path_dir(kind: Option<&str>) -> Value {
    let home = home_dir();
    let value = match kind.unwrap_or("home") {
        "home" => home.clone(),
        "download" => format!("{home}/Downloads"),
        "desktop" => format!("{home}/Desktop"),
        "document" => format!("{home}/Documents"),
        "picture" => format!("{home}/Pictures"),
        "video" => format!("{home}/Videos"),
        "audio" => format!("{home}/Music"),
        "appData" => format!("{home}/.local/share/openbitfun"),
        "appConfig" => format!("{home}/.config/openbitfun"),
        "appCache" => format!("{home}/.cache/openbitfun"),
        "log" => format!("{home}/.local/share/openbitfun/logs"),
        _ => "/tmp".to_string(),
    };
    json!(value)
}

/// `invoke` dispatch: the M0 stub table (the exact command set the dtk-gpui
/// T9 end-to-end run validated). Unknown commands return `None` — the bridge
/// answers `unhandled by host hook` and the frontend rejects the promise
/// visibly while the host log records the name.
fn handle_invoke(cmd: &str, args: &Value, cx: &mut App) -> Option<Value> {
    match cmd {
        // Startup snapshot: the clean no-workspace state (the frontend renders
        // its empty workbench from it).
        "initialize_workspace_startup_state" => Some(json!({
            "cleanupRemovedCount": 0,
            "currentWorkspace": Value::Null,
            "recentWorkspaces": [],
            "openedWorkspaces": [],
            "assistantWorkspaces": [],
            "primaryAssistantWorkspaceId": Value::Null,
            "legacyRemoteWorkspace": Value::Null
        })),
        "get_app_state" => Some(json!({
            "status": { "isInitialized": true, "hasError": false },
            "version": env!("CARGO_PKG_VERSION"),
            "uptime": 1
        })),
        "get_config" => {
            let path = args
                .get("request")
                .and_then(|request| request.get("path"))
                .and_then(Value::as_str);
            match path {
                // No appearance selection configured → the frontend falls
                // back to the system appearance.
                Some("appearance.selection") => Some(Value::Null),
                Some(path) => {
                    tracing::debug!(target: "web_host", "get_config({path}) not implemented; null degrades");
                    Some(Value::Null)
                }
                None => Some(json!({})),
            }
        }
        "get_configs" => {
            let paths = args
                .get("request")
                .and_then(|request| request.get("paths"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let map: serde_json::Map<String, Value> = paths
                .iter()
                .filter_map(|p| p.as_str().map(|p| (p.to_string(), Value::Null)))
                .collect();
            Some(Value::Object(map))
        }
        "set_config" | "reset_config" => Some(Value::Null),
        "list_persisted_sessions_page" => Some(json!({
            "sessions": [],
            "next_cursor": Value::Null,
            "total": 0
        })),
        // Observer/mailbox-style commands answer with the container shape the
        // frontend expects.
        "list_miniapps" | "miniapp_worker_list_running" | "miniapp_market_installed_origins" => {
            Some(json!([]))
        }
        "miniapp_presentation" => Some(json!({ "ok": false, "reason": "gpui-webview host" })),
        "list_pending_permission_requests" => Some(json!([])),
        "dispatch_list_jobs" => Some(json!([])),
        "subscribe_permission_requests" => Some(Value::Null),
        "get_runtime_logging_info" => Some(json!({
            "level": "info",
            "consoleForwarding": true,
            "fileLogging": false
        })),
        "i18n_get_current_language" => {
            Some(json!(gpui_foundation::i18n::current(cx).locale.as_str()))
        }
        "debug_devtools_available" => Some(json!(false)),
        "computer_use_control_status" => Some(json!({
            "supported": false,
            "enabled": false,
            "reason": "gpui-webview host"
        })),
        "account_github_info" => Some(Value::Null),
        "get_version" | "app.getVersion" => Some(json!(env!("CARGO_PKG_VERSION"))),
        "plugin:log|log" => {
            let level = args.get("level").and_then(Value::as_str).unwrap_or("info");
            let message = args.get("message").and_then(Value::as_str).unwrap_or("");
            match level {
                "error" => tracing::error!(target: "web_ui", "{message}"),
                "warn" => tracing::warn!(target: "web_ui", "{message}"),
                _ => tracing::info!(target: "web_ui", "{message}"),
            }
            Some(Value::Null)
        }
        // D6: the bridge's prompt_for_paths dialog must not be reached from
        // this host (ashpd/zbus main-thread hazard); the web_host dialog
        // implementations arrive with the M2 seam batch (T11).
        "plugin:dialog|open" | "plugin:dialog|save" => Some(Value::Null),
        "plugin:dialog|ask" | "plugin:dialog|confirm" => Some(json!(false)),
        "plugin:dialog|message" => Some(Value::Null),
        "plugin:opener|openUrl" | "plugin:opener|openPath" | "plugin:opener|revealItemInDir" => {
            tracing::debug!(target: "web_host", "opener {args}");
            Some(Value::Null)
        }
        "plugin:clipboard|readText" => Some(json!("")),
        "plugin:clipboard|writeText" => Some(Value::Null),
        "plugin:fs|readTextFile" => {
            let path = args.get("path").and_then(Value::as_str).unwrap_or("");
            Some(json!(std::fs::read_to_string(path).unwrap_or_default()))
        }
        "plugin:fs|writeTextFile" | "plugin:fs|writeFile" => {
            tracing::debug!(target: "web_host", "fs write not implemented (M0 stub): {args}");
            Some(Value::Null)
        }
        "show_main_window" | "toggle_main_window_fullscreen" => Some(Value::Null),
        "update_app_status" => Some(Value::Null),
        other => {
            tracing::warn!(target: "web_host", "command not available in the M0 web host: {other}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_dirs_use_home() {
        let value = path_dir(Some("download"));
        let text = value.as_str().unwrap();
        assert!(text.ends_with("/Downloads"), "{text}");
        assert_eq!(path_dir(None), json!(home_dir()));
    }

    #[test]
    fn console_forward_script_is_iife() {
        // T6 regression class: an initialization script must stay a valid
        // IIFE (a missing () silently no-ops).
        let script = CONSOLE_FORWARD_SCRIPT.trim();
        assert!(script.starts_with("(function ()"));
        assert!(script.ends_with("})();"));
        assert!(script.contains("window.ipc.postMessage"));
    }

    #[gpui_kit::test]
    fn startup_snapshot_keeps_the_t9_shape(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            let value =
                handle_invoke("initialize_workspace_startup_state", &Value::Null, cx).unwrap();
            assert!(value.get("currentWorkspace").is_some());
            assert!(value
                .get("openedWorkspaces")
                .and_then(Value::as_array)
                .is_some());
        });
    }

    #[gpui_kit::test]
    fn stub_table_reports_version(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            let value = handle_invoke("get_version", &Value::Null, cx).unwrap();
            assert_eq!(value.as_str().unwrap(), env!("CARGO_PKG_VERSION"));
        });
    }

    #[gpui_kit::test]
    fn unknown_command_takes_the_error_path(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            assert_eq!(
                handle_invoke("start_dialog_turn", &json!({ "request": {} }), cx),
                None
            );
        });
    }

    #[gpui_kit::test]
    fn event_listen_registers_intent_once(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            let request = |event: &str| IpcRequest {
                id: json!(1),
                method: "event.listen".to_string(),
                params: json!({ "event": event }),
            };
            let first = handle_request(&request("agentic://session-created"), cx);
            assert_eq!(first, Some(json!({ "ok": true })));
            let duplicate = handle_request(&request("agentic://session-created"), cx);
            assert_eq!(duplicate, Some(json!({ "ok": true })));
            let subscriptions = subscribed_events();
            assert_eq!(
                subscriptions
                    .iter()
                    .filter(|event| event.as_str() == "agentic://session-created")
                    .count(),
                1
            );
        });
    }
}
