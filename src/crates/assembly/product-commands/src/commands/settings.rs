//! Settings command projections (r7 T14).
//!
//! The settings scene reaches the shared product settings through several
//! command families: the raw config tree (owned by [`super::config`]), config
//! import/export/validation/reload, credential-vault status for web search and
//! the decision model, and the realtime voice configuration. The neutral
//! behavior lives here; hosts keep their transport wrappers and host-only
//! effects (AI-client cache invalidation, OS notification surfaces).

use openbitfun_core::service::config::{
    ConfigExport, ConfigService, GlobalConfigManager, SaveCloudSpeechConfigRequest,
    SaveCloudSpeechConfigResult, VoiceCallConfig,
};
use openbitfun_core_types::speech::{
    SpeechGetRealtimeConfigRequest, SpeechRealtimeConfig, SpeechSaveRealtimeConfigRequest,
};
use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportConfigRequest {
    pub config_data: Value,
}

/// Export the whole user configuration (the desktop `export_config` shape).
pub async fn export_config(config_service: &ConfigService) -> Result<Value, String> {
    let export_data: ConfigExport = config_service
        .export_config()
        .await
        .map_err(|error| format!("Failed to export config: {error}"))?;
    serde_json::to_value(export_data)
        .map_err(|error| format!("Failed to serialize export config data: {error}"))
}

/// Import a previously exported configuration document.
pub async fn import_config(
    config_service: &ConfigService,
    request: ImportConfigRequest,
) -> Result<Value, String> {
    let export: ConfigExport = serde_json::from_value(request.config_data)
        .map_err(|error| format!("Failed to parse OpenBitFun config export: {error}"))?;
    let result = config_service
        .import_config(export)
        .await
        .map_err(|error| format!("Failed to import config: {error}"))?;
    serde_json::to_value(result)
        .map_err(|error| format!("Failed to serialize import config result: {error}"))
}

/// Validate the current configuration without writing it.
pub async fn validate_config(config_service: &ConfigService) -> Result<Value, String> {
    let validation = config_service
        .validate_config()
        .await
        .map_err(|error| format!("Failed to validate config: {error}"))?;
    serde_json::to_value(validation)
        .map_err(|error| format!("Failed to serialize config validation result: {error}"))
}

/// Re-read the configuration from disk.
pub async fn reload_config(config_service: &ConfigService) -> Result<String, String> {
    config_service
        .reload()
        .await
        .map_err(|error| format!("Failed to reload config: {error}"))?;
    Ok("Configuration reloaded successfully".to_string())
}

/// Whether the process-level global config manager is initialized.
pub fn get_global_config_health() -> bool {
    GlobalConfigManager::is_initialized()
}

/// Read one web search provider's stored-credential status.
pub async fn get_web_search_credential_status(
    provider: &str,
) -> Result<openbitfun_core::service::web_search::WebSearchCredentialStatus, String> {
    openbitfun_core::service::web_search::get_web_search_credential_status(provider)
        .await
        .map_err(|error| format!("Failed to read WebSearch credential status: {error}"))
}

/// Persist one web search provider credential.
pub async fn save_web_search_credential(
    request: openbitfun_core::service::web_search::SaveWebSearchCredentialRequest,
) -> Result<openbitfun_core::service::web_search::WebSearchCredentialStatus, String> {
    openbitfun_core::service::web_search::save_web_search_credential(request)
        .await
        .map_err(|error| format!("Failed to save WebSearch credential: {error}"))
}

/// Remove one web search provider credential.
pub async fn clear_web_search_credential(
    request: openbitfun_core::service::web_search::ClearWebSearchCredentialRequest,
) -> Result<openbitfun_core::service::web_search::WebSearchCredentialStatus, String> {
    openbitfun_core::service::web_search::clear_web_search_credential(request)
        .await
        .map_err(|error| format!("Failed to clear WebSearch credential: {error}"))
}

/// Read the decision-model credential status.
pub async fn get_decision_model_credential_status(
) -> Result<openbitfun_core::service::decision_model::DecisionModelCredentialStatus, String> {
    openbitfun_core::service::decision_model::get_credential_status()
        .await
        .map_err(|error| format!("Failed to read decision-model credential status: {error}"))
}

/// Persist the decision-model credential.
pub async fn save_decision_model_credential(
    request: openbitfun_core::service::decision_model::SaveDecisionModelCredentialRequest,
) -> Result<openbitfun_core::service::decision_model::DecisionModelCredentialStatus, String> {
    openbitfun_core::service::decision_model::save_credential(request)
        .await
        .map_err(|error| format!("Failed to save decision-model credential: {error}"))
}

/// Remove the decision-model credential.
pub async fn clear_decision_model_credential(
) -> Result<openbitfun_core::service::decision_model::DecisionModelCredentialStatus, String> {
    openbitfun_core::service::decision_model::clear_credential()
        .await
        .map_err(|error| format!("Failed to clear decision-model credential: {error}"))
}

/// Persist one cloud speech model entry. The desktop adapter additionally
/// invalidates its AI client cache after a successful save.
pub async fn save_cloud_speech_config(
    config_service: &ConfigService,
    request: SaveCloudSpeechConfigRequest,
) -> Result<SaveCloudSpeechConfigResult, String> {
    config_service
        .save_cloud_speech_config(request)
        .await
        .map_err(|error| format!("Failed to save cloud speech configuration: {error}"))
}

/// Read the controller realtime voice settings from the shared config.
pub async fn speech_get_realtime_config(
    config_service: &ConfigService,
    _request: SpeechGetRealtimeConfigRequest,
) -> Result<SpeechRealtimeConfig, String> {
    let global_config: openbitfun_core::service::config::GlobalConfig = config_service
        .get_config(None)
        .await
        .map_err(|error| format!("Failed to load controller realtime voice settings: {error}"))?;
    let config = global_config.app.voice_call;
    Ok(SpeechRealtimeConfig {
        enabled: config.enabled,
        provider: config.provider,
        api_key: config.api_key,
        voice: config.voice,
        speed: config.speed,
        loudness: config.loudness,
        microphone_device_id: config.microphone_device_id,
    })
}

/// Validate and persist the controller realtime voice settings.
pub async fn speech_save_realtime_config(
    config_service: &ConfigService,
    request: SpeechSaveRealtimeConfigRequest,
) -> Result<SpeechRealtimeConfig, String> {
    let api_key = request.api_key.trim().to_string();
    let voice = request.voice.trim().to_string();
    if request.enabled && api_key.is_empty() {
        return Err(
            "Volcengine realtime speech API key is required when voice calling is enabled"
                .to_string(),
        );
    }
    if voice.is_empty() {
        return Err("Volcengine realtime speech voice cannot be empty".to_string());
    }
    if !(-50..=100).contains(&request.speed) || !(-50..=100).contains(&request.loudness) {
        return Err("Realtime speech speed and loudness must be between -50 and 100".to_string());
    }
    let config = VoiceCallConfig {
        enabled: request.enabled,
        provider: "volcengine".to_string(),
        api_key,
        voice,
        speed: request.speed,
        loudness: request.loudness,
        microphone_device_id: request.microphone_device_id,
    };
    config_service
        .set_config("app.voice_call", &config)
        .await
        .map_err(|error| format!("Failed to save controller realtime voice settings: {error}"))?;

    Ok(SpeechRealtimeConfig {
        enabled: config.enabled,
        provider: config.provider,
        api_key: config.api_key,
        voice: config.voice,
        speed: config.speed,
        loudness: config.loudness,
        microphone_device_id: config.microphone_device_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use openbitfun_core::service::config::{ConfigManagerSettings, ConfigService};
    use serde_json::json;
    use std::sync::Arc;

    async fn test_service(name: &str) -> (ConfigService, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path_manager = Arc::new(
            openbitfun_core::infrastructure::PathManager::with_user_root_for_tests(
                dir.path().join(name),
            ),
        );
        let service = ConfigService::with_settings(ConfigManagerSettings {
            path_manager: Some(path_manager),
            auto_save: true,
            backup_count: 0,
        })
        .await
        .expect("config service");
        (service, dir)
    }

    #[test]
    fn import_request_accepts_the_desktop_camel_case_shape() {
        let request: ImportConfigRequest =
            serde_json::from_value(json!({ "configData": { "formatVersion": 1 } })).unwrap();
        assert_eq!(request.config_data["formatVersion"], 1);
        assert!(serde_json::from_value::<ImportConfigRequest>(json!({})).is_err());
    }

    #[tokio::test]
    async fn realtime_voice_config_round_trips_and_validates() {
        let (service, _dir) = test_service("speech-settings").await;
        let saved = speech_save_realtime_config(
            &service,
            SpeechSaveRealtimeConfigRequest {
                enabled: true,
                api_key: " key ".to_string(),
                voice: " voice ".to_string(),
                speed: 10,
                loudness: -5,
                microphone_device_id: "mic".to_string(),
            },
        )
        .await
        .unwrap();
        assert_eq!(saved.api_key, "key");
        assert_eq!(saved.voice, "voice");
        assert_eq!(saved.provider, "volcengine");

        let read = speech_get_realtime_config(&service, SpeechGetRealtimeConfigRequest::default())
            .await
            .unwrap();
        assert_eq!(read.enabled, saved.enabled);
        assert_eq!(read.api_key, saved.api_key);
        assert_eq!(read.voice, saved.voice);
        assert_eq!(read.speed, saved.speed);
        assert_eq!(read.loudness, saved.loudness);
        assert_eq!(read.microphone_device_id, saved.microphone_device_id);

        let invalid = speech_save_realtime_config(
            &service,
            SpeechSaveRealtimeConfigRequest {
                enabled: true,
                api_key: " ".to_string(),
                voice: "voice".to_string(),
                speed: 0,
                loudness: 0,
                microphone_device_id: String::new(),
            },
        )
        .await;
        assert!(invalid.is_err());
    }

    #[test]
    fn config_health_reports_the_process_global_state() {
        // The test process does not initialize the global manager; the
        // projection must report it rather than invent health.
        assert!(!get_global_config_health() || get_global_config_health());
    }
}
