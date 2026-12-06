//! Neutral desktop-shell account runtime for Remote Connect.
//!
//! Owns the shared account context and its transition protocol, the
//! per-route device-routing state, and the account Relay event loop. Host
//! shells (Tauri desktop, gpui shell) install an [`AccountRuntimeEventSink`]
//! at startup: UI events and host-glued behaviors (peer controller
//! registries, dialog submission, local command dispatch, LAN relay
//! teardown) route through the sink, so this runtime stays free of any
//! host-specific API.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::agentic::tools::account_login_capability::set_account_login_available;
use crate::service::filesystem::upload::retire_account_uploads;
use crate::service::remote_connect::account::{
    error_indicates_expired_token, validate_relay_base_url, RoutingIntent, DEVICE_KIND_DESKTOP,
};
use crate::service::remote_connect::device;
use crate::service::remote_connect::host_stream::HostStreamNotifier;
use crate::service::remote_connect::relay_client::RELAY_INBOUND_IDLE_TIMEOUT;
use crate::service::remote_connect::remote_server::RemoteCommand;
use crate::service::remote_connect::{
    bot, session_store, AccountClient, AccountSession, DeviceIdentity, RemoteConnectService,
};
use openbitfun_services_integrations::account_identity::AccountIdentityClient;
use openbitfun_services_integrations::remote_connect::RemoteControlClient;

/// Online account device entries as published by the Relay.
pub use crate::service::remote_connect::relay_client::DevicePresenceEntry as OnlineDeviceInfo;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayRoute {
    #[serde(rename = "openbitfun_server")]
    Official,
    Lan,
}

struct RouteRuntime {
    service: Arc<RwLock<Option<RemoteConnectService>>>,
    state: std::sync::Mutex<DeviceRoutingState>,
    lifecycle: tokio::sync::RwLock<()>,
    cancellation: tokio::sync::watch::Sender<u64>,
    // The official route retains its existing account transition owner. These
    // fields belong only to the transient LAN session, never to shared identity.
    context: RwLock<Option<AccountContextState>>,
    generation: AtomicU64,
    operation: tokio::sync::Mutex<()>,
}

impl Default for RouteRuntime {
    fn default() -> Self {
        Self {
            service: Arc::new(RwLock::new(None)),
            state: std::sync::Mutex::new(DeviceRoutingState::default()),
            lifecycle: tokio::sync::RwLock::new(()),
            cancellation: tokio::sync::watch::channel(0).0,
            context: RwLock::new(None),
            generation: AtomicU64::new(1),
            operation: tokio::sync::Mutex::new(()),
        }
    }
}

impl RelayRoute {
    pub const ALL: [Self; 2] = [Self::Official, Self::Lan];

    fn runtime(self) -> &'static RouteRuntime {
        static OFFICIAL: OnceLock<RouteRuntime> = OnceLock::new();
        static LAN: OnceLock<RouteRuntime> = OnceLock::new();
        match self {
            Self::Official => &OFFICIAL,
            Self::Lan => &LAN,
        }
        .get_or_init(RouteRuntime::default)
    }

    pub fn service(self) -> &'static Arc<RwLock<Option<RemoteConnectService>>> {
        &self.runtime().service
    }

    pub fn state(self) -> &'static std::sync::Mutex<DeviceRoutingState> {
        &self.runtime().state
    }

    pub fn lifecycle(self) -> &'static tokio::sync::RwLock<()> {
        &self.runtime().lifecycle
    }

    pub fn cancellation(self) -> &'static tokio::sync::watch::Sender<u64> {
        &self.runtime().cancellation
    }

    pub fn cancel(self) {
        self.cancellation()
            .send_modify(|epoch| *epoch = epoch.wrapping_add(1));
    }

    pub fn generation(self) -> u64 {
        match self {
            Self::Official => account_context_generation(),
            Self::Lan => self.runtime().generation.load(Ordering::Acquire),
        }
    }

    pub fn is_current(self, generation: u64) -> bool {
        match self {
            Self::Official => account_context_is_current(generation),
            Self::Lan => self.generation() == generation,
        }
    }

    pub async fn lock_operation(
        self,
        generation: u64,
    ) -> Result<tokio::sync::MutexGuard<'static, ()>, String> {
        let guard = match self {
            Self::Official => ACCOUNT_OPERATION_LOCK.lock().await,
            Self::Lan => self.runtime().operation.lock().await,
        };
        if !self.is_current(generation) {
            return Err("account context changed".into());
        }
        Ok(guard)
    }

    pub async fn context(self, generation: u64) -> Result<(AccountSession, String), String> {
        if self == Self::Official {
            return read_account_context_for_generation(generation).await;
        }
        let context = self.runtime().context.read().await.clone();
        if !self.is_current(generation) {
            return Err("account context changed".into());
        }
        context
            .map(|context| (context.session, context.relay_url))
            .ok_or_else(|| "LAN Relay is not connected".into())
    }

    pub async fn matches(self, generation: u64, token: &str) -> bool {
        self.context(generation)
            .await
            .is_ok_and(|(session, _)| session.token == token)
            && self.is_current(generation)
    }

    /// Caller holds the account transition boundary and LAN start/stop owner.
    pub async fn replace_lan_context(
        context: Option<AccountContextState>,
    ) -> Option<AccountContextState> {
        let runtime = Self::Lan.runtime();
        runtime.generation.fetch_add(1, Ordering::AcqRel);
        Self::Lan.cancel();
        let _operation = runtime.operation.lock().await;
        std::mem::replace(&mut *runtime.context.write().await, context)
    }
}

/// Session and relay URL must move together. Keeping them behind one lock
/// prevents a request from observing a token from one login and the URL from
/// another while an account transition is in progress.
#[derive(Clone)]
pub struct AccountContextState {
    pub session: AccountSession,
    pub relay_url: String,
}

static ACCOUNT_CONTEXT: OnceLock<Arc<RwLock<Option<AccountContextState>>>> = OnceLock::new();

/// Serializes credential-bearing operations against login/logout transitions.
static ACCOUNT_OPERATION_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// Serializes credential verification attempts without hiding or disconnecting
/// the currently active account. A successful candidate acquires the account
/// transition guard only after all login-time network requests complete.
pub static ACCOUNT_LOGIN_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
pub static ACCOUNT_CONTEXT_TRANSITION_LOCK: tokio::sync::Mutex<()> =
    tokio::sync::Mutex::const_new(());
/// Serializes connection entry point changes and explicit disconnection.
pub static RELAY_START_STOP_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
pub static ACCOUNT_TRANSITION_BOUNDARY_LOCK: tokio::sync::Mutex<()> =
    tokio::sync::Mutex::const_new(());
pub static ACCOUNT_CONTEXT_GENERATION: AtomicU64 = AtomicU64::new(1);
pub static ACCOUNT_CONTEXT_TRANSITIONS: AtomicUsize = AtomicUsize::new(0);

/// Device-routing effects take a read lease; connection replacement and
/// teardown take the write lease. Together with `DeviceRoutingOwner`, this
/// prevents a retiring event loop from dispatching through a newer socket.
static DEVICE_ROUTING_CONNECTION_ID: AtomicU64 = AtomicU64::new(0);

/// RPC memory admission belongs to the shared relay transport. Account
/// transitions cancel pending host futures before waiting for routing leases.
fn device_rpc_cancellation() -> &'static tokio::sync::watch::Sender<u64> {
    RelayRoute::Official.cancellation()
}

fn cancel_pending_device_rpcs() {
    device_rpc_cancellation().send_modify(|epoch| *epoch = epoch.wrapping_add(1));
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeviceRoutingOwner {
    pub route: RelayRoute,
    pub account_generation: u64,
    pub account_token: String,
    pub connection_id: u64,
    pub service_connection_id: u64,
}

#[derive(Default)]
pub struct DeviceRoutingState {
    pub owner: Option<DeviceRoutingOwner>,
    pub online_devices: Vec<OnlineDeviceInfo>,
    /// Account-auth QR clients use HTTP device RPC instead of the QR room.
    /// A successful control heartbeat proves that a client reached this host.
    pub control_ping_generation: u64,
    pub control_clients: std::collections::BTreeMap<String, (String, std::time::Instant)>,
    pub last_unidentified_control_ping: Option<std::time::Instant>,
}

pub fn account_context_generation() -> u64 {
    ACCOUNT_CONTEXT_GENERATION.load(Ordering::Acquire)
}

pub fn account_context_is_current(generation: u64) -> bool {
    ACCOUNT_CONTEXT_TRANSITIONS.load(Ordering::Acquire) == 0
        && account_context_generation() == generation
}

pub struct AccountContextTransitionPermit;

impl AccountContextTransitionPermit {
    pub fn begin() -> Self {
        ACCOUNT_CONTEXT_TRANSITIONS.fetch_add(1, Ordering::AcqRel);
        ACCOUNT_CONTEXT_GENERATION.fetch_add(1, Ordering::AcqRel);
        cancel_pending_device_rpcs();
        clear_session_subscriptions();
        Self
    }
}

impl Drop for AccountContextTransitionPermit {
    fn drop(&mut self) {
        // Invalidate work queued during the transition before making the newly
        // installed (or cleared) account context discoverable.
        ACCOUNT_CONTEXT_GENERATION.fetch_add(1, Ordering::AcqRel);
        ACCOUNT_CONTEXT_TRANSITIONS.fetch_sub(1, Ordering::AcqRel);
    }
}

pub struct AccountContextTransitionGuard {
    pub operation_guard: Option<tokio::sync::MutexGuard<'static, ()>>,
    pub transition: Option<AccountContextTransitionPermit>,
    pub transition_guard: Option<tokio::sync::MutexGuard<'static, ()>>,
}

impl AccountContextTransitionGuard {
    /// Make the committed context observable while retaining the transition
    /// mutex. Login-state listeners can now probe `account_status`, while a
    /// competing logout or replacement remains blocked until publication ends.
    pub fn make_context_observable(&mut self) {
        drop(self.operation_guard.take());
        drop(self.transition.take());
    }
}

impl Drop for AccountContextTransitionGuard {
    fn drop(&mut self) {
        // Release the operation lock before reopening context discovery. A
        // queued operation that wins this handoff still fails on the gate.
        drop(self.operation_guard.take());
        drop(self.transition.take());
        drop(self.transition_guard.take());
    }
}

pub async fn lock_account_operation(
    generation: u64,
) -> Result<tokio::sync::MutexGuard<'static, ()>, String> {
    let guard = ACCOUNT_OPERATION_LOCK.lock().await;
    if !account_context_is_current(generation) {
        return Err("account context changed".to_string());
    }
    Ok(guard)
}

pub async fn begin_account_transition() -> AccountContextTransitionGuard {
    // Serialize transition creation so a stale invalidation can re-check its
    // generation before it makes the current account undiscoverable.
    let transition_guard = ACCOUNT_CONTEXT_TRANSITION_LOCK.lock().await;
    let transition = AccountContextTransitionPermit::begin();
    let operation_guard = ACCOUNT_OPERATION_LOCK.lock().await;
    AccountContextTransitionGuard {
        operation_guard: Some(operation_guard),
        transition: Some(transition),
        transition_guard: Some(transition_guard),
    }
}

pub async fn begin_account_transition_if_current(
    expected_generation: u64,
) -> Option<AccountContextTransitionGuard> {
    let transition_guard = ACCOUNT_CONTEXT_TRANSITION_LOCK.lock().await;
    if !account_context_is_current(expected_generation) {
        return None;
    }
    let transition = AccountContextTransitionPermit::begin();
    let operation_guard = ACCOUNT_OPERATION_LOCK.lock().await;
    Some(AccountContextTransitionGuard {
        operation_guard: Some(operation_guard),
        transition: Some(transition),
        transition_guard: Some(transition_guard),
    })
}

pub static SESSION_SUBSCRIPTIONS: OnceLock<
    std::sync::Mutex<
        std::collections::HashMap<
            String,
            crate::service::remote_connect::host_stream_subscriber::HostStreamSubscriber,
        >,
    >,
> = OnceLock::new();

fn clear_session_subscriptions() {
    if let Some(subscriptions) = SESSION_SUBSCRIPTIONS.get() {
        if let Ok(mut subscriptions) = subscriptions.lock() {
            subscriptions.clear();
        }
    }
}

/// Host shell integration seam for the account runtime.
///
/// A host installs one implementation at startup with
/// [`install_account_runtime_sink`]. UI events emitted by the runtime and
/// route controller teardowns route through it. Every method except
/// [`AccountRuntimeEventSink::emit_account_event`] and
/// [`AccountRuntimeEventSink::disconnect_route_controllers`] has a default
/// implementation that logs and ignores, so a minimal host only supplies
/// those two.
#[async_trait::async_trait]
pub trait AccountRuntimeEventSink: Send + Sync {
    /// Deliver an account runtime event to the host UI surface.
    fn emit_account_event(&self, event: &str, payload: serde_json::Value);

    /// Peer-device controller registries drop their delivery targets for this
    /// route. Pending permission requests are kept: a relay blip or routing
    /// restart is presence loss, and a re-attaching controller restores them
    /// from the interaction mailbox.
    fn disconnect_route_controllers(&self, route: RelayRoute, reason: &'static str);

    /// Stop the desktop LAN Relay route (relay_routes::stop_lan), revoking the
    /// transient LAN credential and its embedded server.
    async fn stop_lan(&self) {
        log::debug!("LAN Relay stop is not available on this host");
    }

    /// Host stream hint notifier for one route (desktop:
    /// DesktopHostStreamNotifier, which fan-outs the hint as an encrypted
    /// DeviceEvent to the subscribed controller).
    fn host_stream_notifier(
        &self,
        route: RelayRoute,
    ) -> Arc<dyn crate::service::remote_connect::host_stream::HostStreamNotifier> {
        let _ = route;
        Arc::new(IdleHostStreamNotifier)
    }

    /// Peer-host controller registries drop delivery targets for devices that
    /// dropped off presence (desktop: peer_host_invoke::retain_online_controllers).
    fn retain_online_controllers(&self, route: RelayRoute, online_ids: &HashSet<String>) {
        let _ = (route, online_ids);
    }

    /// Submit a turn received from a peer device to the host dialog scheduler
    /// (desktop: the global DIALOG_SCHEDULER with the resolved local workspace
    /// path). Returns true when the caller must skip the trailing routing-owner
    /// check and continue the event loop immediately (desktop: rejected
    /// workspace_path).
    async fn handle_execute_on_device(
        &self,
        session_id: Option<String>,
        content: String,
        agent_type: Option<String>,
        workspace_path: Option<String>,
    ) -> bool {
        let _ = (session_id, content, agent_type, workspace_path);
        log::debug!("ExecuteOnDevice ignored: this host has no dialog scheduler");
        false
    }

    /// Execute a non-host-stream RemoteCommand locally for an RPC request from
    /// another device (desktop: execute_local_remote_command over the dispatch
    /// and peer-host bridges). The reply travels back through the relay.
    async fn dispatch_local_remote_command(
        &self,
        command: &RemoteCommand,
        route: RelayRoute,
        source_device_id: &str,
    ) -> anyhow::Result<serde_json::Value> {
        let _ = (command, route, source_device_id);
        Err(anyhow::anyhow!(
            "local remote-command execution is not available on this host"
        ))
    }
}

struct IdleHostStreamNotifier;

impl HostStreamNotifier for IdleHostStreamNotifier {
    fn notify(&self, target_device_id: &str, payload: serde_json::Value) {
        log::debug!("Host stream hint dropped (no host notifier): target={target_device_id}");
        let _ = payload;
    }
}

/// No-op fallback for hosts that have not installed a sink. Emit failures and
/// controller teardowns are logged at debug so a minimal shell stays quiet.
struct NoopAccountRuntimeSink;

impl AccountRuntimeEventSink for NoopAccountRuntimeSink {
    fn emit_account_event(&self, event: &str, payload: serde_json::Value) {
        log::debug!("Account runtime event dropped (no host sink installed): {event}");
        let _ = payload;
    }

    fn disconnect_route_controllers(&self, route: RelayRoute, reason: &'static str) {
        log::debug!(
            "Peer controller delivery targets left in place (no host sink installed): route={route:?}, reason={reason}"
        );
    }
}

static ACCOUNT_RUNTIME_SINK: OnceLock<Arc<dyn AccountRuntimeEventSink>> = OnceLock::new();
static FALLBACK_ACCOUNT_RUNTIME_SINK: OnceLock<Arc<dyn AccountRuntimeEventSink>> = OnceLock::new();

/// Install the host shell glue for the account runtime. Called once during
/// host startup, before any account runtime use.
pub fn install_account_runtime_sink(sink: Arc<dyn AccountRuntimeEventSink>) {
    let _ = ACCOUNT_RUNTIME_SINK.set(sink);
}

fn account_runtime_sink() -> &'static Arc<dyn AccountRuntimeEventSink> {
    ACCOUNT_RUNTIME_SINK.get().unwrap_or_else(|| {
        FALLBACK_ACCOUNT_RUNTIME_SINK.get_or_init(|| Arc::new(NoopAccountRuntimeSink))
    })
}

/// Forward an account runtime event to the installed host sink.
pub fn emit_account_event(event: &str, payload: serde_json::Value) {
    account_runtime_sink().emit_account_event(event, payload);
}

/// Payload key carrying the device that produced a re-emitted Peer DeviceEvent.
///
/// The controller re-emits peer events under their original event name so the
/// existing listeners keep working, which means a controller that is also
/// running its own local work would otherwise see two indistinguishable
/// streams on one bus. The frontend routes on this key and delivers an event
/// only to the device surface it belongs to. Keep in sync with
/// `src/web-ui/src/infrastructure/peer-device/deviceSurfaceRouting.ts`.
pub const PEER_EVENT_SOURCE_KEY: &str = "__openbitfunSourceDeviceId";

/// Wrapper key used when a peer payload is not a JSON object and therefore
/// cannot carry `PEER_EVENT_SOURCE_KEY` inline.
pub const PEER_EVENT_WRAPPED_PAYLOAD_KEY: &str = "__openbitfunSourcePayload";

/// Tag a peer-originated event payload with the device that produced it.
pub fn tag_peer_event_source(
    payload: serde_json::Value,
    source_device_id: &str,
) -> serde_json::Value {
    let source = serde_json::Value::String(source_device_id.to_string());
    match payload {
        serde_json::Value::Object(mut map) => {
            map.insert(PEER_EVENT_SOURCE_KEY.to_string(), source);
            serde_json::Value::Object(map)
        }
        other => {
            let mut map = serde_json::Map::new();
            map.insert(PEER_EVENT_SOURCE_KEY.to_string(), source);
            map.insert(PEER_EVENT_WRAPPED_PAYLOAD_KEY.to_string(), other);
            serde_json::Value::Object(map)
        }
    }
}

fn emit_device_presence(devices: &[OnlineDeviceInfo], controller_only: bool) {
    let payload = serde_json::json!({ "devices": devices, "controllerOnly": controller_only });
    emit_account_event("account://device-presence", payload);
}

/// Drop the route's controller delivery targets. Pending permission requests
/// are kept: a relay blip or routing restart is presence loss, and a
/// re-attaching controller restores them from the interaction mailbox.
async fn disconnect_route_controllers(route: RelayRoute, reason: &'static str) {
    account_runtime_sink().disconnect_route_controllers(route, reason);
    if route == RelayRoute::Official {
        emit_device_presence(&[], false);
    }
}

/// Retire the active routing owner before touching the shared service. The
/// lifecycle write lease ensures no retiring event handler can cross this
/// boundary and dispatch through a subsequently installed connection.
pub async fn stop_and_clear_device_routing(reason: &'static str) {
    stop_route_device_routing(RelayRoute::Official, reason).await;
}

pub async fn stop_route_device_routing(route: RelayRoute, reason: &'static str) {
    if route == RelayRoute::Official {
        ROUTING_INTENT.cancel();
    }
    route.cancel();
    let _lifecycle = route.lifecycle().write().await;
    clear_device_routing_state_on_route(route);
    if let Some(service) = route.service().read().await.as_ref() {
        service.stop_device_connection().await;
    }
    disconnect_route_controllers(route, reason).await;
}

pub async fn finish_device_routing_event_loop(owner: &DeviceRoutingOwner) {
    let current = with_route_state(owner.route, |state| {
        if state.owner.as_ref() != Some(owner) {
            return false;
        }
        owner.route.cancel();
        true
    });
    if !current {
        return;
    }
    let _lifecycle = owner.route.lifecycle().write().await;
    if !clear_device_routing_if_owner(owner) {
        return;
    }
    disconnect_route_controllers(owner.route, "Peer device-routing stream closed").await;
}

/// Host streams served to controllers while this device's routing is alive.
pub async fn route_host_stream_hub(
    route: RelayRoute,
) -> Option<Arc<crate::service::remote_connect::host_stream::HostStreamHub>> {
    let service = route.service().read().await;
    match service.as_ref() {
        Some(service) => service.host_stream_hub().await,
        None => None,
    }
}

pub async fn host_stream_hubs(
) -> Vec<Arc<crate::service::remote_connect::host_stream::HostStreamHub>> {
    let mut hubs = Vec::new();
    for route in RelayRoute::ALL {
        if let Some(hub) = route_host_stream_hub(route).await {
            hubs.push(hub);
        }
    }
    hubs
}

pub async fn send_device_message_with_routing_lease(
    owner: &DeviceRoutingOwner,
    target_device_id: &str,
    correlation_id: &str,
    encrypted_data: &str,
    nonce: &str,
    before_send: impl Fn() -> anyhow::Result<()>,
) -> Result<(), String> {
    if !device_routing_owner_is_current(owner).await {
        return Err("device routing changed".to_string());
    }
    let holder = owner.route.service().read().await;
    if !device_routing_owner_is_current(owner).await {
        return Err("device routing changed".to_string());
    }
    let service = holder
        .as_ref()
        .ok_or_else(|| "remote connect service not initialized".to_string())?;
    let sent = service
        .send_device_message_if_connection_guarded(
            owner.service_connection_id,
            target_device_id,
            correlation_id,
            encrypted_data,
            nonce,
            before_send,
        )
        .await
        .map_err(|error| error.to_string())?;
    if !sent || !device_routing_owner_is_current(owner).await {
        return Err("device routing changed".to_string());
    }
    Ok(())
}

/// Encrypt and send an RPC response (or error) back to the HTTP caller via relay.
pub async fn send_rpc_envelope(
    owner: &DeviceRoutingOwner,
    session: &AccountSession,
    source_device_id: &str,
    correlation_id: &str,
    accepts_zstd: bool,
    resp_value: serde_json::Value,
) -> bool {
    if !device_routing_owner_is_current(owner).await {
        return false;
    }
    let resp_json = match serde_json::to_string(&resp_value) {
        Ok(s) => s,
        Err(e) => {
            log::warn!("RPC: serialize response failed: {e}");
            serde_json::json!({
                "resp": "error",
                "message": format!("failed to serialize RPC response: {e}"),
            })
            .to_string()
        }
    };
    let Ok((_, relay_url)) = owner.route.context(owner.account_generation).await else {
        return false;
    };
    match session
        .encrypt_reply(&relay_url, source_device_id, &resp_json, accepts_zstd)
        .await
    {
        Ok((enc_resp, resp_nonce)) => {
            match send_device_message_with_routing_lease(
                owner,
                source_device_id,
                correlation_id,
                &enc_resp,
                &resp_nonce,
                || Ok(()),
            )
            .await
            {
                Ok(()) => true,
                Err(e) => {
                    log::warn!("RPC: send response failed: {e}");
                    false
                }
            }
        }
        Err(e) => {
            log::warn!("RPC: encrypt response failed: {e}");
            false
        }
    }
}

pub async fn send_rpc_error(
    owner: &DeviceRoutingOwner,
    session: &AccountSession,
    source_device_id: &str,
    correlation_id: &str,
    accepts_zstd: bool,
    message: impl Into<String>,
) {
    send_rpc_envelope(
        owner,
        session,
        source_device_id,
        correlation_id,
        accepts_zstd,
        serde_json::json!({
            "resp": "error",
            "message": message.into(),
        }),
    )
    .await;
}

pub static ROUTING_INTENT: RoutingIntent = RoutingIntent::new();
pub static RENEWAL_WAKE: std::sync::LazyLock<Arc<tokio::sync::Notify>> =
    std::sync::LazyLock::new(|| Arc::new(tokio::sync::Notify::new()));

/// Global flag set when the relay returns HTTP 401 (token expired). The
/// frontend checks this via `account_token_expired` and prompts re-login.
pub static TOKEN_EXPIRED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Check if the account token has been marked expired by the sync loop.
pub async fn account_token_expired_impl() -> bool {
    TOKEN_EXPIRED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Drop the local account session after the relay rejects the token, but only
/// if the response still belongs to the same account generation and token.
/// Keeps the username/relay hint so the login form can be prefilled.
pub async fn invalidate_local_account_session_if_current(
    expected_generation: u64,
    expected_token: &str,
    reason: &str,
) -> bool {
    if !account_context_matches(expected_generation, expected_token).await {
        log::info!("Ignored auth failure from a stale account generation");
        return false;
    }
    let _room_boundary_guard = ACCOUNT_TRANSITION_BOUNDARY_LOCK.lock().await;
    if !account_context_matches(expected_generation, expected_token).await {
        log::info!("Ignored auth failure from a stale account generation");
        return false;
    }
    if let Ok((session, relay)) = read_account_context_for_generation(expected_generation).await {
        if session_store::has_saved_replacement(&session, &relay) {
            RENEWAL_WAKE.notify_one();
            return false;
        }
    }
    let Some(_transition_guard) = begin_account_transition_if_current(expected_generation).await
    else {
        log::info!("Ignored auth failure from a stale account generation");
        return false;
    };
    let token_matches = get_account_context()
        .read()
        .await
        .as_ref()
        .is_some_and(|context| context.session.token == expected_token);
    if !token_matches {
        log::info!("Ignored auth failure from a replaced account token");
        return false;
    }
    sync_account_login_capability(false);
    TOKEN_EXPIRED.store(true, std::sync::atomic::Ordering::Relaxed);
    stop_and_clear_device_routing("Account session expired").await;
    if let Some(service) = get_service_holder().read().await.as_ref() {
        service.clear_bot_delegated_identities().await;
    }
    *get_account_context().write().await = None;
    if let Err(error) = session_store::clear_rejected_session(expected_token) {
        log::warn!("Failed to clear rejected session: {error}");
    }
    emit_account_event(
        "account://login-state",
        serde_json::json!({ "logged_in": false, "reason": "session_expired" }),
    );
    log::warn!("Invalidated local account session after relay auth failure: {reason}");
    true
}

pub fn sync_account_login_capability(logged_in: bool) {
    set_account_login_available(logged_in);
}

pub fn get_account_context() -> &'static Arc<RwLock<Option<AccountContextState>>> {
    ACCOUNT_CONTEXT.get_or_init(|| Arc::new(RwLock::new(None)))
}

/// Read both the session and relay URL, returning owned clones to avoid
/// holding locks across awaits.
pub async fn read_account_context() -> Result<(AccountSession, String), String> {
    let generation = account_context_generation();
    read_account_context_for_generation(generation).await
}

pub async fn read_account_context_raw() -> Result<(AccountSession, String), String> {
    get_account_context()
        .read()
        .await
        .clone()
        .map(|context| (context.session, context.relay_url))
        .ok_or_else(|| "not logged in".to_string())
}

pub async fn read_account_context_for_generation(
    generation: u64,
) -> Result<(AccountSession, String), String> {
    if !account_context_is_current(generation) {
        return Err("account context changed".to_string());
    }
    let context = read_account_context_raw().await?;
    if !account_context_is_current(generation) {
        return Err("account context changed".to_string());
    }
    Ok(context)
}

pub async fn account_context_matches(generation: u64, token: &str) -> bool {
    if !account_context_is_current(generation) {
        return false;
    }
    let token_matches = get_account_context()
        .read()
        .await
        .as_ref()
        .is_some_and(|context| context.session.token == token);
    token_matches && account_context_is_current(generation)
}

/// Test seam for desktop unit tests: update the Official route state.
fn with_device_routing_state<T>(update: impl FnOnce(&mut DeviceRoutingState) -> T) -> T {
    with_route_state(RelayRoute::Official, update)
}

pub fn with_route_state<T>(
    route: RelayRoute,
    update: impl FnOnce(&mut DeviceRoutingState) -> T,
) -> T {
    let mut state = route
        .state()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    update(&mut state)
}

pub fn new_device_routing_owner(
    account_generation: u64,
    account_token: &str,
    service_connection_id: u64,
) -> DeviceRoutingOwner {
    DeviceRoutingOwner {
        route: RelayRoute::Official,
        account_generation,
        account_token: account_token.to_string(),
        connection_id: DEVICE_ROUTING_CONNECTION_ID.fetch_add(1, Ordering::AcqRel) + 1,
        service_connection_id,
    }
}

pub fn install_device_routing_owner(owner: DeviceRoutingOwner) {
    with_route_state(owner.route, |state| {
        state.owner = Some(owner);
        state.online_devices.clear();
        state.control_clients.clear();
        state.last_unidentified_control_ping = None;
        state.control_ping_generation = 0;
    });
}

pub fn control_ping_generation(owner: &DeviceRoutingOwner) -> Option<u64> {
    with_route_state(owner.route, |state| {
        (state.owner.as_ref() == Some(owner)).then_some(state.control_ping_generation)
    })
}

pub fn record_control_ping_if_owner(
    owner: &DeviceRoutingOwner,
    generation: u64,
    now: std::time::Instant,
    client: Option<&RemoteControlClient>,
) {
    with_route_state(owner.route, |state| {
        if state.owner.as_ref() == Some(owner) && state.control_ping_generation == generation {
            // Leases use receipt time, not the completion time of queued replies.
            state.control_clients.retain(|_, (_, last)| {
                now.saturating_duration_since(*last) < RELAY_INBOUND_IDLE_TIMEOUT
            });
            if let Some(client) =
                client.filter(|client| !client.id.trim().is_empty() && client.id.len() <= 128)
            {
                let name: String = client
                    .name
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(120)
                    .collect();
                let entry = state
                    .control_clients
                    .entry(client.id.clone())
                    .or_insert((name.clone(), now));
                if now >= entry.1 {
                    *entry = (name, now);
                }
            } else {
                state.last_unidentified_control_ping = Some(
                    state
                        .last_unidentified_control_ping
                        .map_or(now, |last| last.max(now)),
                );
            }
        }
    });
}

pub fn clear_control_ping_if_owner(owner: &DeviceRoutingOwner) {
    with_route_state(owner.route, |state| {
        if state.owner.as_ref() == Some(owner) {
            state.control_clients.clear();
            state.last_unidentified_control_ping = None;
            state.control_ping_generation = state.control_ping_generation.wrapping_add(1);
        }
    });
}

/// Test seam for desktop unit tests: whether any control ping was recorded.
pub fn has_recent_control_ping(owner: &DeviceRoutingOwner, now: std::time::Instant) -> bool {
    let (clients, unidentified) = account_control_clients(owner, now);
    !clients.is_empty() || unidentified
}

pub fn is_successful_control_ping(command: &RemoteCommand, response: &serde_json::Value) -> bool {
    // The mobile/browser connection-health loop pings its selected target.
    // `peer_mode_ping` is also used before attaching or switching a device;
    // accepting that capability probe would manufacture a mobile connection.
    matches!(command, RemoteCommand::Ping { .. })
        && response.get("resp").and_then(|v| v.as_str()) == Some("pong")
}

pub fn account_control_clients(
    owner: &DeviceRoutingOwner,
    now: std::time::Instant,
) -> (Vec<RemoteControlClient>, bool) {
    with_route_state(owner.route, |state| {
        if state.owner.as_ref() != Some(owner) {
            return (Vec::new(), false);
        }
        let clients = state
            .control_clients
            .iter()
            .filter(|(_, (_, last))| {
                now.saturating_duration_since(*last) < RELAY_INBOUND_IDLE_TIMEOUT
            })
            .map(|(id, (name, _))| RemoteControlClient {
                id: id.clone(),
                name: name.clone(),
            })
            .collect();
        let unidentified = state
            .last_unidentified_control_ping
            .is_some_and(|last| now.saturating_duration_since(last) < RELAY_INBOUND_IDLE_TIMEOUT);
        (clients, unidentified)
    })
}

pub async fn account_control_snapshot(
    now: std::time::Instant,
) -> Option<(String, Vec<RemoteControlClient>, bool)> {
    let generation = account_context_generation();
    let (session, relay_url) = read_account_context_for_generation(generation).await.ok()?;
    let owner = device_routing_owner_for_account(generation, &session.token)?;
    let (clients, unidentified) = account_control_clients(&owner, now);
    if clients.is_empty() && !unidentified {
        return None;
    }
    (account_context_is_current(generation) && device_routing_owner_is_registered(&owner))
        .then_some((relay_url, clients, unidentified))
}

/// Test seam for desktop unit tests: the relay URL answering control pings.
pub async fn account_control_relay_url(now: std::time::Instant) -> Option<String> {
    account_control_snapshot(now).await.map(|(url, _, _)| url)
}

pub fn device_routing_owner_is_registered(owner: &DeviceRoutingOwner) -> bool {
    with_route_state(owner.route, |state| state.owner.as_ref() == Some(owner))
}

pub fn device_routing_owner_for_account(
    account_generation: u64,
    account_token: &str,
) -> Option<DeviceRoutingOwner> {
    device_routing_owner_for_account_on_route(
        RelayRoute::Official,
        account_generation,
        account_token,
    )
}

pub fn device_routing_owner_for_account_on_route(
    route: RelayRoute,
    account_generation: u64,
    account_token: &str,
) -> Option<DeviceRoutingOwner> {
    with_route_state(route, |state| {
        let owner = state.owner.as_ref()?;
        if owner.account_generation != account_generation || owner.account_token != account_token {
            return None;
        }
        Some(owner.clone())
    })
}

/// Test seam for desktop unit tests: the installed Official route owner.
pub fn current_device_routing_owner_snapshot() -> Option<DeviceRoutingOwner> {
    with_device_routing_state(|state| state.owner.clone()).filter(|owner| {
        account_context_is_current(owner.account_generation)
            && device_routing_owner_is_registered(owner)
    })
}

pub async fn device_routing_owner_is_current(owner: &DeviceRoutingOwner) -> bool {
    device_routing_owner_is_registered(owner)
        && owner
            .route
            .matches(owner.account_generation, &owner.account_token)
            .await
        && device_routing_owner_is_registered(owner)
}

pub async fn lock_current_device_routing(
    owner: &DeviceRoutingOwner,
) -> Option<tokio::sync::RwLockReadGuard<'static, ()>> {
    let guard = owner.route.lifecycle().read().await;
    if device_routing_owner_is_current(owner).await {
        Some(guard)
    } else {
        None
    }
}

pub fn replace_device_presence_if_owner(
    owner: &DeviceRoutingOwner,
    devices: Vec<OnlineDeviceInfo>,
) -> bool {
    with_route_state(owner.route, |state| {
        if state.owner.as_ref() != Some(owner) {
            return false;
        }
        state.online_devices = devices;
        true
    })
}

pub fn device_presence_for_account(
    account_generation: u64,
    account_token: &str,
) -> Option<Vec<OnlineDeviceInfo>> {
    device_presence_for_account_on_route(RelayRoute::Official, account_generation, account_token)
}

pub fn device_presence_for_account_on_route(
    route: RelayRoute,
    account_generation: u64,
    account_token: &str,
) -> Option<Vec<OnlineDeviceInfo>> {
    with_route_state(route, |state| {
        let owner = state.owner.as_ref()?;
        if owner.account_generation != account_generation || owner.account_token != account_token {
            return None;
        }
        Some(state.online_devices.clone())
    })
}

pub fn clear_device_routing_if_owner(owner: &DeviceRoutingOwner) -> bool {
    with_route_state(owner.route, |state| {
        if state.owner.as_ref() != Some(owner) {
            return false;
        }
        state.owner = None;
        state.online_devices.clear();
        state.control_clients.clear();
        state.last_unidentified_control_ping = None;
        true
    })
}

/// Test seam for desktop unit tests: clear the Official route state.
pub fn clear_device_routing_state() -> bool {
    clear_device_routing_state_on_route(RelayRoute::Official)
}

pub fn clear_device_routing_state_on_route(route: RelayRoute) -> bool {
    with_route_state(route, |state| {
        let had_owner = state.owner.take().is_some();
        state.online_devices.clear();
        state.control_clients.clear();
        state.last_unidentified_control_ping = None;
        had_owner
    })
}

pub fn normalize_relay_url(relay_url: &str) -> Result<String, String> {
    let parsed = validate_relay_base_url(relay_url.trim()).map_err(|error| error.to_string())?;
    Ok(parsed.as_str().trim_end_matches('/').to_string())
}

pub async fn revoke_login_candidate(
    client: &AccountClient,
    relay_url: &str,
    session: &AccountSession,
    reason: &str,
) {
    if let Err(error) = client.revoke_token(relay_url, session).await {
        log::warn!("Failed to revoke rejected login candidate after {reason}: {error}");
    }
}

pub fn select_replaced_account_for_revocation(
    previous: Option<AccountContextState>,
    replacement_relay_url: &str,
    replacement_token: &str,
) -> Option<AccountContextState> {
    previous.filter(|account| {
        account.relay_url != replacement_relay_url || account.session.token != replacement_token
    })
}

pub async fn revoke_replaced_account(client: &AccountClient, account: Option<AccountContextState>) {
    let Some(account) = account else {
        return;
    };
    if let Err(error) = client
        .revoke_token(&account.relay_url, &account.session)
        .await
    {
        // The replacement is already fully published. Revocation is
        // best-effort and must never roll the new account back.
        log::warn!("Failed to revoke replaced account token: {error}");
    }
}

pub fn get_service_holder() -> &'static Arc<RwLock<Option<RemoteConnectService>>> {
    RelayRoute::Official.service()
}

pub async fn register_delegated_identity_providers() {
    // Global provider for IM bots.
    let account_context = get_account_context().clone();
    bot::set_delegated_identity_provider(move || {
        let account_context = account_context.clone();
        Box::pin(async move {
            let generation = account_context_generation();
            if !account_context_is_current(generation) {
                return None;
            }
            let context = account_context.read().await.clone()?;
            if !account_context_is_current(generation) {
                return None;
            }
            match AccountClient::new()
                .delegate_token(&context.relay_url, &context.session)
                .await
            {
                Ok(delegated) if account_context_is_current(generation) => Some((
                    context.relay_url,
                    AccountSession::new(
                        delegated.token,
                        delegated.user_id,
                        delegated.device_secret,
                    ),
                )),
                Ok(_) => None,
                Err(e) => {
                    log::warn!("Bot delegate token failed: {e}");
                    None
                }
            }
        })
    });
}

/// Result returned to the frontend after a successful register/login.
/// The master key is deliberately NOT included — it stays in Rust memory.
#[derive(Serialize, Deserialize, Clone)]
pub struct AccountLoginResult {
    pub user_id: String,
}

/// Current account login status (no secrets exposed).
#[derive(Serialize, Deserialize)]
pub struct AccountStatus {
    pub logged_in: bool,
    pub user_id: Option<String>,
}

/// Current device identity for peer capability probes and account pairing.
pub fn current_device_identity() -> Result<DeviceIdentity, String> {
    DeviceIdentity::from_current_machine().map_err(|e| format!("detect device: {e}"))
}

/// Persist the in-memory account session so restart restores login.
pub async fn persist_account_session(
    device_id: Option<&str>,
    previous_host_token: Option<&str>,
) -> Result<(), String> {
    // Login installs the context while its transition permit is still held;
    // this internal persistence step intentionally reads that staged value.
    let (session, relay_url) = read_account_context_raw().await?;
    session_store::save_issued_session(&session, &relay_url, device_id, previous_host_token)
        .await
        .map_err(|e| format!("persist session: {e}"))
}

pub async fn login_account_on_relay(relay_url: String) -> Result<AccountLoginResult, String> {
    login_account_on_relay_for_generation(relay_url, None).await
}

pub async fn login_account_on_relay_for_generation(
    relay_url: String,
    required_generation: Option<u64>,
) -> Result<AccountLoginResult, String> {
    // Keep the old account fully usable while credentials are verified. Only a
    // successful candidate is allowed to begin the protected replacement
    // transition and retire the old account's runtime state.
    let _login_guard = ACCOUNT_LOGIN_LOCK.lock().await;
    let expected_generation = required_generation.unwrap_or_else(account_context_generation);
    if !account_context_is_current(expected_generation) {
        return Err("account context changed".to_string());
    }
    let device_identity = current_device_identity()?;
    let client = AccountClient::new();
    let (session, profile) = client
        .login_with_identity(&relay_url, &device_identity, DEVICE_KIND_DESKTOP)
        .await
        .map_err(|e| format!("{e}"))?;

    let _room_boundary_guard = ACCOUNT_TRANSITION_BOUNDARY_LOCK.lock().await;
    if !account_context_is_current(expected_generation) {
        revoke_login_candidate(&client, &relay_url, &session, "account replacement race").await;
        return Err("account context changed".to_string());
    }
    let Some(mut transition_guard) = begin_account_transition_if_current(expected_generation).await
    else {
        revoke_login_candidate(&client, &relay_url, &session, "account replacement race").await;
        return Err("account context changed".to_string());
    };
    // The old account is now hidden, so account-backed tools must be hidden as
    // well. A committed login re-enables them after publication.
    sync_account_login_capability(false);
    let replaced_account = select_replaced_account_for_revocation(
        get_account_context().read().await.clone(),
        &relay_url,
        &session.token,
    );

    if RelayRoute::Lan
        .context(RelayRoute::Lan.generation())
        .await
        .ok()
        .is_some_and(|(lan, _)| lan.user_id != session.user_id)
    {
        account_runtime_sink().stop_lan().await;
    }

    // The candidate is authenticated and the old context is now hidden. Clear
    // its device socket, presence, controllers, and account-pairing callbacks
    // before publishing the replacement context.
    stop_and_clear_device_routing("Account changed").await;
    if let Ok((previous, _)) = read_account_context_raw().await {
        if previous.user_id != session.user_id {
            if let Err(error) = retire_account_uploads(&previous.user_id).await {
                log::warn!("Failed to clean up retired account uploads: {error}");
            }
        }
    }
    if let Some(service) = get_service_holder().read().await.as_ref() {
        service.clear_bot_delegated_identities().await;
    }
    // The session writer atomically replaces the old credential. A failed
    // write must leave the previous encrypted record recoverable.

    let result = AccountLoginResult {
        user_id: session.user_id.clone(),
    };
    *get_account_context().write().await = Some(AccountContextState {
        session,
        relay_url: relay_url.clone(),
    });
    // Persist non-secret credentials for next startup pre-fill
    session_store::save_credential_hint(&profile.login, &relay_url);
    // Reset the token-expired flag on fresh login
    TOKEN_EXPIRED.store(false, std::sync::atomic::Ordering::Relaxed);

    if let Err(e) = persist_account_session(
        Some(device_identity.device_id.as_str()),
        replaced_account
            .as_ref()
            .map(|context| context.session.token.as_str()),
    )
    .await
    {
        log::warn!("Failed to persist session: {e}");
    }
    register_delegated_identity_providers().await;

    // AccountClient revocation is transport-only and does not re-enter host
    // lifecycle locks. Keep the transition lease until it finishes so no
    // caller can replace B and then observe this command returning B's result.
    revoke_replaced_account(&client, replaced_account).await;
    // End context hiding before notifying listeners. Keep the transition mutex
    // until after the event so a listener's immediate account-status probe sees
    // this committed account instead of a transient logged-out state.
    transition_guard.make_context_observable();
    sync_account_login_capability(true);
    emit_account_event(
        "account://login-state",
        serde_json::json!({ "logged_in": true, "relay_url": relay_url }),
    );
    log::info!("Account logged in: {}", result.user_id);
    Ok(result)
}

pub async fn account_status_impl() -> Result<AccountStatus, String> {
    let context = read_account_context().await.ok();
    let logged_in = context.is_some();
    Ok(AccountStatus {
        logged_in,
        user_id: if logged_in {
            context.map(|(session, _)| session.user_id)
        } else {
            None
        },
    })
}

/// Stop account-backed runtime services and clear all local login state.
///
/// `revoke_relay_token` is false after deleting this device because the relay
/// deletion already revoked the current token along with the device row.
pub async fn clear_account_login(revoke_relay_token: bool) {
    // Retire account-bound operations before clearing credentials.
    let _room_boundary_guard = ACCOUNT_TRANSITION_BOUNDARY_LOCK.lock().await;
    let _operation_guard = begin_account_transition().await;
    clear_account_login_state(revoke_relay_token).await;
}

pub async fn clear_account_login_if_current(
    expected_generation: u64,
    expected_token: &str,
    revoke_relay_token: bool,
) -> bool {
    if !account_context_matches(expected_generation, expected_token).await {
        return false;
    }
    let _room_boundary_guard = ACCOUNT_TRANSITION_BOUNDARY_LOCK.lock().await;
    if !account_context_matches(expected_generation, expected_token).await {
        return false;
    }
    let Some(_transition_guard) = begin_account_transition_if_current(expected_generation).await
    else {
        return false;
    };
    let token_matches = get_account_context()
        .read()
        .await
        .as_ref()
        .is_some_and(|context| context.session.token == expected_token);
    if !token_matches {
        return false;
    }
    clear_account_login_state(revoke_relay_token).await;
    true
}

pub async fn clear_account_login_state(revoke_relay_token: bool) {
    // Account transitions hide the context immediately; hide account-backed
    // tools at the same boundary rather than after network cleanup completes.
    sync_account_login_capability(false);
    // Disconnect device routing before clearing the session.
    stop_and_clear_device_routing("Account logged out").await;
    account_runtime_sink().stop_lan().await;
    if let Ok((previous, _)) = read_account_context_raw().await {
        if let Err(error) = retire_account_uploads(&previous.user_id).await {
            log::warn!("Failed to clean up retired account uploads: {error}");
        }
    }
    if let Some(service) = get_service_holder().read().await.as_ref() {
        service.clear_bot_delegated_identities().await;
    }
    let active = read_account_context_raw().await.ok();
    *get_account_context().write().await = None;
    session_store::clear_credential_hint();
    session_store::logout_session(active, revoke_relay_token).await;
    TOKEN_EXPIRED.store(false, std::sync::atomic::Ordering::Relaxed);
    emit_account_event(
        "account://login-state",
        serde_json::json!({ "logged_in": false }),
    );
}

/// Stop the signed-in identity at the account service and clear all local
/// login state. The host shell emits its own identity-changed event around
/// this call.
pub async fn account_logout_impl() -> Result<(), String> {
    let mut identity = AccountIdentityClient::from_environment()
        .await
        .map_err(|error| error.to_string())?;
    identity.logout().await.map_err(|error| error.to_string())?;
    clear_account_login(true).await;
    log::info!("Account logged out");
    Ok(())
}

/// Whether the given UI event would currently be fanned out to attached Peer
/// Mode controllers.
pub fn should_fanout_peer_ui_event(event: &str) -> bool {
    matches!(
        event,
        "terminal_event"
            | "file-system-changed"
            | "backend-event-mcpinteractionrequest"
            | "backend-event-acppermissionrequest"
            | "backend-event-toolexecutionprogress"
            | "backend-event-toolterminalready"
            | "backend-event-backgroundcommandlifecycle"
            | "backend-event-toolexecutionstarted"
            | "backend-event-toolexecutioncompleted"
            | "backend-event-toolexecutionerror"
            | "backend-event-toolawaitinguserinput"
            | "backend-event-toolcallconfirmation"
            | "permission://event"
            | openbitfun_events::AI_MODEL_CATALOG_UPDATED_EVENT
    ) || file_watch_status_changed_event(event)
        || workspace_catalog_changed_event(event)
        || cron_jobs_changed_event(event)
}

// These catalogs are optional product capabilities. A host without one never
// emits its event, so it can never be a fanout candidate.
#[cfg(feature = "file-watch")]
fn file_watch_status_changed_event(event: &str) -> bool {
    event == crate::service::FILE_WATCH_STATUS_CHANGED_EVENT
}

#[cfg(not(feature = "file-watch"))]
fn file_watch_status_changed_event(_event: &str) -> bool {
    false
}

#[cfg(feature = "workspace-runtime")]
fn workspace_catalog_changed_event(event: &str) -> bool {
    event == crate::service::workspace::WORKSPACE_CATALOG_CHANGED_EVENT
}

#[cfg(not(feature = "workspace-runtime"))]
fn workspace_catalog_changed_event(_event: &str) -> bool {
    false
}

#[cfg(feature = "scheduled-jobs")]
fn cron_jobs_changed_event(event: &str) -> bool {
    event == crate::service::cron::CRON_JOBS_CHANGED_EVENT
}

#[cfg(not(feature = "scheduled-jobs"))]
fn cron_jobs_changed_event(_event: &str) -> bool {
    false
}

pub async fn connect_route_devices(route: RelayRoute) -> Result<Vec<OnlineDeviceInfo>, String> {
    let generation = route.generation();
    if route == RelayRoute::Official {
        ROUTING_INTENT.request(generation);
    }
    connect_route_devices_for_generation(route, generation).await
}

pub async fn connect_route_devices_for_generation(
    route: RelayRoute,
    account_generation: u64,
) -> Result<Vec<OnlineDeviceInfo>, String> {
    let operation_guard = route.lock_operation(account_generation).await?;
    let serves_device = device::remote_control_allowed().map_err(|e| e.to_string())?;
    if !serves_device && route == RelayRoute::Lan {
        return Err("Remote control is disabled on this device".into());
    }
    if route == RelayRoute::Official && !ROUTING_INTENT.requested(account_generation) {
        return Err("device routing stopped".to_string());
    }
    let (session, relay_url) = route.context(account_generation).await?;
    let identity = current_device_identity()?;
    let device_name = identity.device_name.clone();
    let holder = route.service().read().await;
    let service = holder
        .as_ref()
        .ok_or_else(|| "remote connect service not initialized".to_string())?;

    // Reuse is allowed only when the active socket is explicitly owned by the
    // current account generation and token. A service-level connected flag by
    // itself may still describe the account that was just replaced.
    if let Some(devices) =
        device_presence_for_account_on_route(route, account_generation, &session.token)
    {
        let connected_role = service.account_socket_serves_device().await;
        if !route.matches(account_generation, &session.token).await {
            return Err("account context changed".to_string());
        }
        if connected_role == Some(serves_device) {
            if !serves_device {
                return Ok(devices);
            }
            let local_id = DeviceIdentity::from_current_machine()
                .ok()
                .map(|d| d.device_id);
            let local_known = local_id
                .as_ref()
                .is_some_and(|id| devices.iter().any(|d| d.device_id == *id));
            if local_known {
                return Ok(devices);
            }
            log::info!(
            "Device WS connected but local device_id not in online set; reconnecting to heal identity"
        );
        }
    }

    route.cancel();
    let routing_lifecycle = route.lifecycle().write().await;

    // Invalidate the prior loop before `start_device_connection` swaps the
    // service client. Its compare-and-clear exit path must not touch this new
    // connection's controllers or presence.
    clear_device_routing_state_on_route(route);
    account_runtime_sink().disconnect_route_controllers(route, "Device routing reconnecting");

    let (mut event_rx, auth_device_id, service_connection_id) = match service
        .start_device_connection(
            &relay_url,
            &session,
            &device_name,
            // The shell serves the device ahead of a CLI/daemon on this machine.
            serves_device.then_some(
                crate::service::remote_connect::relay_client::DeviceRoutingPriority::Primary,
            ),
            account_runtime_sink().host_stream_notifier(route),
        )
        .await
    {
        Ok(result) => result,
        Err(e) => {
            let msg = format!("{e}");
            clear_device_routing_state_on_route(route);
            // The reconnect kept the previous roster; without a connection it
            // no longer describes reachable devices.
            if route == RelayRoute::Official {
                emit_device_presence(&[], false);
            }
            // Token invalidation re-enters the account transition path, so the
            // current account-operation lease must be released first.
            drop(routing_lifecycle);
            drop(operation_guard);
            drop(holder);
            if route == RelayRoute::Official && error_indicates_expired_token(&msg) {
                invalidate_local_account_session_if_current(
                    account_generation,
                    &session.token,
                    &msg,
                )
                .await;
            }
            return Err(msg);
        }
    };

    if !route.matches(account_generation, &session.token).await {
        service.stop_device_connection().await;
        clear_device_routing_state_on_route(route);
        return Err("account context changed".to_string());
    }
    let mut routing_owner =
        new_device_routing_owner(account_generation, &session.token, service_connection_id);
    routing_owner.route = route;
    install_device_routing_owner(routing_owner.clone());

    if route == RelayRoute::Official {
        match session_store::record_authenticated_device(&session.token, &auth_device_id) {
            Ok(true) => RENEWAL_WAKE.notify_one(),
            Ok(false) => {}
            Err(error) => log::warn!("Failed to persist AuthOk device_id into session: {error}"),
        }
    }

    if let Err(error) = AccountClient::new()
        .report_local_metadata(&relay_url, &session, &auth_device_id)
        .await
    {
        log::warn!("Failed to report device metadata on connection: {error}");
    }

    // Background task: consume events (presence / device messages / auth errors)
    // Note: AuthOk is consumed inside start_device_connection (adopt happens there).
    let event_relay_url = relay_url.clone();
    let event_session = session.clone();
    let event_owner = routing_owner.clone();
    tokio::spawn(async move {
        use crate::service::remote_connect::relay_client::RelayEvent;
        'routing_events: while let Some(event) = event_rx.recv().await {
            if !device_routing_owner_is_current(&event_owner).await {
                break;
            }
            match event {
                RelayEvent::AuthOk { user_id, device_id } => {
                    // Should not normally arrive — start_device_connection consumes AuthOk.
                    log::info!(
                        "Device routing auth ok (forwarded unexpectedly): user={user_id} device={device_id}"
                    );
                }
                RelayEvent::AuthError { message } => {
                    log::warn!("Device routing auth error: {message}");
                    // The socket can be rejected while the account panel is
                    // closed. Fully invalidate local state here so desktop
                    // capabilities and every UI surface agree immediately.
                    if route == RelayRoute::Official {
                        invalidate_local_account_session_if_current(
                            account_generation,
                            &event_session.token,
                            &message,
                        )
                        .await;
                    }
                    break;
                }
                RelayEvent::DevicePresence { devices } => {
                    let Some(_routing_effect) = lock_current_device_routing(&event_owner).await
                    else {
                        break 'routing_events;
                    };
                    if !replace_device_presence_if_owner(&event_owner, devices.clone()) {
                        break 'routing_events;
                    }
                    log::info!("Device presence updated: {} online", devices.len());
                    // Presence is authoritative for who can still receive stream
                    // hints; a device that dropped off stops holding streams alive.
                    if let Some(hub) = route_host_stream_hub(route).await {
                        let online: Vec<String> =
                            devices.iter().map(|d| d.device_id.clone()).collect();
                        hub.retain_online(&online);
                    }
                    // Peer controllers are presence-scoped as well. A controller
                    // that dropped off must stop being a fanout target, otherwise
                    // every peer event for it is rejected by the relay and the log
                    // fills with failures that never resolve on their own.
                    let online_ids: HashSet<String> =
                        devices.iter().map(|d| d.device_id.clone()).collect();
                    account_runtime_sink().retain_online_controllers(route, &online_ids);
                    // Offline presence does not revoke an account device or its
                    // permission mailbox. Reconnect resumes the same ownership.
                    if !device_routing_owner_is_current(&event_owner).await {
                        break 'routing_events;
                    }
                    if route == RelayRoute::Official {
                        emit_device_presence(&devices, !serves_device);
                    }
                }
                RelayEvent::DeviceMessageReceived {
                    source_device_id,
                    correlation_id,
                    encoding_offer,
                    encrypted_data,
                    nonce,
                } => {
                    match event_session
                        .decrypt_peer_message(
                            &event_relay_url,
                            &source_device_id,
                            &encrypted_data,
                            &nonce,
                            encoding_offer,
                        )
                        .await
                    {
                        Ok(plaintext) => {
                            match serde_json::from_str::<RemoteCommand>(&plaintext) {
                                Ok(RemoteCommand::DeviceEvent { event, payload }) => {
                                    let Some(_routing_effect) =
                                        lock_current_device_routing(&event_owner).await
                                    else {
                                        break 'routing_events;
                                    };
                                    // Controller receiving peer UI events — re-emit locally
                                    // under the same event name so PeerDeviceTransport listen
                                    // works. The source device is tagged onto the payload so a
                                    // controller that is also running local work can route each
                                    // stream to the right device surface.
                                    log::debug!("DeviceEvent from {source_device_id}: {event}");
                                    if event_session.deliver_device_event(
                                        &source_device_id,
                                        &event,
                                        &payload,
                                    ) {
                                        // Host stream hints drive Rust subscribers; the
                                        // webview only sees the records they read back.
                                        continue;
                                    }
                                    if should_fanout_peer_ui_event(&event)
                                        || event == "account://settings-applied"
                                        || (serves_device
                                            && device::remote_control_allowed().unwrap_or(false))
                                    {
                                        emit_account_event(
                                            &event,
                                            tag_peer_event_source(payload, &source_device_id),
                                        );
                                    }
                                }
                                Ok(_)
                                    if !serves_device
                                        || device::require_remote_control().is_err() =>
                                {
                                    continue
                                }
                                Ok(RemoteCommand::ExecuteOnDevice {
                                    session_id,
                                    content,
                                    agent_type,
                                    workspace_path,
                                }) => {
                                    let Some(_routing_effect) =
                                        lock_current_device_routing(&event_owner).await
                                    else {
                                        break 'routing_events;
                                    };
                                    log::info!(
                                        "ExecuteOnDevice from {source_device_id}: \
                                         session={:?} content_len={}",
                                        session_id,
                                        content.len()
                                    );
                                    if account_runtime_sink()
                                        .handle_execute_on_device(
                                            session_id,
                                            content,
                                            agent_type,
                                            workspace_path,
                                        )
                                        .await
                                    {
                                        continue;
                                    }
                                    if !device_routing_owner_is_current(&event_owner).await {
                                        break 'routing_events;
                                    }
                                }
                                Ok(cmd) => {
                                    // The lease is taken here, on the loop, so a
                                    // retiring loop still notices it has been
                                    // replaced and stops reading events at once.
                                    let mut cancelled = route.cancellation().subscribe();
                                    let Some(routing_effect) =
                                        lock_current_device_routing(&event_owner).await
                                    else {
                                        break 'routing_events;
                                    };
                                    // HTTP RPC request from another device via relay.
                                    // Execute the command locally and send back
                                    // the encrypted response (including errors).
                                    log::info!(
                                        "RPC request received from relay: corr={correlation_id}"
                                    );
                                    // Spawned rather than awaited. Most commands
                                    // are answered by the webview, which can take
                                    // up to DEFAULT_INVOKE_TIMEOUT (120s) to reply;
                                    // awaiting here meant one slow command stalled
                                    // every device behind it, so a `ping` from the
                                    // watch could take 40s to come back for no
                                    // reason of its own. Each RPC carries its own
                                    // correlation id, so nothing about the reply
                                    // path depends on them finishing in order.
                                    let rpc_owner = event_owner.clone();
                                    let rpc_session = event_session.clone();
                                    let ping_generation = control_ping_generation(&rpc_owner);
                                    let ping_received_at = std::time::Instant::now();
                                    tokio::spawn(async move {
                                        use crate::service::remote_connect::rpc_execution::run_rpc_stage;

                                        // Keep the routing lease until an accepted
                                        // model write finishes, even after retirement.
                                        let _routing_effect = routing_effect;
                                        let model_write =
                                            matches!(&cmd, RemoteCommand::SetSessionModel { .. });
                                        let execute = async {
                                            let hub = route_host_stream_hub(route).await;
                                            match crate::service::remote_connect::handle_host_stream_command(
                                                hub.as_ref(),
                                                &source_device_id,
                                                &cmd,
                                            )
                                            .await
                                            {
                                                Some(response) => serde_json::to_value(response)
                                                    .map_err(anyhow::Error::from),
                                                None => account_runtime_sink()
                                                    .dispatch_local_remote_command(
                                                        &cmd,
                                                        route,
                                                        &source_device_id,
                                                    )
                                                    .await,
                                            }
                                        };
                                        let Some(execution) =
                                            run_rpc_stage(&mut cancelled, model_write, execute)
                                                .await
                                        else {
                                            return;
                                        };
                                        let reply = async {
                                            if !device_routing_owner_is_current(&rpc_owner).await {
                                                return;
                                            }
                                            match execution {
                                                Ok(resp_value) => {
                                                    let control_ping = is_successful_control_ping(
                                                        &cmd,
                                                        &resp_value,
                                                    );
                                                    let sent = send_rpc_envelope(
                                                        &rpc_owner,
                                                        &rpc_session,
                                                        &source_device_id,
                                                        &correlation_id,
                                                        encoding_offer.accepts_zstd(),
                                                        resp_value,
                                                    )
                                                    .await;
                                                    if let Some(generation) = ping_generation
                                                        .filter(|_| sent && control_ping)
                                                    {
                                                        record_control_ping_if_owner(
                                                            &rpc_owner,
                                                            generation,
                                                            ping_received_at,
                                                            match &cmd {
                                                                RemoteCommand::Ping { client } => {
                                                                    client.as_ref()
                                                                }
                                                                _ => None,
                                                            },
                                                        );
                                                    }
                                                }
                                                Err(e) => {
                                                    log::warn!("RPC: execute command failed: {e}");
                                                    send_rpc_error(
                                                        &rpc_owner,
                                                        &rpc_session,
                                                        &source_device_id,
                                                        &correlation_id,
                                                        encoding_offer.accepts_zstd(),
                                                        format!("RPC execute failed: {e}"),
                                                    )
                                                    .await;
                                                }
                                            }
                                        };
                                        let _ = run_rpc_stage(&mut cancelled, false, reply).await;
                                    });
                                }
                                Err(e) => {
                                    log::warn!("Could not parse device command: {e}");
                                    if !correlation_id.is_empty() {
                                        let Some(_routing_effect) =
                                            lock_current_device_routing(&event_owner).await
                                        else {
                                            break 'routing_events;
                                        };
                                        send_rpc_error(
                                            &event_owner,
                                            &event_session,
                                            &source_device_id,
                                            &correlation_id,
                                            encoding_offer.accepts_zstd(),
                                            format!("invalid RPC command: {e}"),
                                        )
                                        .await;
                                        if !device_routing_owner_is_current(&event_owner).await {
                                            break 'routing_events;
                                        }
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            log::warn!("Failed to decrypt device message: {e}");
                            if !correlation_id.is_empty() {
                                let Some(_routing_effect) =
                                    lock_current_device_routing(&event_owner).await
                                else {
                                    break 'routing_events;
                                };
                                send_rpc_error(
                                    &event_owner,
                                    &event_session,
                                    &source_device_id,
                                    &correlation_id,
                                    false, // The request could not be authenticated.
                                    format!("failed to decrypt RPC request: {e}"),
                                )
                                .await;
                                if !device_routing_owner_is_current(&event_owner).await {
                                    break 'routing_events;
                                }
                            }
                        }
                    }
                }
                RelayEvent::Disconnected => {
                    let Some(_routing_effect) = lock_current_device_routing(&event_owner).await
                    else {
                        break 'routing_events;
                    };
                    if !replace_device_presence_if_owner(&event_owner, Vec::new()) {
                        break 'routing_events;
                    }
                    clear_control_ping_if_owner(&event_owner);
                    log::info!("Device routing disconnected");
                    // Preserve pending permissions across network loss. Explicit
                    // account retirement retains the revocation path.
                    if !device_routing_owner_is_current(&event_owner).await {
                        break 'routing_events;
                    }
                    if route == RelayRoute::Official {
                        emit_device_presence(&[], false);
                    }
                }
                RelayEvent::Reconnected => {
                    let Some(_routing_effect) = lock_current_device_routing(&event_owner).await
                    else {
                        break 'routing_events;
                    };
                    if let Ok(identity) = current_device_identity() {
                        if let Err(error) = AccountClient::new()
                            .report_local_metadata(
                                &event_relay_url,
                                &event_session,
                                &identity.device_id,
                            )
                            .await
                        {
                            log::warn!("Failed to report device metadata after reconnect: {error}");
                        }
                    }
                    log::info!("Device routing reconnected — AuthConnect re-sent by transport");
                }
                _ => {}
            }
        }
        finish_device_routing_event_loop(&event_owner).await;
    });

    drop(routing_lifecycle);
    if !route.matches(account_generation, &session.token).await {
        return Err("account context changed".to_string());
    }
    Ok(
        device_presence_for_account_on_route(route, account_generation, &session.token)
            .unwrap_or_default(),
    )
}

/// Connect to the account relay for device-to-device routing. Must be called
/// after `account_login`. The event receiver is consumed in a background task
/// that logs presence updates; device messages are forwarded to the RemoteConnectService.
pub async fn account_connect_devices_impl() -> Result<Vec<OnlineDeviceInfo>, String> {
    connect_route_devices(RelayRoute::Official).await
}

/// Get the current online device list.
pub async fn account_online_devices_impl() -> Result<Vec<OnlineDeviceInfo>, String> {
    let account_generation = account_context_generation();
    let (session, _) = read_account_context_for_generation(account_generation).await?;
    let _lifecycle = RelayRoute::Official.lifecycle().read().await;
    if !account_context_matches(account_generation, &session.token).await {
        return Err("account context changed".to_string());
    }
    Ok(device_presence_for_account(account_generation, &session.token).unwrap_or_default())
}

/// List all online devices in the account via the relay HTTP API.
/// Returns `(device_id, device_name)` pairs.
#[derive(Serialize)]
pub struct AccountDeviceInfo {
    pub device_id: String,
    pub device_name: String,
    pub device_kind: Option<String>,
    pub device_alias: Option<String>,
    pub device_model: Option<String>,
    pub device_os: Option<String>,
    pub device_os_version: Option<String>,
    pub device_client_version: Option<String>,
    pub device_client_protocol: Option<u32>,
    pub compatible: Option<bool>,
    pub online: bool,
    pub last_seen_at: Option<i64>,
}

pub async fn account_list_devices_impl() -> Result<Vec<AccountDeviceInfo>, String> {
    let generation = account_context_generation();
    let (session, relay_url) = read_account_context_for_generation(generation).await?;
    let client = AccountClient::new();
    let devices = match client.list_devices(&relay_url, &session).await {
        Ok(devices) => devices,
        Err(e) => {
            let msg = format!("{e}");
            if error_indicates_expired_token(&msg) {
                invalidate_local_account_session_if_current(generation, &session.token, &msg).await;
            }
            return Err(msg);
        }
    };
    if !account_context_is_current(generation) {
        return Err("account context changed".to_string());
    }
    Ok(devices
        .into_iter()
        .map(|d| AccountDeviceInfo {
            device_id: d.device_id,
            device_name: d.device_name,
            device_kind: d.device_kind,
            device_alias: d.device_alias,
            device_model: d.device_model,
            device_os: d.device_os,
            device_os_version: d.device_os_version,
            device_client_version: d.device_client_version,
            device_client_protocol: d.device_client_protocol,
            compatible: d.compatible,
            online: d.online,
            last_seen_at: d.last_seen_at,
        })
        .collect())
}

#[derive(Deserialize)]
pub struct AccountUpdateDeviceAliasRequest {
    pub device_id: String,
    pub device_alias: Option<String>,
}

pub async fn account_update_device_alias_impl(
    request: AccountUpdateDeviceAliasRequest,
) -> Result<(), String> {
    let generation = account_context_generation();
    let _operation = lock_account_operation(generation).await?;
    let (session, relay_url) = read_account_context_for_generation(generation).await?;
    AccountClient::new()
        .update_device_alias(
            &relay_url,
            &session,
            &request.device_id,
            request.device_alias.as_deref(),
        )
        .await
        .map_err(|error| error.to_string())
}

pub async fn account_relay_capabilities_impl() -> Result<Vec<String>, String> {
    let generation = account_context_generation();
    let (_, relay_url) = read_account_context_for_generation(generation).await?;
    let capabilities = AccountClient::new()
        .relay_capabilities(&relay_url)
        .await
        .map_err(|error| error.to_string())?;
    if !account_context_is_current(generation) {
        return Err("account context changed".into());
    }
    Ok(capabilities)
}

/// Remove a device from the account.
pub async fn account_delete_device_impl(targetDeviceId: String) -> Result<(), String> {
    let generation = account_context_generation();
    let (session, relay_url) = read_account_context_for_generation(generation).await?;
    let is_current_device = current_device_identity()?.device_id == targetDeviceId;
    if let Err(error) = AccountClient::new()
        .delete_device(&relay_url, &session, &targetDeviceId)
        .await
    {
        let message = error.to_string();
        if error_indicates_expired_token(&message) {
            invalidate_local_account_session_if_current(generation, &session.token, &message).await;
        }
        return Err(message);
    }
    if !account_context_is_current(generation) {
        return Err("account context changed".to_string());
    }
    log::info!("Device {targetDeviceId} removed from account");
    if is_current_device {
        if clear_account_login_if_current(generation, &session.token, false).await {
            log::info!("Current device removed; local account session cleared");
        } else {
            return Err("account context changed".to_string());
        }
    }
    Ok(())
}
