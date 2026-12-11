//! Independent desktop Relay connections under the shared signed-in identity.
//!
//! Official routing owns the persisted account session and device directory.
//! LAN routing owns only an in-memory credential and the embedded server. A
//! connection replacement, cancellation or presence update is local to its route.

use super::*;

/// The Relay routes live in the neutral core host runtime so a second host
/// shell can reuse the account runtime and its routing state.
pub(crate) use openbitfun_core::service::remote_connect::host_runtime::RelayRoute;

/// The caller serializes start/stop. Shared identity is verified for this Relay
/// without replacing or persisting the official account context.
pub(super) async fn start_lan(method: ConnectionMethod) -> Result<ConnectionResult, String> {
    let _login = ACCOUNT_LOGIN_LOCK.lock().await;
    let generation = account_context_generation();
    if !account_context_is_current(generation) {
        return Err("account context changed".into());
    }
    let route = RelayRoute::Lan;
    {
        let mut holder = route.service().write().await;
        if holder.is_none() {
            *holder = Some(
                new_remote_connect_service(RemoteConnectConfig {
                    mobile_web_dir: detect_mobile_web_dir(),
                    ..RemoteConnectConfig::default()
                })
                .map_err(|error| error.to_string())?,
            );
        }
    }
    // Replacing a LAN invitation retires only the previous LAN credential.
    // The boundary also prevents a concurrent logout from reopening LAN.
    let _boundary = ACCOUNT_TRANSITION_BOUNDARY_LOCK.lock().await;
    if !account_context_is_current(generation) {
        return Err("account context changed".into());
    }
    // Showing an existing invitation must not reconnect phones already using
    // this interface. Reuse only the current route owner and live transport,
    // and only when the request is for the interface the route is using: one
    // that names it, also when it was chosen automatically at start, or one
    // that names none. The invitation is built for the method that is running.
    {
        let holder = route.service().read().await;
        if let Some(service) = holder.as_ref() {
            let owner = with_route_state(route, |state| state.owner.clone());
            if let Some(serving) = service.serving_method(&method).await {
                if service.is_device_connected().await
                    && match owner {
                        Some(owner) => device_routing_owner_is_current(&owner).await,
                        None => false,
                    }
                {
                    return service
                        .start(serving)
                        .await
                        .map_err(|error| error.to_string());
                }
            }
        }
    }
    // Not running, or asked to move to another interface: start it there.
    stop_lan().await;
    let result = async {
        let holder = route.service().read().await;
        let service = holder.as_ref().ok_or("LAN service not initialized")?;
        let relay_url = service
            .prepare_relay(&method)
            .await
            .map_err(|error| error.to_string())?;
        let identity = current_device_identity()?;
        let client = AccountClient::new();
        let (session, _) = client
            .login_with_identity(&relay_url, &identity, DEVICE_KIND_DESKTOP)
            .await
            .map_err(|error| error.to_string())?;
        // The global GitHub identity is authoritative; a stale official Relay
        // session must never silently join a different signed-in account.
        if get_account_context()
            .read()
            .await
            .as_ref()
            .is_some_and(|context| context.session.user_id != session.user_id)
        {
            revoke_login_candidate(&client, &relay_url, &session, "account identity mismatch")
                .await;
            return Err("Account identity changed; reconnect the official Relay".into());
        }
        RelayRoute::replace_lan_context(Some(AccountContextState { session, relay_url })).await;
        drop(holder);
        connect_route_devices(route).await?;
        route
            .service()
            .read()
            .await
            .as_ref()
            .ok_or("LAN service not initialized")?
            .start(method)
            .await
            .map_err(|error| error.to_string())
    }
    .await;
    if result.is_err() {
        stop_lan().await;
    }
    result
}

/// Caller holds the account transition boundary. Revoke while the embedded
/// server is still alive; socket/hub cancellation is confined to the LAN owner.
pub(super) async fn stop_lan() {
    let previous = RelayRoute::replace_lan_context(None).await;
    stop_route_device_routing(RelayRoute::Lan, "LAN Relay stopped").await;
    revoke_replaced_account(&AccountClient::new(), previous).await;
    if let Some(service) = RelayRoute::Lan.service().read().await.as_ref() {
        service.stop_relay().await;
    }
}
