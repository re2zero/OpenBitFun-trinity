//! r7-webview T7: the startup bootstrap globals, injected as an
//! initialization script before the web-ui bundle runs — the same contract
//! the Tauri desktop installs from `src/apps/desktop/src/appearance.rs`.
//!
//! Globals (read once by the frontend, `global-state.ts` / `startupOverlay`):
//! `__OPENBITFUN_STARTUP_TRACE_ID__`, `__OPENBITFUN_PERF_TRACE_ENABLED__`,
//! `__OPENBITFUN_BOOTSTRAP_LOG_LEVEL__`, `__OPENBITFUN_BOOTSTRAP_LOCALE__`,
//! `__OPENBITFUN_SHOW_STARTUP_WINDOW_CONTROLS__`,
//! `__OPENBITFUN_BOOTSTRAP_APPEARANCE_ID__`,
//! `__OPENBITFUN_BOOTSTRAP_APPEARANCE_SELECTION__`,
//! `__OPENBITFUN_BOOTSTRAP_KEYBINDINGS__` (omitted until the web host
//! assembles the config service, r7 T9), and
//! `__OPENBITFUN_BOOTSTRAP_WORKSPACE_STARTUP_STATE__`.
//!
//! `window.__TAURI__` (r7 T11): the desktop ships with
//! `withGlobalTauri: true`, and the web-ui gates desktop-only flows on a plain
//! `'__TAURI__' in window` check (native clipboard, file exports, remote file
//! downloads). The host provides that surface through the `@tauri-apps/*`
//! aliases, so the marker keeps those flows on the desktop path instead of
//! the browser fallbacks (WebKitGTK has no download handler — the blob-anchor
//! fallback would silently produce nothing). It is a capability marker, not a
//! Tauri runtime: every API call still goes through the gpui-webview adapter.
//!
//! Appearance truth: the generated startup manifest is owned by
//! `openbitfun-product-commands` (r7 T14) and shared with the desktop; the
//! web face resolves the persisted `appearance.selection` prepared before the
//! window exists (the same no-config path degrades to the system default).
//! The script must stay a valid IIFE (T6 regression class).

use serde_json::Value;

use gpui_kit::App;

use openbitfun_product_commands::commands::appearance::{
    resolve_startup_appearance, StartupAppearanceEntry,
};

use super::ipc;

const MAX_BOOTSTRAP_KEYBINDINGS_JSON_BYTES: usize = 64 * 1024;

/// The config-backed facts prepared before the window exists (r7 T14). The
/// bootstrap assembles the same globals the desktop injects from its
/// pre-window config read.
#[derive(Debug, Clone)]
struct StartupFaceConfig {
    appearance_selection: Option<String>,
    locale: String,
    keybindings: Option<Value>,
}

static STARTUP_FACE_CONFIG: std::sync::OnceLock<StartupFaceConfig> = std::sync::OnceLock::new();

/// Install the prepared face bootstrap. One installation per process; later
/// calls keep the first (the bootstrap runs once).
pub(crate) fn install_startup_face_config(
    appearance_selection: Option<String>,
    locale: String,
    keybindings: Option<Value>,
) -> bool {
    STARTUP_FACE_CONFIG
        .set(StartupFaceConfig {
            appearance_selection,
            locale,
            keybindings,
        })
        .is_ok()
}

fn face_config() -> Option<&'static StartupFaceConfig> {
    STARTUP_FACE_CONFIG.get()
}

/// Resolve the startup palette from the persisted selection (or the system
/// default when nothing was prepared/resolved).
fn startup_appearance() -> (StartupAppearanceEntry, Option<String>) {
    let system_is_light = matches!(
        dark_light::detect(),
        dark_light::Mode::Light | dark_light::Mode::Default
    );
    let selection = face_config().and_then(|config| config.appearance_selection.as_deref());
    let resolved = resolve_startup_appearance(selection, system_is_light);
    (resolved.appearance, resolved.selection)
}

/// Primary log level string for the bootstrap global, mirroring the shell's
/// `RUST_LOG`-driven subscriber default.
fn bootstrap_log_level() -> String {
    let raw = std::env::var("RUST_LOG").unwrap_or_else(|_| "info".to_string());
    // The frontend only consumes a coarse level; take the first directive's
    // trailing level token when present ("openbitfun=debug,web_ui=warn").
    raw.split(',')
        .next()
        .and_then(|directive| directive.rsplit('=').next())
        .map(|level| level.trim().to_ascii_lowercase())
        .filter(|level| {
            matches!(
                level.as_str(),
                "trace" | "debug" | "info" | "warn" | "error" | "off"
            )
        })
        .unwrap_or_else(|| "info".to_string())
}

/// The workspace startup snapshot injected for the first paint (r7 T9).
///
/// `launch_main_window` prepares the real snapshot before the window exists
/// (the desktop's `prepare_workspace_startup_bootstrap_snapshot` shape) and
/// installs it here; the frontend consumes the global once and never calls the
/// command on that path. A failed preparation falls back to the clean
/// no-workspace state and the page asks `initialize_workspace_startup_state`
/// instead.
static STARTUP_WORKSPACE_STATE: std::sync::OnceLock<Value> = std::sync::OnceLock::new();

/// Install the prepared startup snapshot before the face builds its script.
pub(crate) fn install_startup_workspace_state(state: Value) -> bool {
    STARTUP_WORKSPACE_STATE.set(state).is_ok()
}

fn workspace_startup_state() -> Value {
    STARTUP_WORKSPACE_STATE
        .get()
        .cloned()
        .unwrap_or_else(ipc::startup_workspace_snapshot)
}

/// Builds the bootstrap initialization script (runs before the bundle).
/// `native_frame` is true only for the main window: the page's #root paints
/// the opaque canvas frame for it, while auxiliary faces (pet, cards,
/// spotlight) are transparent floating windows and must not advertise one.
pub(crate) fn startup_bootstrap_script(cx: &App, native_frame: bool) -> String {
    let (appearance, appearance_selection) = startup_appearance();
    let appearance_mode = if appearance.is_light { "light" } else { "dark" };
    let locale = face_config()
        .map(|config| config.locale.clone())
        .unwrap_or_else(|| {
            gpui_foundation::i18n::current(cx)
                .locale
                .as_str()
                .to_string()
        });
    let locale_json = serde_json::to_string(&locale).unwrap_or_else(|_| "\"zh-CN\"".to_string());
    let log_level_json =
        serde_json::to_string(&bootstrap_log_level()).unwrap_or_else(|_| "\"info\"".to_string());
    let trace_id_json =
        serde_json::to_string("gpui-host").unwrap_or_else(|_| "\"gpui-host\"".to_string());
    let perf_trace_enabled = cfg!(debug_assertions);
    let appearance_id_json = serde_json::to_string(&appearance.id)
        .unwrap_or_else(|_| "\"openbitfun-light\"".to_string());
    // The persisted selection when it names a built-in appearance; `null`
    // means the system default (same contract as the desktop bootstrap).
    let appearance_selection_json =
        serde_json::to_string(&appearance_selection).unwrap_or_else(|_| "null".to_string());
    let bootstrap_keybindings_assignment = face_config()
        .and_then(|config| config.keybindings.as_ref())
        .and_then(|keybindings| serde_json::to_string(keybindings).ok())
        .filter(|json| json.len() <= MAX_BOOTSTRAP_KEYBINDINGS_JSON_BYTES)
        .map(|json| format!("window.__OPENBITFUN_BOOTSTRAP_KEYBINDINGS__ = {json};"))
        .unwrap_or_default();
    let workspace_state_json =
        serde_json::to_string(&workspace_startup_state()).unwrap_or_default();
    // The Linux shell paints the frame radius itself (same contract as the
    // desktop bootstrap); the web face window is Opaque (r7 T4 leftover), so
    // the page background still goes transparent on Linux like the desktop's.
    // Only the main window owns that frame: auxiliary faces are transparent
    // floating windows, and the attribute would make their #root paint the
    // opaque canvas square behind the pet.
    let native_frame_attribute = if cfg!(target_os = "linux") && native_frame {
        "root.setAttribute('data-openbitfun-native-frame', 'client');"
    } else {
        ""
    };
    let transparent_page_background = cfg!(target_os = "linux");

    format!(
        r#"
        (function() {{
            window.__TAURI__ = window.__TAURI__ || {{}};
            window.__OPENBITFUN_STARTUP_TRACE_ID__ = {trace_id_json};
            window.__OPENBITFUN_PERF_TRACE_ENABLED__ = {perf_trace_enabled};
            window.__OPENBITFUN_BOOTSTRAP_LOG_LEVEL__ = {log_level_json};
            window.__OPENBITFUN_BOOTSTRAP_LOCALE__ = {locale_json};
            window.__OPENBITFUN_SHOW_STARTUP_WINDOW_CONTROLS__ = true;
            window.__OPENBITFUN_BOOTSTRAP_APPEARANCE_ID__ = {appearance_id_json};
            window.__OPENBITFUN_BOOTSTRAP_APPEARANCE_SELECTION__ = {appearance_selection_json};
            {bootstrap_keybindings_assignment}
            window.__OPENBITFUN_BOOTSTRAP_WORKSPACE_STARTUP_STATE__ = {workspace_state_json};
            function applyAppearance() {{
                var root = document.documentElement;
                if (!root) return false;

                root.setAttribute('data-openbitfun-appearance', '{id}');
                root.setAttribute('data-openbitfun-appearance-mode', '{appearance_mode}');
                root.setAttribute('data-openbitfun-design-system-root', '');
                root.setAttribute('data-color-scheme', '{appearance_mode}');
                root.setAttribute('data-contrast', 'standard');
                root.setAttribute('data-density', 'compact');
                {native_frame_attribute}

                root.style.setProperty('--openbitfun-color-surface-canvas', '{bg_primary}');
                root.style.setProperty('--openbitfun-color-surface-panel', '{bg_secondary}');
                root.style.setProperty('--openbitfun-color-surface-tertiary', '{bg_primary}');
                root.style.setProperty('--openbitfun-color-surface-workbench', '{bg_primary}');
                root.style.setProperty('--openbitfun-color-surface-scene', '{bg_scene}');
                root.style.setProperty('--openbitfun-color-surface-chrome', '{bg_primary}');
                root.style.setProperty('--openbitfun-color-content-primary', '{text_primary}');
                root.style.setProperty('--openbitfun-color-content-muted', '{text_muted}');
                root.style.setProperty('--openbitfun-color-accent-default', '{accent_color}');
                root.style.backgroundColor = {transparent_page_background} ? 'transparent' : '{bg_primary}';

                if (document.body) {{
                    document.body.style.backgroundColor = {transparent_page_background} ? 'transparent' : '{bg_primary}';
                }}

                return true;
            }}

            if (document.documentElement) {{
                applyAppearance();
            }}

            if (document.readyState === 'loading') {{
                document.addEventListener('DOMContentLoaded', applyAppearance);
            }} else {{
                applyAppearance();
            }}
        }})();
        "#,
        id = appearance.id,
        appearance_mode = appearance_mode,
        bg_primary = appearance.bg_primary,
        bg_secondary = appearance.bg_secondary,
        bg_scene = appearance.bg_scene,
        text_primary = appearance.text_primary,
        text_muted = appearance.text_muted,
        accent_color = appearance.accent_color,
        trace_id_json = trace_id_json,
        perf_trace_enabled = perf_trace_enabled,
        log_level_json = log_level_json,
        locale_json = locale_json,
        appearance_id_json = appearance_id_json,
        appearance_selection_json = appearance_selection_json,
        bootstrap_keybindings_assignment = bootstrap_keybindings_assignment,
        workspace_state_json = workspace_state_json,
        native_frame_attribute = native_frame_attribute,
        transparent_page_background = transparent_page_background,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use openbitfun_product_commands::commands::appearance::manifest;

    #[test]
    fn manifest_has_defaults() {
        let manifest = manifest();
        assert!(!manifest.appearances.is_empty());
        assert!(!manifest.default_light_appearance_id.is_empty());
        assert!(!manifest.default_dark_appearance_id.is_empty());
    }

    #[test]
    fn startup_appearance_resolves_to_a_manifest_entry() {
        let (appearance, _selection) = startup_appearance();
        assert!(manifest()
            .appearances
            .iter()
            .any(|entry| entry.id == appearance.id));
    }

    #[test]
    fn workspace_startup_state_matches_the_m0_invoke_shape() {
        let state = workspace_startup_state();
        assert!(state.get("currentWorkspace").is_some());
        assert!(state
            .get("openedWorkspaces")
            .and_then(Value::as_array)
            .is_some());
    }

    #[test]
    fn log_level_follows_rust_log_directives() {
        // The helper reads the process env; exercise the fallback shape.
        let level = bootstrap_log_level();
        assert!(["trace", "debug", "info", "warn", "error", "off"].contains(&level.as_str()));
    }

    #[gpui_kit::test]
    fn script_marks_the_tauri_desktop_surface(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            // `i18n::init` drives the process-global i18n service, which wakes
            // other tests' schedulers when the suite runs in parallel; the
            // script only needs a `ShellText` global.
            cx.set_global(gpui_foundation::i18n::fallback_text(
                openbitfun_core::service::i18n::LocaleId::ZhCN,
            ));
            let script = startup_bootstrap_script(cx, true);
            assert!(
                script.contains("window.__TAURI__ = window.__TAURI__ || {};"),
                "desktop-only frontend flows gate on a plain __TAURI__ check"
            );
            // The main window owns the native frame; an auxiliary face (pet,
            // card, spotlight) must stay transparent.
            assert!(script.contains("data-openbitfun-native-frame"));
            let aux = startup_bootstrap_script(cx, false);
            assert!(!aux.contains("data-openbitfun-native-frame"), "{aux}");
            let trimmed = script.trim();
            assert!(trimmed.starts_with("(function()"), "{trimmed}");
            assert!(trimmed.ends_with("})();"), "{trimmed}");
        });
    }
}
