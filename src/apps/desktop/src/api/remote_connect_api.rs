//! Tauri commands for Remote Connect.

use crate::embedded_relay_host::DesktopEmbeddedRelayHost;
use openbitfun_core::agentic::tools::page_deploy_host::set_page_deploy_handler;
use openbitfun_core::agentic::tools::page_manage_host::set_page_manage_handler;
use openbitfun_core::agentic::tools::page_publish_host::set_page_publish_handler;
pub(crate) use openbitfun_core::service::remote_connect::host_runtime::*;
use openbitfun_core::service::remote_connect::session_store::{load_credential_hint, AccountHint};
use openbitfun_core::service::remote_connect::{
    bot::{self, weixin, BotConfig},
    device, lan, session_store, AccountClient, AccountSession, ConnectionMethod, ConnectionResult,
    DeviceIdentity, RemoteConnectConfig, RemoteConnectService,
};
use openbitfun_services_integrations::remote_connect::account::{
    error_indicates_expired_token, DEVICE_KIND_DESKTOP,
};
use openbitfun_services_integrations::remote_connect::{
    deploy_page_version_on_relay, join_relay_url, list_pages_from_relay,
    publish_page_content_on_relay,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use tauri::{AppHandle, Emitter};

#[cfg(test)]
mod page_tool_tests;
mod relay_routes;
#[cfg(test)]
mod relay_routes_tests;
pub(crate) use relay_routes::RelayRoute;

/// Global handle to the DialogScheduler, set during app startup. Used by the
/// device-routing background task to execute commands received from peer
/// devices (ExecuteOnDevice).
static DIALOG_SCHEDULER: OnceLock<Arc<openbitfun_core::agentic::coordination::DialogScheduler>> =
    OnceLock::new();

/// Set the global scheduler handle. Called once during app startup.
pub fn set_dialog_scheduler(
    scheduler: Arc<openbitfun_core::agentic::coordination::DialogScheduler>,
) {
    let _ = DIALOG_SCHEDULER.set(scheduler);
}

/// AppHandle used by the device-routing background task to emit UI events
/// (presence / settings-applied) without requiring a Tauri command context.
static ACCOUNT_APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();

/// Store the app handle for account device-routing events. Called once during setup.
pub fn set_account_app_handle(app: AppHandle) {
    let _ = ACCOUNT_APP_HANDLE.set(app);
}

/// Shared AppHandle for account / peer-host bridges.
pub fn account_app_handle() -> Option<&'static AppHandle> {
    ACCOUNT_APP_HANDLE.get()
}

/// Current device id for peer capability probes.
pub fn current_device_id_for_peer() -> Result<String, String> {
    Ok(current_device_identity()?.device_id)
}

/// Host glue for the neutral account runtime in
/// `openbitfun_core::service::remote_connect::host_runtime`. Each method
/// replays the desktop behavior the moved runtime used to call inline.
struct DesktopAccountRuntimeSink;

#[async_trait::async_trait]
impl AccountRuntimeEventSink for DesktopAccountRuntimeSink {
    fn emit_account_event(&self, event: &str, payload: serde_json::Value) {
        if let Some(app) = ACCOUNT_APP_HANDLE.get() {
            if let Err(e) = app.emit(event, payload) {
                log::warn!("Failed to emit {event}: {e}");
            }
        }
    }

    fn disconnect_route_controllers(&self, route: RelayRoute, reason: &'static str) {
        crate::api::peer_host_invoke::disconnect_route_controllers(route);
        log::debug!("Peer controller delivery targets cleared: route={route:?}, reason={reason}");
    }

    async fn stop_lan(&self) {
        relay_routes::stop_lan().await;
    }

    fn host_stream_notifier(
        &self,
        route: RelayRoute,
    ) -> Arc<dyn openbitfun_core::service::remote_connect::host_stream::HostStreamNotifier> {
        Arc::new(DesktopHostStreamNotifier(route))
    }

    fn retain_online_controllers(&self, route: RelayRoute, online_ids: &HashSet<String>) {
        crate::api::peer_host_invoke::retain_online_controllers(route, online_ids);
    }

    async fn handle_execute_on_device(
        &self,
        session_id: Option<String>,
        content: String,
        agent_type: Option<String>,
        workspace_path: Option<String>,
    ) -> bool {
        let Some(scheduler) = DIALOG_SCHEDULER.get() else {
            log::warn!("DialogScheduler not available for ExecuteOnDevice");
            return false;
        };
        use openbitfun_core::agentic::coordination::{DialogSubmissionPolicy, DialogTriggerSource};
        let session_id = session_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let policy = DialogSubmissionPolicy::for_source(DialogTriggerSource::RemoteRelay);
        let workspace = match resolve_requested_local_workspace_path(workspace_path.as_deref()) {
            Ok(path) => path,
            Err(error) => {
                log::warn!("ExecuteOnDevice rejected invalid workspace: {error}");
                return true;
            }
        };
        let agent = agent_type.unwrap_or_else(|| "Standard".to_string());
        if let Err(e) = scheduler
            .submit(
                session_id,
                content,
                None,
                None,
                agent,
                Some(workspace),
                None,
                None,
                policy,
                None,
                None,
                None,
            )
            .await
        {
            log::warn!("ExecuteOnDevice failed: {e}");
        }
        false
    }

    async fn dispatch_local_remote_command(
        &self,
        command: &openbitfun_core::service::remote_connect::remote_server::RemoteCommand,
        route: RelayRoute,
        source_device_id: &str,
    ) -> anyhow::Result<serde_json::Value> {
        execute_local_remote_command(command, route, source_device_id).await
    }
}

/// Install the desktop host glue for the neutral account runtime. Called once
/// during app setup, before any account runtime use.
pub fn install_desktop_account_runtime() {
    openbitfun_core::service::remote_connect::host_runtime::install_account_runtime_sink(Arc::new(
        DesktopAccountRuntimeSink,
    ));
}

/// Delivers host stream hints as encrypted `DeviceEvent`s to the one device
/// that subscribed. Only the stream id, epoch and cursor travel; the controller
/// reads content back over RPC, so the relay forwards nothing it could store.
struct DesktopHostStreamNotifier(RelayRoute);

impl openbitfun_core::service::remote_connect::host_stream::HostStreamNotifier
    for DesktopHostStreamNotifier
{
    fn notify(&self, target_device_id: &str, payload: serde_json::Value) {
        send_peer_device_event_to(
            self.0,
            target_device_id.to_owned(),
            openbitfun_core::service::remote_connect::host_stream::HOST_STREAM_CHANGED_EVENT
                .to_owned(),
            payload,
        );
    }
}

/// Emit granular auto-sync progress for the account login / devices UI.
pub fn fanout_peer_device_event(event: String, payload: serde_json::Value) {
    if crate::api::peer_host_invoke::attached_controllers().is_empty() {
        return;
    }
    for route in RelayRoute::ALL {
        enqueue_peer_device_event(
            route,
            PeerEventTargets::AttachedControllers,
            event.clone(),
            payload.clone(),
        );
    }
}

/// Send one `DeviceEvent` to a specific account device, attached or not.
fn send_peer_device_event_to(
    route: RelayRoute,
    target_device_id: String,
    event: String,
    payload: serde_json::Value,
) {
    enqueue_peer_device_event(
        route,
        PeerEventTargets::Device(target_device_id),
        event,
        payload,
    );
}

fn enqueue_peer_device_event(
    route: RelayRoute,
    targets: PeerEventTargets,
    event: String,
    payload: serde_json::Value,
) {
    let Some(routing_owner) = with_route_state(route, |state| state.owner.clone())
        .filter(|owner| route.is_current(owner.account_generation))
    else {
        return;
    };
    let tx = PEER_EVENT_FANOUT_TX.get_or_init(|| {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<PeerEventFanoutItem>();
        tokio::spawn(async move {
            while let Some(item) = rx.recv().await {
                fanout_peer_device_event_once(item).await;
            }
        });
        tx
    });
    if let Err(e) = tx.send(PeerEventFanoutItem {
        routing_owner,
        targets,
        event,
        payload,
    }) {
        log::debug!("peer event fanout queue closed: {e}");
    }
}

enum PeerEventTargets {
    AttachedControllers,
    Device(String),
}

struct PeerEventFanoutItem {
    routing_owner: DeviceRoutingOwner,
    targets: PeerEventTargets,
    event: String,
    payload: serde_json::Value,
}

static PEER_EVENT_FANOUT_TX: OnceLock<tokio::sync::mpsc::UnboundedSender<PeerEventFanoutItem>> =
    OnceLock::new();

async fn fanout_peer_device_event_once(item: PeerEventFanoutItem) {
    let mut cancelled = item.routing_owner.route.cancellation().subscribe();
    tokio::select! {
        biased;
        _ = cancelled.changed() => {},
        _ = fanout_peer_device_event_current(item) => {}
    }
}

async fn fanout_peer_device_event_current(item: PeerEventFanoutItem) {
    let Some(_routing_effect) = lock_current_device_routing(&item.routing_owner).await else {
        return;
    };
    let targets = match &item.targets {
        PeerEventTargets::AttachedControllers => {
            crate::api::peer_host_invoke::attached_route_controllers(item.routing_owner.route)
        }
        PeerEventTargets::Device(device_id) => vec![device_id.clone()],
    };
    if targets.is_empty() {
        return;
    }
    let (session, relay_url) = match item
        .routing_owner
        .route
        .context(item.routing_owner.account_generation)
        .await
    {
        Ok(ctx) => ctx,
        Err(e) => {
            log::debug!("peer event fanout skipped (no account): {e}");
            return;
        }
    };
    if session.token != item.routing_owner.account_token
        || !device_routing_owner_is_current(&item.routing_owner).await
    {
        return;
    }
    use openbitfun_core::service::remote_connect::remote_server::RemoteCommand;
    let mut payload = item.payload;
    if let Err(error) = openbitfun_core_types::agent_identity_wire::translate_agent_identity_fields(
        &mut payload,
        openbitfun_core_types::agent_identity_wire::AgentIdentityDialect::Legacy,
    ) {
        log::warn!("Peer event contains conflicting Agent profiles; preserving records: {error}");
    }
    let envelope = match serde_json::to_string(&RemoteCommand::DeviceEvent {
        event: item.event.clone(),
        payload,
    }) {
        Ok(s) => s,
        Err(e) => {
            log::warn!("peer event fanout serialize failed: {e}");
            return;
        }
    };
    for target in targets {
        let before_send = session.peer_message_guard();
        let (encrypted_data, nonce, uses_zstd) = match session
            .encrypt_for_peer_with_encoding(&relay_url, &target, &envelope)
            .await
        {
            Ok(value) => value,
            Err(error) => {
                log::warn!("peer event fanout encrypt failed: {error}");
                continue;
            }
        };
        let correlation_id = uuid::Uuid::new_v4().to_string();
        if let Err(e) = send_device_message_with_routing_lease(
            &item.routing_owner,
            &target,
            &correlation_id,
            &encrypted_data,
            &nonce,
            || before_send(uses_zstd),
        )
        .await
        {
            log::debug!("peer event fanout to {target} failed: {e}");
        }
    }
}

/// Whether the given UI event would currently be fanned out to attached Peer
/// Mode controllers. Callers can use this to avoid cloning/serializing payloads
/// when no fanout will happen.
pub fn peer_ui_event_fanout_active(event: &str) -> bool {
    should_fanout_peer_ui_event(event)
        && !crate::api::peer_host_invoke::attached_controllers().is_empty()
}

/// Fan-out non-agentic UI events to attached Peer Mode controllers when needed.
pub fn maybe_fanout_peer_ui_event(event: &str, payload: serde_json::Value) {
    if !peer_ui_event_fanout_active(event) {
        return;
    }
    fanout_peer_device_event(event.to_string(), payload);
}

/// EventEmitter wrapper that mirrors selected UI events to Peer Mode controllers.
pub struct PeerAwareEmitter {
    inner: Arc<dyn openbitfun_core::infrastructure::events::EventEmitter>,
}

impl PeerAwareEmitter {
    pub fn new(inner: Arc<dyn openbitfun_core::infrastructure::events::EventEmitter>) -> Self {
        Self { inner }
    }
}

#[async_trait::async_trait]
impl openbitfun_core::infrastructure::events::EventEmitter for PeerAwareEmitter {
    async fn emit(&self, event_name: &str, payload: serde_json::Value) -> anyhow::Result<()> {
        // Only clone the payload when a peer fanout will actually happen;
        // otherwise move it into the inner emitter zero-copy.
        if peer_ui_event_fanout_active(event_name) {
            self.inner.emit(event_name, payload.clone()).await?;
            fanout_peer_device_event(event_name.to_string(), payload);
        } else {
            self.inner.emit(event_name, payload).await?;
        }
        Ok(())
    }
}

pub fn wrap_peer_aware_emitter(
    inner: Arc<dyn openbitfun_core::infrastructure::events::EventEmitter>,
) -> Arc<dyn openbitfun_core::infrastructure::events::EventEmitter> {
    Arc::new(PeerAwareEmitter::new(inner))
}

/// Check if the account token has been marked expired by the sync loop.
#[tauri::command]
pub async fn account_token_expired() -> bool {
    account_token_expired_impl().await
}

fn register_page_manage_host() {
    set_page_manage_handler(Arc::new(|request| {
        Box::pin(async move {
            if TOKEN_EXPIRED.load(Ordering::Relaxed) {
                return Err("Pages account session expired; sign in again".into());
            }
            let generation = account_context_generation();
            let (session, relay_url) = read_account_context_for_generation(generation).await?;
            openbitfun_core::product_runtime::account_pages::manage_with_account_context(
                &relay_url,
                &session.token,
                request,
                || account_context_is_current(generation),
            )
            .await
        })
    }));
}

fn register_page_deploy_host() {
    set_page_deploy_handler(Arc::new(|slug, version_id| {
        Box::pin(async move {
            let generation = account_context_generation();
            let (session, relay_url) = read_account_context_for_generation(generation).await?;
            let page = list_pages_from_relay(&relay_url, &session.token)
                .await
                .map_err(|e| e.to_string())?
                .into_iter()
                .find(|page| page.slug == slug)
                .ok_or_else(|| {
                    "Page not found; refresh the Page list before deploying".to_string()
                })?;
            let info = deploy_page_version_on_relay(
                &relay_url,
                &session.token,
                &slug,
                &version_id,
                &page.generation,
            )
            .await
            .map_err(|e| e.to_string())?;
            if !account_context_is_current(generation) {
                return Err("account context changed".to_string());
            }
            let mut value = serde_json::to_value(info).map_err(|e| e.to_string())?;
            if let Some(obj) = value.as_object_mut() {
                let path = obj
                    .get("url_path")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let preview_path = obj
                    .get("preview_url_path")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                obj.insert(
                    "url".into(),
                    serde_json::Value::String(join_relay_url(&relay_url, &path)),
                );
                if !preview_path.is_empty() {
                    obj.insert(
                        "preview_url".into(),
                        serde_json::Value::String(join_relay_url(&relay_url, &preview_path)),
                    );
                }
            }
            Ok(value)
        })
    }));
}

fn register_page_publish_host() {
    set_page_publish_handler(Arc::new(|request| {
        Box::pin(async move {
            let generation = account_context_generation();
            let (session, relay_url) = read_account_context_for_generation(generation).await?;
            let result = publish_page_content_on_relay(
                &relay_url,
                &session.token,
                &request.slug,
                &request.visibility,
                request.title.as_deref(),
                request.note.as_deref(),
                request.deploy,
                request.directory.as_deref(),
                request.files.as_ref(),
            )
            .await
            .map_err(|e| e.to_string())?;
            if !account_context_is_current(generation) {
                return Err("account context changed".to_string());
            }
            serde_json::to_value(result).map_err(|e| e.to_string())
        })
    }));
}

// ── Credential persistence (non-secret: username + relay_url only) ──────
// Owned by shared `session_store` so Desktop and CLI use the same hint file.

/// Tauri command: get the persisted credential hint for pre-filling the login form.
#[tauri::command]
pub async fn account_get_credential_hint() -> Option<AccountHint> {
    load_credential_hint()
}

/// Tauri resource directory path for mobile-web, set during app setup.
static MOBILE_WEB_RESOURCE_PATH: OnceLock<PathBuf> = OnceLock::new();

fn bot_control() -> &'static openbitfun_core::service::remote_connect::control::RemoteBotControl {
    static CONTROL: OnceLock<openbitfun_core::service::remote_connect::control::RemoteBotControl> =
        OnceLock::new();
    CONTROL.get_or_init(|| {
        openbitfun_core::service::remote_connect::control::RemoteBotControl::new(
            get_service_holder().clone(),
        )
    })
}

/// ProductControl adapter: all mutations execute on this host without requiring
/// a visible window. Account login remains a separate user-owned flow.
pub(crate) async fn execute_remote_control(
    request: openbitfun_product_domains::remote_control::RemoteControlRequest,
) -> Result<serde_json::Value, String> {
    use openbitfun_product_domains::remote_control::{
        RemoteControlMethod as Method, RemoteControlRequest as Request,
    };
    use serde_json::json;
    ensure_service().await?;
    if matches!(request, Request::Status) {
        let mut status = bot_control()
            .status()
            .await
            .map_err(|error| error.to_string())?;
        status["host"] = json!({"kind":"desktop"});
        status["connections"] = serde_json::to_value(remote_connect_status().await?)
            .map_err(|error| error.to_string())?;
        return Ok(status);
    }
    // Do not open an unanswerable host-only login dialog from a remote Agent.
    read_account_context().await.map_err(|_| {
        "account_required: Sign in to OpenBitFun on the executing Desktop host first".to_string()
    })?;
    match request {
        Request::Start {
            method: Method::MobileWeb,
            ..
        } => {
            let result = remote_connect_start(StartRemoteConnectRequest {
                method: "openbitfun_server".into(),
                lan_ip: None,
            })
            .await?;
            serde_json::to_value(result).map_err(|error| error.to_string())
        }
        Request::Start {
            method: Method::Lan,
            lan_ip,
        } => {
            let result = remote_connect_start(StartRemoteConnectRequest {
                method: "lan".into(),
                lan_ip,
            })
            .await?;
            serde_json::to_value(result).map_err(|error| error.to_string())
        }
        Request::Stop {
            method: Method::MobileWeb,
        } => {
            remote_connect_stop(Some(StopRemoteConnectRequest {
                method: "openbitfun_server".into(),
            }))
            .await?;
            Ok(json!({"stopped":true,"method":"mobile_web"}))
        }
        Request::Stop {
            method: Method::Lan,
        } => {
            remote_connect_stop(Some(StopRemoteConnectRequest {
                method: "lan".into(),
            }))
            .await?;
            Ok(json!({"stopped":true,"method":"lan"}))
        }
        other => {
            let generation = account_context_generation();
            let _account_guard = lock_account_operation(generation).await?;
            let (session, _) = read_account_context_for_generation(generation).await?;
            if let Some(service) = get_service_holder().read().await.as_ref() {
                service.set_bot_account(Some(session.user_id)).await;
            }
            bot_control()
                .execute(other)
                .await
                .map_err(|error| error.to_string())
        }
    }
}

/// Called from Tauri setup to register the resolved resource directory path
/// for the bundled mobile-web files.
pub fn set_mobile_web_resource_path(path: PathBuf) {
    log::info!("Registered mobile-web resource path: {}", path.display());
    let _ = MOBILE_WEB_RESOURCE_PATH.set(path);
}

fn register_page_tool_hosts() {
    register_page_manage_host();
    register_page_deploy_host();
    register_page_publish_host();
}

async fn maintain_device_session() -> anyhow::Result<bool> {
    let generation = account_context_generation();
    let Ok((old, relay_url)) = read_account_context_for_generation(generation).await else {
        return Ok(true);
    };
    let Some(saved) = session_store::renew_session_if_due(false).await? else {
        return Ok(true);
    };
    let generation = if saved.replaces(&old, &relay_url) {
        let Some(mut transition) = begin_account_transition_if_current(generation).await else {
            return Ok(true);
        };
        *get_account_context().write().await = Some(AccountContextState {
            session: AccountSession::new(saved.token, saved.user_id, saved.master_key),
            relay_url,
        });
        transition.make_context_observable();
        let next = account_context_generation();
        ROUTING_INTENT.rotated(generation, next);
        next
    } else if saved.token == old.token
        && device_routing_owner_for_account(generation, &old.token).is_none()
    {
        generation
    } else {
        return Ok(true);
    };
    if ROUTING_INTENT.requested(generation) {
        reconnect_requested_devices(generation)
            .await
            .map_err(anyhow::Error::msg)?;
    }
    Ok(true)
}

fn monitor_remote_control_permission() {
    let mut allowed = device::remote_control_allowed().unwrap_or(false);
    tokio::spawn(async move {
        loop {
            allowed = device::wait_for_remote_control_change(allowed).await;
            if allowed {
                restore_saved_bots().await;
            } else {
                if let Err(error) = remote_connect_stop(None).await {
                    log::warn!("Failed to stop remote control: {error}");
                }
                bot_control().suspend().await;
            }
            if read_account_context().await.is_ok() {
                if let Err(error) = account_connect_devices_with_retry().await {
                    log::warn!("Failed to update account connection after remote control setting changed: {error}");
                }
            }
        }
    });
}

pub fn init_on_startup() {
    register_page_tool_hosts();
    monitor_remote_control_permission();
    tokio::spawn(async {
        let startup_generation = account_context_generation();
        let error = session_store::renew_session_if_due(false).await.err();
        if let Some(error) = &error {
            log::warn!("Startup device credential maintenance failed: {error}");
        }
        session_store::schedule_renewal_checks(
            RENEWAL_WAKE.clone(),
            error.is_some(),
            maintain_device_session,
        );
        // Restore persisted account session (if any) before anything else
        // so that device routing and bot delegation work on restart.
        match session_store::load_session_detailed() {
            Ok(Some(loaded)) => {
                let user_id = loaded.user_id.clone();
                let relay_url = match normalize_relay_url(&loaded.relay_url) {
                    Ok(url) => url,
                    Err(error) => {
                        log::warn!("Ignoring invalid persisted relay URL: {error}");
                        // Keep the record intact. A newer build, repaired
                        // configuration, or explicit user action may recover
                        // it; startup validation must never become data loss.
                        sync_account_login_capability(false);
                        if let Err(error) = ensure_service().await {
                            log::warn!("Remote connect startup init failed: {error}");
                        }
                        return;
                    }
                };
                if openbitfun_services_integrations::remote_connect::account::persisted_relay_requires_migration(&relay_url) {
                    if let Some(device_id) = loaded.device_id.as_deref() {
                        if let Err(error) = DeviceIdentity::adopt_account_device_id(device_id) {
                            log::warn!("Failed to adopt migrating account device id: {error}");
                            return;
                        }
                    }
                    if let Err(error) = ensure_service().await {
                        log::warn!("Remote connect startup init failed: {error}");
                        return;
                    }
                    match login_account_on_relay_for_generation(openbitfun_product_domains::account::DEFAULT_RELAY_URL.to_string(), Some(startup_generation)).await {
                        Ok(_) => {
                            if let Err(error) = account_connect_devices_with_retry().await {
                                log::warn!("New Relay routing failed: {error}");
                            }
                            restore_saved_bots().await;
                        }
                        Err(error) => {
                            sync_account_login_capability(false);
                            log::warn!("New Relay sign-in required; previous credential retained: {error}");
                            if let Err(error) = ensure_service().await {
                                log::warn!("Remote connect startup init failed: {error}");
                            }
                        }
                    }
                    return;
                }
                let Some(restore_guard) =
                    begin_account_transition_if_current(startup_generation).await
                else {
                    log::info!(
                        "Skipped persisted session restore after a newer account transition"
                    );
                    if let Err(error) = ensure_service().await {
                        log::warn!("Remote connect startup init failed: {error}");
                    }
                    return;
                };
                if let Some(device_id) = loaded.device_id.as_deref() {
                    if let Err(e) = DeviceIdentity::adopt_account_device_id(device_id) {
                        log::warn!("Failed to adopt restored session device_id: {e}");
                    }
                }
                let session = AccountSession::new(loaded.token, user_id.clone(), loaded.master_key);
                *get_account_context().write().await = Some(AccountContextState {
                    session,
                    relay_url: relay_url.clone(),
                });
                sync_account_login_capability(true);
                log::info!("Restored account session for user {user_id}");
                drop(restore_guard);

                // Initialize the remote-connect service if not yet ready.
                if let Err(e) = ensure_service().await {
                    log::warn!("Remote connect startup init failed: {e}");
                }

                // Re-register delegated identity providers for mobile-web / bots.
                register_delegated_identity_providers().await;

                // Best-effort: restore bot connections now that delegated
                // identity is available again.
                restore_saved_bots().await;

                // Re-establish device routing WebSocket in the background.
                // Uses the same Tauri command logic — fire and forget.
                tokio::spawn(async {
                    match account_connect_devices_with_retry().await {
                        Ok(_) => log::info!("Device routing restored on startup"),
                        Err(e) => log::warn!("Startup device connect failed: {e}"),
                    }
                });
            }
            Ok(None) => {
                sync_account_login_capability(false);
                // No persisted session — normal for first-time users.
                if let Err(e) = ensure_service().await {
                    log::warn!("Remote connect startup init failed: {e}");
                }
            }
            Err(e) => {
                sync_account_login_capability(false);
                log::warn!("Failed to load persisted session: {e}");
                if let Err(e) = ensure_service().await {
                    log::warn!("Remote connect startup init failed: {e}");
                }
            }
        }
    });
}

/// Synchronous cleanup called when the application exits.
pub fn cleanup_on_exit() {
    log::info!("Remote connect cleanup completed on exit");
}

async fn ensure_service() -> Result<(), String> {
    let holder = get_service_holder();
    if holder.read().await.is_some() {
        return Ok(());
    }
    let mut guard = holder.write().await;
    if guard.is_some() {
        return Ok(());
    }
    *guard = Some(
        new_remote_connect_service(RemoteConnectConfig {
            mobile_web_dir: detect_mobile_web_dir(),
            ..RemoteConnectConfig::default()
        })
        .map_err(|error| format!("init remote connect: {error}"))?,
    );
    drop(guard);
    restore_saved_bots().await;
    Ok(())
}

fn new_remote_connect_service(config: RemoteConnectConfig) -> anyhow::Result<RemoteConnectService> {
    RemoteConnectService::new(config, Arc::new(DesktopEmbeddedRelayHost::default()))
}

/// Restore any bot connections that were previously saved to disk.
async fn restore_saved_bots() {
    let generation = account_context_generation();
    let Ok(_account_guard) = lock_account_operation(generation).await else {
        return;
    };
    let Ok((session, _)) = read_account_context_for_generation(generation).await else {
        return;
    };
    if let Err(error) = bot_control().restore(&session.user_id).await {
        log::warn!("Failed to restore saved bot state: {error}");
    }
}

/// Auto-detect the mobile-web build output directory.
fn detect_mobile_web_dir() -> Option<String> {
    if let Ok(dir) = std::env::var("OPENBITFUN_MOBILE_WEB_DIR") {
        let p = std::path::Path::new(&dir);
        if p.join("index.html").exists() {
            log::info!("Using OPENBITFUN_MOBILE_WEB_DIR: {dir}");
            return Some(dir);
        }
        log::warn!("OPENBITFUN_MOBILE_WEB_DIR set but index.html not found: {dir}");
    }

    if let Some(resource_path) = MOBILE_WEB_RESOURCE_PATH.get() {
        if is_valid_mobile_web_dir(resource_path) {
            let dir = resource_path.to_string_lossy().into_owned();
            log::info!("Using Tauri bundled mobile-web: {dir}");
            return Some(dir);
        }
        log::debug!(
            "Tauri resource path registered but not a valid mobile-web dir: {}",
            resource_path.display()
        );
    }

    if let Some(dir) = detect_from_exe() {
        return Some(dir);
    }

    if let Some(dir) = detect_from_cwd() {
        return Some(dir);
    }

    log::warn!("mobile-web dist directory not found; LAN mode will not serve static files");
    None
}

fn detect_from_exe() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let exe_dir = exe.parent()?;

    let mut candidates: Vec<PathBuf> = Vec::new();

    if cfg!(target_os = "macos") {
        // Primary: tauri.conf.json maps dist -> mobile-web/dist in Resources
        candidates.push(exe_dir.join("../Resources/mobile-web/dist"));
        // Fallback: legacy layout without dist subdirectory
        candidates.push(exe_dir.join("../Resources/mobile-web"));
        // Fallback: array-format bundling may place files at Resources/dist directly
        candidates.push(exe_dir.join("../Resources/dist"));
    }
    candidates.push(exe_dir.join("mobile-web/dist"));
    candidates.push(exe_dir.join("mobile-web"));
    candidates.push(exe_dir.join("resources/mobile-web/dist"));
    candidates.push(exe_dir.join("resources/mobile-web"));

    if cfg!(target_os = "linux") {
        candidates.push(exe_dir.join("../lib/openbitfun/mobile-web/dist"));
        candidates.push(exe_dir.join("../lib/openbitfun/mobile-web"));
        candidates.push(exe_dir.join("../share/openbitfun/mobile-web/dist"));
        candidates.push(exe_dir.join("../share/openbitfun/mobile-web"));
        candidates.push(exe_dir.join("../share/com.openbitfun.desktop/mobile-web/dist"));
        candidates.push(exe_dir.join("../share/com.openbitfun.desktop/mobile-web"));
    }

    check_candidates(&candidates, "exe-relative")
}

fn detect_from_cwd() -> Option<String> {
    let cwd = std::env::current_dir().ok()?;
    let candidates = [
        cwd.join("src/mobile-web/dist"),
        cwd.join("../../mobile-web/dist"),
        cwd.join("../mobile-web/dist"),
    ];

    check_candidates(&candidates, "cwd-relative")
}

fn check_candidates(candidates: &[PathBuf], source: &str) -> Option<String> {
    for candidate in candidates {
        if is_valid_mobile_web_dir(candidate) {
            if let Ok(abs) = candidate.canonicalize() {
                log::info!("Detected mobile-web dir ({}): {}", source, abs.display());
                return Some(abs.to_string_lossy().into_owned());
            }
        }
    }
    None
}

fn is_valid_mobile_web_dir(dir: &std::path::Path) -> bool {
    dir.join("index.html").exists() && dir.join("assets").is_dir()
}

// ── Request / Response DTOs ────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct StartRemoteConnectRequest {
    pub method: String,
    pub lan_ip: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RelayConnectionStatus {
    pub method: String,
    pub relay_connected: bool,
    pub relay_url: Option<String>,
    pub clients: Vec<openbitfun_services_integrations::remote_connect::RemoteControlClient>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RemoteConnectStatusResponse {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connections: Vec<RelayConnectionStatus>,
    pub relay_connected: bool,
    pub relay_url: Option<String>,
    pub active_method: Option<ConnectionMethod>,
    pub clients: Vec<openbitfun_services_integrations::remote_connect::RemoteControlClient>,
    pub bot_connected: Option<String>,
    pub bot_verbose_mode: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_control_allowed: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct ConnectionMethodInfo {
    pub id: String,
    pub name: String,
    pub available: bool,
    pub description: String,
}

#[derive(Debug, Serialize)]
pub struct DeviceInfo {
    pub device_id: String,
    pub device_name: String,
    pub mac_address: String,
}

#[derive(Debug, Serialize)]
pub struct LanNetworkInterface {
    pub interface_name: String,
    pub ip: String,
    pub gateway_ip: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct LanNetworkInfo {
    pub local_ip: String,
    pub gateway_ip: Option<String>,
    pub available_ips: Vec<LanNetworkInterface>,
}

fn detect_default_gateway_ip() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let output = openbitfun_core::util::process_manager::create_command("route")
            .args(["-n", "get", "default"])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let re = Regex::new(r"(?m)^\s*gateway:\s*([0-9]+\.[0-9]+\.[0-9]+\.[0-9]+)\s*$").ok()?;
        return re
            .captures(&stdout)
            .and_then(|c| c.get(1).map(|m| m.as_str().to_string()));
    }

    #[cfg(target_os = "linux")]
    {
        let output = openbitfun_core::util::process_manager::create_command("ip")
            .args(["route", "show", "default"])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let re = Regex::new(r"(?m)^default\s+via\s+([0-9]+\.[0-9]+\.[0-9]+\.[0-9]+)\b").ok()?;
        return re
            .captures(&stdout)
            .and_then(|c| c.get(1).map(|m| m.as_str().to_string()));
    }

    #[cfg(target_os = "windows")]
    {
        let output = openbitfun_core::util::process_manager::create_command("route")
            .args(["print", "-4"])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let re =
            Regex::new(r"(?m)^\s*0\.0\.0\.0\s+0\.0\.0\.0\s+([0-9]+\.[0-9]+\.[0-9]+\.[0-9]+)\s+")
                .ok()?;
        return re
            .captures(&stdout)
            .and_then(|c| c.get(1).map(|m| m.as_str().to_string()));
    }

    #[allow(unreachable_code)]
    None
}

/// Detect per-interface gateway IPs by parsing the system routing table.
///
/// Returns a map keyed by interface identifier (interface name on macOS/Linux,
/// interface IP on Windows) → gateway IP.  Only interfaces that have a default
/// route entry appear in the map.
fn detect_interface_gateways() -> HashMap<String, String> {
    let mut map = HashMap::new();

    #[cfg(target_os = "macos")]
    {
        if let Ok(output) = openbitfun_core::util::process_manager::create_command("netstat")
            .args(["-rn", "-f", "inet"])
            .output()
        {
            if output.status.success() {
                let stdout = String::from_utf8_lossy(&output.stdout);
                // Lines look like:
                //   default            192.168.1.1       UGScg    en0
                for line in stdout.lines() {
                    let parts: Vec<&str> = line.split_whitespace().collect();
                    if parts.len() >= 4 && parts[0] == "default" {
                        let gateway = parts[1];
                        let netif = parts[3];
                        if is_ipv4(gateway) {
                            map.insert(netif.to_string(), gateway.to_string());
                        }
                    }
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(output) = openbitfun_core::util::process_manager::create_command("ip")
            .args(["route", "show", "default"])
            .output()
        {
            if output.status.success() {
                let stdout = String::from_utf8_lossy(&output.stdout);
                // Lines look like:
                //   default via 192.168.1.1 dev eth0 proto dhcp metric 100
                for line in stdout.lines() {
                    let parts: Vec<&str> = line.split_whitespace().collect();
                    let mut via = None;
                    let mut dev = None;
                    for i in 0..parts.len() {
                        match parts[i] {
                            "via" if i + 1 < parts.len() => via = Some(parts[i + 1]),
                            "dev" if i + 1 < parts.len() => dev = Some(parts[i + 1]),
                            _ => {}
                        }
                    }
                    if let (Some(gw), Some(iface)) = (via, dev) {
                        if is_ipv4(gw) {
                            map.insert(iface.to_string(), gw.to_string());
                        }
                    }
                }
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        if let Ok(output) = openbitfun_core::util::process_manager::create_command("route")
            .args(["print", "-4"])
            .output()
        {
            if output.status.success() {
                let stdout = String::from_utf8_lossy(&output.stdout);
                // Lines look like:
                //   0.0.0.0  0.0.0.0  192.168.1.1  192.168.1.2  25
                // Column 3 = gateway, column 4 = interface IP
                for line in stdout.lines() {
                    let parts: Vec<&str> = line.split_whitespace().collect();
                    if parts.len() >= 4
                        && parts[0] == "0.0.0.0"
                        && parts[1] == "0.0.0.0"
                        && is_ipv4(parts[2])
                        && is_ipv4(parts[3])
                    {
                        // Key by interface IP so it can be matched later
                        map.insert(parts[3].to_string(), parts[2].to_string());
                    }
                }
            }
        }
    }

    map
}

/// Quick check whether a string looks like an IPv4 address.
fn is_ipv4(s: &str) -> bool {
    s.split('.').count() == 4 && s.split('.').all(|p| p.parse::<u8>().is_ok())
}

#[tauri::command]
pub async fn remote_connect_get_device_info() -> Result<DeviceInfo, String> {
    ensure_service().await?;
    // Always read the persisted/account-adopted identity — not a stale copy
    // captured when RemoteConnectService was first constructed.
    let id = DeviceIdentity::from_current_machine().map_err(|e| format!("detect device: {e}"))?;
    Ok(DeviceInfo {
        device_id: id.device_id,
        device_name: id.device_name,
        mac_address: id.mac_address,
    })
}

#[tauri::command]
pub async fn remote_connect_get_lan_ip() -> Result<String, String> {
    lan::get_local_ip().map_err(|e| format!("get local ip: {e}"))
}

#[tauri::command]
pub async fn remote_connect_get_lan_network_info() -> Result<LanNetworkInfo, String> {
    let interfaces = lan::list_local_ips().map_err(|e| format!("list local ips: {e}"))?;
    let local_ip = interfaces
        .first()
        .map(|e| e.ip.clone())
        .ok_or_else(|| "no local IPv4 addresses found".to_string())?;
    let gateway_ip = detect_default_gateway_ip();
    // Build per-interface gateway map once from the routing table.
    let gateway_map = detect_interface_gateways();
    let available_ips = interfaces
        .into_iter()
        .map(|e| {
            // Look up by interface name (macOS/Linux) or by IP (Windows).
            let gw = gateway_map
                .get(&e.interface_name)
                .or_else(|| gateway_map.get(&e.ip))
                .cloned();
            LanNetworkInterface {
                gateway_ip: gw,
                interface_name: e.interface_name,
                ip: e.ip,
            }
        })
        .collect();
    Ok(LanNetworkInfo {
        local_ip,
        gateway_ip,
        available_ips,
    })
}

#[tauri::command]
pub async fn remote_connect_get_methods() -> Result<Vec<ConnectionMethodInfo>, String> {
    ensure_service().await?;
    let holder = get_service_holder();
    let guard = holder.read().await;
    let service = guard.as_ref().ok_or("service not initialized")?;
    let methods = service.available_methods().await;

    let infos = methods
        .into_iter()
        .map(|m| match m {
            ConnectionMethod::Lan { .. } => ConnectionMethodInfo {
                id: "lan".into(),
                name: "LAN".into(),
                available: true,
                description: "Same local network".into(),
            },
            ConnectionMethod::OpenBitFunServer => ConnectionMethodInfo {
                id: "openbitfun_server".into(),
                name: "OpenBitFun Server".into(),
                available: true,
                description: "Official OpenBitFun relay".into(),
            },
            ConnectionMethod::BotFeishu => ConnectionMethodInfo {
                id: "bot_feishu".into(),
                name: "Feishu Bot".into(),
                available: true,
                description: "Via Feishu messenger".into(),
            },
            ConnectionMethod::BotTelegram => ConnectionMethodInfo {
                id: "bot_telegram".into(),
                name: "Telegram Bot".into(),
                available: true,
                description: "Via Telegram".into(),
            },
            ConnectionMethod::BotWeixin => ConnectionMethodInfo {
                id: "bot_weixin".into(),
                name: "WeChat (Weixin)".into(),
                available: true,
                description: "Via WeChat iLink bot".into(),
            },
        })
        .collect();

    Ok(infos)
}

fn parse_connection_method(
    method: &str,
    lan_ip: Option<String>,
) -> Result<ConnectionMethod, String> {
    match method {
        "lan" => Ok(ConnectionMethod::Lan {
            ip: lan_ip.filter(|s| !s.is_empty()),
        }),
        "openbitfun_server" => Ok(ConnectionMethod::OpenBitFunServer),
        "bot_feishu" => Ok(ConnectionMethod::BotFeishu),
        "bot_telegram" => Ok(ConnectionMethod::BotTelegram),
        "bot_weixin" => Ok(ConnectionMethod::BotWeixin),
        _ => Err(format!("unknown connection method: {method}")),
    }
}

/// Whether the official route already serves the signed-in account on the
/// endpoint of [`prepared_relay_url`]: its device routing is owned by the
/// current account generation and token and its transport is up (connected,
/// or reconnecting by itself).
///
/// Showing the invitation of such a route needs no sign-in and no connection.
/// Presence is deliberately not consulted: it arrives after the connection
/// and is empty while the transport reconnects, and neither is a reason to
/// replace a route that controllers may be attached to.
async fn official_route_is_serving(prepared_relay_url: &str) -> bool {
    let generation = account_context_generation();
    let Ok((session, relay_url)) = read_account_context_for_generation(generation).await else {
        return false;
    };
    if relay_requires_account_login(Some(&relay_url), prepared_relay_url) {
        return false;
    }
    let Some(owner) = device_routing_owner_for_account(generation, &session.token) else {
        return false;
    };
    if !device_routing_owner_is_current(&owner).await {
        return false;
    }
    match get_service_holder().read().await.as_ref() {
        Some(service) => service.is_device_connected().await,
        None => false,
    }
}

/// Start a connection method and return its invitation.
///
/// For a Relay route that is already connected this only returns the
/// invitation again: the route is not signed in again, not reconnected and
/// not restarted, its routing owner and attached controllers stay as they
/// are, and a failure to build the invitation leaves it running. The dialog
/// relies on that and calls this whenever it needs the link.
///
/// A LAN route is one endpoint per interface. It is reused when the request
/// names no interface or the one it uses (also when that one was chosen
/// automatically at start); a request for another interface restarts it there.
#[tauri::command]
pub async fn remote_connect_start(
    request: StartRemoteConnectRequest,
) -> Result<ConnectionResult, String> {
    ensure_service().await?;
    let method = parse_connection_method(&request.method, request.lan_ip)?;
    let _start_stop = RELAY_START_STOP_LOCK.lock().await;
    device::require_remote_control().map_err(|e| e.to_string())?;
    if matches!(
        method,
        ConnectionMethod::BotFeishu | ConnectionMethod::BotTelegram | ConnectionMethod::BotWeixin
    ) {
        // IM transports also require the signed-in account before pairing.
        if read_account_context().await.is_err() {
            account_login(AccountAuthRequest {}).await?;
        }
        let generation = account_context_generation();
        let _account_guard = lock_account_operation(generation).await?;
        let (session, _) = read_account_context_for_generation(generation).await?;
        if let Some(service) = get_service_holder().read().await.as_ref() {
            service.set_bot_account(Some(session.user_id)).await;
        }
        let bot_type = match method {
            ConnectionMethod::BotFeishu => "feishu",
            ConnectionMethod::BotTelegram => "telegram",
            _ => "weixin",
        };
        return bot_control()
            .start_connection(bot_type)
            .await
            .map_err(|error| error.to_string());
    }
    if matches!(method, ConnectionMethod::Lan { .. }) {
        return relay_routes::start_lan(method).await;
    }
    let relay_url = {
        let holder = get_service_holder().read().await;
        holder
            .as_ref()
            .ok_or("service not initialized")?
            .prepare_relay(&method)
            .await
            .map_err(|e| e.to_string())?
    };
    if official_route_is_serving(&relay_url).await {
        // Already connected: hand out the invitation and touch nothing else.
        let holder = get_service_holder().read().await;
        return holder
            .as_ref()
            .ok_or("service not initialized")?
            .start(method)
            .await
            .map_err(|e| format!("start remote connect: {e}"));
    }
    let result = async {
        let current_url = read_account_context().await.ok().map(|(_, url)| url);
        if relay_requires_account_login(current_url.as_deref(), &relay_url) {
            login_account_on_relay(relay_url).await?;
        }
        account_connect_devices().await?;
        let holder = get_service_holder().read().await;
        holder
            .as_ref()
            .ok_or("service not initialized")?
            .start(method)
            .await
            .map_err(|e| format!("start remote connect: {e}"))
    }
    .await;
    if result.is_err() {
        stop_and_clear_device_routing("Relay connection failed").await;
        if let Some(service) = get_service_holder().read().await.as_ref() {
            service.stop_relay().await;
        }
    }
    result
}

#[derive(Debug, Deserialize)]
pub struct StopRemoteConnectRequest {
    pub method: String,
}

#[tauri::command]
pub async fn remote_connect_stop(request: Option<StopRemoteConnectRequest>) -> Result<(), String> {
    let selected = request
        .map(|request| match request.method.as_str() {
            "lan" => Ok(RelayRoute::Lan),
            "openbitfun_server" => Ok(RelayRoute::Official),
            _ => Err("unknown Relay connection method".to_string()),
        })
        .transpose()?;
    let _start_stop = RELAY_START_STOP_LOCK.lock().await;
    let _boundary = ACCOUNT_TRANSITION_BOUNDARY_LOCK.lock().await;
    // Omitted request preserves the old stop-all contract for older clients.
    if selected.is_none() || selected == Some(RelayRoute::Lan) {
        relay_routes::stop_lan().await;
    }
    if selected.is_none() || selected == Some(RelayRoute::Official) {
        stop_and_clear_device_routing("Relay stopped").await;
        if let Some(service) = get_service_holder().read().await.as_ref() {
            service.stop_relay().await;
        }
    }
    Ok(())
}

#[tauri::command]
pub async fn remote_connect_stop_bot() -> Result<(), String> {
    for method in ["weixin", "telegram", "feishu"] {
        bot_control()
            .stop(method)
            .await
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[tauri::command]
pub async fn remote_connect_status() -> Result<RemoteConnectStatusResponse, String> {
    ensure_service().await?;

    let mut connections = Vec::new();
    for route in RelayRoute::ALL {
        let holder = route.service().read().await;
        if let Some(service) = holder.as_ref() {
            let owner = with_route_state(route, |state| state.owner.clone());
            let connected = match owner.as_ref() {
                Some(owner) => {
                    device_routing_owner_is_current(owner).await
                        && service.is_device_connected().await
                }
                None => false,
            };
            let clients = owner
                .as_ref()
                .filter(|_| connected)
                .map(|owner| account_control_clients(owner, std::time::Instant::now()).0)
                .unwrap_or_default();
            connections.push(RelayConnectionStatus {
                method: match route {
                    RelayRoute::Official => "openbitfun_server",
                    RelayRoute::Lan => "lan",
                }
                .into(),
                relay_connected: connected,
                relay_url: service.device_relay_url().await,
                clients,
            });
        }
    }
    let holder = get_service_holder();
    let guard = holder.read().await;
    let service = guard.as_ref().ok_or("service not initialized")?;
    let relay_connected = service.is_device_connected().await;
    let relay_url = service.device_relay_url().await;
    let clients = account_control_snapshot(std::time::Instant::now())
        .await
        .map(|(_, clients, _)| clients)
        .unwrap_or_default();
    Ok(RemoteConnectStatusResponse {
        connections,
        relay_connected,
        relay_url,
        active_method: service.active_method().await,
        clients,
        bot_connected: service.bot_connected_info().await,
        bot_verbose_mode: bot::load_bot_persistence().verbose_mode,
        remote_control_allowed: Some(device::remote_control_allowed().map_err(|e| e.to_string())?),
    })
}

#[derive(Deserialize)]
pub struct SetRemoteControlRequest {
    allowed: bool,
}

#[tauri::command]
pub async fn remote_connect_set_allowed(request: SetRemoteControlRequest) -> Result<(), String> {
    device::set_remote_control_allowed(request.allowed).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn remote_connect_get_form_state() -> Result<bot::RemoteConnectFormState, String> {
    Ok(bot::load_bot_persistence().form_state)
}

#[tauri::command]
pub async fn remote_connect_set_form_state(
    request: bot::RemoteConnectFormState,
) -> Result<(), String> {
    bot::update_bot_persistence(|data| data.form_state = request);
    Ok(())
}

#[derive(Debug, Deserialize)]
pub struct ConfigureBotRequest {
    pub bot_type: String,
    pub app_id: Option<String>,
    pub app_secret: Option<String>,
    pub bot_token: Option<String>,
    pub weixin_ilink_token: Option<String>,
    pub weixin_base_url: Option<String>,
    pub weixin_bot_account_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct WeixinQrStartRequest {
    pub base_url: Option<String>,
    pub existing_ilink_token: Option<String>,
    pub existing_bot_account_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct WeixinQrPollRequest {
    pub session_key: String,
    pub base_url: Option<String>,
    pub verify_code: Option<String>,
}

#[tauri::command]
pub async fn remote_connect_configure_bot(request: ConfigureBotRequest) -> Result<(), String> {
    ensure_service().await?;
    let bot_config = match request.bot_type.as_str() {
        "feishu" => BotConfig::Feishu {
            app_id: request.app_id.unwrap_or_default(),
            app_secret: request.app_secret.unwrap_or_default(),
        },
        "telegram" => BotConfig::Telegram {
            bot_token: request.bot_token.unwrap_or_default(),
        },
        "weixin" => BotConfig::Weixin {
            ilink_token: request.weixin_ilink_token.unwrap_or_default(),
            base_url: request.weixin_base_url.unwrap_or_default(),
            bot_account_id: request.weixin_bot_account_id.unwrap_or_default(),
        },
        _ => return Err(format!("unknown bot type: {}", request.bot_type)),
    };

    bot_control()
        .configure(bot_config)
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn remote_connect_weixin_qr_start(
    request: WeixinQrStartRequest,
) -> Result<weixin::WeixinQrStartResponse, String> {
    weixin::weixin_qr_start_with_existing(
        request.base_url,
        request.existing_ilink_token,
        request.existing_bot_account_id,
    )
    .await
    .map_err(|e| format!("weixin qr start: {e}"))
}

#[tauri::command]
pub async fn remote_connect_weixin_qr_poll(
    request: WeixinQrPollRequest,
) -> Result<weixin::WeixinQrPollResponse, String> {
    weixin::weixin_qr_poll(&request.session_key, request.base_url, request.verify_code)
        .await
        .map_err(|e| format!("weixin qr poll: {e}"))
}

#[tauri::command]
pub async fn remote_connect_get_bot_verbose_mode() -> Result<bool, String> {
    let data = bot::load_bot_persistence();
    Ok(data.verbose_mode)
}

#[tauri::command]
pub async fn remote_connect_set_bot_verbose_mode(verbose: bool) -> Result<(), String> {
    log::info!(
        "remote_connect_set_bot_verbose_mode called with verbose={}",
        verbose
    );
    bot::update_bot_persistence(|data| data.verbose_mode = verbose);
    log::info!("Saved bot verbose_mode={} to persistence", verbose);
    Ok(())
}

// ── Account commands ────────────────────────────────────────────────────

/// Login uses the shared GitHub credential; no per-Relay credentials or URL.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountAuthRequest {}

#[tauri::command]
pub async fn account_login(_request: AccountAuthRequest) -> Result<AccountLoginResult, String> {
    login_account_on_relay(openbitfun_product_domains::account::DEFAULT_RELAY_URL.to_string()).await
}

/// Whether showing an invitation must sign in again on `target`.
///
/// A restored session keeps the endpoint base while the prepared official
/// endpoint also announces `?v=`. The version is not part of the endpoint
/// identity, and an unneeded login rotates the token and drops device routing.
fn relay_requires_account_login(current: Option<&str>, target: &str) -> bool {
    current.map(openbitfun_product_domains::account::relay_endpoint_base)
        != Some(openbitfun_product_domains::account::relay_endpoint_base(
            target,
        ))
}

#[tauri::command]
pub async fn account_status() -> Result<AccountStatus, String> {
    account_status_impl().await
}

#[tauri::command]
pub async fn account_logout(app: tauri::AppHandle) -> Result<(), String> {
    account_logout_impl().await?;
    super::account_identity_api::emit_identity_changed(&app, "signed-out");
    Ok(())
}

// ── P2: Device routing commands ──────────────────────────────────────────

const STARTUP_DEVICE_CONNECT_MAX_ATTEMPTS: usize = 5;

async fn account_connect_devices_with_retry() -> Result<Vec<OnlineDeviceInfo>, String> {
    let generation = account_context_generation();
    ROUTING_INTENT.request(generation);
    reconnect_requested_devices(generation).await
}

async fn reconnect_requested_devices(
    expected_generation: u64,
) -> Result<Vec<OnlineDeviceInfo>, String> {
    for attempt in 1..=STARTUP_DEVICE_CONNECT_MAX_ATTEMPTS {
        if !account_context_is_current(expected_generation)
            || !ROUTING_INTENT.requested(expected_generation)
        {
            return Err("account context changed".to_string());
        }
        match connect_route_devices_for_generation(RelayRoute::Official, expected_generation).await
        {
            Ok(devices) => return Ok(devices),
            Err(error) => {
                if error_indicates_expired_token(&error)
                    || error.contains("account context changed")
                    || attempt == STARTUP_DEVICE_CONNECT_MAX_ATTEMPTS
                {
                    return Err(error);
                }
                let delay_ms = 500_u64.saturating_mul(2_u64.pow((attempt - 1) as u32));
                log::warn!(
                    "Startup device connection attempt {attempt}/{STARTUP_DEVICE_CONNECT_MAX_ATTEMPTS} \
                     failed; retrying in {delay_ms}ms: {error}"
                );
                tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
            }
        }
    }
    Err("device connection failed".to_string())
}

/// Connect to the account relay for device-to-device routing. Must be called
/// after `account_login`. The event receiver is consumed in a background task
/// that logs presence updates; device messages are forwarded to the RemoteConnectService.
#[tauri::command]
pub async fn account_connect_devices() -> Result<Vec<OnlineDeviceInfo>, String> {
    account_connect_devices_impl().await
}

/// Get the current online device list.
#[tauri::command]
pub async fn account_online_devices() -> Result<Vec<OnlineDeviceInfo>, String> {
    account_online_devices_impl().await
}

/// Send an encrypted session to a peer device. The `session_json` is encrypted
/// with the master key before being sent over the relay.
// ── P4: Session / settings sync commands ─────────────────────────────────

/// Execute a task on a remote device — sends an ExecuteOnDevice command
/// over the device-messaging WS pathway.
#[tauri::command]
pub async fn account_execute_on_device(
    target_device_id: String,
    session_id: Option<String>,
    content: String,
    agent_type: Option<String>,
    workspace_path: Option<String>,
) -> Result<(), String> {
    let account_generation = account_context_generation();
    let (session, relay_url) = read_account_context_for_generation(account_generation).await?;

    use openbitfun_core::service::remote_connect::remote_server::RemoteCommand;
    if !device::remote_control_allowed().map_err(|e| e.to_string())? {
        // User-scoped sockets can call peer commands, but only a machine host
        // can send the legacy one-way ExecuteOnDevice event.
        use openbitfun_core::service::remote_connect::remote_server::RemoteResponse;
        let request = RemoteCommand::HostInvoke {
            command: "start_dialog_turn".into(),
            args: serde_json::json!({ "request": {
                "sessionId": session_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                "turnId": uuid::Uuid::new_v4().to_string(),
                "userInput": content,
                "agentType": agent_type.unwrap_or_else(|| "Standard".into()),
                "workspacePath": workspace_path,
            }}),
        };
        let command_json = serde_json::to_string(&request).map_err(|e| e.to_string())?;
        let response = AccountClient::new()
            .device_rpc(&relay_url, &session, &target_device_id, &command_json)
            .await
            .map_err(|e| e.to_string())?;
        if !account_context_matches(account_generation, &session.token).await {
            return Err("account context changed".into());
        }
        return match serde_json::from_str(&response)
            .map_err(|e| format!("Invalid peer reply: {e}"))?
        {
            RemoteResponse::HostInvokeResult { ok: true, .. } => Ok(()),
            RemoteResponse::HostInvokeResult {
                error: Some(message),
                ..
            }
            | RemoteResponse::Error { message } => Err(message),
            _ => Err("The peer did not acknowledge the remote turn".into()),
        };
    }
    let envelope = serde_json::to_string(&RemoteCommand::ExecuteOnDevice {
        session_id,
        content,
        agent_type,
        workspace_path,
    })
    .map_err(|e| format!("serialize envelope: {e}"))?;

    let _routing_effect = RelayRoute::Official.lifecycle().read().await;
    let routing_owner = device_routing_owner_for_account(account_generation, &session.token)
        .ok_or_else(|| "device routing not connected for current account".to_string())?;
    if !device_routing_owner_is_current(&routing_owner).await {
        return Err("device routing changed".to_string());
    }
    let before_send = session.peer_message_guard();
    let (encrypted_data, nonce, uses_zstd) = session
        .encrypt_for_peer_with_encoding(&relay_url, &target_device_id, &envelope)
        .await
        .map_err(|e| format!("{e}"))?;

    let correlation_id = uuid::Uuid::new_v4().to_string();
    send_device_message_with_routing_lease(
        &routing_owner,
        &target_device_id,
        &correlation_id,
        &encrypted_data,
        &nonce,
        || before_send(uses_zstd),
    )
    .await
}

#[tauri::command]
pub async fn account_list_devices() -> Result<Vec<AccountDeviceInfo>, String> {
    account_list_devices_impl().await
}

#[tauri::command]
pub async fn account_update_device_alias(
    request: AccountUpdateDeviceAliasRequest,
) -> Result<(), String> {
    account_update_device_alias_impl(request).await
}

#[tauri::command]
pub async fn account_relay_capabilities() -> Result<Vec<String>, String> {
    account_relay_capabilities_impl().await
}

/// Remove a device from the account.
#[tauri::command]
pub async fn account_delete_device(targetDeviceId: String) -> Result<(), String> {
    account_delete_device_impl(targetDeviceId).await
}

/// Send any RemoteCommand to a target device via HTTP RPC.
/// The command is encrypted with the master_key, sent to the relay,
/// which routes it to the target device's WS. The target executes it
/// and the response is returned (decrypted).
/// Returns the decrypted response JSON.
const ACCOUNT_DEVICE_RPC_DEFAULT_TIMEOUT_MS: u64 = 120_000;
const ACCOUNT_DEVICE_RPC_MIN_TIMEOUT_MS: u64 = 1_000;
/// Upper bound for a controller-requested deadline. Ordinary commands keep
/// the 120 s default; Browser Control setup asks for 185 s because it waits
/// on browser-owned consent (see `peer_host_invoke::invoke_timeout_for`).
const ACCOUNT_DEVICE_RPC_MAX_TIMEOUT_MS: u64 = 190_000;

fn account_device_rpc_timeout_ms(requested: Option<u64>) -> u64 {
    requested
        .unwrap_or(ACCOUNT_DEVICE_RPC_DEFAULT_TIMEOUT_MS)
        .clamp(
            ACCOUNT_DEVICE_RPC_MIN_TIMEOUT_MS,
            ACCOUNT_DEVICE_RPC_MAX_TIMEOUT_MS,
        )
}

#[tauri::command]
pub async fn account_device_rpc(
    target_device_id: String,
    command_json: String,
    timeout_ms: Option<u64>,
) -> Result<String, String> {
    let account_generation = account_context_generation();
    let (session, relay_url) = read_account_context_for_generation(account_generation).await?;
    let client = AccountClient::new();
    let timeout_ms = account_device_rpc_timeout_ms(timeout_ms);
    let timeout = std::time::Duration::from_millis(timeout_ms);
    // The relay forwards this deadline to the target as `timeoutMs`; the local
    // guard below only bounds the controller wait for the same budget.
    let response = tokio::time::timeout(
        timeout + std::time::Duration::from_secs(5),
        client.device_rpc_with_timeout(
            &relay_url,
            &session,
            &target_device_id,
            &command_json,
            timeout,
        ),
    )
    .await
    .map_err(|_| format!("device RPC timed out after {timeout_ms}ms"))?
    .map_err(|e| format!("{e}"))?;
    if !account_context_matches(account_generation, &session.token).await {
        return Err("account context changed".to_string());
    }
    Ok(response)
}

/// Result of an auto-sync operation, returned to the frontend.
fn resolve_requested_local_workspace_path(workspace_path: Option<&str>) -> Result<String, String> {
    let requested = workspace_path
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .ok_or_else(|| "workspace_path is required".to_string())?;
    let path = std::path::PathBuf::from(requested);
    if !path.is_absolute() {
        return Err("workspace_path must be absolute".to_string());
    }
    let canonical = path
        .canonicalize()
        .map_err(|error| format!("resolve workspace_path: {error}"))?;
    if !canonical.is_dir() {
        return Err("workspace_path is not a directory".to_string());
    }
    canonical
        .to_str()
        .map(ToOwned::to_owned)
        .ok_or_else(|| "workspace_path is not valid UTF-8".to_string())
}

/// Execute a RemoteCommand locally (for RPC requests from other devices).
/// Returns the RemoteResponse serialized as JSON to be encrypted and sent back.
async fn execute_local_remote_command(
    cmd: &openbitfun_core::service::remote_connect::remote_server::RemoteCommand,
    route: RelayRoute,
    source_device_id: &str,
) -> anyhow::Result<serde_json::Value> {
    use openbitfun_core::service::remote_connect::remote_server::{RemoteCommand, RemoteResponse};

    match cmd {
        RemoteCommand::HostInvoke { command, args } => {
            // Detached jobs are independent of Peer controller attachment.
            // Route their distinct target command family directly to the
            // durable dispatch runner before the generic webview bridge.
            if crate::api::dispatch_host::is_target_command(command) {
                let result = crate::api::dispatch_host::dispatch(command, args.clone()).await;
                let (ok, value, error) = match result {
                    Ok(value) => (true, Some(value), None),
                    Err(error) => (false, None, Some(format!("{error:#}"))),
                };
                return serde_json::to_value(RemoteResponse::HostInvokeResult { ok, value, error })
                    .map_err(|e| anyhow::anyhow!("serialize response: {e}"));
            }

            // Control-plane peer attach/detach/ping can run without webview bridge.
            if command == "peer_control_attach" {
                crate::api::peer_host_invoke::attach_route_controller(
                    route,
                    source_device_id.to_string(),
                );
                return serde_json::to_value(RemoteResponse::HostInvokeResult {
                    ok: true,
                    value: Some(serde_json::json!({ "attached": true })),
                    error: None,
                })
                .map_err(|e| anyhow::anyhow!("serialize response: {e}"));
            }
            if command == "peer_control_detach" {
                let request_ids =
                    crate::api::peer_host_invoke::detach_route_controller(route, source_device_id);
                crate::api::peer_host_invoke::fail_closed_permission_requests(
                    request_ids,
                    "Last Peer controller detached",
                )
                .await
                .map_err(anyhow::Error::msg)?;
                return serde_json::to_value(RemoteResponse::HostInvokeResult {
                    ok: true,
                    value: Some(serde_json::json!({ "detached": true })),
                    error: None,
                })
                .map_err(|e| anyhow::anyhow!("serialize response: {e}"));
            }
            if command == "peer_mode_ping" {
                let value = crate::api::peer_host_invoke::peer_mode_ping_for_caller(
                    route,
                    source_device_id,
                );
                return serde_json::to_value(RemoteResponse::HostInvokeResult {
                    ok: true,
                    value: Some(value),
                    error: None,
                })
                .map_err(|e| anyhow::anyhow!("serialize response: {e}"));
            }

            let result = crate::api::peer_host_invoke::dispatch(command, args.clone()).await;
            serde_json::to_value(RemoteResponse::HostInvokeResult {
                ok: result.ok,
                value: result.value,
                error: result.error,
            })
            .map_err(|e| anyhow::anyhow!("serialize response: {e}"))
        }
        RemoteCommand::DeviceEvent { event, payload } => {
            // Peer→controller events are handled on the controller; on peer this is a no-op ack.
            let _ = (event, payload);
            serde_json::to_value(RemoteResponse::DeviceEventAccepted)
                .map_err(|e| anyhow::anyhow!("serialize response: {e}"))
        }
        other => {
            // RemoteServer uses the global dispatcher internally — no need for
            // manual coordinator access. The dummy shared secret is irrelevant
            // because we call dispatch() directly (encryption is handled at the
            // RPC envelope level, not here).
            let server = openbitfun_core::service::remote_connect::RemoteServer::new([0u8; 32]);
            let response = server.dispatch(other).await;
            serde_json::to_value(&response).map_err(|e| anyhow::anyhow!("serialize response: {e}"))
        }
    }
}

#[cfg(test)]
mod sync_state_tests {
    use super::*;

    /// Serializes these tests against the process-global account context.
    /// Async-aware so the guard may be held across each test's awaits; the
    /// plain `#[test]` cases take it with `blocking_lock`, which cannot stall
    /// because they run without an ambient runtime.
    pub(super) static ACCOUNT_CONTEXT_TEST_LOCK: tokio::sync::Mutex<()> =
        tokio::sync::Mutex::const_new(());

    #[test]
    fn account_control_clients_deduplicate_expire_and_fence_disconnects() {
        use openbitfun_services_integrations::remote_connect::{
            relay_client::RELAY_INBOUND_IDLE_TIMEOUT, RemoteControlClient,
        };
        let _test_guard = ACCOUNT_CONTEXT_TEST_LOCK.blocking_lock();
        let owner = new_device_routing_owner(1, "clients", 1);
        install_device_routing_owner(owner.clone());
        let now = std::time::Instant::now();
        let later = now + std::time::Duration::from_secs(10);
        let phone = RemoteControlClient {
            id: "phone".into(),
            name: "Safari · iOS".into(),
        };
        let browser = RemoteControlClient {
            id: "browser".into(),
            name: "Chrome · Windows".into(),
        };
        record_control_ping_if_owner(&owner, 0, now, Some(&phone));
        record_control_ping_if_owner(&owner, 0, later, Some(&browser));
        record_control_ping_if_owner(&owner, 0, now, Some(&browser));
        assert_eq!(
            account_control_clients(&owner, later),
            (vec![browser.clone(), phone], false)
        );
        assert_eq!(
            account_control_clients(&owner, now + RELAY_INBOUND_IDLE_TIMEOUT),
            (vec![browser], false)
        );
        record_control_ping_if_owner(&owner, 0, later, None);
        assert!(account_control_clients(&owner, later).1);
        clear_control_ping_if_owner(&owner);
        record_control_ping_if_owner(&owner, 0, later, None);
        assert_eq!(account_control_clients(&owner, later), (vec![], false));
        install_device_routing_owner(new_device_routing_owner(2, "replacement", 2));
        assert_eq!(account_control_clients(&owner, later), (vec![], false));
        clear_device_routing_state();
    }

    #[test]
    fn account_control_ping_requires_a_successful_control_response() {
        use openbitfun_core::service::remote_connect::remote_server::RemoteCommand;
        assert!(is_successful_control_ping(
            &RemoteCommand::Ping { client: None },
            &serde_json::json!({"resp": "pong"})
        ));
        assert!(!is_successful_control_ping(
            &RemoteCommand::Ping { client: None },
            &serde_json::json!({"resp": "error"})
        ));
        let peer_ping = RemoteCommand::HostInvoke {
            command: "peer_mode_ping".into(),
            args: serde_json::json!({}),
        };
        assert!(!is_successful_control_ping(
            &peer_ping,
            &serde_json::json!({"resp": "host_invoke_result", "ok": true})
        ));
        assert!(!is_successful_control_ping(
            &peer_ping,
            &serde_json::json!({"resp": "host_invoke_result", "ok": false})
        ));
        let directory = RemoteCommand::HostInvoke {
            command: "account_list_devices".into(),
            args: serde_json::json!({}),
        };
        assert!(!is_successful_control_ping(
            &directory,
            &serde_json::json!({"resp": "host_invoke_result", "ok": true})
        ));
    }

    #[test]
    fn account_control_ping_expires_disconnects_and_fences_replaced_routes() {
        use openbitfun_services_integrations::remote_connect::relay_client::RELAY_INBOUND_IDLE_TIMEOUT;
        let _test_guard = ACCOUNT_CONTEXT_TEST_LOCK.blocking_lock();
        let first = new_device_routing_owner(1, "first", 1);
        let second = new_device_routing_owner(2, "second", 2);
        let now = std::time::Instant::now();
        install_device_routing_owner(first.clone());
        assert!(!has_recent_control_ping(&first, now));
        record_control_ping_if_owner(&first, 0, now, None);
        assert!(has_recent_control_ping(&first, now));
        assert!(!has_recent_control_ping(
            &first,
            now + RELAY_INBOUND_IDLE_TIMEOUT
        ));
        clear_control_ping_if_owner(&first);
        assert!(!has_recent_control_ping(&first, now));
        record_control_ping_if_owner(&first, 0, now, None);
        assert!(
            !has_recent_control_ping(&first, now),
            "a queued pre-disconnect ping must not revive connectivity"
        );
        let reconnected = control_ping_generation(&first).unwrap();
        record_control_ping_if_owner(&first, reconnected, now, None);
        assert!(has_recent_control_ping(&first, now));
        install_device_routing_owner(second.clone());
        record_control_ping_if_owner(&first, 0, now, None);
        assert!(!has_recent_control_ping(&first, now));
        assert!(!has_recent_control_ping(&second, now));
        record_control_ping_if_owner(&second, 0, now, None);
        clear_control_ping_if_owner(&first);
        assert!(has_recent_control_ping(&second, now));
        let newer = now + std::time::Duration::from_secs(1);
        record_control_ping_if_owner(&second, 0, newer, None);
        record_control_ping_if_owner(&second, 0, now, None);
        assert!(has_recent_control_ping(
            &second,
            now + RELAY_INBOUND_IDLE_TIMEOUT
        ));
        assert!(!has_recent_control_ping(
            &second,
            newer + RELAY_INBOUND_IDLE_TIMEOUT
        ));
        clear_device_routing_state();
        assert!(!has_recent_control_ping(&second, now));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn account_control_status_uses_its_own_route_without_a_room_invitation() {
        use openbitfun_services_integrations::remote_connect::relay_client::RELAY_INBOUND_IDLE_TIMEOUT;
        let _test_guard = ACCOUNT_CONTEXT_TEST_LOCK.lock().await;
        let relay_url = "https://relay.example/base/";
        *get_account_context().write().await = Some(AccountContextState {
            session: AccountSession::new("control-token".into(), "control-user".into(), [7; 32]),
            relay_url: relay_url.into(),
        });
        let owner = new_device_routing_owner(account_context_generation(), "control-token", 1);
        install_device_routing_owner(owner.clone());
        let now = std::time::Instant::now();
        assert_eq!(
            account_control_relay_url(now).await,
            None,
            "login alone is not a connection"
        );

        record_control_ping_if_owner(&owner, 0, now, None);
        assert_eq!(
            account_control_relay_url(now).await.as_deref(),
            Some(relay_url)
        );
        assert_eq!(
            account_control_relay_url(now + RELAY_INBOUND_IDLE_TIMEOUT).await,
            None
        );
        clear_control_ping_if_owner(&owner);
        assert_eq!(account_control_relay_url(now).await, None);

        let reconnect_generation = control_ping_generation(&owner).unwrap();
        record_control_ping_if_owner(&owner, reconnect_generation, now, None);
        assert_eq!(
            account_control_relay_url(now).await.as_deref(),
            Some(relay_url)
        );
        let transition = AccountContextTransitionPermit::begin();
        assert_eq!(account_control_relay_url(now).await, None);
        drop(transition);
        assert_eq!(
            account_control_relay_url(now).await,
            None,
            "a previous account route cannot revive after a transition"
        );
        clear_device_routing_state();
        *get_account_context().write().await = None;
    }

    #[test]
    fn relay_status_has_one_account_device_contract_for_both_endpoints() {
        for (method, endpoint) in [
            (
                serde_json::json!("openbitfun_server"),
                "https://remote.openbitfun.com/v/1.0.2",
            ),
            (
                serde_json::json!({"lan":{"ip":"192.168.1.2"}}),
                "http://192.168.1.2:9700",
            ),
        ] {
            let payload = serde_json::json!({
                "relay_connected": true, "relay_url": endpoint, "active_method": method,
                "clients": [{"id":"phone","name":"Safari"}],
                "bot_connected": null, "bot_verbose_mode": false,
            });
            let status: RemoteConnectStatusResponse =
                serde_json::from_value(payload.clone()).unwrap();
            assert_eq!(serde_json::to_value(status).unwrap(), payload);
        }
    }

    #[test]
    fn relay_url_normalization_removes_all_trailing_slashes() {
        assert_eq!(
            normalize_relay_url("https://relay.example.com///").unwrap(),
            "https://relay.example.com"
        );
    }

    #[test]
    fn device_rpc_timeout_is_bounded_for_peer_requests() {
        assert_eq!(
            account_device_rpc_timeout_ms(None),
            ACCOUNT_DEVICE_RPC_DEFAULT_TIMEOUT_MS
        );
        assert_eq!(account_device_rpc_timeout_ms(Some(10_000)), 10_000);
        assert_eq!(
            account_device_rpc_timeout_ms(Some(100)),
            ACCOUNT_DEVICE_RPC_MIN_TIMEOUT_MS
        );
        assert_eq!(
            account_device_rpc_timeout_ms(Some(u64::MAX)),
            ACCOUNT_DEVICE_RPC_MAX_TIMEOUT_MS
        );
        // Browser Control setup's Peer budget must survive the clamp and
        // still exceed the host invoke limit for those commands.
        assert_eq!(account_device_rpc_timeout_ms(Some(185_000)), 185_000);
        assert!(
            account_device_rpc_timeout_ms(Some(185_000))
                > crate::api::peer_host_invoke::BROWSER_CONTROL_SETUP_INVOKE_TIMEOUT.as_millis()
                    as u64
        );
    }

    #[test]
    fn replaced_token_revocation_never_selects_the_published_credential() {
        let account = |token: &str, relay_url: &str| AccountContextState {
            session: AccountSession::new(token.to_string(), "user-a".to_string(), [7; 32]),
            relay_url: relay_url.to_string(),
        };

        assert!(select_replaced_account_for_revocation(
            Some(account("token-b", "https://relay.example.com")),
            "https://relay.example.com",
            "token-b",
        )
        .is_none());
        let same_account_old_token = select_replaced_account_for_revocation(
            Some(account("token-a", "https://relay.example.com")),
            "https://relay.example.com",
            "token-b",
        )
        .expect("same-account relogin must revoke the old token");
        assert_eq!(same_account_old_token.session.token, "token-a");
        let other_relay = select_replaced_account_for_revocation(
            Some(account("same-token", "https://relay-a.example.com")),
            "https://relay-b.example.com",
            "same-token",
        )
        .expect("the same token text on a different relay is a distinct credential");
        assert_eq!(other_relay.relay_url, "https://relay-a.example.com");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn external_account_reads_are_hidden_during_transition() {
        let _test_guard = ACCOUNT_CONTEXT_TEST_LOCK.lock().await;
        *get_account_context().write().await = Some(AccountContextState {
            session: AccountSession::new("token-a".to_string(), "user-a".to_string(), [7; 32]),
            relay_url: "https://relay.example.com".to_string(),
        });
        assert!(read_account_context().await.is_ok());

        let permit = AccountContextTransitionPermit::begin();
        assert!(read_account_context().await.is_err());
        assert!(read_account_context_raw().await.is_ok());
        drop(permit);

        *get_account_context().write().await = None;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn login_event_probe_sees_context_before_transition_mutex_is_released() {
        let _test_guard = ACCOUNT_CONTEXT_TEST_LOCK.lock().await;
        let transition_guard = ACCOUNT_CONTEXT_TRANSITION_LOCK.lock().await;
        let transition = AccountContextTransitionPermit::begin();
        let mut guard = AccountContextTransitionGuard {
            operation_guard: None,
            transition: Some(transition),
            transition_guard: Some(transition_guard),
        };

        assert!(!account_context_is_current(account_context_generation()));
        guard.make_context_observable();
        assert!(account_context_is_current(account_context_generation()));
        assert!(ACCOUNT_CONTEXT_TRANSITION_LOCK.try_lock().is_err());

        drop(guard);
        assert!(ACCOUNT_CONTEXT_TRANSITION_LOCK.try_lock().is_ok());
    }

    #[test]
    fn stale_routing_owner_cannot_clear_or_update_replacement() {
        let _test_guard = ACCOUNT_CONTEXT_TEST_LOCK.blocking_lock();
        clear_device_routing_state();
        let owner_a = DeviceRoutingOwner {
            route: RelayRoute::Official,
            account_generation: 10,
            account_token: "token-a".to_string(),
            connection_id: 1,
            service_connection_id: 101,
        };
        let owner_b = DeviceRoutingOwner {
            route: RelayRoute::Official,
            account_generation: 12,
            account_token: "token-b".to_string(),
            connection_id: 2,
            service_connection_id: 102,
        };
        install_device_routing_owner(owner_a.clone());
        assert!(replace_device_presence_if_owner(
            &owner_a,
            vec![OnlineDeviceInfo {
                device_id: "a-device".to_string(),
                device_name: "A".to_string(),
                ..Default::default()
            }],
        ));

        install_device_routing_owner(owner_b.clone());
        assert!(!replace_device_presence_if_owner(
            &owner_a,
            vec![OnlineDeviceInfo {
                device_id: "late-a-device".to_string(),
                device_name: "Late A".to_string(),
                ..Default::default()
            }],
        ));
        assert!(!clear_device_routing_if_owner(&owner_a));
        assert_eq!(
            device_presence_for_account(owner_b.account_generation, &owner_b.account_token),
            Some(Vec::new())
        );
        assert!(clear_device_routing_if_owner(&owner_b));
    }

    #[test]
    fn routing_presence_is_bound_to_account_generation_and_token() {
        let _test_guard = ACCOUNT_CONTEXT_TEST_LOCK.blocking_lock();
        clear_device_routing_state();
        let owner = DeviceRoutingOwner {
            route: RelayRoute::Official,
            account_generation: 20,
            account_token: "token-current".to_string(),
            connection_id: 3,
            service_connection_id: 103,
        };
        install_device_routing_owner(owner.clone());
        assert!(replace_device_presence_if_owner(
            &owner,
            vec![OnlineDeviceInfo {
                device_id: "current-device".to_string(),
                device_name: "Current".to_string(),
                device_alias: Some("My laptop".into()),
                device_model: Some("Mac14,7".into()),
                device_os: Some("macos".into()),
                device_os_version: Some("15".into()),
                ..Default::default()
            }],
        ));

        let presence = device_presence_for_account(20, "token-current").unwrap();
        let payload = serde_json::json!({ "devices": presence });
        assert_eq!(payload["devices"][0]["device_alias"], "My laptop");
        assert_eq!(payload["devices"][0]["device_name"], "Current");
        assert_eq!(payload["devices"][0]["device_model"], "Mac14,7");
        assert_eq!(payload["devices"][0]["device_os"], "macos");
        assert_eq!(payload["devices"][0]["device_os_version"], "15");
        assert!(device_presence_for_account(21, "token-current").is_none());
        assert!(device_presence_for_account(20, "token-replaced").is_none());
        clear_device_routing_state();
    }
}

#[cfg(test)]
mod peer_event_tests {
    use super::should_fanout_peer_ui_event;

    #[test]
    fn permission_events_are_fanned_out_to_peer_controllers() {
        assert!(should_fanout_peer_ui_event("permission://event"));
        assert!(!should_fanout_peer_ui_event("permission://internal"));
    }

    #[test]
    fn model_catalog_updates_are_fanned_out_to_peer_controllers() {
        assert!(should_fanout_peer_ui_event("ai://model-catalog-updated"));
    }

    #[test]
    fn workspace_catalog_hints_are_fanned_out_to_peer_controllers() {
        assert!(should_fanout_peer_ui_event("workspace-catalog-changed"));
        assert!(!should_fanout_peer_ui_event("workspace-identity-changed"));
    }

    #[test]
    fn cron_job_change_hints_are_fanned_out_to_peer_controllers() {
        assert!(should_fanout_peer_ui_event("cron://jobs-changed"));
        assert!(!should_fanout_peer_ui_event("cron://internal"));
    }
}

#[derive(Deserialize)]
pub struct SubscribeSessionRequest {
    target_device_id: String,
    session_id: String,
}
#[derive(Deserialize)]
pub struct UnsubscribeSessionRequest {
    subscription_id: String,
}

#[tauri::command]
pub async fn account_load_older_session(request: UnsubscribeSessionRequest) -> Result<(), String> {
    let load = {
        let subscriptions = SESSION_SUBSCRIPTIONS
            .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
            .lock()
            .map_err(|_| "session subscription owner unavailable")?;
        subscriptions
            .get(&request.subscription_id)
            .ok_or("session subscription is no longer active")?
            .load_older()
    };
    load.await.map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn account_subscribe_session(request: SubscribeSessionRequest) -> Result<String, String> {
    let generation = account_context_generation();
    let (session, relay) = read_account_context_for_generation(generation).await?;
    // Events can arrive before this command returns. Give every attempt an
    // identity so a late error/page from a retired reader cannot poison its successor.
    let id = uuid::Uuid::new_v4().to_string();
    let event_subscription_id = id.clone();
    let error_subscription_id = id.clone();
    let source = request.target_device_id.clone();
    let error_source = source.clone();
    let error_session_id = request.session_id.clone();
    let subscriber =
        openbitfun_core::service::remote_connect::host_stream_subscriber::HostStreamSubscriber::start(
            session,
            relay,
            request.target_device_id,
            request.session_id,
            Arc::new(move |event| {
                if !account_context_is_current(generation) {
                    anyhow::bail!("account subscription retired");
                }
                let mut payload = tag_peer_event_source(event.payload, &source);
                payload["subscriptionId"] = event_subscription_id.clone().into();
                emit_account_event(&event.event, payload);
                Ok(())
            }),
            Arc::new(move |error| {
                if account_context_is_current(generation) {
                    emit_account_event(
                        "account://session-sync-error",
                        serde_json::json!({"message":error,"sessionId":error_session_id,"targetDeviceId":error_source,
                            "subscriptionId":error_subscription_id,"retrying":true}),
                    );
                }
            }),
        )
        .await
        .map_err(|e| e.to_string())?;
    let mut subscriptions = SESSION_SUBSCRIPTIONS
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
        .lock()
        .map_err(|_| "session subscription owner unavailable")?;
    if !account_context_is_current(generation) {
        return Err("account context changed".into());
    }
    subscriptions.insert(id.clone(), subscriber);
    Ok(id)
}

#[tauri::command]
pub async fn account_unsubscribe_session(request: UnsubscribeSessionRequest) -> Result<(), String> {
    if let Some(subscriptions) = SESSION_SUBSCRIPTIONS.get() {
        subscriptions
            .lock()
            .map_err(|_| "session subscription owner unavailable")?
            .remove(&request.subscription_id);
    }
    Ok(())
}

#[cfg(test)]
mod relay_account_login_tests {
    use super::relay_requires_account_login;

    #[test]
    fn version_parameter_does_not_change_the_endpoint_identity() {
        let official = "https://remote.openbitfun.com/relay?v=1.0.9";
        for current in [
            "https://remote.openbitfun.com/relay",
            "https://remote.openbitfun.com/relay/",
            "https://remote.openbitfun.com/relay?v=1.0.8",
            official,
        ] {
            assert!(
                !relay_requires_account_login(Some(current), official),
                "{current}"
            );
        }
    }

    #[test]
    fn missing_or_different_endpoint_requires_login() {
        let official = "https://remote.openbitfun.com/relay?v=1.0.9";
        assert!(relay_requires_account_login(None, official));
        // The legacy alias migrates to the current endpoint through one login.
        assert!(relay_requires_account_login(
            Some("https://remote.openbitfun.com/v/1.0.2"),
            official
        ));
        assert!(relay_requires_account_login(
            Some("http://192.168.1.2:9700"),
            official
        ));
    }
}
