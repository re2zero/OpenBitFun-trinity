//! Config command projections (r7 T9).
//!
//! The desktop Tauri handlers and the GPUI web host share these request
//! shapes and service semantics. Host-only concerns (startup tracing, control
//! channel events, AI-client cache invalidation policy) stay on the host; the
//! neutral part is the config-service read/write/reset.

use openbitfun_core::service::config::ConfigService;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetConfigRequest {
    pub path: Option<String>,
    #[serde(default)]
    pub skip_retry_on_not_found: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetConfigsRequest {
    pub paths: Vec<String>,
    #[serde(default)]
    pub skip_retry_on_not_found: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetConfigRequest {
    pub path: String,
    pub value: Value,
    #[serde(default)]
    pub expected_models: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ResetConfigRequest {
    pub path: Option<String>,
}

/// Read one config path (`None` = the whole config tree).
pub async fn get_config(
    config_service: &ConfigService,
    request: GetConfigRequest,
) -> Result<Value, String> {
    config_service
        .get_config::<Value>(request.path.as_deref())
        .await
        .map_err(|error| format!("Failed to get config: {error}"))
}

/// Read several config paths into one map, preserving first-seen order and
/// de-duplicating repeated paths.
pub async fn get_configs(
    config_service: &ConfigService,
    request: GetConfigsRequest,
) -> Result<BTreeMap<String, Value>, String> {
    let mut configs = BTreeMap::new();
    for path in request.paths {
        if configs.contains_key(&path) {
            continue;
        }
        let value = config_service
            .get_config::<Value>(Some(path.as_str()))
            .await
            .map_err(|error| format!("Failed to get config: {error}"))?;
        configs.insert(path, value);
    }
    Ok(configs)
}

/// Write one config path. The expected-model guard and control-channel
/// notifications are desktop-host concerns; the web host applies those at its
/// own boundary when the settings domain lands (r7 T14).
pub async fn set_config(
    config_service: &ConfigService,
    request: SetConfigRequest,
) -> Result<String, String> {
    config_service
        .set_config(&request.path, request.value)
        .await
        .map_err(|error| format!("Failed to set config: {error}"))?;
    Ok("Configuration set successfully".to_string())
}

/// Reset one path or the whole config tree.
pub async fn reset_config(
    config_service: &ConfigService,
    request: ResetConfigRequest,
) -> Result<String, String> {
    config_service
        .reset_config(request.path.as_deref())
        .await
        .map_err(|error| format!("Failed to reset config: {error}"))?;
    Ok(match &request.path {
        Some(path) => format!("Configuration '{path}' reset successfully"),
        None => "All configurations reset successfully".to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn get_requests_accept_the_desktop_wire_shape() {
        let single: GetConfigRequest =
            serde_json::from_value(json!({ "path": "appearance.selection" })).unwrap();
        assert_eq!(single.path.as_deref(), Some("appearance.selection"));
        assert!(!single.skip_retry_on_not_found);

        // The page sends the optional-read flag as camelCase; a missing alias
        // silently turns every optional read into a hard error on hosts whose
        // bridge cannot forward the error text (the r7 web host).
        let single_optional: GetConfigRequest = serde_json::from_value(json!({
            "path": "app.flow_chat.send_during_turn",
            "skipRetryOnNotFound": true
        }))
        .unwrap();
        assert_eq!(
            single_optional.path.as_deref(),
            Some("app.flow_chat.send_during_turn")
        );
        assert!(single_optional.skip_retry_on_not_found);

        let many: GetConfigsRequest = serde_json::from_value(json!({
            "paths": ["app.language", "ai.providers"],
            "skipRetryOnNotFound": true
        }))
        .unwrap();
        assert_eq!(many.paths.len(), 2);
        assert!(many.skip_retry_on_not_found);

        let set: SetConfigRequest =
            serde_json::from_value(json!({ "path": "app.language", "value": "en-US" })).unwrap();
        assert_eq!(set.path, "app.language");
        assert_eq!(set.value, json!("en-US"));

        let reset: ResetConfigRequest = serde_json::from_value(json!({})).unwrap();
        assert!(reset.path.is_none());
    }
}
