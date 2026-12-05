//! dtk-gpui bridge: DTK globals, shared locale, and the DTK truth for fonts
//! and colors (r6 M2/T2-T3).
//!
//! Replaces the retired ely bridge. `gpui_kit::init` still owns the component
//! theme object; this module installs the DTK theme and icon globals beside it
//! and routes typography through `dtk_gpui::theme::FontConfig` (D8: the font
//! stack belongs to dtk-gpui, no embedded font files). Colors come from the
//! same DTK palette: [`crate::theme`] builds the shell presets from
//! `dtk_gpui::theme::theme_json`, so the preset applied after this bootstrap
//! is the DTK truth rather than an override (D1).
//!
//! Bootstrap order matters: `dtk_support::init` runs right after
//! `gpui_kit::init` and before the shell applies its preset, so the DTK
//! globals exist for widget rendering and the preset install lands on the DTK
//! color pipeline.

use dtk_gpui::icons::DtkIconState;
use dtk_gpui::theme::{ColorType, DtkTheme, FontConfig};
use dtk_gpui::widgets;
use gpui_kit::component::theme::Theme;
use gpui_kit::component::ActiveTheme;
use gpui_kit::{App, Font, SharedString};

use crate::assets::ShellAssets;

/// Composes the window asset source. dtk-gpui embeds its icon bundle at build
/// time and resolves dsg/XDG icons from disk; it serves nothing through
/// `AssetSource`, so the shell source passes through unchanged. The function
/// is the one seam a future dtk asset source would be composed into.
pub fn compose_assets(shell: ShellAssets) -> ShellAssets {
    shell
}

/// Bootstraps the DTK globals after `gpui_kit::init` and before the shell
/// preset is applied.
pub fn init(cx: &mut App) {
    // The DTK globals start on the mode gpui-kit booted with. The shell preset
    // applied next is built from the same DTK palette (theme.rs), so the second
    // install re-applies one truth instead of overriding it.
    let color_type = if cx.theme().mode.is_dark() {
        ColorType::Dark
    } else {
        ColorType::Light
    };
    DtkTheme::init(cx, color_type);
    DtkIconState::init(cx);
    sync_fonts(cx);
    if !locale_shared() {
        tracing::warn!(
            "dtk-gpui and gpui-kit do not share one rust-i18n locale global; DTK widget copy may not follow shell language switches"
        );
    }
    tracing::info!(
        "dtk-gpui bootstrap complete: ui font '{}', mono '{}', size mode {:?}, CJK fallback on",
        DtkTheme::font_config(cx).effective_family(),
        mono_font_family(cx),
        cx.global::<DtkTheme>().size_mode()
    );
}

/// Routes the gpui-kit theme typography through the DTK `FontConfig`.
///
/// The UI family is dtk's `effective_family()` (`.SystemUIFont` by default);
/// gpui-kit's system probe may then name the installed family GPUI resolves
/// it to, so both component lines draw the same face. dtk's `mono_family`,
/// when the application injected one, likewise replaces the theme's
/// installed-mono resolution; with no injection the theme keeps gpui-kit's
/// system probe, the scheme dtk defers to.
pub fn sync_fonts(cx: &mut App) {
    let config = DtkTheme::font_config(cx);
    apply_font_config(cx, &config);
}

fn apply_font_config(cx: &mut App, config: &FontConfig) {
    let ui_family = config.effective_family();
    let mono_family = config.mono_family.clone();
    Theme::update(cx, |theme| {
        theme.font_family = ui_family;
        if let Some(mono) = mono_family {
            theme.mono_font_family = mono;
        }
    });
}

/// The DTK font truth as a gpui font: family, weight, and the CJK fallback
/// list (`FontConfig::system()` keeps the fallback on by default).
pub fn ui_font(cx: &App) -> Font {
    DtkTheme::font_config(cx).to_gpui_font()
}

/// The mono family the terminal grid and code surfaces draw with: a dtk
/// `mono_family` injection wins; otherwise the theme's installed-mono
/// resolution (the system scheme dtk defers to).
pub fn mono_font_family(cx: &App) -> SharedString {
    resolve_mono_family(
        DtkTheme::font_config(cx).mono_family,
        cx.theme().mono_font_family.clone(),
    )
}

fn resolve_mono_family(configured: Option<SharedString>, theme_mono: SharedString) -> SharedString {
    configured.unwrap_or(theme_mono)
}

/// Points the DTK widget catalogs at the shell locale. dtk and gpui-kit share
/// the `rust-i18n` process global (D7), so the shell locale loader calls both
/// seams: one locale, two catalogs.
pub fn set_locale(locale: &str) {
    widgets::i18n::set_locale(locale);
}

/// Whether dtk and gpui-kit resolve the same locale global. They must share
/// one `rust-i18n` version in the dependency graph; a divergence breaks
/// language switches for DTK widget copy.
pub fn locale_shared() -> bool {
    widgets::i18n::shared_with_gpui_kit()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_locale_moves_both_catalogs() {
        set_locale("zh-CN");
        assert_eq!(widgets::i18n::locale(), "zh-CN");
        assert_eq!(gpui_kit::component::locale().to_string(), "zh-CN");
        assert!(locale_shared());
        assert_eq!(widgets::i18n::t("dtk.dialog.ok"), "确定");
        set_locale("en");
    }

    #[test]
    fn mono_family_prefers_the_dtk_injection() {
        let theme_mono = SharedString::from("Theme Mono");
        assert_eq!(
            resolve_mono_family(Some("Dtk Mono".into()), theme_mono.clone()),
            SharedString::from("Dtk Mono")
        );
        assert_eq!(
            resolve_mono_family(None, theme_mono),
            SharedString::from("Theme Mono")
        );
    }

    #[test]
    fn system_font_config_is_the_font_truth() {
        let config = FontConfig::system();
        assert_eq!(
            config.effective_family(),
            SharedString::from(".SystemUIFont")
        );
        assert!(config.cjk_fallback, "CJK fallback is on by default (D8)");
        assert!(config.to_gpui_font().fallbacks.is_some());
    }

    #[gpui_kit::test]
    fn init_installs_dtk_globals(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            init(cx);
            assert!(cx.has_global::<DtkTheme>());
            assert!(cx.has_global::<DtkIconState>());
            assert!(locale_shared());
            assert!(cx.theme().font_family == ui_font(cx).family);
        });
    }
}
