//! GPUI webview host: window bootstrap, window options, and host-side policy.
//!
//! r7 T21 retired the native page family (window chrome, sessions, task board,
//! settings pages, workbench) — the shell is now a window that hosts the stock
//! OpenBitFun web-ui bundle ([`crate::web_host`]) plus the product backend
//! ([`crate::runtime`]). This module keeps the pieces the process entry still
//! needs: tracing setup, the shared main-window options, and the close-button
//! policy the window callback consults without a GPUI context.

#[cfg(feature = "webview")]
use crate::runtime;
#[cfg(all(feature = "webview", target_os = "linux"))]
use crate::runtime::RuntimeEvent;
use gpui_foundation::theme::{self, DEFAULT_PRESET_ID};
use gpui_kit::component::{ActiveTheme as _, TitleBar};
use gpui_kit::{
    point, prelude::*, px, size, App, Bounds, SharedString, TitlebarOptions,
    WindowBackgroundAppearance, WindowBounds, WindowOptions,
};
#[cfg(all(feature = "webview", target_os = "linux"))]
use tokio::sync::mpsc;

/// Bootstraps tracing (stdout plus the per-session log file) and installs the
/// panic hook. Called from the binary entry before anything else resolves a
/// log directory.
pub fn init_tracing() {
    let filter = std::env::var("RUST_LOG").unwrap_or_else(|_| "info".to_string());
    gpui_host::diagnostics::set_effective_level(&filter);
    let (filter_layer, handle) =
        tracing_subscriber::reload::Layer::new(tracing_subscriber::EnvFilter::new(filter));
    let _ = LOG_FILTER.set(handle);
    use tracing_subscriber::layer::SubscriberExt as _;
    use tracing_subscriber::util::SubscriberInitExt as _;

    let session_log_dir = gpui_host::diagnostics::create_session_log_dir();
    let startup_trace_id = format!(
        "{}-{}",
        chrono::Local::now().format("%Y%m%dT%H%M%S"),
        std::process::id()
    );
    gpui_host::diagnostics::initialize_run_state(session_log_dir.clone(), &startup_trace_id);

    let registry = tracing_subscriber::registry()
        .with(filter_layer)
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stdout));
    // An absent file just drops the layer; `Option<Layer>` is a layer too.
    let file_layer = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(session_log_dir.join(gpui_host::diagnostics::SHELL_LOG_FILE))
        .ok()
        .map(|file| {
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(std::sync::Mutex::new(file))
        });
    let _ = registry.with(file_layer).try_init();
    gpui_host::diagnostics::install_panic_hook();
}

/// Live handle onto the log filter; `L` is the inner filter type and `S` the
/// registry the layer is installed on. `reload` only swaps the filter.
type LogFilterHandle =
    tracing_subscriber::reload::Handle<tracing_subscriber::EnvFilter, tracing_subscriber::Registry>;
static LOG_FILTER: std::sync::OnceLock<LogFilterHandle> = std::sync::OnceLock::new();

/// Applies one `app.logging.level` value to the live filter. Before the
/// subscriber exists this is a no-op.
pub(crate) fn apply_log_level(level: &str) {
    gpui_host::diagnostics::set_effective_level(level);
    if let Some(handle) = LOG_FILTER.get() {
        let _ = handle.reload(tracing_subscriber::EnvFilter::new(level.to_string()));
        tracing::info!("Log level applied: {level}");
    }
}

/// Whether the window close button quits (`true`) or minimizes (`false`),
/// mirrored from the shared `app.close_button_behavior` setting. Read by the
/// `on_window_should_close` callback, which has no cx access. The default
/// matches the shared settings document (`minimize_to_tray`).
static CLOSE_QUITS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The shared close-button behavior value that means "quit"
/// (`app.close_button_behavior`; the shared document's other values —
/// including its default `minimize_to_tray` — minimize, desktop parity).
const CLOSE_QUIT: &str = "quit";

/// Whether one raw setting value means "quit" (`true`) or "minimize"
/// (`false`). Desktop parity: only the explicit `quit` value quits; unknown
/// values minimize, the same tolerance the shared settings document and the
/// desktop apply (`minimize_to_tray` is the document default).
pub(crate) fn parse_close_behavior(raw: &str) -> bool {
    matches!(raw.trim().to_ascii_lowercase().as_str(), CLOSE_QUIT)
}

/// Seeds the close-button policy from the shared setting. The web bootstrap
/// reads `app.close_button_behavior` before the window exists and
/// `set_config` re-applies it on every write.
pub(crate) fn set_close_behavior(raw: &str) {
    CLOSE_QUITS.store(
        parse_close_behavior(raw),
        std::sync::atomic::Ordering::Relaxed,
    );
}

/// Whether the close button currently quits (`true`) or minimizes (`false`);
/// the web face's `window_bridge` follows the same value (r7 T7).
pub(crate) fn close_button_quits() -> bool {
    CLOSE_QUITS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Shared main-window options for the web face and the unsupported-build
/// notice.
fn main_window_options() -> WindowOptions {
    WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some(SharedString::from("OpenBitFun")),
            ..TitleBar::title_bar_options()
        }),
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(80.), px(80.)),
            size: size(px(1180.), px(760.)),
        })),
        window_min_size: Some(size(px(960.), px(640.))),
        // Window surface: the DTK palettes paint the shell chrome
        // opaque (window/base roles), so the compositor blur has
        // nothing to show through. Only Wayland has a per-window
        // blur protocol (KDE's blur manager) and the shell still
        // opts into it there. On X11 `Blurred` switches the wgpu
        // surface to the transparent pipeline with no blur behind
        // it and visibly shifts the whole window's color rendition
        // (measured on the pre-DTK palette: #0e0e10 rendered as
        // rgb(18,19,41), reproduced on Xvfb, absent with Opaque),
        // so X11 stays opaque. Override with
        // OPENBITFUN_GPUI_FORCE_BLUR for X11 blur experiments.
        window_background: if std::env::var("WAYLAND_DISPLAY").is_ok()
            || std::env::var("WAYLAND_SOCKET").is_ok()
            || std::env::var("OPENBITFUN_GPUI_FORCE_BLUR").is_ok()
        {
            WindowBackgroundAppearance::Blurred
        } else {
            WindowBackgroundAppearance::Opaque
        },
        ..TitleBar::window_options()
    }
}

/// Bootstraps theme/i18n/runtime assembly and opens the main window. Called
/// from the binary entry after the process-lifetime tokio runtime exists.
pub fn launch_main_window(tokio_handle: tokio::runtime::Handle) {
    // The default build mounts no face, so the runtime bootstrap (and the
    // tokio handle it needs) stays unused by design.
    #[cfg(not(feature = "webview"))]
    let _ = &tokio_handle;
    // r7-webview T9: prepare the real workspace startup snapshot before the web
    // face injects its bootstrap globals (the desktop prepares the same
    // snapshot before its window exists). Failure falls back to the clean
    // state and the page's `initialize_workspace_startup_state` command.
    #[cfg(feature = "webview")]
    if let Some(state) = tokio_handle.block_on(runtime::prepare_web_startup_workspace_state()) {
        crate::web_host::bootstrap::install_startup_workspace_state(state);
    }

    // r7-webview T1: upstream hard rule 4 — the webview face only runs on
    // X11/XWayland, so the lane feature locks the Linux backend to X11 and
    // Wayland sessions ride XWayland. Default builds keep the adaptive
    // application entry unchanged.
    #[cfg(all(feature = "webview", target_os = "linux"))]
    let app = gpui_kit::platform::linux(gpui_kit::WindowingModes::X11).with_assets(
        gpui_foundation::dtk_support::compose_assets(gpui_foundation::assets::ShellAssets),
    );
    #[cfg(not(all(feature = "webview", target_os = "linux")))]
    let app = gpui_kit::application().with_assets(gpui_foundation::dtk_support::compose_assets(
        gpui_foundation::assets::ShellAssets,
    ));
    app.run(move |cx: &mut App| {
        gpui_kit::init(cx);
        // DTK theme/icon globals and the font truth land before the shell
        // preset; the preset itself is built from the same DTK palette
        // (theme.rs), so colors, fonts, and DTK widgets share one truth. The
        // DTK palette is also the source of the webview's `--dtk-*` CSS
        // variables.
        gpui_foundation::dtk_support::init(cx);

        let presets = theme::load_presets();
        let active_preset = presets
            .iter()
            .position(|preset| preset.id == DEFAULT_PRESET_ID)
            .unwrap_or(0);
        if let Some(preset) = presets.get(active_preset) {
            preset.apply(cx);
        }

        // The tray menu follows locale switches; the shell owns the refresh
        // because the tray itself is shell-side (M22).
        gpui_foundation::i18n::set_locale_loaded_hook(crate::tray::apply_locale);
        gpui_foundation::i18n::init(cx);

        #[cfg(all(feature = "webview", target_os = "linux"))]
        launch_web_face(tokio_handle, cx);
        #[cfg(not(all(feature = "webview", target_os = "linux")))]
        launch_unsupported_face(cx);
    });
}

/// Mounts the web face and starts the embedded runtime behind it.
#[cfg(all(feature = "webview", target_os = "linux"))]
fn launch_web_face(tokio_handle: tokio::runtime::Handle, cx: &mut App) {
    if crate::web_host::assets::resolve().is_none() {
        // No web-ui bundle: the face would only paint its failure notice, so
        // skip the runtime bootstrap as well.
        launch_unsupported_face(cx);
        return;
    }
    use crate::web_host::WebFace;

    let (event_tx, event_rx) = mpsc::unbounded_channel::<RuntimeEvent>();
    // The view keeps its own sender for the session reload action.
    let view_event_tx = event_tx.clone();
    runtime::spawn_bootstrap(tokio_handle, event_tx);

    // r7-webview T17: the spotlight quick window is an r7 host surface (the
    // Tauri desktop keeps global search in-window), so its trigger is a host
    // binding/action rather than an IPC command.
    cx.bind_keys([gpui_kit::KeyBinding::new(
        "ctrl-alt-space",
        crate::web_host::window_commands::ToggleSpotlight,
        None,
    )]);
    cx.on_action(
        |_: &crate::web_host::window_commands::ToggleSpotlight, cx: &mut gpui_kit::App| {
            crate::web_host::window_commands::toggle_spotlight(cx);
        },
    );
    // r7-webview T4: the face runs on the locked X11 backend, where GPUI has
    // no per-window blur protocol — a "blurred" surface there is plain
    // transparent. Paint the DTK window base opaquely behind the page instead;
    // the page's own translucent layers (overlays, rounded margins) then read
    // against a real backdrop instead of the desktop.
    let mut options = main_window_options();
    options.window_background = WindowBackgroundAppearance::Opaque;
    let open_result = gpui_kit::open_window(options, cx, |window, cx| {
        cx.new(|cx| WebFace::new(view_event_tx, event_rx, window, cx))
    });
    // gpui-kit 0.13 opens windows asynchronously; the task resolves once the
    // window exists, so log from the task instead of the call.
    cx.spawn(async move |cx| match open_result.await {
        Ok(_) => {
            tracing::info!("Main window opened (web face)");
            cx.update(|cx| cx.activate(true));
        }
        Err(err) => {
            tracing::error!("Failed to open the web face window: {}", err);
        }
    })
    .detach();
}

/// Opens the explicit unsupported-build notice (no web face, no native pages).
fn launch_unsupported_face(cx: &mut App) {
    let message = unsupported_message();
    tracing::error!("{message}");
    let open_result = gpui_kit::open_window(main_window_options(), cx, move |_window, cx| {
        cx.new(|_cx| UnsupportedFace {
            message: message.clone(),
        })
    });
    cx.spawn(async move |_cx| {
        if let Err(err) = open_result.await {
            tracing::error!("Failed to open the unsupported-build window: {}", err);
        }
    })
    .detach();
}

/// Why this build cannot host the web face, in one honest line.
fn unsupported_message() -> String {
    #[cfg(not(feature = "webview"))]
    let reason = "this binary was built without the `webview` feature";
    #[cfg(feature = "webview")]
    let reason = "no dist-gpui-host bundle resolved (set OPENBITFUN_GPUI_WEBUI_DIST to a built dist directory)";
    format!("The OpenBitFun web face is unavailable: {reason}.")
}

/// Honest unsupported state for builds without the web face.
struct UnsupportedFace {
    message: String,
}

impl gpui_kit::Render for UnsupportedFace {
    fn render(
        &mut self,
        _window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<Self>,
    ) -> impl gpui_kit::IntoElement {
        let theme = cx.theme();
        gpui_kit::div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme.background)
            .child(
                gpui_kit::div()
                    .max_w(px(560.))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .text_color(theme.foreground)
                    .child("The web face could not start")
                    .child(
                        gpui_kit::div()
                            .text_size(px(12.))
                            .text_color(theme.muted_foreground)
                            .child(self.message.clone()),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::parse_close_behavior;

    #[test]
    fn close_behavior_follows_the_desktop_vocabulary() {
        // Only the explicit `quit` value quits; the shared document's default
        // (`minimize_to_tray`) and every other value minimize, desktop parity.
        assert!(parse_close_behavior("quit"));
        assert!(parse_close_behavior(" QUIT "));
        assert!(!parse_close_behavior("minimize_to_tray"));
        assert!(!parse_close_behavior("minimize"));
        assert!(!parse_close_behavior(""), "empty keeps the shared default");
        assert!(
            !parse_close_behavior("something-else"),
            "unknown values minimize"
        );
    }
}
