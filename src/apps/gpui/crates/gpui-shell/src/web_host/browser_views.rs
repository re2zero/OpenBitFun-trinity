//! r7-webview T18: embedded browser child webviews.
//!
//! The Tauri desktop embeds the in-window browser as native child webviews of
//! the main window (`browser_webview_*` commands + the `@tauri-apps/api/webview`
//! handle); the web-ui browser scene drives that surface through
//! `platform/gpui-host/api/webview.ts`. This module is the GPUI host half:
//!
//! - one native child [`WebView`] per browser label, created inside the main
//!   GPUI window and positioned by the face render tree (its prepaint applies
//!   the logical bounds from the registry);
//! - the desktop command bodies (`browser_webview_create/eval/navigate/
//!   reload/set_bounds/capture_preview/set_agent_target_state` and
//!   `browser_get_url`) with the same payload shapes;
//! - the Tauri webview-handle plugin methods the shim calls
//!   (`plugin:webview|get_all_webviews` / `webview_close` / `webview_hide` /
//!   `webview_show` / `set_webview_focus`);
//! - the page-load bridge: native `started`/`finished` events and the page's
//!   own `browser-webview-document-ready` / inspector events are pushed into
//!   the face event hop, which the main page receives through its `listen`
//!   subscriptions (the Tauri `emit_to("main", …)` contract).
//!
//! Deliberate boundaries:
//! - **Native view capture is unsupported**: `browser_webview_capture_preview`
//!   answers the `unsupported` status the page's preview cache already handles
//!   (the desktop capture path is Tauri/WebDriver-specific).
//! - **Keyboard focus inside a browser child is the upstream multi-webview
//!   gap** (dtk focus wiring assumes one webview per window): clicks land in
//!   the page (X routes them to the child window), but X input focus stays on
//!   the main webview. Typing in the address bar (main page) works; typing
//!   into a page form needs the upstream fix. Registered in HANDOFF-079.
//! - **No agent browser host**: the desktop installs a `BuiltInBrowserHost`
//!   (WebDriver automation over these children); this host keeps the target
//!   registry state (active/open-request/conversation) but does not attach an
//!   automation driver yet.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use gpui_kit::{App, AppContext as _, Entity};
use gpui_webview::WebView;
use lb_wry::PageLoadEvent;
use serde::Deserialize;
use serde_json::{json, Value};

use super::commands;
use super::event_pump;
use super::windows;

/// The page-load event name (desktop `BROWSER_WEBVIEW_PAGE_LOAD_EVENT`).
pub(crate) const PAGE_LOAD_EVENT: &str = "browser-webview-page-load";

/// Browser child labels: the same prefixes the desktop validates.
const LABEL_PREFIXES: [&str; 2] = ["embedded-browser-view-", "embedded-browser-panel-view-"];

/// Child-originated events the host forwards to the main page. The desktop
/// forwards everything a child can emit; this host restricts the bridge to the
/// events the web-ui actually consumes, so an arbitrary site cannot spoof the
/// product's event bus.
const CHILD_EVENT_PREFIXES: [&str; 2] = [
    "browser-inspector-element-selected-",
    "browser-inspector-cancelled-",
];
const CHILD_EVENT_EXACT: [&str; 1] = ["browser-webview-document-ready"];

/// `window.__TAURI_INTERNALS__` shim for child pages: the lifecycle and
/// inspector scripts the main page injects call
/// `internals.invoke('plugin:event|emit', …)`; the desktop gets that from the
/// real Tauri runtime. Here the shim posts the emit over wry's IPC channel and
/// the host forwards the allow-listed event onto the face hop.
const CHILD_INTERNALS_SHIM: &str = r#"
(function () {
  if (window.__TAURI_INTERNALS__) { return; }
  function post(message) {
    try {
      if (window.ipc && window.ipc.postMessage) {
        window.ipc.postMessage(JSON.stringify(message));
      }
    } catch (_) {}
  }
  window.__TAURI_INTERNALS__ = {
    invoke: function (cmd, args) {
      if (cmd === 'plugin:event|emit') {
        post({
          id: 'browser-host-event',
          method: 'browser.event.emit',
          params: {
            event: args && args.event,
            payload: args && args.payload
          }
        });
        return Promise.resolve(null);
      }
      return Promise.reject(new Error('gpui-host: unsupported tauri command: ' + cmd));
    },
    metadata: {
      currentWindow: { label: __OPENBITFUN_BROWSER_LABEL__ },
      currentWebview: { label: __OPENBITFUN_BROWSER_LABEL__ }
    }
  };
})();
"#;

/// Browser child bounds in logical pixels (the Tauri `LogicalPosition/Size`
/// the desktop passes through unchanged).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BrowserBounds {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl BrowserBounds {
    fn device_rect(self, scale_factor: f32) -> lb_wry::Rect {
        // Same conversion gpui-webview applies to the face's own webview
        // (`PhysicalPosition<f64> → dpi::Position`, which stores i32), so the
        // initial child geometry matches what its prepaint will enforce.
        let scale = f64::from(scale_factor);
        lb_wry::Rect {
            position: lb_wry::dpi::PhysicalPosition::new(
                f64::from(self.x) * scale,
                f64::from(self.y) * scale,
            )
            .into(),
            size: lb_wry::dpi::PhysicalSize::new(
                f64::from(self.width) * scale,
                f64::from(self.height) * scale,
            )
            .into(),
        }
    }
}

/// Lifecycle metadata the desktop's browser target registry keeps for the
/// agent surface (active target, open-request ownership, conversation scope).
#[derive(Clone, Debug, Default)]
struct BrowserTargetMeta {
    url: String,
    title: Option<String>,
    active: bool,
    last_active_seq: u64,
    open_request_id: Option<String>,
    conversation_id: Option<String>,
}

impl BrowserTargetMeta {
    fn page_load(&mut self, event: &str, url: &str) {
        let _ = event;
        self.url = url.to_string();
        // A navigation invalidates the cached document title.
        self.title = None;
    }

    /// The desktop's `browser_webview_set_agent_target_state` state machine:
    /// one active target at a time; a late presentation callback must not
    /// overwrite the open-request owner of a conversation-scoped target.
    fn apply_agent_target_state(
        &mut self,
        active: bool,
        open_request_id: Option<&str>,
        next_seq: &mut u64,
    ) {
        if active {
            *next_seq = next_seq.saturating_add(1);
            self.active = true;
            self.last_active_seq = *next_seq;
            if let Some(request_id) = open_request_id
                .map(str::trim)
                .filter(|request_id| !request_id.is_empty())
                .filter(|_| self.conversation_id.is_none())
            {
                self.open_request_id = Some(request_id.to_string());
            }
        } else {
            self.active = false;
        }
    }
}

struct BrowserView {
    web: Entity<WebView>,
    bounds: BrowserBounds,
    visible: bool,
    meta: BrowserTargetMeta,
}

#[derive(Default)]
struct BrowserRegistry {
    next_active_seq: u64,
    views: HashMap<String, BrowserView>,
}

fn registry() -> &'static Mutex<BrowserRegistry> {
    static REGISTRY: OnceLock<Mutex<BrowserRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(BrowserRegistry::default()))
}

fn lock_registry() -> std::sync::MutexGuard<'static, BrowserRegistry> {
    match registry().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

// ---- Pure validation / bookkeeping (unit tested) --------------------------

fn validate_label(label: &str) -> Result<(), String> {
    if LABEL_PREFIXES
        .iter()
        .any(|prefix| label.starts_with(prefix))
    {
        Ok(())
    } else {
        Err("invalid browser webview label".to_string())
    }
}

fn validate_bounds(x: f64, y: f64, width: f64, height: f64) -> Result<(), String> {
    if !x.is_finite()
        || !y.is_finite()
        || !width.is_finite()
        || !height.is_finite()
        || width <= 1.0
        || height <= 1.0
    {
        Err("invalid webview bounds".to_string())
    } else {
        Ok(())
    }
}

/// The scheme gate for a requested URL (create/navigate commands): the
/// desktop parses the URL and accepts only http/https.
fn validate_navigation_url(url: &str) -> Result<(), String> {
    match lower_scheme(url).as_deref() {
        Some("http") | Some("https") => Ok(()),
        Some(scheme) => Err(format!("unsupported protocol: {scheme}")),
        None => Err("invalid url".to_string()),
    }
}

/// Later in-page navigations: WebKit decides these (link clicks, redirects,
/// form posts). Allow the plain web schemes; everything else (file://,
/// custom handlers) is denied instead of reaching the local filesystem.
fn navigation_allowed(url: &str) -> bool {
    matches!(
        lower_scheme(url).as_deref(),
        Some("http") | Some("https") | Some("about") | Some("data") | Some("blob")
    )
}

fn lower_scheme(url: &str) -> Option<String> {
    let trimmed = url.trim_start();
    let colon = trimmed.find(':')?;
    let scheme = &trimmed[..colon];
    if scheme.is_empty()
        || !scheme
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
        || !scheme
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphabetic())
    {
        return None;
    }
    Some(scheme.to_ascii_lowercase())
}

fn child_event_allowed(event: &str) -> bool {
    CHILD_EVENT_EXACT.contains(&event)
        || CHILD_EVENT_PREFIXES
            .iter()
            .any(|prefix| event.starts_with(prefix))
}

fn internals_shim_script(label: &str) -> String {
    let label = serde_json::to_string(label).unwrap_or_else(|_| "\"browser\"".to_string());
    CHILD_INTERNALS_SHIM.replace("__OPENBITFUN_BROWSER_LABEL__", &label)
}

/// Parse one child-page IPC message and return the allow-listed event to
/// forward. `None` = not a host event (or not allowed).
fn parse_child_event(body: &str) -> Option<(String, Value)> {
    #[derive(Deserialize)]
    struct ChildMessage {
        #[serde(default)]
        method: String,
        #[serde(default)]
        params: Value,
    }
    let message: ChildMessage = serde_json::from_str(body).ok()?;
    if message.method != "browser.event.emit" {
        return None;
    }
    let event = message.params.get("event")?.as_str()?.to_string();
    if !child_event_allowed(&event) {
        return None;
    }
    let payload = message
        .params
        .get("payload")
        .cloned()
        .unwrap_or(Value::Null);
    Some((event, payload))
}

// ---- Live registry -------------------------------------------------------

fn web_of(label: &str) -> Option<Entity<WebView>> {
    lock_registry()
        .views
        .get(label)
        .map(|view| view.web.clone())
}

fn require_web(label: &str) -> Result<Entity<WebView>, String> {
    web_of(label).ok_or_else(|| format!("Webview not found: {label}"))
}

/// Visible browser views, in creation-label order, for the main face render.
pub(crate) fn renderable() -> Vec<(Entity<WebView>, BrowserBounds)> {
    let guard = lock_registry();
    let mut views: Vec<(Entity<WebView>, BrowserBounds)> = guard
        .views
        .iter()
        .filter(|(_, view)| view.visible)
        .map(|(_, view)| (view.web.clone(), view.bounds))
        .collect();
    views.sort_by(|left, right| {
        left.0
            .entity_id()
            .as_u64()
            .cmp(&right.0.entity_id().as_u64())
    });
    views
}

fn webview_infos() -> Value {
    let mut infos =
        vec![json!({ "label": windows::MAIN_LABEL, "windowLabel": windows::MAIN_LABEL })];
    let guard = lock_registry();
    let mut labels: Vec<&String> = guard.views.keys().collect();
    labels.sort();
    for label in labels {
        infos.push(json!({ "label": label, "windowLabel": windows::MAIN_LABEL }));
    }
    Value::Array(infos)
}

fn update_page_load(label: &str, event: &str, url: &str) {
    if let Some(view) = lock_registry().views.get_mut(label) {
        view.meta.page_load(event, url);
    }
}

// ---- Command bodies ------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateRequest {
    label: String,
    url: String,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    #[serde(default)]
    open_request_id: Option<String>,
    #[serde(default)]
    conversation_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LabelRequest {
    label: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NavigateRequest {
    label: String,
    url: String,
    #[serde(default)]
    #[allow(dead_code)]
    open_request_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EvalRequest {
    label: String,
    script: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BoundsRequest {
    label: String,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentTargetStateRequest {
    label: String,
    active: bool,
    #[serde(default)]
    open_request_id: Option<String>,
}

fn create(args: &Value, cx: &mut App) -> Result<Value, String> {
    const CMD: &str = "browser_webview_create";
    let request: CreateRequest = commands::parse(CMD, commands::request(args))?;
    validate_label(&request.label)?;
    validate_bounds(request.x, request.y, request.width, request.height)?;
    validate_navigation_url(&request.url)?;
    if lock_registry().views.contains_key(&request.label) {
        return Err(format!(
            "{CMD}: a webview with this label already exists: {}",
            request.label
        ));
    }

    let label = request.label.clone();
    let url = request.url.clone();
    let bounds = BrowserBounds {
        x: request.x as f32,
        y: request.y as f32,
        width: request.width as f32,
        height: request.height as f32,
    };
    let build_label = label.clone();
    let page_label = label.clone();
    let title_label = label.clone();
    let web = windows::with_window(windows::MAIN_LABEL, cx, move |window, cx| {
        let script = internals_shim_script(&build_label);
        let builder = lb_wry::WebViewBuilder::new()
            .with_url(url)
            .with_visible(false)
            .with_bounds(bounds.device_rect(window.scale_factor()))
            .with_navigation_handler(|url: String| navigation_allowed(&url))
            // The desktop installs the same shared script before page scripts
            // so target="_blank" links stay inside the embedded view.
            .with_initialization_script(include_str!(
                "../../../../../../shared/browser/blankTargetIntercept.js"
            ))
            .with_initialization_script(script)
            .with_document_title_changed_handler(move |title| {
                if let Some(view) = lock_registry().views.get_mut(&title_label) {
                    view.meta.title = Some(title);
                }
            })
            .with_on_page_load_handler(move |event, url| {
                let event_name = match event {
                    PageLoadEvent::Started => "started",
                    PageLoadEvent::Finished => "finished",
                };
                update_page_load(&page_label, event_name, &url);
                let _ = event_pump::push_frontend_event(
                    PAGE_LOAD_EVENT,
                    json!({ "label": page_label, "event": event_name, "url": url }),
                );
            })
            .with_ipc_handler(move |request: lb_wry::http::Request<String>| {
                if let Some((event, payload)) = parse_child_event(request.body()) {
                    let _ = event_pump::push_frontend_event(&event, payload);
                }
            });
        WebView::build(builder, window, cx)
            .map(|webview| {
                let view = cx.new(|_| webview);
                // Same DPI bridge correction as the hosting face: the child
                // lays out in GPUI logical pixels like the main page.
                windows::apply_webview_page_scale(&view.read(cx), window.scale_factor());
                view
            })
            .map_err(|error| format!("failed to create browser webview: {error}"))
    })
    .ok_or_else(|| format!("{CMD}: the main window is not open"))??;

    let meta = BrowserTargetMeta {
        url: request.url.clone(),
        open_request_id: request
            .open_request_id
            .clone()
            .filter(|id| !id.trim().is_empty()),
        conversation_id: request.conversation_id.clone(),
        ..BrowserTargetMeta::default()
    };
    lock_registry().views.insert(
        label,
        BrowserView {
            web,
            bounds,
            visible: false,
            meta,
        },
    );
    // The face tree must include the new child on the next frame.
    cx.refresh_windows();
    tracing::info!(
        target: "web_host",
        "browser webview created: {} ({}x{} at {},{})",
        request.label,
        bounds.width,
        bounds.height,
        bounds.x,
        bounds.y
    );
    Ok(Value::Null)
}

fn navigate(args: &Value, cx: &mut App) -> Result<Value, String> {
    const CMD: &str = "browser_webview_navigate";
    let request: NavigateRequest = commands::parse(CMD, commands::request(args))?;
    validate_label(&request.label)?;
    validate_navigation_url(&request.url)?;
    let web = require_web(&request.label)?;
    web.read(cx)
        .raw()
        .load_url(&request.url)
        .map_err(|error| format!("{CMD}: navigate failed: {error}"))?;
    Ok(Value::Null)
}

fn evaluate(args: &Value, cx: &mut App) -> Result<Value, String> {
    const CMD: &str = "browser_webview_eval";
    let request: EvalRequest = commands::parse(CMD, commands::request(args))?;
    validate_label(&request.label)?;
    let web = require_web(&request.label)?;
    web.read(cx)
        .evaluate_script(&request.script)
        .map_err(|error| format!("{CMD}: eval failed: {error}"))?;
    Ok(Value::Null)
}

fn reload(args: &Value, cx: &mut App) -> Result<Value, String> {
    const CMD: &str = "browser_webview_reload";
    let request: LabelRequest = commands::parse(CMD, commands::request(args))?;
    validate_label(&request.label)?;
    let web = require_web(&request.label)?;
    web.read(cx)
        .reload()
        .map_err(|error| format!("{CMD}: reload failed: {error}"))?;
    Ok(Value::Null)
}

fn set_bounds(args: &Value, cx: &mut App) -> Result<Value, String> {
    const CMD: &str = "browser_webview_set_bounds";
    let request: BoundsRequest = commands::parse(CMD, commands::request(args))?;
    validate_bounds(request.x, request.y, request.width, request.height)?;
    let mut guard = lock_registry();
    let Some(view) = guard.views.get_mut(&request.label) else {
        return Err(format!("{CMD}: Webview not found: {}", request.label));
    };
    let bounds = BrowserBounds {
        x: request.x as f32,
        y: request.y as f32,
        width: request.width as f32,
        height: request.height as f32,
    };
    let changed = view.bounds != bounds;
    view.bounds = bounds;
    drop(guard);
    if changed {
        // The face prepaint applies the new geometry on the next frame.
        cx.refresh_windows();
    }
    Ok(Value::Null)
}

fn get_url(args: &Value, cx: &mut App) -> Result<Value, String> {
    const CMD: &str = "browser_get_url";
    let request: LabelRequest = commands::parse(CMD, commands::request(args))?;
    let web = require_web(&request.label)?;
    // The committed document URL, like the desktop: empty means the initial
    // document has not committed yet (the panel waits for the native event).
    let live = web.read(cx).url().unwrap_or_default();
    Ok(json!(live))
}

fn capture_preview(args: &Value) -> Result<Value, String> {
    let request: LabelRequest =
        commands::parse("browser_webview_capture_preview", commands::request(args))?;
    validate_label(&request.label)?;
    // The page's preview cache treats this status as "no frame capture": the
    // native view is visible whenever the placeholder would matter.
    Ok(json!({
        "status": "unsupported",
        "reason": "native browser page capture is not available on the gpui webview host"
    }))
}

fn set_agent_target_state(args: &Value) -> Result<Value, String> {
    let request: AgentTargetStateRequest = commands::parse(
        "browser_webview_set_agent_target_state",
        commands::request(args),
    )?;
    validate_label(&request.label)?;
    let mut guard = lock_registry();
    let mut next_seq = guard.next_active_seq;
    {
        let Some(view) = guard.views.get_mut(&request.label) else {
            return Err(format!("Webview not found: {}", request.label));
        };
        view.meta.apply_agent_target_state(
            request.active,
            request.open_request_id.as_deref(),
            &mut next_seq,
        );
    }
    if request.active {
        // Desktop semantics: one active target at a time.
        for (label, view) in guard.views.iter_mut() {
            if label != &request.label {
                view.meta.active = false;
            }
        }
    }
    guard.next_active_seq = next_seq;
    Ok(Value::Null)
}

/// The desktop browser commands. `None` = not this domain; `Some(Err)` =
/// handled failure (the caller logs it and answers the bridge error path).
pub(crate) fn dispatch(cmd: &str, args: &Value, cx: &mut App) -> Option<Result<Value, String>> {
    match cmd {
        "browser_webview_create" => Some(create(args, cx)),
        "browser_webview_navigate" => Some(navigate(args, cx)),
        "browser_webview_eval" => Some(evaluate(args, cx)),
        "browser_webview_reload" => Some(reload(args, cx)),
        "browser_webview_set_bounds" => Some(set_bounds(args, cx)),
        "browser_get_url" => Some(get_url(args, cx)),
        "browser_webview_capture_preview" => Some(capture_preview(args)),
        "browser_webview_set_agent_target_state" => Some(set_agent_target_state(args)),
        _ => None,
    }
}

// ---- Tauri webview-handle plugin methods ---------------------------------

fn label_param(params: &Value) -> Option<&str> {
    params.get("label").and_then(Value::as_str)
}

fn close_browser(label: &str, cx: &mut App) {
    if label == windows::MAIN_LABEL {
        // The main app face is not a closable child; the window close path
        // owns it (window.close / the shell close button).
        tracing::debug!(target: "web_host", "webview_close(main) -> no-op");
        return;
    }
    let removed = lock_registry().views.remove(label);
    let Some(view) = removed else {
        // The page's cleanup races panel unmount; closing an already-closed
        // browser target is the idempotent no-op Tauri's handle path implies.
        return;
    };
    // Dropping the entity releases the native child (the vendored lb-wry
    // teardown registers the adopted GdkWindow so destroying it from this
    // IPC turn no longer aborts GTK; see third_party/lb-wry patch notes).
    drop(view);
    cx.refresh_windows();
    tracing::info!(target: "web_host", "browser webview closed: {label}");
}

fn set_browser_visible(label: &str, visible: bool, cx: &mut App) {
    if label == windows::MAIN_LABEL {
        tracing::debug!(target: "web_host", "webview visibility(main) -> no-op");
        return;
    }
    let web = {
        let mut guard = lock_registry();
        let Some(view) = guard.views.get_mut(label) else {
            return;
        };
        if view.visible == visible {
            return;
        }
        view.visible = visible;
        view.web.clone()
    };
    if let Err(error) = web.read(cx).set_visible(visible) {
        tracing::warn!(target: "web_host", "browser webview visibility failed: {error}");
    }
    cx.refresh_windows();
}

fn focus_browser(label: &str, cx: &mut App) {
    // Raise the hosting window; the page itself receives clicks through the
    // native child window (see the module header for the keyboard gap).
    windows::focus(windows::MAIN_LABEL, cx);
    if label == windows::MAIN_LABEL {
        return;
    }
    if let Some(web) = web_of(label) {
        if let Err(error) = web.read(cx).raw().focus() {
            tracing::debug!(target: "web_host", "browser webview focus failed: {error}");
        }
    }
}

/// Tauri `plugin:webview|*` methods used by the `api/webview` shim.
pub(crate) fn dispatch_method(method: &str, params: &Value, cx: &mut App) -> Option<Value> {
    match method {
        "plugin:webview|get_all_webviews" => Some(webview_infos()),
        "plugin:webview|webview_close" => {
            if let Some(label) = label_param(params) {
                close_browser(label, cx);
            }
            Some(Value::Null)
        }
        "plugin:webview|webview_hide" => {
            if let Some(label) = label_param(params) {
                set_browser_visible(label, false, cx);
            }
            Some(Value::Null)
        }
        "plugin:webview|webview_show" => {
            if let Some(label) = label_param(params) {
                set_browser_visible(label, true, cx);
            }
            Some(Value::Null)
        }
        "plugin:webview|set_webview_focus" => {
            if let Some(label) = label_param(params) {
                focus_browser(label, cx);
            }
            Some(Value::Null)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_must_use_a_browser_prefix() {
        assert!(validate_label("embedded-browser-view-0").is_ok());
        assert!(validate_label("embedded-browser-panel-view-tab-1").is_ok());
        assert!(validate_label("main").is_err());
        assert!(validate_label("embedded-browser-").is_err());
        assert!(validate_label("agent-companion-pet").is_err());
    }

    #[test]
    fn bounds_must_be_finite_and_visible() {
        assert!(validate_bounds(0.0, 0.0, 800.0, 600.0).is_ok());
        assert!(validate_bounds(-10000.0, -10000.0, 1024.0, 768.0).is_ok());
        assert!(validate_bounds(0.0, 0.0, 1.0, 600.0).is_err());
        assert!(validate_bounds(0.0, 0.0, 800.0, 0.0).is_err());
        assert!(validate_bounds(f64::NAN, 0.0, 800.0, 600.0).is_err());
        assert!(validate_bounds(0.0, 0.0, f64::INFINITY, 600.0).is_err());
    }

    #[test]
    fn command_urls_are_limited_to_http_and_https() {
        assert!(validate_navigation_url("https://example.com/").is_ok());
        assert!(validate_navigation_url("http://127.0.0.1:8080/page").is_ok());
        assert!(validate_navigation_url("HTTPS://example.com/").is_ok());
        assert!(validate_navigation_url("file:///etc/passwd").is_err());
        assert!(validate_navigation_url("javascript:alert(1)").is_err());
        assert!(validate_navigation_url("not a url").is_err());
    }

    #[test]
    fn in_page_navigation_keeps_web_schemes_only() {
        assert!(navigation_allowed("https://example.com/next"));
        assert!(navigation_allowed("about:blank"));
        assert!(navigation_allowed("data:text/html,ok"));
        assert!(navigation_allowed("blob:https://example.com/123"));
        assert!(!navigation_allowed("file:///home/user/secret"));
        assert!(!navigation_allowed("custom-app://open"));
        assert!(!navigation_allowed("javascript:void(0)"));
    }

    #[test]
    fn child_events_are_allow_listed() {
        assert!(child_event_allowed("browser-webview-document-ready"));
        assert!(child_event_allowed(
            "browser-inspector-element-selected-embedded-browser-panel-view-3"
        ));
        assert!(child_event_allowed(
            "browser-inspector-cancelled-embedded-browser-panel-view-3"
        ));
        assert!(!child_event_allowed("agentic://session-created"));
        assert!(!child_event_allowed("permission://event"));
    }

    #[test]
    fn child_ipc_messages_only_forward_allow_listed_events() {
        let body = json!({
            "id": "browser-host-event",
            "method": "browser.event.emit",
            "params": {
                "event": "browser-webview-document-ready",
                "payload": { "label": "embedded-browser-view-0", "sequence": 1, "url": "https://example.com" }
            }
        })
        .to_string();
        let (event, payload) = parse_child_event(&body).expect("forwarded");
        assert_eq!(event, "browser-webview-document-ready");
        assert_eq!(payload["sequence"], 1);

        let spoof = json!({
            "method": "browser.event.emit",
            "params": { "event": "agentic://session-created", "payload": {} }
        })
        .to_string();
        assert!(parse_child_event(&spoof).is_none());

        let other_method = json!({
            "method": "browser.something",
            "params": { "event": "browser-webview-document-ready" }
        })
        .to_string();
        assert!(parse_child_event(&other_method).is_none());
        assert!(parse_child_event("not json").is_none());
    }

    #[test]
    fn internals_shim_is_an_iife_with_the_child_label() {
        let script = internals_shim_script("embedded-browser-view-7");
        assert!(script.trim().starts_with("(function ()"));
        assert!(script.trim().ends_with("})();"));
        assert!(script.contains("\"embedded-browser-view-7\""));
        assert!(script.contains("browser.event.emit"));
        assert!(!script.contains("__OPENBITFUN_BROWSER_LABEL__"));
    }

    #[test]
    fn agent_target_state_keeps_one_active_target() {
        let mut next = 0;
        let mut first = BrowserTargetMeta::default();
        let mut second = BrowserTargetMeta::default();
        first.apply_agent_target_state(true, Some("request-a"), &mut next);
        second.apply_agent_target_state(true, Some("request-b"), &mut next);
        assert_eq!(first.last_active_seq, 1);
        assert_eq!(second.last_active_seq, 2);
        second.apply_agent_target_state(false, None, &mut next);
        assert!(!second.active);
        assert_eq!(second.open_request_id.as_deref(), Some("request-b"));
    }

    #[test]
    fn conversation_owned_targets_ignore_late_presentation_callbacks() {
        let mut next = 0;
        let mut meta = BrowserTargetMeta {
            conversation_id: Some("owner".to_string()),
            open_request_id: Some("new-request".to_string()),
            ..BrowserTargetMeta::default()
        };
        meta.apply_agent_target_state(true, Some("old-request"), &mut next);
        assert_eq!(meta.open_request_id.as_deref(), Some("new-request"));

        let mut unscoped = BrowserTargetMeta::default();
        unscoped.apply_agent_target_state(true, Some(" free-request "), &mut next);
        assert_eq!(unscoped.open_request_id.as_deref(), Some("free-request"));
    }

    #[test]
    fn page_load_updates_url_and_clears_the_title() {
        let mut meta = BrowserTargetMeta {
            title: Some("Old title".to_string()),
            ..BrowserTargetMeta::default()
        };
        meta.page_load("started", "https://example.com/next");
        assert_eq!(meta.url, "https://example.com/next");
        assert!(meta.title.is_none());
    }

    #[test]
    fn device_bounds_scale_the_logical_rectangle() {
        use lb_wry::dpi::{PhysicalPosition, PhysicalSize, Position, Size};
        let bounds = BrowserBounds {
            x: 10.0,
            y: 20.0,
            width: 300.0,
            height: 200.0,
        };
        let rect = bounds.device_rect(2.0);
        match rect.position {
            Position::Physical(PhysicalPosition { x, y }) => assert_eq!((x, y), (20, 40)),
            other => panic!("expected physical position, got {other:?}"),
        }
        match rect.size {
            Size::Physical(PhysicalSize { width, height }) => {
                assert_eq!((width, height), (600, 400))
            }
            other => panic!("expected physical size, got {other:?}"),
        }
    }

    #[gpui_kit::test]
    fn plugin_webview_methods_answer_the_handle_contract(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            let infos = dispatch_method("plugin:webview|get_all_webviews", &Value::Null, cx)
                .expect("get_all_webviews is handled");
            let labels: Vec<&str> = infos
                .as_array()
                .expect("webview list")
                .iter()
                .filter_map(|info| info.get("label").and_then(Value::as_str))
                .collect();
            assert_eq!(labels, vec![windows::MAIN_LABEL]);

            // Unknown browser labels keep the handle lifecycle idempotent (the
            // page's cleanup runs after a panel already closed its view).
            for method in [
                "plugin:webview|webview_close",
                "plugin:webview|webview_hide",
                "plugin:webview|webview_show",
                "plugin:webview|set_webview_focus",
            ] {
                assert_eq!(
                    dispatch_method(method, &json!({ "label": "embedded-browser-view-x" }), cx),
                    Some(Value::Null),
                    "{method}"
                );
            }
            // The main face never becomes a closable/hideable child.
            assert_eq!(
                dispatch_method(
                    "plugin:webview|webview_close",
                    &json!({ "label": windows::MAIN_LABEL }),
                    cx
                ),
                Some(Value::Null)
            );
            assert!(dispatch_method("plugin:webview|unknown_method", &Value::Null, cx).is_none());
        });
    }
}
