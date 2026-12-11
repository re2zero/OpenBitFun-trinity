//! r8: the relay account surface — GitHub identity sign-in, the relay account
//! session (login/logout/status), the device directory and presence routing —
//! projected onto the GPUI web host.
//!
//! The behavior lives in the neutral owner
//! `openbitfun_core::service::remote_connect::host_runtime` (the same bodies
//! the desktop Tauri wrappers call; the desktop keeps only its AppHandle emit
//! and peer-device fanout around them). This module is the web transport
//! projection — request shapes mirror the desktop wire contract, so the page
//! cannot tell which host answered:
//!
//! - the runtime sink forwards `account://device-presence` /
//!   `account://login-state` / `account-identity-changed` over the face hop
//!   (the same `event.listen` stream every other host push rides);
//! - the official route's `RemoteConnectService` is created client-side: this
//!   host connects out to the cloud relay and never serves an embedded relay,
//!   an invitation, or IM bots;
//! - GitHub authorization opens in the system browser through the opener seam,
//!   exactly like the desktop.
//!
//! Kept unsupported on purpose (visible error path, not a fake): the
//! controller-plane commands — `account_execute_on_device`,
//! `account_subscribe_session`, `account_unsubscribe_session`,
//! `account_load_older_session`, `account_device_rpc` — need the peer-device
//! controller runtime only desktop/CLI hosts carry. The update installer and
//! diagnostics family stay in the `commands.rs` unsupported arm.

use std::sync::{Arc, OnceLock};

use serde_json::{json, Value};

use openbitfun_core::service::remote_connect::embedded_relay_host::EmbeddedRelayHost;
use openbitfun_core::service::remote_connect::host_runtime::{
    self, AccountRuntimeEventSink, AccountUpdateDeviceAliasRequest, RelayRoute,
};
use openbitfun_core::service::remote_connect::session_store::load_credential_hint;
use openbitfun_core::service::remote_connect::{RemoteConnectConfig, RemoteConnectService};
use openbitfun_product_domains::account::{GitHubAuthPollRequest, DEFAULT_RELAY_URL};
use openbitfun_services_integrations::account_identity::{self, AccountIdentityClient};

use super::commands::{block_on, parse, request, to_json};
use super::event_pump::push_frontend_event;

/// The web face's account runtime sink: account events ride the face hop (the
/// page's `event.listen` subscriptions filter them), and this host keeps no
/// peer-device controller registry, so route-controller teardown is a log.
/// The remaining hook methods keep their log-and-ignore defaults — without
/// them the moved routing loop would silently drop the desktop-only dispatch
/// paths instead of surfacing them in the log.
struct WebFaceAccountRuntimeSink;

impl AccountRuntimeEventSink for WebFaceAccountRuntimeSink {
    fn emit_account_event(&self, event: &str, payload: Value) {
        if !push_frontend_event(event, payload) {
            tracing::debug!(
                target: "web_host",
                "Dropping an account event before the face hop is wired: {event}"
            );
        }
    }

    fn disconnect_route_controllers(&self, route: RelayRoute, reason: &'static str) {
        tracing::debug!(
            target: "web_host",
            "Route controllers cleared: route={route:?}, reason={reason}"
        );
    }
}

static ACCOUNT_SURFACE: OnceLock<()> = OnceLock::new();

/// Upper bound for one credential-store / account-backend hop of the startup
/// identity probe (see `account_github_info`).
const ACCOUNT_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// Embedded-relay (LAN invitation) serving is not a gpui-shell feature; the
/// port exists so the service type is shared. Starting it answers an error
/// instead of pretending to serve.
struct NoopEmbeddedRelayHost;

#[async_trait::async_trait]
impl EmbeddedRelayHost for NoopEmbeddedRelayHost {
    async fn start(&self, _port: u16, _static_dir: Option<String>) -> anyhow::Result<()> {
        anyhow::bail!("embedded relay serving is not available on the gpui webview host")
    }

    async fn stop(&self) {}
}

/// Install the account runtime for this host: the event sink above plus the
/// official route's `RemoteConnectService` (client-side device routing only).
/// Called once from the runtime bootstrap, before the web face can invoke any
/// account command. Idempotent.
pub(crate) async fn install_account_surface() {
    if ACCOUNT_SURFACE.set(()).is_err() {
        return;
    }
    host_runtime::install_account_runtime_sink(Arc::new(WebFaceAccountRuntimeSink));
    let service = match RemoteConnectService::new(
        RemoteConnectConfig::default(),
        Arc::new(NoopEmbeddedRelayHost),
    ) {
        Ok(service) => service,
        Err(error) => {
            tracing::warn!(target: "web_host", "remote connect service unavailable: {error:#}");
            return;
        }
    };
    *host_runtime::get_service_holder().write().await = Some(service);
    tracing::info!(target: "web_host", "Relay account surface installed (client-side device routing)");
}

/// Flatten `block_on`'s outer context error over the inner command result and
/// serialize the answer. The moved bodies answer `Result<T: Serialize,
/// String>`; without the flatten the outer layer would silently serialize
/// failures as `{"Err": ...}` JSON shapes instead of failing the invoke.
fn account_result<T: serde::ser::Serialize>(
    cmd: &str,
    result: Result<Result<T, String>, String>,
) -> Result<Value, String> {
    match result {
        Ok(Ok(value)) => to_json(cmd, value),
        Ok(Err(error)) => Err(error),
        Err(error) => Err(error),
    }
}

pub(crate) fn dispatch(cmd: &str, args: &Value) -> Option<Result<Value, String>> {
    match cmd {
        // ── GitHub identity (device-code style sign-in; the page opens the
        // authorization URL in the system browser through the opener seam) ──
        "account_github_start" => Some(account_result(cmd, block_on(async {
            account_identity::start_auth_flow()
                .await
                .map_err(|error| error.to_string())
        }))),
        "account_github_poll" => {
            let request: GitHubAuthPollRequest = match parse(cmd, request(args)) {
                Ok(value) => value,
                Err(error) => return Some(Err(error)),
            };
            Some(account_result(cmd, block_on(poll_github_and_register(request))))
        }
        "account_github_info" => Some(
            account_result(cmd, block_on(async {
                // The credential store is a D-Bus keyring: a locked collection
                // waits on an interactive prompt, and an absent service can
                // leave the call pending. This command runs on the face's
                // startup sequence over the synchronous IPC hook, so an
                // unbounded wait freezes the whole window. Bound both hops;
                // the page treats the error like the desktop's failure reply.
                let mut client = tokio::time::timeout(
                    ACCOUNT_PROBE_TIMEOUT,
                    AccountIdentityClient::from_environment(),
                )
                .await
                .map_err(|_| "account identity client timed out".to_string())?
                .map_err(|error| error.to_string())?;
                tokio::time::timeout(ACCOUNT_PROBE_TIMEOUT, client.me())
                    .await
                    .map_err(|_| "account identity probe timed out".to_string())?
                    .map_err(|error| error.to_string())
            })),
        ),
        "account_logout" => Some(account_result(cmd, block_on(async {
            host_runtime::account_logout_impl().await?;
            push_frontend_event("account-identity-changed", json!({ "status": "signed-out" }));
            Ok(Value::Null)
        }))),
        // ── Relay account session ──
        "account_login" => Some(
            account_result(cmd, block_on(host_runtime::login_account_on_relay(
                DEFAULT_RELAY_URL.to_string(),
            ))),
        ),
        "account_status" => Some(account_result(cmd, block_on(
            host_runtime::account_status_impl(),
        ))),
        "account_token_expired" => Some(account_result(cmd, block_on(async {
            Ok::<_, String>(host_runtime::account_token_expired_impl().await)
        }))),
        "account_get_credential_hint" => Some(to_json(cmd, load_credential_hint())),
        // ── Device directory and presence routing ──
        "account_connect_devices" => Some(account_result(cmd, block_on(
            host_runtime::account_connect_devices_impl(),
        ))),
        "account_online_devices" => Some(account_result(cmd, block_on(
            host_runtime::account_online_devices_impl(),
        ))),
        "account_list_devices" => Some(account_result(cmd, block_on(
            host_runtime::account_list_devices_impl(),
        ))),
        "account_relay_capabilities" => Some(account_result(cmd, block_on(
            host_runtime::account_relay_capabilities_impl(),
        ))),
        "account_update_device_alias" => {
            let request: AccountUpdateDeviceAliasRequest = match parse(cmd, request(args)) {
                Ok(value) => value,
                Err(error) => return Some(Err(error)),
            };
            Some(
                account_result(cmd, block_on(host_runtime::account_update_device_alias_impl(request))),
            )
        }
        "account_delete_device" => {
            let target = request(args)
                .get("targetDeviceId")
                .or_else(|| request(args).get("target_device_id"))
                .and_then(|value| value.as_str())
                .map(|value| value.to_string());
            let Some(target) = target else {
                return Some(Err(format!(
                    "{cmd}: invalid request: targetDeviceId is required"
                )));
            };
            Some(
                account_result(cmd, block_on(host_runtime::account_delete_device_impl(target))),
            )
        }
        // ── Local device facts ──
        "remote_connect_get_device_info" => Some(account_result(cmd, block_on(device_info()))),
        "remote_connect_status" => Some(account_result(cmd, block_on(remote_connect_status()))),
        // ── Honest unsupported: the controller plane ──
        "account_execute_on_device"
        | "account_subscribe_session"
        | "account_unsubscribe_session"
        | "account_load_older_session"
        | "account_device_rpc" => Some(Err(format!(
            "{cmd} is not available on the gpui webview host: controlling another device needs the peer-device controller runtime"
        ))),
        _ => None,
    }
}

/// GitHub poll plus the desktop parity step: an authorized sign-in completes
/// the same relay registration (`account_login`) before the identity event —
/// relay failure must not turn a valid GitHub identity into a failed sign-in.
async fn poll_github_and_register(request: GitHubAuthPollRequest) -> Result<Value, String> {
    let response = account_identity::poll_auth_flow(request)
        .await
        .map_err(|error| error.to_string())?;
    if response.status == "authorized" {
        if let Err(error) =
            host_runtime::login_account_on_relay(DEFAULT_RELAY_URL.to_string()).await
        {
            tracing::warn!("GitHub sign-in completed but Relay registration failed: {error}");
        }
        push_frontend_event("account-identity-changed", json!({ "status": "signed-in" }));
    }
    to_json("account_github_poll", response)
}

/// The local device identity — the persisted/account-adopted one, never a
/// stale copy captured at service construction (desktop parity; wire keys are
/// the desktop DTO's snake_case fields).
async fn device_info() -> Result<Value, String> {
    let id = host_runtime::current_device_identity()?;
    Ok(json!({
        "device_id": id.device_id,
        "device_name": id.device_name,
        "mac_address": id.mac_address,
    }))
}

/// Relay status without the desktop-only bot surfaces. This host owns no bot
/// persistence, so those fields answer their neutral defaults instead of
/// pretending; the wire keys stay the desktop response's snake_case fields.
async fn remote_connect_status() -> Result<Value, String> {
    let holder = host_runtime::get_service_holder();
    let guard = holder.read().await;
    let Some(service) = guard.as_ref() else {
        return Ok(json!({
            "connections": [],
            "relay_connected": false,
            "relay_url": null,
            "active_method": null,
            "clients": [],
            "bot_connected": null,
            "bot_verbose_mode": false,
        }));
    };
    let owner = host_runtime::with_route_state(RelayRoute::Official, |state| state.owner.clone());
    let connected = match owner.as_ref() {
        Some(owner) => {
            host_runtime::device_routing_owner_is_current(owner).await
                && service.is_device_connected().await
        }
        None => false,
    };
    let clients = match owner.as_ref().filter(|_| connected) {
        Some(owner) => serde_json::to_value(
            host_runtime::account_control_clients(owner, std::time::Instant::now()).0,
        )
        .unwrap_or_default(),
        None => Value::Array(Vec::new()),
    };
    let relay_url = serde_json::to_value(service.device_relay_url().await).unwrap_or(Value::Null);
    let active_method = serde_json::to_value(service.active_method().await).unwrap_or(Value::Null);
    Ok(json!({
        "connections": [{
            "method": "openbitfun_server",
            "relay_connected": connected,
            "relay_url": relay_url,
            "clients": clients,
        }],
        "relay_connected": service.is_device_connected().await,
        "relay_url": relay_url,
        "active_method": active_method,
        "clients": clients,
        "bot_connected": null,
        "bot_verbose_mode": false,
    }))
}
