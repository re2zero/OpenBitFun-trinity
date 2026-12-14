//! r7-webview T3+T7: the host bridge — IPC router over the dtk-gpui
//! `ipc_hook` passthrough.
//!
//! Method surface (wire contract fixed by the web-ui adapter
//! `src/web-ui/src/platform/gpui-host/runtime.ts`):
//! - `invoke` `{cmd, args}` — Tauri-shaped command dispatch. The M0 table is
//!   the command set the dtk-gpui T9 run validated end-to-end, extended with
//!   the T7 wiring (`startup_window_control`, `app.*`); every command outside
//!   it answers the bridge error path (`None` → `unhandled by host hook`) and
//!   is logged with its name — visible degradation, never a null fake success
//!   (r7 design D-decision). Commands that wait on the network, a download or
//!   Git are acknowledged at once and answered from a worker thread
//!   ([`super::deferred`]).
//! - `host.log` — page console/panic forwarding to tracing.
//! - `event.listen` / `event.emit` — intent registration (T8): the registry
//!   now feeds the event pump's dispatch filter
//!   ([`event_pump`]), and `subscribe_permission_requests` /
//!   `list_pending_permission_requests` route through the embedded runtime.
//! - `window.*` / `path.dir` — real window-handle facts and controls (T7):
//!   DPI/bounds/monitor/cursor cross as physical pixels, controls map onto
//!   the GPUI window API, `close` follows the shell's close-button setting.
//!   `webview:drag-drop` pushes need a dtk-gpui drag hook that does not exist
//!   yet — the page's `event.listen` intent registers, nothing fires until
//!   the upstream hook lands (r7 lane cross-repo item).
//!
//! Command operation ids stay identical to the Tauri desktop (r7 D9: the
//! Product Operation Registry rows transfer unchanged).

use std::sync::{Arc, RwLock};

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::{App, WindowBounds};
use serde_json::{json, Value};

use dtk_gpui::webview::bridge::capability::IpcRequest;
use dtk_gpui::webview::bridge::{BridgeOptions, IpcHook};

use super::deferred;
use super::unsupported;
use super::window_bridge::{self, physical_point, physical_size, resize_edge};
use super::windows;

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

/// Whether the page registered a listener for `event`. The pump dispatches
/// only subscribed events, the same delivery semantics as a Tauri emit
/// without a listener.
pub(crate) fn is_subscribed(event: &str) -> bool {
    event_subscriptions()
        .read()
        .map(|guard| guard.iter().any(|known| known == event))
        .unwrap_or(false)
}

/// Transport control events (`host:`): a reply to something the page already
/// asked for (a deferred command outcome, a dialog result). The page cannot
/// subscribe before requesting, so delivery is never gated on a listener.
pub(crate) fn is_control_event(event: &str) -> bool {
    event.starts_with("host:")
}

/// Per-window bridge options (r7 T17): the hook captures the hosting window's
/// label, so `window.*` requests, `window.close`/`window.hide` semantics and
/// `event.emit` broadcasts resolve against the requesting face instead of a
/// process-wide "main" window.
pub(crate) fn bridge_options_for(
    role: &windows::WindowRole,
    initialization_scripts: Vec<String>,
) -> BridgeOptions {
    let label = role.label();
    let hook: IpcHook = Arc::new(move |request, cx| handle_request_for(&label, request, cx));
    let mut scripts = vec![CONSOLE_FORWARD_SCRIPT.to_string()];
    scripts.extend(initialization_scripts);
    BridgeOptions {
        ipc_hook: Some(hook),
        notification_hook: None,
        initialization_scripts: scripts,
    }
}

/// Main-window bridge options (tests and callers that do not host aux faces).
pub(crate) fn bridge_options(initialization_scripts: Vec<String>) -> BridgeOptions {
    bridge_options_for(&windows::WindowRole::Main, initialization_scripts)
}

/// `None` means the bridge answers `unhandled by host hook: <method>` for the
/// request (the visible error path).
fn handle_request_for(label: &str, request: &IpcRequest, cx: &mut App) -> Option<Value> {
    match request.method.as_str() {
        "invoke" => {
            let cmd = request
                .params
                .get("cmd")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let args = request.params.get("args").cloned().unwrap_or(Value::Null);
            let reply = handle_invoke_for(&cmd, &args, cx);
            // The reply summary keeps a malformed answer (wrong shape, double
            // wrapping) visible in one debug line instead of only as a page
            // error later.
            let summary = match &reply {
                Some(value) => {
                    let text = value.to_string();
                    let cut = text.char_indices().nth(240).map_or(text.len(), |(i, _)| i);
                    text[..cut].to_string()
                }
                None => "<error>".to_string(),
            };
            tracing::debug!(target: "web_host", "invoke {cmd} -> {summary}");
            reply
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
            // Tauri `emit` reaches every window; the page adapter already
            // delivered to its own listeners, so only the other faces are
            // dispatched here (r7 T17: pet ↔ main activity/settings events).
            let event = request
                .params
                .get("event")
                .and_then(Value::as_str)
                .unwrap_or("");
            let payload = request
                .params
                .get("payload")
                .cloned()
                .unwrap_or(Value::Null);
            if !event.is_empty() {
                tracing::debug!(target: "web_host", "event.emit {event} from {label}");
                windows::broadcast_event(event, &payload, Some(label), cx);
            }
            Some(Value::Null)
        }
        // r7-webview T7: real window facts and controls through the stored
        // main-window handle (window_bridge). DPI/bounds cross as physical
        // pixels; controls map onto the GPUI window API.
        "window.scaleFactor" => {
            windows::with_window(label, cx, |window, _| json!(window.scale_factor() as f64))
        }
        "window.innerSize" | "window.outerSize" => windows::with_window(label, cx, |window, _| {
            physical_size(window.viewport_size(), window.scale_factor())
        }),
        "window.outerPosition" | "window.innerPosition" => {
            windows::with_window(label, cx, |window, _| {
                let scale_factor = window.scale_factor();
                match window.window_bounds() {
                    WindowBounds::Windowed(bounds)
                    | WindowBounds::Maximized(bounds)
                    | WindowBounds::Fullscreen(bounds) => {
                        physical_point(bounds.origin, scale_factor)
                    }
                }
            })
        }
        // r7-webview T18: the browser panel's visibility gate reads this pair.
        // GPUI exposes no minimized-state read (it can minimize but not query),
        // so report false; a minimized X11 window unmaps its webview children
        // and the page's own visibilitychange still drives the hide.
        "window.isMinimized" => {
            tracing::debug!(target: "web_host", "window.isMinimized -> false (no gpui read)");
            Some(json!(false))
        }
        "window.isMaximized" => {
            windows::with_window(label, cx, |window, _| json!(window.is_maximized()))
        }
        "window.isFullscreen" => {
            windows::with_window(label, cx, |window, _| json!(window.is_fullscreen()))
        }
        "window.isVisible" => Some(json!(true)),
        "window.currentMonitor" => windows::with_window(label, cx, |window, cx| {
            let scale_factor = window.scale_factor();
            match window.display(cx) {
                Some(display) => {
                    let bounds = display.bounds();
                    json!({
                        "name": Value::Null,
                        "width": bounds.size.width.to_f64(),
                        "height": bounds.size.height.to_f64(),
                        "x": bounds.origin.x.to_f64(),
                        "y": bounds.origin.y.to_f64(),
                        "scaleFactor": scale_factor as f64,
                    })
                }
                None => Value::Null,
            }
        }),
        "window.cursorPosition" => windows::with_window(label, cx, |window, _| {
            physical_point(window.mouse_position(), window.scale_factor())
        }),
        "window.theme" => Some(json!(if cx.theme().mode.is_dark() {
            "dark"
        } else {
            "light"
        })),
        "window.hide" => {
            // gpui has no per-window hide. The main window minimizes (the
            // close-button "minimize" behavior); auxiliary windows (pet,
            // cards, spotlight) close and reopen on demand — the honest
            // equivalent of the Tauri hide (r7 T17).
            if windows::WindowRole::from_label(label).is_some_and(|role| role.is_main()) {
                windows::with_window(label, cx, |window, _| {
                    window.minimize_window();
                    Value::Null
                })
            } else {
                windows::close(label, cx);
                Some(Value::Null)
            }
        }
        "window.show" | "window.setFocus" => {
            // A withdrawn (tray-hidden) main window needs the map-back path,
            // not a bare activate.
            if label == windows::MAIN_LABEL && !windows::is_visible(windows::MAIN_LABEL) {
                windows::show_main_window(cx);
                Some(Value::Null)
            } else {
                windows::with_window(label, cx, |window, _| {
                    window.activate_window();
                    Value::Null
                })
            }
        }
        "window.close" => {
            // Auxiliary windows close themselves; the main window keeps the
            // shell close-button semantics (quit or minimize by setting).
            if windows::WindowRole::from_label(label).is_some_and(|role| role.is_main()) {
                windows::with_window(label, cx, |window, cx| {
                    window_bridge::close_requested(window, cx);
                    Value::Null
                })
            } else {
                windows::close(label, cx);
                Some(Value::Null)
            }
        }
        "window.minimize" => windows::with_window(label, cx, |window, _| {
            window.minimize_window();
            Value::Null
        }),
        "window.maximize" | "window.unmaximize" => windows::with_window(label, cx, |window, _| {
            let maximized = window.is_maximized();
            let should_maximize = request.method == "window.maximize";
            if maximized != should_maximize {
                window.zoom_window();
            }
            Value::Null
        }),
        "window.setFullscreen" => windows::with_window(label, cx, |window, _| {
            let fullscreen = request
                .params
                .get("fullscreen")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if window.is_fullscreen() != fullscreen {
                window.toggle_fullscreen();
            }
            Value::Null
        }),
        "window.startDragging" => {
            // GDK's move drag releases GTK's pointer grab before asking the WM
            // (the tao/Tauri path); GPUI's own `_NET_WM_MOVERESIZE` send only
            // works on WMs that tolerate the outstanding grab.
            #[cfg(target_os = "linux")]
            let started = windows::begin_move_drag(label, cx);
            #[cfg(not(target_os = "linux"))]
            let started = false;
            if !started {
                windows::with_window(label, cx, |window, _| {
                    window.start_window_move();
                });
            }
            Some(Value::Null)
        }
        "window.startResizeDragging" => windows::with_window(label, cx, |window, _| {
            let direction = request.params.get("direction").and_then(Value::as_str);
            window.start_window_resize(resize_edge(direction));
            Value::Null
        }),
        "window.setTitle" => {
            let title = request
                .params
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("OpenBitFun")
                .to_string();
            windows::with_window(label, cx, move |window, _| {
                window.set_window_title(&title);
                Value::Null
            })
        }
        "window.setSize" => {
            // The frontend passes logical width/height (the pet bubble resize
            // contract). GPUI resizes the window; a request without a size is
            // the documented no-op.
            let width = request
                .params
                .get("size")
                .and_then(|size| size.get("width"))
                .and_then(Value::as_f64);
            let height = request
                .params
                .get("size")
                .and_then(|size| size.get("height"))
                .and_then(Value::as_f64);
            match (width, height) {
                (Some(width), Some(height)) => {
                    windows::resize(label, width as f32, height as f32, cx);
                    Some(Value::Null)
                }
                _ => {
                    tracing::debug!(target: "web_host", "window.setSize without a size -> no-op");
                    Some(Value::Null)
                }
            }
        }
        "window.setPosition"
        | "window.setAlwaysOnTop"
        | "window.setDecorations"
        | "window.setResizable"
        | "window.setSkipTaskbar"
        | "window.setVisibleOnAllWorkspaces"
        | "window.setTitleBarStyle"
        | "window.setShadow" => {
            // No gpui equivalent post-creation (GPUI exposes resize and the
            // WM-driven move, not programmatic moves or stacking hints, and
            // decorations are owned by the window kind); answer the no-op
            // success the adapter documents, visibly logged.
            tracing::debug!(target: "web_host", "{} -> no-op (no gpui equivalent)", request.method);
            Some(Value::Null)
        }
        "path.dir" => Some(path_dir(request.params.get("kind").and_then(Value::as_str))),
        other => {
            // r7 T18: the `api/webview` shim addresses browser children with
            // the Tauri webview plugin methods (get_all/close/hide/show/focus).
            if let Some(value) = super::browser_views::dispatch_method(other, &request.params, cx) {
                return Some(value);
            }
            // r7 T11: the plugin shims call their host methods directly
            // (`plugin:fs|…`, `plugin:dialog|…`) rather than wrapping them in
            // an `invoke`; the seam table answers them here, with the request
            // params as the argument object.
            if let Some(value) = super::seams::dispatch(other, &request.params, cx) {
                return Some(value);
            }
            // Every method outside the wired surface: answer null without
            // side effects and keep it visible in the logs.
            tracing::debug!(target: "web_host", "method {other} -> null");
            Some(Value::Null)
        }
    }
}

fn home_dir() -> String {
    std::env::var("HOME").unwrap_or_else(|_| "/root".to_string())
}

/// App-owned directories come from the shared path manager (the same roots
/// the assembled backend writes into); user directories stay XDG-standard.
/// Without an initialized manager (early startup), fall back to the
/// home-based layout.
fn app_dir_from_path_manager(kind: &str) -> Option<String> {
    let path_manager = openbitfun_core::infrastructure::try_get_path_manager_arc().ok()?;
    let path = match kind {
        "appData" => path_manager.user_data_dir(),
        "appConfig" => path_manager.user_config_dir(),
        "appCache" => path_manager.cache_root(),
        "log" => path_manager.logs_dir(),
        _ => return None,
    };
    Some(path.to_string_lossy().into_owned())
}

fn path_dir(kind: Option<&str>) -> Value {
    let home = home_dir();
    let kind = kind.unwrap_or("home");
    if let Some(app_dir) = app_dir_from_path_manager(kind) {
        return json!(app_dir);
    }
    let value = match kind {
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

/// The clean no-workspace startup snapshot — the honest state while the web
/// host backend is not assembled (r7 T9 replaces it with the real restore).
/// Shared by the invoke answer and the bootstrap global injection.
pub(crate) fn startup_workspace_snapshot() -> Value {
    json!({
        "cleanupRemovedCount": 0,
        "currentWorkspace": Value::Null,
        "recentWorkspaces": [],
        "openedWorkspaces": [],
        "assistantWorkspaces": [],
        "primaryAssistantWorkspaceId": Value::Null,
        "legacyRemoteWorkspace": Value::Null
    })
}

/// The startup splash's minimal window controls (desktop command parity).
/// The startup splash is a main-window surface, so these route to the main
/// face; `close` follows the same close-button setting as the native close
/// button.
/// Answer one fallible command from the synchronous chain: a failure is
/// logged and takes the bridge error path, like the domain tables.
fn answer(cmd: &str, outcome: Result<Value, String>) -> Option<Value> {
    match outcome {
        Ok(value) => Some(value),
        Err(error) => {
            tracing::warn!(target: "web_host", "command {cmd} failed: {error}");
            None
        }
    }
}

fn startup_window_control(args: &Value, cx: &mut App) -> Option<Value> {
    let action = args
        .get("request")
        .and_then(|request| request.get("action"))
        .and_then(Value::as_str)
        .unwrap_or("get_state");
    let label = windows::MAIN_LABEL;
    match action {
        "minimize" => windows::with_window(label, cx, |window, _| {
            window.minimize_window();
            json!({ "isMaximized": window.is_maximized() })
        }),
        "toggle_maximize" => windows::with_window(label, cx, |window, _| {
            window.zoom_window();
            json!({ "isMaximized": window.is_maximized() })
        }),
        "close" => windows::with_window(label, cx, |window, cx| {
            window_bridge::close_requested(window, cx);
            json!({ "isMaximized": false })
        }),
        // "get_state" and unknown actions: report the live state.
        _ => windows::with_window(
            label,
            cx,
            |window, _| json!({ "isMaximized": window.is_maximized() }),
        ),
    }
}

/// The cx-free half of the `invoke` chain: every domain that needs neither
/// the GPUI `App` nor the UI thread. A deferred command runs exactly this on
/// its worker thread, so a domain added here must be thread-safe.
pub(crate) fn invoke_plain(cmd: &str, args: &Value) -> Option<Result<Value, String>> {
    // A command this host cannot serve answers its registered reason; the
    // check runs first so a later table cannot quietly take it over.
    if let Some(refusal) = unsupported::refusal(cmd) {
        return Some(Err(refusal));
    }
    // The desktop-parity domains (changes panel, session control, external
    // ecosystems, workspace administration and search, accounts).
    if let Some(outcome) = super::parity::dispatch(cmd, args) {
        return Some(outcome);
    }
    // r7 T19: the MiniApp domain (catalog, drafts, JS workers, host
    // primitives, AI bridge and the in-product tab presentation registry).
    if let Some(outcome) = super::miniapp_commands::dispatch(cmd, args) {
        return Some(outcome);
    }
    // r7 T20: SSH connection management, remote file IO/transfers, remote
    // workspace state and port forwarding (shared bodies with the desktop).
    if let Some(outcome) = super::remote_workspace_commands::dispatch(cmd, args) {
        return Some(outcome);
    }
    // r7 T20: detached-dispatch controller (SSH targets; device targets need
    // the relay account surface this host does not own).
    if let Some(outcome) = super::dispatch_commands::dispatch(cmd, args) {
        return Some(outcome);
    }
    if let Some(outcome) = super::commands::dispatch(cmd, args) {
        return Some(outcome);
    }
    // r7 T16: session management, goal/memory mode, tool catalog and the
    // memory store project onto the same neutral application the T9 session
    // loop uses.
    if let Some(outcome) = super::session_commands::dispatch(cmd, args) {
        return Some(outcome);
    }
    // r8: the relay account surface (GitHub identity, relay session, device
    // directory/presence) projects the neutral host_runtime bodies.
    if let Some(outcome) = super::account_commands::dispatch(cmd, args) {
        return Some(outcome);
    }
    // Managed Git worktrees (desktop `worktree_api.rs` parity) and local
    // speech (desktop `speech_api.rs` parity), both deferred by family.
    if let Some(outcome) = super::worktree_commands::dispatch(cmd, args) {
        return Some(outcome);
    }
    super::speech_commands::dispatch(cmd, args)
}

/// `invoke` dispatch: a deferred command is acknowledged at once and answered
/// from a worker thread ([`super::deferred`]). Everything else keeps the
/// synchronous chain: the host window commands first (r7 T17: pet/cards/
/// spotlight/main-window controls), then the r7 T9 core command domains
/// (startup snapshot, config, workspace, session main loop, permission
/// mailbox — projected through `openbitfun-product-commands`), then the r7 T11
/// plugin seams ([`super::seams`]) and the M0/T7 host table for the remaining
/// surface. Unknown commands return `None` — the bridge answers `unhandled by
/// host hook` and the frontend rejects the promise visibly while the host log
/// records the name.
fn handle_invoke_for(cmd: &str, args: &Value, cx: &mut App) -> Option<Value> {
    // A registered unsupported command also takes the deferred path: its
    // reason can only reach the page as a deferred error.
    if deferred::is_deferred(cmd) || unsupported::is_registered(cmd) {
        // A thread that cannot start acknowledged nothing: fall through and
        // answer on this thread.
        match deferred::spawn(cmd, args, invoke_plain) {
            Ok((acknowledgement, _worker)) => return Some(acknowledgement),
            Err(error) => tracing::warn!(
                target: "web_host",
                "Deferred command worker could not start; answering inline: {error}"
            ),
        }
    }
    if let Some(outcome) = super::window_commands::dispatch(cmd, args, cx) {
        return match outcome {
            Ok(value) => Some(value),
            Err(error) => {
                tracing::warn!(target: "web_host", "command {cmd} failed: {error}");
                None
            }
        };
    }
    if let Some(outcome) = super::desktop_cards::dispatch(cmd, args, cx) {
        return match outcome {
            Ok(value) => Some(value),
            Err(error) => {
                tracing::warn!(target: "web_host", "command {cmd} failed: {error}");
                None
            }
        };
    }
    // r7 T18: embedded browser child webviews (the desktop browser_webview_*
    // surface) — host-local native views over the main window.
    if let Some(outcome) = super::browser_views::dispatch(cmd, args, cx) {
        return match outcome {
            Ok(value) => Some(value),
            Err(error) => {
                tracing::warn!(target: "web_host", "command {cmd} failed: {error}");
                None
            }
        };
    }
    match invoke_plain(cmd, args) {
        Some(Ok(value)) => return Some(value),
        Some(Err(error)) => {
            tracing::warn!(target: "web_host", "command {cmd} failed: {error}");
            return None;
        }
        None => {}
    }
    // The commands that must reach the GPUI platform API (the compatibility
    // config write, language writes, the reveal entry, the settings surface
    // control) stay on this thread.
    if let Some(outcome) = super::commands::dispatch_with_cx(cmd, args, cx) {
        return match outcome {
            Ok(value) => Some(value),
            Err(error) => {
                tracing::warn!(target: "web_host", "command {cmd} failed: {error}");
                None
            }
        };
    }
    if cmd.starts_with("plugin:") || cmd == "send_system_notification" {
        if let Some(value) = super::seams::dispatch(cmd, args, cx) {
            return Some(value);
        }
    }
    // The WebKitGTK paste path never sees OS clipboard content in-band, so
    // the page reads pasted images and files through these host commands.
    if let Some(outcome) = super::clipboard_commands::dispatch(cmd) {
        return match outcome {
            Ok(value) => Some(value),
            Err(error) => {
                tracing::warn!(target: "web_host", "command {cmd} failed: {error}");
                None
            }
        };
    }
    match cmd {
        "startup_window_control" => startup_window_control(args, cx),
        "app.getName" => Some(json!("OpenBitFun")),
        "app.hide" | "app.show" => Some(Value::Null),
        // r7 T19: the MiniApp domain is served by `miniapp_commands` above.
        // r7-webview T8: start the permission event forwarding (the desktop
        // `subscribe_permission_requests` contract); the pump answers through
        // `permission://event` pushes.
        "subscribe_permission_requests" => {
            match super::event_pump::request_permission_forwarding() {
                Ok(()) => Some(Value::Null),
                Err(error) => {
                    tracing::warn!(target: "web_host", "permission forwarding failed to start: {error}");
                    None
                }
            }
        }
        "get_runtime_logging_info" => Some(json!({
            "level": "info",
            "consoleForwarding": true,
            "fileLogging": false
        })),
        "debug_devtools_available" => Some(json!(false)),
        "computer_use_control_status" => Some(json!({
            "supported": false,
            "enabled": false,
            "reason": "gpui-webview host"
        })),
        "get_version" | "app.getVersion" => Some(json!(env!("CARGO_PKG_VERSION"))),
        "update_app_status" => Some(Value::Null),
        // r8: the shell tray owns the unread badge; the web face pushes the
        // count and the tray forwards "mark all read" back as
        // `tray://mark-all-read` (same contract as the desktop tray).
        "set_tray_unread_count" => {
            let count = args
                .get("request")
                .and_then(|request| request.get("count"))
                .or_else(|| args.get("count"))
                .and_then(|value| value.as_u64())
                .unwrap_or(0);
            crate::tray::set_unread_count(u32::try_from(count).unwrap_or(u32::MAX));
            Some(Value::Null)
        }
        // The shell tray registers during bootstrap, off the critical startup
        // path — the desktop defers creation to this same command; here the
        // honest answer is "already up".
        "initialize_tray_after_startup" => Some(Value::Null),
        // The web face is this host's control surface; acknowledge readiness
        // the way the desktop presentation adapter does.
        "mark_openbitfun_control_surface_ready" => {
            if let Some(version) = args
                .get("request")
                .and_then(|request| request.get("creationApiVersion"))
                .and_then(|value| value.as_str())
            {
                tracing::debug!(target: "web_host", "control surface ready (creationApiVersion={version})");
            }
            Some(Value::Null)
        }
        // The unready twin (page teardown/reload) mirrors the same ack.
        "mark_openbitfun_control_surface_unready" => Some(Value::Null),
        // Desktop system commands (system_api.rs) mapped onto this host's own
        // window lifecycle: the close "ask" dialog's two answers.
        "quit_app" => {
            window_bridge::quit_now(cx);
            Some(Value::Null)
        }
        "minimize_to_tray" => windows::with_window(windows::MAIN_LABEL, cx, |window, cx| {
            windows::hide_main_window(window, cx);
            Value::Null
        }),
        // macOS-only on the desktop (the frontend acknowledgement of a close
        // request); every other system answers the same no-op success.
        "hide_main_window_after_close_request" => Some(Value::Null),
        // System commands that need the GPUI platform API or the shell's own
        // settings providers (system_api.rs, session_storage_directory.rs,
        // sleep_prevention.rs).
        "open_html_file_in_browser" => {
            answer(cmd, super::commands::open_html_file_in_browser(args, cx))
        }
        "reveal_models_dev_cache_directory" => {
            answer(cmd, super::commands::reveal_models_dev_cache_directory(cx))
        }
        "reveal_session_storage_directory" => answer(
            cmd,
            super::commands::reveal_session_storage_directory(args, cx),
        ),
        "set_prevent_sleep_enabled" => {
            answer(cmd, super::product_control::set_prevent_sleep_enabled(args))
        }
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
            // The clean fallback the bootstrap injects before the runtime is
            // assembled keeps the frontend contract shape.
            let value = startup_workspace_snapshot();
            assert!(value.get("currentWorkspace").is_some());
            assert!(value
                .get("openedWorkspaces")
                .and_then(Value::as_array)
                .is_some());
            // Without an assembled product context the T9 command answers the
            // inspected error path instead of inventing a snapshot.
            assert_eq!(
                handle_invoke_for("initialize_workspace_startup_state", &Value::Null, cx),
                None
            );
        });
    }

    #[gpui_kit::test]
    fn stub_table_reports_version(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            let value = handle_invoke_for("get_version", &Value::Null, cx).unwrap();
            assert_eq!(value.as_str().unwrap(), env!("CARGO_PKG_VERSION"));
        });
    }

    #[gpui_kit::test]
    fn unknown_command_takes_the_error_path(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            // A command no domain owns (and no stub covers) is the visible
            // bridge error path.
            assert_eq!(
                handle_invoke_for("git_status", &json!({ "request": {} }), cx),
                None
            );
            // A T9 command without the assembled context is handled but fails
            // loudly (None), never a fake success.
            assert_eq!(
                handle_invoke_for("start_dialog_turn", &json!({ "request": {} }), cx),
                None
            );
        });
    }

    #[gpui_kit::test]
    fn deferred_commands_are_acknowledged_on_the_ui_thread(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            for cmd in [
                "worktree_list_projects",
                "speech_list_models",
                "list_ai_models_by_config",
            ] {
                let reply = handle_invoke_for(cmd, &json!({ "request": {} }), cx)
                    .unwrap_or_else(|| panic!("{cmd} is acknowledged"));
                assert_eq!(
                    reply.as_object().map(|object| object.len()),
                    Some(1),
                    "{cmd}: {reply}"
                );
                assert!(
                    reply
                        .get(deferred::DEFERRED_REPLY_KEY)
                        .and_then(Value::as_u64)
                        .is_some(),
                    "{cmd}: {reply}"
                );
            }
            // The realtime-config read is a plain config call: synchronous,
            // and the inspected error path without an assembled context.
            assert_eq!(
                handle_invoke_for("speech_get_realtime_config", &json!({ "request": {} }), cx),
                None
            );
        });
    }

    #[test]
    fn control_events_are_not_gated_on_a_subscription() {
        {
            assert!(is_control_event(deferred::INVOKE_RESULT_EVENT));
            assert!(is_control_event(super::super::seams::DIALOG_RESULT_EVENT));
            // Product events keep the subscription filter.
            assert!(!is_control_event("worktree://changed"));
            assert!(!is_control_event("speech://model-status-changed"));
            assert!(!is_control_event("agentic://session-created"));
        }
    }

    #[gpui_kit::test]
    fn event_listen_registers_intent_once(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            let request = |event: &str| IpcRequest {
                id: json!(1),
                method: "event.listen".to_string(),
                params: json!({ "event": event }),
            };
            let first = handle_request_for("main", &request("agentic://session-created"), cx);
            assert_eq!(first, Some(json!({ "ok": true })));
            let duplicate = handle_request_for("main", &request("agentic://session-created"), cx);
            assert_eq!(duplicate, Some(json!({ "ok": true })));
            let subscriptions = subscribed_events();
            assert_eq!(
                subscriptions
                    .iter()
                    .filter(|event| event.as_str() == "agentic://session-created")
                    .count(),
                1
            );
            // The pump dispatch filter reads the same registry.
            assert!(is_subscribed("agentic://session-created"));
            assert!(!is_subscribed("agentic://session-never-listened"));
        });
    }

    #[gpui_kit::test]
    fn permission_commands_route_through_the_runtime_pump(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            // Forwarding start without an assembled runtime defers to the
            // Ready signal (order-independent start) and answers success —
            // the desktop command contract.
            assert_eq!(
                handle_invoke_for("subscribe_permission_requests", &Value::Null, cx),
                Some(Value::Null)
            );
            // The pending snapshot is a product-context command now (r7 T9):
            // without the assembled context it is the inspected error path.
            assert_eq!(
                handle_invoke_for("list_pending_permission_requests", &Value::Null, cx),
                None
            );
        });
    }
}
