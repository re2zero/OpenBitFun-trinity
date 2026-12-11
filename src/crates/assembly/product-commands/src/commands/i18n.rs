//! I18n command projections (r7 T14).
//!
//! The desktop Tauri handlers and the GPUI web host share these request
//! shapes and config-backed semantics. Host-only concerns stay on the host:
//! syncing the global i18n runtime service, rebuilding the localized tray /
//! macOS menu, and reloading the GPUI shell catalog.

use openbitfun_core::service::config::ConfigService;
use openbitfun_core::service::i18n::{LocaleId, LocaleMetadata};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// The config path that owns the persisted interface language.
pub const LANGUAGE_CONFIG_PATH: &str = "app.language";

/// The locale the frontend uses when nothing is persisted (desktop parity).
pub const DEFAULT_LOCALE: &str = "zh-CN";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocaleMetadataResponse {
    pub id: String,
    pub name: String,
    #[serde(rename = "englishName")]
    pub english_name: String,
    #[serde(rename = "nativeName")]
    pub native_name: String,
    pub rtl: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SetLanguageRequest {
    pub language: String,
}

/// The persisted interface language, normalized to a supported locale id.
/// A missing or unsupported stored value degrades to the default locale, the
/// same read tolerance the desktop command has.
pub async fn get_current_language(config_service: &ConfigService) -> Result<String, String> {
    match config_service
        .get_config::<String>(Some(LANGUAGE_CONFIG_PATH))
        .await
    {
        Ok(language) => Ok(LocaleId::from_str(&language)
            .unwrap_or_default()
            .as_str()
            .to_string()),
        Err(_) => Ok(DEFAULT_LOCALE.to_string()),
    }
}

/// Every compiled-in locale with its display metadata.
pub fn get_supported_languages() -> Vec<LocaleMetadataResponse> {
    LocaleMetadata::all()
        .into_iter()
        .map(|locale| LocaleMetadataResponse {
            id: locale.id.as_str().to_string(),
            name: locale.name,
            english_name: locale.english_name,
            native_name: locale.native_name,
            rtl: locale.rtl,
        })
        .collect()
}

/// The legacy `{currentLanguage, fallbackLanguage, autoDetect}` shape.
pub async fn get_config(config_service: &ConfigService) -> Result<Value, String> {
    Ok(json!({
        "currentLanguage": get_current_language(config_service).await?,
        "fallbackLanguage": "en-US",
        "autoDetect": false
    }))
}

/// Validate and persist one interface language. Returns the canonical locale
/// id; runtime effects (service sync, menus, shell catalog) are host-owned.
pub async fn set_language(
    config_service: &ConfigService,
    language: &str,
) -> Result<String, String> {
    let Some(locale_id) = LocaleId::from_str(language) else {
        return Err(format!("Unsupported language: {language}"));
    };
    let language = locale_id.as_str().to_string();
    config_service
        .set_config(LANGUAGE_CONFIG_PATH, language.clone())
        .await
        .map_err(|error| format!("Failed to set language: {error}"))?;
    Ok(language)
}

/// The legacy `i18n_set_config` shape: `currentLanguage` switches the
/// language, anything else is a no-op compatibility write.
pub async fn set_config(config_service: &ConfigService, config: &Value) -> Result<String, String> {
    if let Some(language) = config
        .get("currentLanguage")
        .and_then(|value| value.as_str())
    {
        set_language(config_service, language).await?;
        Ok("i18n config saved".to_string())
    } else {
        Ok("i18n config saved (no language change)".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openbitfun_core::service::config::{ConfigManagerSettings, ConfigService};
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
    fn supported_languages_keep_the_desktop_wire_shape() {
        let languages = get_supported_languages();
        assert!(!languages.is_empty());
        let english = languages
            .iter()
            .find(|language| language.id == "en-US")
            .expect("en-US must be compiled in");
        let value = serde_json::to_value(english).unwrap();
        assert!(value.get("englishName").is_some());
        assert!(value.get("nativeName").is_some());
        assert!(value.get("rtl").is_some());
        assert!(value.get("english_name").is_none());
    }

    #[tokio::test]
    async fn set_language_validates_and_persists() {
        let (service, _dir) = test_service("i18n").await;
        assert_eq!(
            get_current_language(&service).await.unwrap(),
            DEFAULT_LOCALE
        );
        let saved = set_language(&service, "en-US").await.unwrap();
        assert_eq!(saved, "en-US");
        assert_eq!(get_current_language(&service).await.unwrap(), "en-US");
        assert!(set_language(&service, "klingon").await.is_err());

        let config = get_config(&service).await.unwrap();
        assert_eq!(config["currentLanguage"], "en-US");
        assert_eq!(config["fallbackLanguage"], "en-US");
        assert_eq!(config["autoDetect"], false);
    }

    #[tokio::test]
    async fn set_config_only_switches_a_provided_language() {
        let (service, _dir) = test_service("i18n-set-config").await;
        let message = set_config(&service, &json!({ "currentLanguage": "zh-TW" }))
            .await
            .unwrap();
        assert_eq!(message, "i18n config saved");
        assert_eq!(get_current_language(&service).await.unwrap(), "zh-TW");

        let unchanged = set_config(&service, &json!({ "autoDetect": true }))
            .await
            .unwrap();
        assert_eq!(unchanged, "i18n config saved (no language change)");
        assert_eq!(get_current_language(&service).await.unwrap(), "zh-TW");
    }
}
