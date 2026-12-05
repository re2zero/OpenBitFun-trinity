//! r7-webview T3: the web hosting face — the full-window `DtkWebView` root
//! that renders the stock OpenBitFun web-ui bundle instead of the native
//! GPUI pages.
//!
//! The face mounts when the lane `webview` feature is compiled in AND a
//! usable web-ui source resolves ([`assets`]). Upstream rule 3 applies: the
//! native subview covers every GPUI pixel inside its bounds, so this view
//! renders the webview alone — the React app owns the window chrome, the
//! dialogs, the context menus and every overlay while the face is active
//! (that is exactly how the Tauri desktop shipped).
//!
//! The command surface is the M0 stub ([`ipc`]); the product command layers
//! arrive with the r7 M1 milestones (product-commands neutrality).
//!
//! Deferred engine issues (公子令 2026-12-05, moved to the dtk-gpui upstream):
//! the foreign-GdkWindow embedding never makes the container GtkWindow
//! active, so the WebKit IM context never receives focus-in and fcitx never
//! attaches (Chinese input types raw letters), and the page composites
//! transparent on compositor desktops (DMABUF/compositing knobs did not
//! clear it). Probe evidence and the three fix rounds live in the lane git
//! history (dd5c71378 / 0ca149348 / b18f673fe) and `.relay/findings.md`.

pub mod assets;
pub mod bootstrap;
pub mod ipc;
pub mod window_bridge;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::{div, prelude::*, px, App, Context, Entity, IntoElement, Render, Styled, Window};
use tokio::sync::mpsc;

use crate::runtime::RuntimeEvent;

/// The webview entity plus, on failure, the honest unsupported notice.
/// `DtkWebView` owns the native subview for the face's lifetime; the upstream
/// `Drop` hides and releases it, so no explicit teardown is needed here.
pub struct WebFace {
    web: Option<Entity<dtk_gpui::webview::DtkWebView>>,
    failure: Option<String>,
    /// Keeps the runtime event receiver alive for the face lifetime. The M0
    /// face does not pump `RuntimeEvent`s yet (no business surface); dropping
    /// the receiver would turn every bootstrap publish into a send error, so
    /// the channel buffers instead. T8 replaces this with the event pump.
    _runtime_events: mpsc::UnboundedReceiver<RuntimeEvent>,
    /// Mirrors `ShellWindow::new`: the view keeps its own sender for the
    /// session reload action and later web-face replies.
    _view_events: mpsc::UnboundedSender<RuntimeEvent>,
}

impl WebFace {
    pub fn new(
        view_event_tx: mpsc::UnboundedSender<RuntimeEvent>,
        runtime_events: mpsc::UnboundedReceiver<RuntimeEvent>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // r7-webview T7: the window bridge resolves `window.*` requests
        // against this handle; store it before the webview can deliver any.
        window_bridge::store_window_handle(window);
        // Mirror the native close-button semantics (quit through the setting,
        // otherwise minimize). The web face owns no terminal PTYs yet, so the
        // quit path is direct (see `window_bridge::close_requested`).
        window.on_window_should_close(cx, move |window, cx| {
            window_bridge::close_requested(window, cx);
            false
        });
        let bootstrap_script = bootstrap::startup_bootstrap_script(cx);
        let outcome = match assets::resolve() {
            Some(assets::WebUiSource::DevUrl(url)) => Some(dtk_gpui::webview::bridge::build_with(
                ipc::bridge_options(vec![bootstrap_script]),
                url,
                window,
                cx,
            )),
            Some(assets::WebUiSource::Dist(dir)) => {
                Some(dtk_gpui::webview::bridge::build_asset_dir(
                    ipc::bridge_options(vec![bootstrap_script]),
                    dtk_gpui::webview::bridge::assets::AssetServer::new(dir, "index.html"),
                    window,
                    cx,
                ))
            }
            None => None,
        };
        let (web, failure) = match outcome {
            Some(Ok(web)) => (Some(web), None),
            Some(Err(error)) => (None, Some(format!("{error:#}"))),
            None => (None, Some("no web face source resolved".to_string())),
        };
        Self {
            web,
            failure,
            _runtime_events: runtime_events,
            _view_events: view_event_tx,
        }
    }
}

impl Render for WebFace {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match (self.web.clone(), self.failure.clone()) {
            (Some(web), _) => div().size_full().child(web).into_any_element(),
            (None, Some(failure)) => failure_panel(cx, &failure).into_any_element(),
            (None, None) => div().size_full().into_any_element(),
        }
    }
}

/// Honest unsupported state (degrade loudly): no web-ui bundle, no webview
/// engine, or a failed build — say which, never fall back to a fake face.
fn failure_panel(cx: &App, failure: &str) -> impl IntoElement {
    let theme = cx.theme();
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(theme.background)
        .child(
            div()
                .max_w(px(560.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .text_color(theme.foreground)
                .child("The web face could not start")
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme.muted_foreground)
                        .child(format!("Set OPENBITFUN_GPUI_WEBUI_DIST to a dist-gpui-host directory and retry. Reason: {failure}")),
                ),
        )
}
