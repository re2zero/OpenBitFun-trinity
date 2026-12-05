//! I18n API
//!
//! r7 T14: the request shapes and config-backed reads are shared with the web
//! host through `openbitfun-product-commands::commands::i18n`. Desktop keeps
//! its language-write transaction (product-control validation + rollback) and
//! the host runtime effects (global service, menus, tray).

use crate::api::app_state::AppState;
use log::{error, info, warn};
use openbitfun_core::service::i18n::{sync_global_i18n_service_locale, LocaleId};
use openbitfun_product_commands::commands::i18n as i18n_commands;
use serde::Deserialize;
use serde_json::Value;
use tauri::State;

pub use openbitfun_product_commands::commands::i18n::{LocaleMetadataResponse, SetLanguageRequest};

#[derive(Debug, Deserialize)]
pub struct TranslateRequest {
    pub key: String,
    pub args: Option<Value>,
}

pub(crate) async fn apply_language_runtime_effects(
    app: &tauri::AppHandle,
    _state: &AppState,
    language: &str,
) -> Result<(), String> {
    let Some(locale_id) = LocaleId::from_str(language) else {
        return Err(format!("Unsupported language: {language}"));
    };
    match sync_global_i18n_service_locale(locale_id).await {
        Ok(true) => {}
        Ok(false) => {
            warn!(
                "Global I18nService not initialized after language change: language={}",
                language
            );
        }
        Err(error) => {
            return Err(format!(
                "Failed to sync backend language runtime: language={language}, error={error}"
            ));
        }
    }

    #[cfg(target_os = "macos")]
    {
        let has_workspace = _state.workspace_id.read().await.is_some();
        let mode = if has_workspace {
            crate::macos_menubar::MenubarMode::Workspace
        } else {
            crate::macos_menubar::MenubarMode::Startup
        };
        let edit_mode = *_state.macos_edit_menu_mode.read().await;
        crate::macos_menubar::set_macos_menubar_with_mode(app, language, mode, edit_mode)
            .map_err(|error| format!("Failed to rebuild the localized menu: {error}"))?;
    }

    crate::tray::rebuild_tray_menu_public(app).await;
    Ok(())
}

#[tauri::command]
pub async fn i18n_get_current_language(state: State<'_, AppState>) -> Result<String, String> {
    i18n_commands::get_current_language(&state.config_service).await
}

#[tauri::command]
pub async fn i18n_set_language(
    _state: State<'_, AppState>,
    app: tauri::AppHandle,
    request: SetLanguageRequest,
) -> Result<String, String> {
    // Desktop keeps the product-control transaction (typed validation and
    // rollback on a failed runtime effect), exactly as before the migration.
    let Some(locale_id) = LocaleId::from_str(&request.language) else {
        return Err(format!("Unsupported language: {}", request.language));
    };
    let language = locale_id.as_str().to_string();
    crate::openbitfun_control_host::configure_option_from_gui(
        &app,
        "setting.application.appearance",
        "language",
        Value::String(language.clone()),
    )
    .await
    .map_err(|error| {
        error!("Failed to set language: language={language}, error={error}");
        format!("Failed to set language: {error}")
    })?;
    info!("Language set to: {language}");
    Ok(format!("Language switched to: {language}"))
}

#[tauri::command]
pub async fn i18n_get_supported_languages() -> Result<Vec<LocaleMetadataResponse>, String> {
    Ok(i18n_commands::get_supported_languages())
}

#[tauri::command]
pub async fn i18n_get_config(state: State<'_, AppState>) -> Result<Value, String> {
    i18n_commands::get_config(&state.config_service).await
}

#[tauri::command]
pub async fn i18n_set_config(
    _state: State<'_, AppState>,
    app: tauri::AppHandle,
    config: Value,
) -> Result<String, String> {
    if let Some(language) = config.get("currentLanguage").and_then(|v| v.as_str()) {
        let Some(locale_id) = LocaleId::from_str(language) else {
            return Err(format!("Unsupported language: {language}"));
        };

        crate::openbitfun_control_host::configure_option_from_gui(
            &app,
            "setting.application.appearance",
            "language",
            Value::String(locale_id.as_str().to_string()),
        )
        .await
        .map(|_| "i18n config saved".to_string())
        .map_err(|error| {
            error!("Failed to save i18n config: language={language}, error={error}");
            format!("Failed to save i18n config: {error}")
        })
    } else {
        Ok("i18n config saved (no language change)".to_string())
    }
}
