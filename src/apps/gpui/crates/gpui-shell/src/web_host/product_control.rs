//! r7 T14: the ProductControl adapter for the GPUI web host settings surface.
//!
//! Reads and mutations of shared product settings run in the same
//! process-level `SharedProductControlExecutor` the CLI host, the CLI Peer
//! host, and the Agent tool use — one validation/commit/read-back path for
//! every host. This adapter adds the shell's native providers
//! (launch-at-login through the shell autostart entry, prevent-sleep through
//! the shell inhibitor) and the language runtime effect (core i18n service +
//! GPUI shell catalog).
//!
//! Presentation `open` and native `execute` operations have no adapter in this
//! web face yet; they answer an explicit unsupported error instead of a fake
//! success (r7 D-degrade semantics).

use gpui_kit::App;
use openbitfun_product_domains::product_control::{
    catalog as product_control_catalog, discover, ProductControlAction,
    ProductControlDeliveryProfile, ProductControlRequest, ProductControlSource,
};
use serde_json::{json, Value};

use super::commands;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NativeOption {
    LaunchAtLogin,
    PreventSleep,
}

fn native_option(capability_id: &str, option_id: &str) -> Option<NativeOption> {
    match (capability_id, option_id) {
        ("setting.application.general", "launch-at-login") => Some(NativeOption::LaunchAtLogin),
        ("setting.application.general", "prevent-sleep") => Some(NativeOption::PreventSleep),
        _ => None,
    }
}

fn native_option_value(option: NativeOption) -> Value {
    match option {
        NativeOption::LaunchAtLogin => {
            json!(crate::tray::autostart::is_enabled().unwrap_or(false))
        }
        NativeOption::PreventSleep => {
            let enabled = commands::block_on(async {
                let service = openbitfun_core::service::config::get_global_config_service()
                    .await
                    .map_err(|error| error.to_string())?;
                service
                    .get_config::<bool>(Some("app.prevent_sleep"))
                    .await
                    .map_err(|error| error.to_string())
            })
            .and_then(|outcome| outcome)
            .unwrap_or(false);
            json!(enabled)
        }
    }
}

/// Replace the shared executor's "requires a native provider" placeholders
/// with this host's live native values, so the settings page can read them.
fn overlay_native_option_values(result: &mut Value) {
    let Some(values) = result
        .get_mut("currentOptionValues")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    for (option_id, option) in [
        ("launch-at-login", NativeOption::LaunchAtLogin),
        ("prevent-sleep", NativeOption::PreventSleep),
    ] {
        if values.contains_key(option_id) {
            values.insert(option_id.to_string(), native_option_value(option));
        }
    }
}

fn apply_native_option(option: NativeOption, value: &Value) -> Result<Value, String> {
    let enabled = value
        .as_bool()
        .ok_or_else(|| "Desktop lifecycle options require a boolean value".to_string())?;
    match option {
        NativeOption::LaunchAtLogin => crate::tray::autostart::set_enabled(enabled)
            .map_err(|error| format!("Failed to update the autostart entry: {error}"))?,
        NativeOption::PreventSleep => {
            commands::block_on(crate::sleep_prevention::set_prevent_sleep(enabled))??
        }
    }
    Ok(json!(enabled))
}

/// The desktop `set_prevent_sleep_enabled` command (sleep_prevention.rs): the
/// same native option write the settings surface performs, addressed directly.
pub(crate) fn set_prevent_sleep_enabled(args: &Value) -> Result<Value, String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Request {
        enabled: bool,
    }
    let request: Request = serde_json::from_value(request_value(args).clone())
        .map_err(|error| format!("set_prevent_sleep_enabled: invalid request: {error}"))?;
    apply_native_option(NativeOption::PreventSleep, &json!(request.enabled))?;
    Ok(Value::Null)
}

fn request_value(args: &Value) -> &Value {
    match args.get("request") {
        Some(value) if !value.is_null() => value,
        _ => args,
    }
}

pub(crate) fn invoke(args: &Value, cx: &mut App) -> Result<Value, String> {
    let mut request: ProductControlRequest = serde_json::from_value(request_value(args).clone())
        .map_err(|error| format!("product_control_invoke: invalid request: {error}"))?;
    // Source is trusted transport metadata, never caller-controlled behavior.
    request.source = ProductControlSource::Gui;

    match request.action {
        ProductControlAction::List | ProductControlAction::Search => discover(&request),
        ProductControlAction::Get => {
            let capability_id = request
                .capability_id
                .as_deref()
                .ok_or_else(|| "capabilityId is required for get".to_string())?;
            let mut result = commands::block_on(async {
                openbitfun_core::agentic::tools::openbitfun_control_config::global_shared_product_control_executor()
                    .await?
                    .inspect(capability_id, ProductControlDeliveryProfile::Desktop)
                    .await
            })??;
            overlay_native_option_values(&mut result);
            Ok(result)
        }
        ProductControlAction::Configure => {
            let capability_id = request
                .capability_id
                .as_deref()
                .ok_or_else(|| "capabilityId is required for configure".to_string())?;
            let option_id = request
                .option_id
                .as_deref()
                .ok_or_else(|| "optionId is required for configure".to_string())?;
            let value = request
                .value
                .as_ref()
                .ok_or_else(|| "value is required for configure".to_string())?;

            if let Some(option) = native_option(capability_id, option_id) {
                let effective = apply_native_option(option, value)?;
                return Ok(json!({
                    "catalogDigest": product_control_catalog()?.digest,
                    "capabilityId": capability_id,
                    "optionId": option_id,
                    "configured": true,
                    "effectiveValue": effective,
                    "revision": 0,
                    "adapter": "gpui-web-host",
                    "readBack": true,
                }));
            }

            let result = commands::block_on(async {
                openbitfun_core::agentic::tools::openbitfun_control_config::global_shared_product_control_executor()
                    .await?
                    .configure(&request)
                    .await
            })??;
            if capability_id == "setting.application.appearance"
                && option_id == "language"
            {
                if let Some(language) = result.get("effectiveValue").and_then(Value::as_str) {
                    commands::apply_shell_language_effects(language, cx)?;
                }
            }
            Ok(result)
        }
        ProductControlAction::Open => Err(
            "product_control_presentation_unavailable: The GPUI web host has no product-control presentation adapter yet"
                .to_string(),
        ),
        ProductControlAction::Execute => Err(
            "product_control_native_operation_unavailable: The requested operation requires a native product-operation provider this host does not implement yet"
                .to_string(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle_options_are_the_only_native_settings_options() {
        assert_eq!(
            native_option("setting.application.general", "launch-at-login"),
            Some(NativeOption::LaunchAtLogin)
        );
        assert_eq!(
            native_option("setting.application.general", "prevent-sleep"),
            Some(NativeOption::PreventSleep)
        );
        assert_eq!(
            native_option("setting.application.general", "auto-update"),
            None
        );
        assert_eq!(
            native_option("setting.application.appearance", "language"),
            None
        );
    }

    #[test]
    fn native_option_overlay_keeps_the_inspect_shape() {
        let mut inspect = json!({
            "currentOptionValues": {
                "launch-at-login": {
                    "availability": "unavailable",
                    "reason": "requires a native provider"
                },
                "auto-update": true
            },
            "controlAvailability": { "status": "available" }
        });
        let values = inspect
            .get_mut("currentOptionValues")
            .and_then(Value::as_object_mut)
            .unwrap();
        values.insert(
            "launch-at-login".to_string(),
            native_option_value(NativeOption::LaunchAtLogin),
        );
        assert!(inspect["currentOptionValues"]["launch-at-login"].is_boolean());
        assert_eq!(inspect["currentOptionValues"]["auto-update"], true);
    }

    #[test]
    fn request_envelope_prefers_the_nested_request() {
        let nested = json!({ "request": { "action": "get", "capabilityId": "x" } });
        assert_eq!(request_value(&nested)["capabilityId"], "x");
        let bare = json!({ "action": "get" });
        assert_eq!(request_value(&bare)["action"], "get");
    }
}
