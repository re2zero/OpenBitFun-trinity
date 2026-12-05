//! Shell theme presets sourced from the DTK palette truth (r6 M2/T3).
//!
//! D1: the DTK `DPalette` four color tables are the single color truth.
//! `dtk_gpui::theme::theme_json` maps them onto gpui-kit's semantic
//! `ThemeConfig` keys; this module parses that document, fills the shell-only
//! surfaces (sidebar, status bar, scrollbar, selection ...) from the same
//! palette roles, and installs the result through the documented
//! `Theme::apply_config` path, which switches the mode and refreshes every
//! window.
//!
//! Presets converge to light/dark (D1). The DTK size mode (`D_DTK_SIZEMODE`,
//! `SizeMode::from_env`) selects the frame radius (compact 6 / normal 8) at
//! load time, matching the radius `DtkTheme::init` applies to the DTK globals.

use std::rc::Rc;

use dtk_gpui::theme::palette::standard_palette;
use dtk_gpui::theme::{
    ColorGroup, ColorType, DtkColor, Role, SizeMode, adjust_color, adjust_lightness, blend_color,
    theme_json,
};
use gpui_kit::App;
use gpui_kit::component::theme::{Theme, ThemeConfig};

/// A parsed shell palette ready to be applied to the global gpui theme.
#[derive(Debug, Clone)]
pub struct ThemePreset {
    pub id: &'static str,
    pub(crate) config: Rc<ThemeConfig>,
}

impl ThemePreset {
    pub fn apply(&self, cx: &mut App) {
        // Keep the DTK global palette on the same light/dark truth this preset
        // installs. DTK widgets (buttons, selectors, line edits) paint from
        // `cx.dtk_palette()`; a mode switch that only moved the gpui theme
        // would leave them on the palette captured at bootstrap (light fill
        // under a dark window). `set_color_type` also re-applies the dtk theme
        // JSON; the shell config below lands after it, so the shell-only
        // surfaces still win.
        if cx.try_global::<dtk_gpui::theme::DtkTheme>().is_some() {
            let color_type = if self.config.mode.is_dark() {
                ColorType::Dark
            } else {
                ColorType::Light
            };
            dtk_gpui::theme::DtkTheme::set_color_type(cx, color_type);
        }
        // `apply_config` is the one-step install: it registers the config for
        // its mode, loads colors/radius, and switches the mode. `Theme::update`
        // then syncs the Base layer and refreshes every window. Installing the
        // config through `dark_theme`/`light_theme` instead would be skipped
        // by `Theme::change` when the mode actually changes (that path assumes
        // `apply_config` already ran in the edit closure).
        let config = Rc::clone(&self.config);
        Theme::update(cx, |theme| theme.apply_config(&config));
        install_text_view_style(cx);
        tracing::info!(
            "Theme preset applied: {} (frame radius {}px)",
            self.id,
            self.config.radius.unwrap_or_default()
        );
    }
}

/// Re-installs the shell's rich-text defaults after a theme change. The
/// component's own install (via `Theme::change` → `sync_base`) paints inline
/// code with the accent color — a loud highlight over every backticked path
/// in the transcript. The desktop markdown renders inline code as a quiet
/// tertiary surface with the inherited foreground (`Markdown.scss`), so this
/// recipe mirrors the component's `base_text_view_style` shape with the
/// inline-code highlight swapped to the neutral surface token, and installs
/// the transcript's fenced-code highlighter (the same syntect palette the
/// file viewer uses) so assistant code blocks are not rendered plain. Safe to
/// reinstall: the shell builds gpui-component without tree-sitter, so the
/// defaults carry no code-block highlighter to lose.
pub fn install_text_view_style(cx: &mut App) {
    use gpui_kit::base::{TextViewDefaults, TextViewStyle};
    use gpui_kit::component::ActiveTheme;
    use gpui_kit::{HighlightStyle, StyleRefinement, Styled as _};

    let theme = cx.theme();
    let flavor = crate::highlight::HighlightFlavor::for_theme(theme.mode.is_dark());
    let radius = theme.semantic_tokens().radius.md;
    let mut table = StyleRefinement::default();
    table.corner_radii.top_left = Some(radius.into());
    table.corner_radii.top_right = Some(radius.into());
    table.corner_radii.bottom_left = Some(radius.into());
    table.corner_radii.bottom_right = Some(radius.into());
    let mut code_block = StyleRefinement::default();
    code_block.corner_radii = table.corner_radii.clone();
    let table_head = StyleRefinement::default()
        .bg(theme.table_head)
        .text_color(theme.table_head_foreground);

    let style = TextViewStyle::default()
        .with_foreground(theme.foreground)
        .with_muted_foreground(theme.muted_foreground)
        .with_link(theme.link)
        .with_selection(theme.selection)
        .with_code_background(theme.muted)
        .with_border(theme.border)
        .with_code_block(code_block)
        .with_table(table)
        .with_table_head(table_head)
        .with_inline_code(HighlightStyle {
            background_color: Some(theme.muted),
            ..Default::default()
        });
    TextViewDefaults::new()
        .with_style(style)
        .with_code_block_highlighter(crate::highlight::code_block_highlighter(flavor))
        .with_inherit_text_color(true)
        .install(cx);
}

/// Preset ids the shell exposes. The design-system palettes and the CLI
/// compatibility presets retired with D1; the DTK palette is light/dark only.
pub const DARK_PRESET_ID: &str = "dtk-dark";
pub const LIGHT_PRESET_ID: &str = "dtk-light";

/// Preset applied on the first frame.
pub const DEFAULT_PRESET_ID: &str = DARK_PRESET_ID;

/// App-global theme state: the parsed presets and the active selection. Lives
/// outside `ShellWindow` so button handlers, the settings page, and the
/// bootstrap can reach it with just `&mut App`.
pub struct ShellState {
    pub presets: Vec<ThemePreset>,
    pub active_preset: usize,
}

impl gpui_kit::Global for ShellState {}

/// Applies a preset by id. Returns `false` when no loaded preset carries that
/// id (the caller decides how to degrade).
pub fn apply_by_id(preset_id: &str, cx: &mut App) -> bool {
    let Some(index) = cx
        .global::<ShellState>()
        .presets
        .iter()
        .position(|preset| preset.id == preset_id)
    else {
        return false;
    };
    let preset = cx.global::<ShellState>().presets[index].clone();
    cx.global_mut::<ShellState>().active_preset = index;
    preset.apply(cx);
    true
}

/// Parses the shell palettes: one DTK dark and one DTK light config. A failure
/// degrades to skipping that mode with a warning instead of failing startup.
pub fn load_presets() -> Vec<ThemePreset> {
    let size_mode = SizeMode::from_env();
    [
        (DARK_PRESET_ID, ColorType::Dark),
        (LIGHT_PRESET_ID, ColorType::Light),
    ]
    .into_iter()
    .filter_map(
        |(id, color_type)| match build_config(color_type, size_mode) {
            Ok(config) => Some(ThemePreset {
                id,
                config: Rc::new(config),
            }),
            Err(err) => {
                tracing::warn!("Skipping DTK theme preset {}: {}", id, err);
                None
            }
        },
    )
    .collect()
}

/// Builds one shell palette: the DTK theme JSON document extended with the
/// shell-only surfaces the DTK-to-ThemeConfig mapping leaves out.
pub fn build_config(color_type: ColorType, size_mode: SizeMode) -> Result<ThemeConfig, String> {
    let mut document: serde_json::Value =
        serde_json::from_str(&theme_json::config_json(color_type, size_mode))
            .map_err(|err| format!("invalid dtk theme JSON: {}", err))?;
    let colors = document
        .get_mut("colors")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or_else(|| "dtk theme JSON is missing the colors map".to_string())?;
    // dtk-gpui's mapping spells the five base roles with their short names
    // ("primary", "muted", "accent", "secondary", "danger"); gpui-kit's
    // `ThemeConfigColors` deserializes only the `<role>.background` form, so
    // the short keys would be silently dropped. Normalize to the contract
    // spelling (upstream spelling gap at dtk HEAD b8f5c64).
    for (short, canonical) in [
        ("primary", "primary.background"),
        ("muted", "muted.background"),
        ("accent", "accent.background"),
        ("secondary", "secondary.background"),
        ("danger", "danger.background"),
    ] {
        if !colors.contains_key(canonical) {
            if let Some(value) = colors.remove(short) {
                colors.insert(canonical.to_string(), value);
            }
        }
    }
    for (key, value) in shell_surfaces(color_type) {
        colors.insert(key.to_string(), value);
    }
    serde_json::from_value(document).map_err(|err| format!("invalid dtk theme config: {}", err))
}

/// gpui-kit surfaces the DTK-to-`ThemeConfig` mapping does not cover, filled
/// from the same DPalette roles so the shell chrome stays on the DTK truth.
/// The generic interaction keys repeat the dtk `generatedBrush` rules (hover
/// L±10, press `adjust(L-20, B+20)` blended with Highlight at 10%) because the
/// dtk mapping only emits the `button.*` spellings for them.
fn shell_surfaces(color_type: ColorType) -> Vec<(&'static str, serde_json::Value)> {
    let palette = standard_palette(color_type);
    let dark = color_type.is_dark();
    let hex = |color: DtkColor| serde_json::Value::String(color.to_hex());
    let border = palette.frame_border();
    let text = palette.text();
    let button_hover = adjust_lightness(palette.button(), if dark { 10 } else { -10 });
    let button_press = blend_color(
        adjust_color(palette.button(), 0, 0, -20, 0, 0, 20, 0),
        DtkColor {
            a: 0.1,
            ..palette.highlight()
        },
    );
    vec![
        (
            "primary.hover.background",
            hex(adjust_lightness(palette.highlight(), 20)),
        ),
        (
            "primary.active.background",
            hex(adjust_lightness(palette.highlight(), -20)),
        ),
        ("secondary.hover.background", hex(button_hover)),
        ("secondary.active.background", hex(button_press)),
        ("popover.foreground", hex(text)),
        ("title_bar.border", hex(border)),
        ("status_bar.background", hex(palette.window())),
        ("status_bar.border", hex(border)),
        ("selection.background", hex(palette.highlight())),
        ("link.hover", hex(palette.q(ColorGroup::Normal, Role::Link))),
        ("sidebar.border", hex(border)),
        ("sidebar.foreground", hex(text)),
        ("sidebar.accent.background", hex(palette.item_background())),
        ("sidebar.accent.foreground", hex(text)),
        ("scrollbar.thumb.background", hex(border)),
        ("scrollbar.thumb.hover.background", hex(palette.button())),
        ("window.border", hex(border)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::component::theme::ThemeMode;

    fn config(color_type: ColorType, size_mode: SizeMode) -> ThemeConfig {
        build_config(color_type, size_mode).expect("dtk palette builds a theme config")
    }

    #[test]
    fn builtin_presets_converge_to_light_and_dark() {
        let presets = load_presets();
        assert_eq!(presets.len(), 2, "DTK light/dark only (D1)");
        assert_eq!(presets[0].id, DARK_PRESET_ID);
        assert_eq!(presets[1].id, LIGHT_PRESET_ID);
        assert_eq!(presets[0].config.mode, ThemeMode::Dark);
        assert_eq!(presets[1].config.mode, ThemeMode::Light);
        assert_eq!(DEFAULT_PRESET_ID, DARK_PRESET_ID);
    }

    #[test]
    fn dark_preset_is_the_dtk_palette() {
        let config = config(ColorType::Dark, SizeMode::Normal);
        // dguiapplicationhelper dark_qpalette/dark_dpalette truth.
        assert_eq!(config.colors.background.as_deref(), Some("#252525"));
        assert_eq!(config.colors.foreground.as_deref(), Some("#FFFFFFB2"));
        assert_eq!(config.colors.primary.as_deref(), Some("#024CCA"));
        assert_eq!(config.colors.danger.as_deref(), Some("#E43F2E"));
    }

    #[test]
    fn light_preset_is_the_dtk_palette() {
        let config = config(ColorType::Light, SizeMode::Normal);
        assert_eq!(config.colors.background.as_deref(), Some("#F8F8F8"));
        // Runtime platform accent (the dtkgui table default #0081FF is
        // overridden by DConfig on this machine family).
        assert_eq!(config.colors.primary.as_deref(), Some("#1F6EE7"));
        assert_eq!(config.colors.foreground.as_deref(), Some("#000000B2"));
    }

    #[test]
    fn shell_surfaces_follow_the_palette_roles() {
        let dark = config(ColorType::Dark, SizeMode::Normal);
        assert_eq!(dark.colors.sidebar.as_deref(), Some("#252525"));
        assert_eq!(dark.colors.sidebar_accent.as_deref(), Some("#FFFFFF0C"));
        assert_eq!(dark.colors.status_bar.as_deref(), Some("#252525"));
        assert_eq!(dark.colors.selection.as_deref(), Some("#024CCA"));
        assert_eq!(dark.colors.window_border.as_deref(), Some("#FFFFFF19"));
        assert_eq!(dark.colors.scrollbar_thumb.as_deref(), Some("#FFFFFF19"));
        assert_eq!(dark.colors.status_bar_border.as_deref(), Some("#FFFFFF19"));
        // Generic interaction keys mirror the dtk `button.*` generatedBrush
        // rules and stay distinct from their base colors.
        assert!(dark.colors.primary_hover.is_some());
        assert!(dark.colors.primary_active.is_some());
        assert_ne!(
            dark.colors.primary_active.as_deref(),
            dark.colors.primary.as_deref()
        );
        assert_ne!(
            dark.colors.secondary_hover.as_deref(),
            dark.colors.secondary.as_deref()
        );
    }

    #[test]
    fn size_mode_selects_the_dtk_frame_radius() {
        let normal = config(ColorType::Light, SizeMode::Normal);
        let compact = config(ColorType::Light, SizeMode::Compact);
        assert_eq!(normal.radius, Some(8), "PM_FrameRadius normal");
        assert_eq!(compact.radius, Some(6), "PM_FrameRadius compact");
        assert_eq!(normal.radius_lg, Some(8));
        assert_eq!(compact.radius_lg, Some(6));
        assert_eq!(normal.window_radius, Some(12), "DXcb top-level radius");
    }
}
