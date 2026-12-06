//! Shell locale state backed by the core i18n-runtime (Fluent) service.
//!
//! r7 T21 retired the native page family together with its ~1700-key copy
//! catalog. What the shell still resolves at runtime is the tray menu; the web
//! face carries the product's real locale catalogs (`src/web-ui`), so this
//! module keeps only the active-locale global, the locale-loaded hook the tray
//! re-labels through, and the tiny shell catalog registration.
//!
//! The core service is async while the GPUI render path is sync, so locale
//! switches resolve on the foreground executor and store the result in a gpui
//! global.

use gpui_kit::{App, Global};
use openbitfun_core::service::i18n::{
    get_global_i18n_service, initialize_global_i18n_service, LocaleId,
};

/// Shell-registered callback run after every locale load (see `load_locale`).
type LocaleLoadedHook = fn(locale: LocaleId, cx: &App);

static LOCALE_LOADED_HOOK: std::sync::Mutex<Option<LocaleLoadedHook>> = std::sync::Mutex::new(None);

/// The shell registers `tray::apply_locale` here at bootstrap.
pub fn set_locale_loaded_hook(hook: LocaleLoadedHook) {
    *LOCALE_LOADED_HOOK.lock().unwrap() = Some(hook);
}

fn locale_loaded_hook() -> Option<LocaleLoadedHook> {
    *LOCALE_LOADED_HOOK.lock().unwrap()
}

/// The shell's active locale. The native page copy that used to ride along
/// retired with the pages; the web bootstrap injects this locale into the
/// page, and the tray resolves its labels through the same service.
#[derive(Debug, Clone)]
pub struct ShellText {
    pub locale: LocaleId,
}

impl Global for ShellText {}

pub fn init(cx: &mut App) {
    let service = cx
        .foreground_executor()
        .block_on(initialize_global_i18n_service(None));
    match service {
        Ok(service) => {
            // The shell catalog is compiled in beside the app, not shipped in
            // the core locale registry; register it for every supported
            // locale so later switches resolve without re-registering.
            for locale in [LocaleId::ZhCN, LocaleId::ZhTW, LocaleId::EnUS] {
                let source = match locale.as_str() {
                    "zh-CN" => include_str!("../../../locales/zh-CN.ftl"),
                    "zh-TW" => include_str!("../../../locales/zh-TW.ftl"),
                    _ => include_str!("../../../locales/en-US.ftl"),
                };
                if let Err(error) = cx
                    .foreground_executor()
                    .block_on(service.register_locale_resource(locale, source))
                {
                    tracing::error!(
                        "Failed to register shell ftl for {}: {}",
                        locale.as_str(),
                        error
                    );
                }
            }
        }
        Err(err) => {
            tracing::error!("Failed to initialize i18n service: {}", err);
            return;
        }
    }
    load_locale(locale_from_env(), cx);
}

pub fn load_locale(locale: LocaleId, cx: &mut App) {
    // The service is process-global; pin it to this locale so the tray's
    // label resolution runs in the language the shell just switched to.
    if let Some(service) = cx.foreground_executor().block_on(get_global_i18n_service()) {
        if let Err(err) = cx
            .foreground_executor()
            .block_on(service.set_locale(locale))
        {
            tracing::warn!("Failed to switch i18n locale: {}", err);
        }
    }
    cx.set_global(ShellText { locale });
    // The component library keeps its own copy (dialog defaults, list search
    // placeholders); point it at the same locale.
    gpui_kit::component::set_locale(component_locale(locale));
    // The DTK widget catalogs share that same rust-i18n global (D7); the
    // explicit seam keeps them on one locale even if the component library
    // ever stops writing it.
    crate::dtk_support::set_locale(component_locale(locale));
    cx.refresh_windows();
    tracing::info!("Shell locale loaded: {}", locale.as_str());
    // The tray labels are resolved through the same service; the shell hooks
    // its refresh here so the menu follows the switch (M22) without a
    // foundation -> shell dependency.
    if let Some(hook) = locale_loaded_hook() {
        hook(locale, cx);
    }
}

/// Maps the shell locale onto the component library's locale ids.
fn component_locale(locale: LocaleId) -> &'static str {
    match locale {
        LocaleId::ZhCN => "zh-CN",
        LocaleId::ZhTW => "zh-TW",
        LocaleId::EnUS => "en",
    }
}

pub fn current(cx: &App) -> ShellText {
    cx.global::<ShellText>().clone()
}

/// Initial locale from the session environment; the runtime bootstrap refines
/// it to the configured `app.language` once the config service is up.
fn locale_from_env() -> LocaleId {
    let lang = std::env::var("LANG")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if lang.starts_with("zh_tw") || lang.starts_with("zh-tw") || lang.starts_with("zh-hant") {
        LocaleId::ZhTW
    } else if lang.starts_with("zh") {
        LocaleId::ZhCN
    } else {
        LocaleId::EnUS
    }
}

/// Locale state before the i18n service resolves (tests and the pre-bootstrap
/// script path).
pub fn fallback_text(locale: LocaleId) -> ShellText {
    ShellText { locale }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(source: &str) -> std::collections::BTreeSet<String> {
        source
            .lines()
            .filter_map(|line| {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    return None;
                }
                line.split_once('=').map(|(key, _)| key.trim().to_string())
            })
            .collect()
    }

    #[test]
    fn the_shell_catalogs_agree_on_keys_and_parse_as_fluent() {
        let en = keys(include_str!("../../../locales/en-US.ftl"));
        let zh_cn = keys(include_str!("../../../locales/zh-CN.ftl"));
        let zh_tw = keys(include_str!("../../../locales/zh-TW.ftl"));
        assert_eq!(en, zh_cn, "en-US and zh-CN shell keys must match");
        assert_eq!(en, zh_tw, "en-US and zh-TW shell keys must match");
        assert!(
            !en.is_empty(),
            "the shell catalog still owns the tray labels"
        );
        for (locale, source) in [
            ("en-US", include_str!("../../../locales/en-US.ftl")),
            ("zh-CN", include_str!("../../../locales/zh-CN.ftl")),
            ("zh-TW", include_str!("../../../locales/zh-TW.ftl")),
        ] {
            if let Err((_, errors)) = fluent_bundle::FluentResource::try_new(source.to_string()) {
                panic!("{locale}.ftl is not valid Fluent: {errors:?}");
            }
        }
    }
}
