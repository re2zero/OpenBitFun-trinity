//! Model Settings commands over a model configuration that is not saved yet:
//! the provider's model list and the connection test. Both local hosts (the
//! Tauri desktop and the GPUI web host) answer through these bodies so a draft
//! configuration resolves the same stream options, proxy and subscription
//! profile a persisted model would.

use openbitfun_core::infrastructure::ai::client_factory::{
    apply_model_default_reasoning, apply_subscription_auth_with_options,
    apply_subscription_request_profile,
};
use openbitfun_core::infrastructure::ai::{build_stream_options_for_model, AIClient};
use openbitfun_core::infrastructure::subscription_auth::SubscriptionHttpOptions;
use openbitfun_core::service::config::types::{AIModelConfig, ModelCapability, ModelCategory};
use openbitfun_core::service::config::{ConfigService, GlobalConfig};
use openbitfun_core::util::types::{AIConfig, ConnectionTestResult, RemoteModelInfo};

/// `{ config }`: the draft model configuration a settings editor holds.
#[derive(Debug, serde::Deserialize)]
pub struct ModelConfigRequest {
    pub config: AIModelConfig,
}

/// A client for a model configuration that is not saved yet.
pub async fn create_transient_ai_client_for_config(
    config_service: &ConfigService,
    model_config: AIModelConfig,
) -> Result<AIClient, String> {
    let auth = model_config.auth.clone();

    let global_config: GlobalConfig = config_service
        .get_config(None)
        .await
        .map_err(|error| format!("Failed to get configuration: {error}"))?;
    let stream_options = build_stream_options_for_model(&global_config.ai, Some(&model_config));

    let mut ai_config: AIConfig = model_config
        .clone()
        .try_into()
        .map_err(|error| format!("Failed to convert configuration: {error}"))?;
    let skip_ssl_verify = ai_config.skip_ssl_verify;

    let proxy_config = if global_config.ai.proxy.enabled {
        Some(global_config.ai.proxy.clone())
    } else {
        None
    };
    let subscription_options = SubscriptionHttpOptions::new(proxy_config.clone(), skip_ssl_verify);

    apply_subscription_auth_with_options(&auth, &mut ai_config, &subscription_options)
        .await
        .map_err(|error| format!("Failed to resolve subscription auth: {error}"))?;

    let client = apply_subscription_request_profile(
        &auth,
        AIClient::new_with_runtime_options(ai_config, proxy_config, stream_options),
    );
    Ok(apply_model_default_reasoning(client, &model_config).await)
}

/// `list_ai_models_by_config`: the provider's model list for a draft
/// configuration.
pub async fn list_models_by_config(
    config_service: &ConfigService,
    request: ModelConfigRequest,
) -> Result<Vec<RemoteModelInfo>, String> {
    let config_name = request.config.name.clone();
    let ai_client = create_transient_ai_client_for_config(config_service, request.config).await?;

    ai_client.list_models().await.map_err(|error| {
        log::error!("Failed to list models for config: name={config_name}, error={error}");
        format!("Failed to list models: {error}")
    })
}

/// `test_ai_config_connection`: chat reachability for a draft configuration,
/// plus the image-input probe when the model declares image understanding. A
/// configured router answers through its own probe first.
pub async fn test_config_connection(
    config_service: &ConfigService,
    request: ModelConfigRequest,
) -> Result<ConnectionTestResult, String> {
    let model_name = request.config.name.clone();
    if let Some(result) =
        openbitfun_core::agentic::execution::round_model_routing::configuration::test_configured_router_connection(&request.config)
            .await
            .map_err(|error| error.to_string())?
    {
        log::info!(
            "Router model connection test completed: model={}, success={}, response_time={}ms",
            model_name,
            result.success,
            result.response_time_ms
        );
        return Ok(result);
    }
    let supports_image_input = request
        .config
        .capabilities
        .iter()
        .any(|cap| matches!(cap, ModelCapability::ImageUnderstanding))
        || matches!(request.config.category, ModelCategory::Multimodal);

    let ai_client = create_transient_ai_client_for_config(config_service, request.config)
        .await
        .map_err(|error| {
            log::error!("Failed to create AI client during test: {error}");
            error
        })?;

    match ai_client.test_connection().await {
        Ok(result) => {
            if !result.success {
                log::info!(
                    "AI config connection test completed: model={}, success={}, response_time={}ms",
                    model_name,
                    result.success,
                    result.response_time_ms
                );
                return Ok(result);
            }

            if supports_image_input {
                match ai_client.test_image_input_connection().await {
                    Ok(image_result) => {
                        let response_time_ms =
                            result.response_time_ms + image_result.response_time_ms;

                        if !image_result.success {
                            let merged = ConnectionTestResult {
                                success: false,
                                response_time_ms,
                                model_response: image_result
                                    .model_response
                                    .or(result.model_response),
                                message_code: image_result.message_code,
                                error_details: image_result.error_details,
                            };
                            log::info!(
                                "AI config connection test completed: model={}, success={}, response_time={}ms",
                                model_name,
                                merged.success,
                                merged.response_time_ms
                            );
                            return Ok(merged);
                        }

                        let merged = ConnectionTestResult {
                            success: true,
                            response_time_ms,
                            model_response: image_result.model_response.or(result.model_response),
                            message_code: result.message_code,
                            error_details: result.error_details,
                        };
                        log::info!(
                            "AI config connection test completed: model={}, success={}, response_time={}ms",
                            model_name,
                            merged.success,
                            merged.response_time_ms
                        );
                        return Ok(merged);
                    }
                    Err(error) => {
                        log::error!(
                            "AI config multimodal image input test failed unexpectedly: model={}, error={}",
                            model_name,
                            error
                        );
                        return Err(format!("Connection test failed: {error}"));
                    }
                }
            }

            log::info!(
                "AI config connection test completed: model={}, success={}, response_time={}ms",
                model_name,
                result.success,
                result.response_time_ms
            );
            Ok(result)
        }
        Err(error) => {
            log::error!(
                "AI config connection test failed: model={}, error={}",
                model_name,
                error
            );
            Err(format!("Connection test failed: {error}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_config_request_reads_the_settings_editor_shape() {
        let request: ModelConfigRequest = serde_json::from_value(serde_json::json!({
            "config": {
                "id": "draft-1",
                "name": "Draft",
                "base_url": "https://example.test/v1",
                "api_key": "key",
                "model_name": "model-a",
                "provider": "openai",
                "enabled": true,
                "context_window": 200000,
                "max_tokens": 8192,
                "category": "general_chat",
                "capabilities": [],
                "recommended_for": [],
                "auth": { "type": "api_key" }
            }
        }))
        .expect("the desktop request shape stays readable");
        assert_eq!(request.config.id, "draft-1");
        assert_eq!(request.config.model_name, "model-a");
    }
}
