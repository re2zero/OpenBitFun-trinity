//! Browser control: the CDP-based launch, status and disconnect commands of
//! the Device Control settings page.
//!
//! Mirrors the desktop handlers in
//! src/apps/desktop/src/api/browser_control_api.rs. Every command runs
//! deferred ([`super::deferred`]): the bodies call the core browser launcher
//! and CDP client only and never touch the GPUI `App`.
//!
//! The desktop's `init_on_startup` reattach is not wired here: it is an
//! automatic background reconnect that the settings page can trigger on
//! demand, and it would add a browser side effect to this host's startup.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::Instant;

use openbitfun_core::agentic::tools::browser_control::browser_launcher::{
    BrowserKind, BrowserLauncher, CdpPortProbe, LaunchResult, DEFAULT_CDP_PORT,
};
use openbitfun_core::agentic::tools::browser_control::cdp_client::{
    CdpClient, UserProfileConnectError, USER_PROFILE_APPROVAL_TIMEOUT,
};
use openbitfun_core::agentic::tools::implementations::control_hub_tool::disconnect_external_browser;
use openbitfun_core::service::config::{get_global_config_service, GlobalConfig};

use super::commands::{block_on, parse, request, to_json};

/// The commands this domain owns; [`super::parity`] mounts the table by this
/// list and checks it against [`dispatch`].
pub(crate) const COMMANDS: &[&str] = &[
    "browser_control_disconnect",
    "browser_control_enable_default_cdp",
    "browser_control_get_status",
    "browser_control_launch",
    "browser_control_list_browsers",
    "browser_control_restart_with_cdp",
];

pub(crate) fn dispatch(cmd: &str, args: &Value) -> Option<Result<Value, String>> {
    let payload = request(args);
    let outcome = match cmd {
        "browser_control_list_browsers" => list_browsers(),
        "browser_control_get_status" => get_status(payload),
        "browser_control_launch" => launch(payload),
        "browser_control_enable_default_cdp" => enable_default_cdp(payload),
        "browser_control_restart_with_cdp" => restart_with_cdp(payload),
        "browser_control_disconnect" => disconnect(payload),
        _ => return None,
    };
    Some(outcome)
}

fn default_cdp_port() -> u16 {
    DEFAULT_CDP_PORT
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BrowserControlStatusRequest {
    #[serde(default = "default_cdp_port")]
    port: u16,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BrowserControlLaunchRequest {
    #[serde(default = "default_cdp_port")]
    port: u16,
}

async fn selected_browser_kind() -> Result<BrowserKind, String> {
    let config = get_global_config_service()
        .await
        .map_err(|error| error.to_string())?
        .get_config::<GlobalConfig>(None)
        .await
        .map_err(|error| error.to_string())?;
    BrowserLauncher::resolve_browser_kind(Some(&config.ai.browser_control_preferred_browser))
        .map_err(|error| error.to_string())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct BrowserControlBrowserOption {
    value: String,
    label: String,
    installed: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct BrowserControlBrowsersResponse {
    options: Vec<BrowserControlBrowserOption>,
}

/// List selectable browsers for CDP browser control.
fn list_browsers() -> Result<Value, String> {
    let browsers = [
        ("default", "Default browser", true),
        (
            "chrome",
            "Google Chrome",
            BrowserLauncher::is_browser_installed(&BrowserKind::Chrome),
        ),
        (
            "edge",
            "Microsoft Edge",
            BrowserLauncher::is_browser_installed(&BrowserKind::Edge),
        ),
        (
            "brave",
            "Brave Browser",
            BrowserLauncher::is_browser_installed(&BrowserKind::Brave),
        ),
        (
            "chromium",
            "Chromium",
            BrowserLauncher::is_browser_installed(&BrowserKind::Chromium),
        ),
        (
            "arc",
            "Arc",
            BrowserLauncher::is_browser_installed(&BrowserKind::Arc),
        ),
    ];
    to_json(
        "browser_control_list_browsers",
        BrowserControlBrowsersResponse {
            options: browsers
                .into_iter()
                .map(|(value, label, installed)| BrowserControlBrowserOption {
                    value: value.to_string(),
                    label: label.to_string(),
                    installed,
                })
                .collect(),
        },
    )
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct BrowserControlStatusResponse {
    cdp_available: bool,
    default_cdp_supported: bool,
    default_cdp_enabled: bool,
    /// Browser-owned settings URL for the guarded user-profile CDP flow. The
    /// UI always displays it while setup is pending so the user can recover if
    /// the platform-specific automatic open did not produce the right tab.
    #[serde(skip_serializing_if = "Option::is_none")]
    setup_url: Option<String>,
    /// The selected browser is running with remote debugging on, so the host
    /// can attach whenever it needs to. Distinguishes "ready, nothing attached
    /// yet" from "nothing to attach to".
    browser_ready: bool,
    browser_kind: String,
    browser_version: Option<String>,
    port: u16,
    page_count: usize,
}

/// Check CDP browser control status.
fn get_status(payload: &Value) -> Result<Value, String> {
    let request: BrowserControlStatusRequest = parse("browser_control_get_status", payload)?;
    let response = block_on(async move {
        let port = request.port;
        let configured_kind = selected_browser_kind().await?;
        let default_cdp_supported = BrowserLauncher::supports_default_cdp(&configured_kind);
        // Probe the live endpoint once and answer both questions from it:
        // whether the persistent setting is on, and whether there is something
        // to attach to right now. The probe is a file read, a short local TCP
        // connect and, when no DevToolsActivePort file is published, one HTTP
        // request to the port; none of these opens a WebSocket, so it never
        // prompts the browser the way attaching does.
        let user_profile_endpoint =
            BrowserLauncher::user_profile_debug_endpoint_or_guarded_port(&configured_kind, port)
                .await;
        // An endpoint inferred from a 404 port probe is only a candidate until
        // the browser accepts the WebSocket, so it makes the browser "ready"
        // but never proves the persistent setting is on.
        let published_endpoint = user_profile_endpoint
            .as_ref()
            .is_some_and(|endpoint| !BrowserLauncher::is_inferred_guarded_endpoint(endpoint));
        let default_cdp_enabled = default_cdp_supported
            && (published_endpoint
                || BrowserLauncher::is_default_cdp_enabled_async(&configured_kind).await);
        let user_profile_connection =
            CdpClient::browser_connection_for_kind(port, &configured_kind).await;
        let browser_connection_suppressed = CdpClient::browser_connection_suppressed(port).await;
        // Guarded remote debugging answers 404 on /json*, so only a legacy
        // HTTP endpoint is read through the HTTP discovery API.
        let legacy_version = if user_profile_connection.is_none()
            && BrowserLauncher::probe_cdp_port(port).await == CdpPortProbe::Http
        {
            CdpClient::get_version(port).await.ok()
        } else {
            None
        };
        // Chrome and Edge share the logical 9222 slot in Settings. Do not
        // report the selected browser as connected merely because the other
        // one owns a legacy fixed-port endpoint left from an earlier
        // selection.
        let legacy_matches_selection = legacy_version.as_ref().is_some_and(|version| {
            let detected = version
                .browser
                .as_deref()
                .and_then(BrowserLauncher::browser_kind_from_cdp_version);
            match &configured_kind {
                BrowserKind::Chrome | BrowserKind::Edge => {
                    detected.map(|kind| kind == configured_kind).unwrap_or(true)
                }
                _ => true,
            }
        });
        // A listening debug port is ready, not connected on the user's
        // behalf. Keep the UI's Connect action available until its grant
        // exists, matching the Agent's access gate rather than showing a
        // misleading Connected state.
        let legacy_authorized =
            CdpClient::authorized_browser_kind(port).await.as_ref() == Some(&configured_kind);
        let available = !browser_connection_suppressed
            && (user_profile_connection.is_some()
                || (legacy_matches_selection && legacy_authorized));
        let browser_ready =
            available || user_profile_endpoint.is_some() || legacy_matches_selection;

        let (version, page_count, actual_kind) = if available {
            let ver_info = if let Some(connection) = &user_profile_connection {
                connection.client.browser_version().await.ok()
            } else {
                legacy_version
            };
            let ver = ver_info.as_ref().and_then(|v| v.browser.clone());
            // Identify the actual browser from the CDP version response.
            let kind = ver
                .as_deref()
                .and_then(BrowserLauncher::browser_kind_from_cdp_version)
                .unwrap_or_else(|| configured_kind.clone());
            // Only count targets of type "page" (real browser tabs), not
            // service workers, browser targets, etc.
            let pages = if let Some(connection) = &user_profile_connection {
                connection.client.browser_pages().await.ok()
            } else {
                CdpClient::list_pages(port).await.ok()
            }
            .map(|pages| {
                pages
                    .iter()
                    .filter(|target| target.page_type.as_deref() == Some("page"))
                    .count()
            })
            .unwrap_or(0);
            (ver, pages, kind)
        } else {
            (None, 0, configured_kind)
        };
        Ok::<_, String>(BrowserControlStatusResponse {
            cdp_available: available,
            default_cdp_supported,
            default_cdp_enabled,
            setup_url: BrowserLauncher::user_profile_debugging_setup_url(&actual_kind)
                .map(str::to_string),
            browser_ready,
            browser_kind: actual_kind.to_string(),
            browser_version: version,
            port,
            page_count,
        })
    })??;
    to_json("browser_control_get_status", response)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct BrowserControlLaunchResponse {
    success: bool,
    status: String,
    message: Option<String>,
    browser_kind: String,
    /// Remote debugging settings URL, sent when the user has to open it
    /// themselves because the platform cannot open a `chrome://` URL for them.
    #[serde(skip_serializing_if = "Option::is_none")]
    setup_url: Option<String>,
}

fn to_launch_response(kind: &BrowserKind, result: LaunchResult) -> BrowserControlLaunchResponse {
    match result {
        LaunchResult::AlreadyConnected => BrowserControlLaunchResponse {
            success: true,
            status: "already_connected".into(),
            message: None,
            browser_kind: kind.to_string(),
            setup_url: None,
        },
        LaunchResult::Launched => BrowserControlLaunchResponse {
            success: true,
            status: "launched".into(),
            message: None,
            browser_kind: kind.to_string(),
            setup_url: None,
        },
        LaunchResult::UserProfileReady { .. } => BrowserControlLaunchResponse {
            success: false,
            status: "user_profile_ready".into(),
            message: None,
            browser_kind: kind.to_string(),
            setup_url: None,
        },
        LaunchResult::UserProfileSetupRequired {
            instructions,
            setup_url,
            opened,
            ..
        } => BrowserControlLaunchResponse {
            success: false,
            // The two cases need different guidance: one asks the user to
            // finish on a page that is already in front of them, the other
            // asks them to open that page first.
            status: if opened {
                "requires_user_profile_setup".into()
            } else {
                "requires_manual_user_profile_setup".into()
            },
            message: Some(instructions),
            browser_kind: kind.to_string(),
            setup_url: Some(setup_url),
        },
        LaunchResult::LaunchedButCdpNotReady { message, .. } => BrowserControlLaunchResponse {
            success: false,
            status: "cdp_not_ready".into(),
            message: Some(message),
            browser_kind: kind.to_string(),
            setup_url: None,
        },
        LaunchResult::BrowserRunningWithoutCdp { instructions, .. } => {
            BrowserControlLaunchResponse {
                success: false,
                status: "needs_restart".into(),
                message: Some(instructions),
                browser_kind: kind.to_string(),
                setup_url: None,
            }
        }
    }
}

/// Overall budget for one Browser Control setup command, measured from its
/// start. It stays below the Peer host invoke limit for these commands
/// (180 s) so a late fallback cannot outlive the request waiting for it.
const BROWSER_CONTROL_SETUP_BUDGET: Duration = Duration::from_secs(170);
/// Approval time kept back when a late 404 sends the flow back to setup.
const FALLBACK_APPROVAL_RESERVE: Duration = Duration::from_secs(20);

/// Setup wait available to the late-404 fallback, leaving the approval
/// reserve. `None` means the overall budget cannot fit another round.
fn fallback_setup_wait(remaining: Duration) -> Option<Duration> {
    remaining
        .checked_sub(FALLBACK_APPROVAL_RESERVE)
        .filter(|wait| !wait.is_zero())
}

/// Approval wait for the next WebSocket attempt inside the overall deadline.
fn approval_budget(remaining: Duration) -> Duration {
    remaining.min(USER_PROFILE_APPROVAL_TIMEOUT)
}

fn setup_budget_exhausted(kind: &BrowserKind) -> BrowserControlLaunchResponse {
    BrowserControlLaunchResponse {
        success: false,
        status: "user_profile_connection_failed".into(),
        message: Some(format!(
            "Browser Control setup for {kind} ran out of time. Connect again from Settings > Browser control."
        )),
        browser_kind: kind.to_string(),
        setup_url: None,
    }
}

async fn complete_launch(
    kind: &BrowserKind,
    logical_port: u16,
    result: LaunchResult,
    wait_for_user_profile_setup: bool,
    deadline: Instant,
) -> Result<BrowserControlLaunchResponse, String> {
    let mut result = result;
    // An endpoint inferred from a 404 port probe gets one chance: a 404 on
    // the WebSocket upgrade falls back to setup. Authorization denials and
    // other handshake failures remain errors, never another setup attempt.
    let mut inferred_fallback_available = true;
    loop {
        let LaunchResult::UserProfileReady { endpoint } = result else {
            let response = to_launch_response(kind, result);
            if response.success {
                CdpClient::authorize_legacy_browser(logical_port, kind).await;
            }
            return Ok(response);
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(setup_budget_exhausted(kind));
        }
        // Attaching to a guarded real profile makes the browser show its own
        // approval request, and that prompt is only answerable from a
        // visible window. Browser control itself is background work, so this
        // is one of the few flows that must surface the browser.
        BrowserLauncher::activate_browser(kind);
        let connection = CdpClient::connect_user_profile_browser_within(
            logical_port,
            endpoint.port,
            kind,
            &endpoint.web_socket_url,
            approval_budget(remaining),
        )
        .await;
        match connection {
            Ok(_) => {
                return Ok(BrowserControlLaunchResponse {
                    success: true,
                    status: "connected_user_profile".into(),
                    message: None,
                    browser_kind: kind.to_string(),
                    setup_url: None,
                })
            }
            Err(UserProfileConnectError::NotABrowserEndpoint(error))
                if inferred_fallback_available
                    && BrowserLauncher::is_inferred_guarded_endpoint(&endpoint) =>
            {
                tracing::info!(
                    target: "web_host",
                    "Port {} is not a guarded browser endpoint, continuing with {} setup: {}",
                    endpoint.port,
                    kind,
                    error
                );
                inferred_fallback_available = false;
                let Some(setup_wait) =
                    fallback_setup_wait(deadline.saturating_duration_since(Instant::now()))
                else {
                    return Ok(setup_budget_exhausted(kind));
                };
                result = BrowserLauncher::enable_default_cdp_without_port_fallback(
                    kind,
                    logical_port,
                    wait_for_user_profile_setup,
                    setup_wait,
                )
                .await
                .map_err(|error| error.to_string())?;
            }
            Err(error) => {
                return Ok(BrowserControlLaunchResponse {
                    success: false,
                    status: "user_profile_connection_failed".into(),
                    message: Some(error.into_error().to_string()),
                    browser_kind: kind.to_string(),
                    setup_url: None,
                });
            }
        }
    }
}

/// Launch the user's default browser with the CDP debug port.
fn launch(payload: &Value) -> Result<Value, String> {
    let request: BrowserControlLaunchRequest = parse("browser_control_launch", payload)?;
    let response = block_on(async move {
        let deadline = Instant::now() + BROWSER_CONTROL_SETUP_BUDGET;
        let port = request.port;
        let kind = selected_browser_kind().await?;
        if CdpClient::authorized_browser_kind(port)
            .await
            .is_some_and(|connected| connected != kind)
        {
            // Switching the selected browser revokes its previous page
            // bindings, even if the replacement connection fails later.
            disconnect_external_browser(port).await;
        }
        CdpClient::allow_browser_connection(port).await;
        if CdpClient::browser_connection_for_kind(port, &kind)
            .await
            .is_some()
        {
            return Ok::<_, String>(to_launch_response(&kind, LaunchResult::AlreadyConnected));
        }
        let result = BrowserLauncher::launch_with_cdp(&kind, port)
            .await
            .map_err(|error| error.to_string())?;
        complete_launch(&kind, port, result, false, deadline).await
    })??;
    to_json("browser_control_launch", response)
}

/// Open the selected browser's persistent guarded-CDP setting and wait for the
/// user-owned consent toggle. Once enabled, immediately request and retain the
/// real-profile connection so the Settings action is one continuous flow.
fn enable_default_cdp(payload: &Value) -> Result<Value, String> {
    let request: BrowserControlLaunchRequest =
        parse("browser_control_enable_default_cdp", payload)?;
    let response = block_on(async move {
        let deadline = Instant::now() + BROWSER_CONTROL_SETUP_BUDGET;
        let port = request.port;
        let kind = selected_browser_kind().await?;
        if CdpClient::authorized_browser_kind(port)
            .await
            .is_some_and(|connected| connected != kind)
        {
            disconnect_external_browser(port).await;
        }
        CdpClient::allow_browser_connection(port).await;
        if !BrowserLauncher::supports_default_cdp(&kind) {
            return Ok::<_, String>(BrowserControlLaunchResponse {
                success: false,
                status: "default_cdp_unsupported".into(),
                message: Some(format!(
                    "{kind} does not expose a supported persistent guarded-CDP setting"
                )),
                browser_kind: kind.to_string(),
                setup_url: None,
            });
        }
        if CdpClient::browser_connection_for_kind(port, &kind)
            .await
            .is_some()
        {
            return Ok(to_launch_response(&kind, LaunchResult::AlreadyConnected));
        }
        let result = BrowserLauncher::enable_default_cdp(&kind, port)
            .await
            .map_err(|error| error.to_string())?;
        complete_launch(&kind, port, result, true, deadline).await
    })??;
    to_json("browser_control_enable_default_cdp", response)
}

/// Restart the user's default browser with the CDP debug port enabled.
fn restart_with_cdp(payload: &Value) -> Result<Value, String> {
    let request: BrowserControlLaunchRequest = parse("browser_control_restart_with_cdp", payload)?;
    let response = block_on(async move {
        let deadline = Instant::now() + BROWSER_CONTROL_SETUP_BUDGET;
        let port = request.port;
        let kind = selected_browser_kind().await?;
        disconnect_external_browser(port).await;
        CdpClient::allow_browser_connection(port).await;
        let result = BrowserLauncher::restart_with_cdp(&kind, port)
            .await
            .map_err(|error| error.to_string())?;
        complete_launch(&kind, port, result, false, deadline).await
    })??;
    to_json("browser_control_restart_with_cdp", response)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct BrowserControlDisconnectResponse {
    success: bool,
    status: String,
    browser_kind: String,
}

/// Detach the host from the selected browser without closing browser tabs or
/// changing the browser-owned remote debugging preference.
fn disconnect(payload: &Value) -> Result<Value, String> {
    let request: BrowserControlLaunchRequest = parse("browser_control_disconnect", payload)?;
    let response = block_on(async move {
        let kind = selected_browser_kind().await?;
        let disconnected_count = disconnect_external_browser(request.port).await;
        Ok::<_, String>(BrowserControlDisconnectResponse {
            success: true,
            status: if disconnected_count > 0 {
                "disconnected".into()
            } else {
                "already_disconnected".into()
            },
            browser_kind: kind.to_string(),
        })
    })??;
    to_json("browser_control_disconnect", response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_sorted_unique() {
        let mut sorted = COMMANDS.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted, COMMANDS);
    }

    #[test]
    fn every_listed_command_is_owned_for_any_argument_shape() {
        for cmd in COMMANDS {
            for args in [
                Value::Null,
                serde_json::json!({}),
                serde_json::json!({ "request": {} }),
            ] {
                assert!(dispatch(cmd, &args).is_some(), "{cmd}: {args}");
            }
        }
    }

    #[test]
    fn an_unlisted_command_is_not_owned() {
        assert!(dispatch("browser_control_telemetry", &Value::Null).is_none());
    }

    #[test]
    fn the_status_request_defaults_to_the_shared_port() {
        let request: BrowserControlStatusRequest =
            serde_json::from_value(serde_json::json!({})).expect("status request");
        assert_eq!(request.port, DEFAULT_CDP_PORT);
        let request: BrowserControlStatusRequest =
            serde_json::from_value(serde_json::json!({ "port": 9333 })).expect("status request");
        assert_eq!(request.port, 9333);
    }

    #[test]
    fn a_malformed_launch_request_is_rejected_before_any_browser_call() {
        assert!(launch(&serde_json::json!({ "port": -1 })).is_err());
        assert!(disconnect(&serde_json::json!({ "port": "9222" })).is_err());
    }

    #[test]
    fn setup_budget_stays_below_the_peer_host_invoke_limit() {
        assert!(BROWSER_CONTROL_SETUP_BUDGET < Duration::from_secs(180));
    }

    #[test]
    fn late_404_fallback_is_bounded_by_the_remaining_budget() {
        assert_eq!(
            fallback_setup_wait(Duration::from_secs(110)),
            Some(Duration::from_secs(90))
        );
        assert_eq!(fallback_setup_wait(FALLBACK_APPROVAL_RESERVE), None);
        assert_eq!(fallback_setup_wait(Duration::from_secs(5)), None);
        assert_eq!(
            approval_budget(Duration::from_secs(30)),
            Duration::from_secs(30)
        );
        assert_eq!(
            approval_budget(Duration::from_secs(170)),
            USER_PROFILE_APPROVAL_TIMEOUT
        );
        // Worst case: setup (60 s) + approval (90 s) + late 404 fallback setup
        // + approval never exceeds the overall budget because every step is
        // capped by what remains of the same deadline.
        let after_first_round = BROWSER_CONTROL_SETUP_BUDGET - Duration::from_secs(60);
        let fallback = fallback_setup_wait(after_first_round).unwrap();
        assert!(fallback + FALLBACK_APPROVAL_RESERVE <= after_first_round);
    }
}
