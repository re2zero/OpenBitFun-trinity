//! r7-webview T19: the MiniApp Web agent surface host for the GPUI face.
//!
//! Desktop parity port of `src/apps/desktop/src/miniapp_web_host.rs`: the DOM
//! lives inside the product webview, so this host owns transport only —
//! request correlation, surface readiness and timeouts — while the session
//! registry, target handles and method whitelist stay in
//! `openbitfun_core::agentic::tools::miniapp_surface`.
//!
//! The web face has no independent MiniApp Shell windows, so `open` always
//! asks the page for its in-product tab surface; a published desktop app is not
//! launched (that adapter needs the Shell executable and the desktop launcher).
//! Requests ride the same `agentic://miniapp-web-request` event name and the
//! page answers through `report_miniapp_web_result`, byte-for-byte the desktop
//! protocol.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use openbitfun_core::agentic::tools::miniapp_surface::{
    set_miniapp_web_host, MiniAppWebCommand, MiniAppWebHost, MiniAppWebOpenRequest,
};
use openbitfun_product_domains::miniapp::web_surface::{
    MiniAppWebAppSummary, MiniAppWebErrorCode, MiniAppWebSurfaceInfo,
    MINIAPP_WEB_BRIDGE_TIMEOUT_MS, MINIAPP_WEB_MAX_APPS, MINIAPP_WEB_MAX_DESCRIPTION_CHARS,
};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::oneshot;

const MINIAPP_WEB_REQUEST_EVENT: &str = "agentic://miniapp-web-request";

/// Opening may have to create a tab, mount the frame, and wait for the first
/// render, so it is the slowest request on this surface.
const OPEN_TIMEOUT: Duration = Duration::from_secs(90);
/// One DOM action against an already-mounted frame.
const EXECUTE_TIMEOUT: Duration = Duration::from_secs(30);
/// A bridge round trip is bounded by the MiniApp, not by us: give it one DOM
/// action plus the contract timeout and slack, so the surface can report
/// `BRIDGE_TIMEOUT` itself instead of losing the race to our transport.
const BRIDGE_TIMEOUT: Duration = EXECUTE_TIMEOUT.saturating_add(Duration::from_millis(
    MINIAPP_WEB_BRIDGE_TIMEOUT_MS + 10_000,
));

type PendingResponse = oneshot::Sender<Result<Value, String>>;

static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);
static SURFACE_READY: AtomicBool = AtomicBool::new(false);
static PENDING_RESPONSES: OnceLock<Mutex<HashMap<String, PendingResponse>>> = OnceLock::new();

fn pending_responses() -> &'static Mutex<HashMap<String, PendingResponse>> {
    PENDING_RESPONSES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lock_pending_responses() -> std::sync::MutexGuard<'static, HashMap<String, PendingResponse>> {
    pending_responses()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Fail every waiting caller. Used when the surface detaches so a turn never
/// blocks on a listener that is gone.
fn fail_pending(message: &str) {
    let pending = std::mem::take(&mut *lock_pending_responses());
    for (_, sender) in pending {
        let _ = sender.send(Err(message.to_string()));
    }
}

async fn dispatch_surface_request(
    action: &str,
    payload: Value,
    timeout: Duration,
    purpose: &str,
) -> Result<Value, String> {
    if !SURFACE_READY.load(Ordering::Acquire) {
        return Err(format!(
            "{}: the Web UI MiniApp surface listener is not attached",
            MiniAppWebErrorCode::SurfaceUnavailable.as_str()
        ));
    }
    let request_id = format!(
        "miniapp-web-{}-{}",
        std::process::id(),
        NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed)
    );
    let expires_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(u64::MAX)
        .saturating_add(timeout.as_millis() as u64);
    let (sender, receiver) = oneshot::channel();
    lock_pending_responses().insert(request_id.clone(), sender);

    let mut payload = match payload {
        Value::Object(map) => map,
        _ => {
            lock_pending_responses().remove(&request_id);
            return Err(format!(
                "{}: MiniApp surface request payload was not an object",
                MiniAppWebErrorCode::InvalidParams.as_str()
            ));
        }
    };
    payload.insert("requestId".to_string(), Value::String(request_id.clone()));
    payload.insert("action".to_string(), Value::String(action.to_string()));
    payload.insert("expiresAt".to_string(), json!(expires_at));

    if !super::event_pump::push_frontend_event(MINIAPP_WEB_REQUEST_EVENT, Value::Object(payload)) {
        lock_pending_responses().remove(&request_id);
        return Err(format!(
            "{}: failed to deliver the MiniApp surface request",
            MiniAppWebErrorCode::HostError.as_str()
        ));
    }

    receive_surface_result(&request_id, receiver, timeout, purpose).await
}

async fn receive_surface_result(
    request_id: &str,
    receiver: oneshot::Receiver<Result<Value, String>>,
    timeout: Duration,
    purpose: &str,
) -> Result<Value, String> {
    match tokio::time::timeout(timeout, receiver).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err(format!(
            "{}: MiniApp surface response channel closed",
            MiniAppWebErrorCode::HostError.as_str()
        )),
        Err(_) => {
            lock_pending_responses().remove(request_id);
            // One slow action does not detach the listener. Readiness follows
            // explicit surface lifecycle reports, so a timeout remains retryable.
            Err(format!(
                "{}: the Web UI MiniApp surface did not {purpose} in time",
                MiniAppWebErrorCode::Timeout.as_str()
            ))
        }
    }
}

struct WebMiniAppWebHost;

#[async_trait::async_trait]
impl MiniAppWebHost for WebMiniAppWebHost {
    async fn open(&self, request: MiniAppWebOpenRequest) -> Result<MiniAppWebSurfaceInfo, String> {
        // Reject an unknown app before involving the UI, and tell the surface
        // which runtime profile the app is installed with so it can report
        // capabilities honestly instead of guessing from the frame alone.
        let manager =
            openbitfun_core::miniapp::try_get_global_miniapp_manager().ok_or_else(|| {
                format!(
                    "{}: the MiniApp manager is not running in this process",
                    MiniAppWebErrorCode::SurfaceUnavailable.as_str()
                )
            })?;
        let meta = manager
            .get_meta(&request.app_id)
            .await
            .map_err(|error| format!("{}: {error}", MiniAppWebErrorCode::UnknownApp.as_str()))?;
        let strict_runtime = manager.uses_market_strict_runtime(&request.app_id).await;

        let result = dispatch_surface_request(
            "open",
            json!({
                "appId": request.app_id,
                "name": meta.name,
                "strictRuntime": strict_runtime,
            }),
            OPEN_TIMEOUT,
            "open the MiniApp surface",
        )
        .await?;

        let mut surface: MiniAppWebSurfaceInfo =
            serde_json::from_value(result).map_err(|error| {
                format!(
                    "{}: unreadable surface description: {error}",
                    MiniAppWebErrorCode::HostError.as_str()
                )
            })?;
        // The app id and runtime profile are host facts; never let a surface
        // response retarget the session to another app.
        surface.app_id = request.app_id;
        surface.strict_runtime = strict_runtime;
        Ok(surface)
    }

    async fn execute(&self, command: MiniAppWebCommand) -> Result<Value, String> {
        let timeout = if command.method.starts_with("bridge_") {
            BRIDGE_TIMEOUT
        } else {
            EXECUTE_TIMEOUT
        };
        dispatch_surface_request(
            "execute",
            json!({ "command": command }),
            timeout,
            "complete the MiniApp surface action",
        )
        .await
    }

    /// Discovery reads installed metadata only: no UI round trip, no host paths.
    /// A failure stays a failure, because an empty list would tell the Agent that
    /// nothing is installed.
    async fn list_apps(&self) -> Result<Vec<MiniAppWebAppSummary>, String> {
        let manager =
            openbitfun_core::miniapp::try_get_global_miniapp_manager().ok_or_else(|| {
                format!(
                    "{}: the MiniApp manager is not running in this process",
                    MiniAppWebErrorCode::SurfaceUnavailable.as_str()
                )
            })?;
        let metas = manager
            .list()
            .await
            .map_err(|error| format!("{}: {error}", MiniAppWebErrorCode::HostError.as_str()))?;
        let mut apps = metas
            .into_iter()
            .map(|meta| {
                let strict_runtime = matches!(
                    meta.runtime_profile,
                    openbitfun_product_domains::miniapp::types::MiniAppRuntimeProfile::MarketStrict
                );
                MiniAppWebAppSummary {
                    app_id: meta.id,
                    name: meta.name,
                    description: meta
                        .description
                        .chars()
                        .take(MINIAPP_WEB_MAX_DESCRIPTION_CHARS)
                        .collect(),
                    version: meta.version,
                    updated_at: meta.updated_at,
                    strict_runtime,
                }
            })
            .collect::<Vec<_>>();
        // Most recently updated first: the app the user was just working on is
        // the one they usually name.
        apps.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.name.cmp(&b.name))
        });
        apps.truncate(MINIAPP_WEB_MAX_APPS);
        Ok(apps)
    }
}

/// Install the web-face surface host. Safe to call once during bootstrap.
pub(crate) fn install() {
    set_miniapp_web_host(Arc::new(WebMiniAppWebHost));
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct MiniAppWebSurfaceReadyRequest {
    pub(crate) ready: bool,
}

/// Attach or detach the Web UI MiniApp surface listener.
pub(crate) fn mark_miniapp_web_surface_ready(request: Option<MiniAppWebSurfaceReadyRequest>) {
    let ready = request.map(|request| request.ready).unwrap_or(false);
    SURFACE_READY.store(ready, Ordering::Release);
    if !ready {
        fail_pending(&format!(
            "{}: the Web UI MiniApp surface detached",
            MiniAppWebErrorCode::SurfaceUnavailable.as_str()
        ));
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReportMiniAppWebResultRequest {
    request_id: String,
    success: bool,
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    error: Option<String>,
}

/// Return a MiniApp surface result to the waiting Agent call.
pub(crate) fn report_miniapp_web_result(
    request: ReportMiniAppWebResultRequest,
) -> Result<(), String> {
    let sender = lock_pending_responses()
        .remove(&request.request_id)
        .ok_or_else(|| "MiniApp surface request is no longer pending".to_string())?;
    let result = if request.success {
        Ok(request.result.unwrap_or(Value::Null))
    } else {
        Err(request
            .error
            .filter(|message| !message.trim().is_empty())
            .unwrap_or_else(|| {
                format!(
                    "{}: the MiniApp surface action failed",
                    MiniAppWebErrorCode::HostError.as_str()
                )
            }))
    };
    sender
        .send(result)
        .map_err(|_| "MiniApp surface request receiver is no longer available".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_action_timeout_does_not_detach_the_surface() {
        SURFACE_READY.store(true, Ordering::Release);
        let (sender, receiver) = oneshot::channel();
        lock_pending_responses().insert("timeout-test".into(), sender);
        let result =
            receive_surface_result("timeout-test", receiver, Duration::from_millis(1), "answer")
                .await;
        assert!(result.unwrap_err().starts_with("TIMEOUT:"));
        assert!(SURFACE_READY.load(Ordering::Acquire));
        assert!(!lock_pending_responses().contains_key("timeout-test"));
        let (sender, receiver) = oneshot::channel();
        sender.send(Ok(json!({"retried": true}))).unwrap();
        assert_eq!(
            receive_surface_result("retry-test", receiver, EXECUTE_TIMEOUT, "answer")
                .await
                .unwrap(),
            json!({"retried": true})
        );
        // Detaching the page listener fails every pending caller once; these
        // statics are process-global, so the readiness lifecycle stays in this
        // one test and never races a parallel sibling.
        let (sender, receiver) = oneshot::channel();
        lock_pending_responses().insert("detach-test".into(), sender);
        mark_miniapp_web_surface_ready(Some(MiniAppWebSurfaceReadyRequest { ready: false }));
        let error = receiver.await.unwrap().unwrap_err();
        assert!(error.contains("surface detached"));
        assert!(!lock_pending_responses().contains_key("detach-test"));
        SURFACE_READY.store(false, Ordering::Release);
    }
}
