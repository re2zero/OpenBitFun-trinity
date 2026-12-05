//! r7-webview T8: the web-face event pump.
//!
//! The React face consumes the same projected frontend events the Tauri
//! desktop emits ([`openbitfun_events::project_agentic_frontend_event`]), so
//! the pump ports the desktop delivery pipeline instead of translating the
//! native [`crate::runtime::RuntimeEvent`] vocabulary:
//!
//! - **Delivery**: the neutral `event_subscription_driver`
//!   (`openbitfun_product_commands::event_delivery`) coalesces streamed text
//!   chunks with the desktop's scheduling contract, then each merged event is
//!   recorded into the [`SessionEventJournal`], projected to its stable
//!   frontend name, and stamped with the journal cursor.
//! - **Subscription table**: only events the page registered through
//!   `event.listen` are dispatched into the webview (the
//!   [`crate::web_host::ipc`] registry); unregistered events are dropped, the
//!   same semantics as a Tauri emit without a listener. A page that reloads
//!   re-registers and catches up from the journal (the backfill command
//!   serves the recorded projection once the command domains land, r7 T9).
//! - **Permission events** mirror the neutral seam
//!   (`DesktopRuntimeContext::start_permission_event_forwarding`, r7 T6) with
//!   a lagged receiver rebuilding from the pending snapshot; the web face
//!   carries no peer mailbox to reconcile on stream close.
//!
//! Events cross from the tokio pump tasks into the GPUI main thread through
//! an unbounded hop channel ([`install_hop`]); the webview entity drains and
//! dispatches them (`DtkWebView::dispatch_event` → page `dtk:event`
//! CustomEvents). The pump starts once the embedded runtime reports ready
//! ([`ensure_started`]), so no event is dropped behind a half-assembled
//! runtime.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use openbitfun_agent_runtime::sdk::{
    AgentEventReceiver, PermissionRequestEvent, SessionEventJournal,
};
use openbitfun_core::service::session_projection_store::{
    runtime_event_log_dir, FileSessionProjectionStore,
};
use openbitfun_events::AgenticEvent;
use serde_json::Value;
use tokio::sync::mpsc;

use openbitfun_product_commands::event_delivery::{
    event_subscription_driver, AgenticEventFeed, FeedItem,
};

use crate::runtime::{self, RuntimeHandle};

/// The wire name the desktop emits permission lifecycle events under (the
/// React `AgentAPI::onPermissionRequestEvent` contract).
pub(crate) const PERMISSION_EVENT_NAME: &str = "permission://event";

/// One projected frontend event waiting for the webview dispatch.
pub(crate) type FrontendDelivery = (String, Value);

static HOP_TX: std::sync::OnceLock<mpsc::UnboundedSender<FrontendDelivery>> =
    std::sync::OnceLock::new();
static HOP_RX: std::sync::OnceLock<
    std::sync::Mutex<Option<mpsc::UnboundedReceiver<FrontendDelivery>>>,
> = std::sync::OnceLock::new();
static AGENTIC_PUMP_STARTED: AtomicBool = AtomicBool::new(false);
static PERMISSION_FORWARD_STARTED: AtomicBool = AtomicBool::new(false);
static PERMISSION_FORWARD_REQUESTED: AtomicBool = AtomicBool::new(false);
static JOURNAL: std::sync::OnceLock<Arc<SessionEventJournal>> = std::sync::OnceLock::new();

/// Install the pump→webview hop channel. Called once when the web face
/// mounts; the face entity takes the receiver side ([`take_hop_receiver`]).
pub(crate) fn install_hop(
    tx: mpsc::UnboundedSender<FrontendDelivery>,
    rx: mpsc::UnboundedReceiver<FrontendDelivery>,
) -> bool {
    if HOP_TX.set(tx).is_err() {
        return false;
    }
    HOP_RX.set(std::sync::Mutex::new(Some(rx))).is_ok()
}

/// Install the bootstrap-owned journal before the pump starts (r7 T9): the
/// session application serves `load_session_event_backfill` from the same
/// journal the pump records into, so a reopened page can prove contiguity.
pub(crate) fn install_journal(journal: Arc<SessionEventJournal>) -> bool {
    JOURNAL.set(journal).is_ok()
}

/// Push one host event through the same hop the projected runtime events use
/// (r7 T11: async seam replies such as `host:dialog-result`). The face's
/// dispatch loop applies the page's `event.listen` subscription filter.
pub(crate) fn push_frontend_event(name: &str, payload: Value) -> bool {
    HOP_TX
        .get()
        .map(|tx| tx.send((name.to_string(), payload)).is_ok())
        .unwrap_or(false)
}

/// The web face's terminal event sink (r7 T13): the desktop wire name and the
/// `terminal-core` `{type, payload}` enum, delivered through the face hop.
pub(crate) struct WebTerminalEventSink;

impl openbitfun_product_commands::commands::terminal::TerminalEventSink for WebTerminalEventSink {
    fn emit(&self, event: &openbitfun_core::service::terminal::TerminalEvent) -> bool {
        match serde_json::to_value(event) {
            Ok(payload) => push_frontend_event(
                openbitfun_product_commands::commands::terminal::TERMINAL_EVENT_NAME,
                payload,
            ),
            Err(error) => {
                tracing::error!("Failed to serialize a terminal event: {error}");
                false
            }
        }
    }
}

/// Subscribe the shared terminal session manager and forward every PTY event
/// to the face hop. The first command (or this call) initializes the API. Call
/// from a tokio context (the runtime bootstrap).
pub(crate) fn start_terminal_event_loop(
    state: openbitfun_product_commands::commands::terminal::TerminalCommandState,
) {
    tokio::spawn(async move {
        openbitfun_product_commands::commands::terminal::run_terminal_event_loop(
            &state,
            Arc::new(WebTerminalEventSink),
        )
        .await;
    });
}

/// The `EventEmitter` the shared file watcher (and any future shared service)
/// emits through on this host: every event rides the same hop the projected
/// runtime events use, so the page's `event.listen` subscriptions receive it.
/// Events fired before the face installs its hop are dropped with a log, like
/// every other pre-wire publication.
pub(crate) struct WebFaceEventEmitter;

#[async_trait::async_trait]
impl openbitfun_events::EventEmitter for WebFaceEventEmitter {
    async fn emit(&self, event_name: &str, payload: Value) -> anyhow::Result<()> {
        if !push_frontend_event(event_name, payload) {
            tracing::debug!(
                target: "web_host",
                "Dropping a shared-service event before the face hop is wired: {event_name}"
            );
        }
        Ok(())
    }
}

/// Take the receiver half of the hop channel. One taker: the face drains it.
pub(crate) fn take_hop_receiver() -> Option<mpsc::UnboundedReceiver<FrontendDelivery>> {
    HOP_RX
        .get()?
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
}

/// Start the agentic delivery pump once the embedded runtime is assembled.
/// Idempotent; a failed subscription leaves the pump unstarted so a later
/// call can retry.
pub(crate) fn ensure_started(handle: &RuntimeHandle) {
    if AGENTIC_PUMP_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let receiver = match handle.agent_runtime().subscribe_events() {
        Ok(receiver) => receiver,
        Err(error) => {
            AGENTIC_PUMP_STARTED.store(false, Ordering::Release);
            tracing::error!(
                "Web-face event pump failed to subscribe to runtime events: {}",
                error.into_message()
            );
            return;
        }
    };
    let journal = JOURNAL.get_or_init(build_journal);
    let tx = match HOP_TX.get() {
        Some(tx) => tx.clone(),
        None => {
            AGENTIC_PUMP_STARTED.store(false, Ordering::Release);
            tracing::error!("Web-face event pump started before the face installed its hop");
            return;
        }
    };
    handle.tokio_handle().spawn(async move {
        event_subscription_driver(BroadcastFeed { receiver }, move |event| {
            let journal = journal.clone();
            let tx = tx.clone();
            async move { deliver_frontend_event(&journal, &tx, event).await }
        })
        .await;
    });
    // A page may have asked for permission forwarding before the runtime was
    // ready; honor that now (order-independent start, same semantics).
    if PERMISSION_FORWARD_REQUESTED.load(Ordering::Acquire) {
        if let Err(error) = start_permission_forwarding(handle) {
            tracing::error!("Deferred permission forwarding failed to start: {error}");
        }
    }
    tracing::info!("Web-face event pump attached");
}

/// The frontend asked for permission event forwarding — the desktop
/// `subscribe_permission_requests` command contract. When the runtime is not
/// assembled yet the request is deferred to [`ensure_started`].
pub(crate) fn request_permission_forwarding() -> Result<(), String> {
    match runtime::runtime_handle() {
        Some(handle) => start_permission_forwarding(handle),
        None => {
            PERMISSION_FORWARD_REQUESTED.store(true, Ordering::Release);
            Ok(())
        }
    }
}

/// Forward permission lifecycle events to the hop channel, mirroring the
/// neutral seam's semantics (r7 T6): a lagged receiver cannot be trusted, so
/// it rebuilds from the pending snapshot; the web face has no peer mailbox to
/// reconcile when the stream closes.
fn start_permission_forwarding(handle: &RuntimeHandle) -> Result<(), String> {
    if PERMISSION_FORWARD_STARTED.swap(true, Ordering::AcqRel) {
        return Ok(());
    }
    let mut receiver = match handle.agent_runtime().subscribe_permission_requests() {
        Ok(receiver) => receiver,
        Err(error) => {
            PERMISSION_FORWARD_STARTED.store(false, Ordering::Release);
            return Err(error.into_message());
        }
    };
    let runtime = handle.agent_runtime().clone();
    let tx = match HOP_TX.get() {
        Some(tx) => tx.clone(),
        None => {
            PERMISSION_FORWARD_STARTED.store(false, Ordering::Release);
            return Err("web-face hop channel is not installed".to_string());
        }
    };
    handle.tokio_handle().spawn(async move {
        loop {
            match receiver.recv().await {
                Ok(event) => deliver_permission_event(&tx, &event),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    // Replay what is still pending so the page's mailbox
                    // survives dropped broadcasts.
                    match runtime.pending_permission_requests() {
                        Ok(requests) => {
                            for request in requests {
                                deliver_permission_event(
                                    &tx,
                                    &PermissionRequestEvent::Asked { request },
                                );
                            }
                        }
                        Err(error) => {
                            tracing::error!(
                                "Failed to snapshot pending permissions: {}",
                                error.into_message()
                            );
                        }
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    tracing::info!("Permission request source closed");
                    break;
                }
            }
        }
    });
    tracing::info!("Web-face permission event forwarding attached");
    Ok(())
}

/// Record one merged event and enqueue its projected frontend shape. The
/// journal cursor rides on the payload (`session_event_journal` metadata
/// keys), never replacing a stable product field.
async fn deliver_frontend_event(
    journal: &Arc<SessionEventJournal>,
    tx: &mpsc::UnboundedSender<FrontendDelivery>,
    event: AgenticEvent,
) {
    let cursor = journal.record(&event);
    let Some(projected) = openbitfun_events::project_agentic_frontend_event(event) else {
        tracing::debug!(target: "web_host", "Unhandled AgenticEvent type in web-face delivery");
        return;
    };
    let mut payload = projected.payload;
    if let Some(cursor) = cursor {
        openbitfun_agent_runtime::sdk::attach_session_event_cursor(&mut payload, cursor);
    }
    let _ = tx.send((projected.event_name, payload));
}

/// Serialize one permission lifecycle event onto the desktop wire shape.
fn deliver_permission_event(
    tx: &mpsc::UnboundedSender<FrontendDelivery>,
    event: &PermissionRequestEvent,
) {
    match serde_json::to_value(event) {
        Ok(payload) => {
            let _ = tx.send((PERMISSION_EVENT_NAME.to_string(), payload));
        }
        Err(error) => tracing::error!("Failed to serialize a permission event: {error}"),
    }
}

/// The durable store lives under this shell's isolation root, the same shape
/// the desktop and the CLI peer host use: a Turn that outlives this process
/// is replayable instead of frozen at the last checkpoint. The bootstrap
/// installs the shared journal (r7 T9) before the pump starts; this fallback
/// keeps a pump started without it honest.
fn build_journal() -> Arc<SessionEventJournal> {
    if let Some(journal) = JOURNAL.get() {
        return journal.clone();
    }
    match openbitfun_core::infrastructure::try_get_path_manager_arc() {
        Ok(path_manager) => Arc::new(SessionEventJournal::new().with_store(Arc::new(
            FileSessionProjectionStore::new(runtime_event_log_dir(&path_manager)),
        ))),
        Err(error) => {
            tracing::warn!("Web-face runtime event log disabled: {error}");
            Arc::new(SessionEventJournal::new())
        }
    }
}

/// Feed adapter over the runtime's event broadcast.
struct BroadcastFeed {
    receiver: AgentEventReceiver,
}

#[async_trait]
impl AgenticEventFeed for BroadcastFeed {
    async fn next(&mut self) -> FeedItem {
        match self.receiver.recv().await {
            Ok(envelope) => FeedItem::Event(envelope.event),
            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                FeedItem::Lagged { skipped }
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => FeedItem::Closed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_event_serializes_with_the_desktop_wire_shape() {
        let request = crate::runtime::test_permission_request("req-1");
        let asked = PermissionRequestEvent::Asked {
            request: request.clone(),
        };
        let value = serde_json::to_value(&asked).expect("serializable");
        assert_eq!(value["event"], "asked");
        assert_eq!(value["request"]["requestId"], "req-1");

        // The same serialization the desktop emits; a plain request round
        // trip keeps the pending-list payload identical to the live event.
        let request_value = serde_json::to_value(&request).expect("serializable");
        assert_eq!(request_value["requestId"], "req-1");
    }

    #[test]
    fn hop_channel_round_trips_deliveries() {
        let (tx, rx) = mpsc::unbounded_channel::<FrontendDelivery>();
        assert!(install_hop(tx.clone(), rx));
        // A second install loses the race by contract (the face mounts once).
        let (other_tx, other_rx) = mpsc::unbounded_channel::<FrontendDelivery>();
        assert!(!install_hop(other_tx, other_rx));

        deliver_permission_event(
            &tx,
            &PermissionRequestEvent::Cancelled {
                request_id: "req-9".to_string(),
                reason: "test".to_string(),
            },
        );
        let mut rx = take_hop_receiver().expect("receiver not yet taken");
        let (name, payload) = rx.try_recv().expect("delivered");
        assert_eq!(name, PERMISSION_EVENT_NAME);
        assert_eq!(payload["event"], "cancelled");
        assert_eq!(payload["requestId"], "req-9");

        // r7 T11: host events (async seam replies) ride the same hop; the
        // face's dispatch loop applies the page's subscription filter.
        assert!(push_frontend_event(
            crate::web_host::seams::DIALOG_RESULT_EVENT,
            serde_json::json!({ "token": "t1", "result": "/picked.txt" })
        ));
        let (name, payload) = rx.try_recv().expect("host event delivered");
        assert_eq!(name, crate::web_host::seams::DIALOG_RESULT_EVENT);
        assert_eq!(payload["token"], "t1");
    }
}
