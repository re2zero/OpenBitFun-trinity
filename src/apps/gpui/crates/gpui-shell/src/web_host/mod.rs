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

pub mod assets;
pub mod ipc;

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::{
    canvas, div, prelude::*, px, App, Bounds, Context, Entity, IntoElement, MouseDownEvent, Pixels,
    Render, Styled, Window,
};
use tokio::sync::mpsc;

use crate::runtime::RuntimeEvent;

/// The webview entity plus, on failure, the honest unsupported notice.
/// `DtkWebView` owns the native subview for the face's lifetime; the upstream
/// `Drop` hides and releases it, so no explicit teardown is needed here.
pub struct WebFace {
    web: Option<Entity<dtk_gpui::webview::DtkWebView>>,
    /// UI-thread-local raw handle for the paint-phase focus grabs (T4 IME).
    wry: Option<gpui_webview::WebViewHandle>,
    /// The webview element bounds, mirrored through the shared cell for the
    /// mouse hook without touching the entity.
    web_bounds: Rc<Cell<Bounds<Pixels>>>,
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
        let outcome =
            match assets::resolve() {
                Some(assets::WebUiSource::DevUrl(url)) => Some(
                    dtk_gpui::webview::bridge::build_with(ipc::bridge_options(), url, window, cx),
                ),
                Some(assets::WebUiSource::Dist(dir)) => {
                    Some(dtk_gpui::webview::bridge::build_asset_dir(
                        ipc::bridge_options(),
                        dtk_gpui::webview::bridge::assets::AssetServer::new(dir, "index.html"),
                        window,
                        cx,
                    ))
                }
                None => None,
            };
        let (web, wry, failure) = match outcome {
            Some(Ok(web)) => {
                // T4 IME: hand the native view the GTK focus right away. The
                // upstream element never calls grab_focus (it only blurs on
                // outside clicks), so the WebKitGTK IM context never attaches
                // to the input method and typing passes raw letters even when
                // the desktop IME is switched to Chinese (公子 T4 finding).
                #[cfg(target_os = "linux")]
                {
                    grab_native_focus(web.read(cx).webview().read(cx).raw());
                    probe_native_view(web.read(cx).webview().read(cx).raw());
                }
                let wry = web.read(cx).webview().read(cx).handle();
                (Some(web), Some(wry), None)
            }
            Some(Err(error)) => (None, None, Some(format!("{error:#}"))),
            None => (None, None, Some("no web-ui source resolved".to_string())),
        };
        Self {
            web,
            wry,
            web_bounds: Rc::new(Cell::new(Bounds::default())),
            failure,
            _runtime_events: runtime_events,
            _view_events: view_event_tx,
        }
    }
}

impl Render for WebFace {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match (self.web.clone(), self.wry.clone(), self.failure.clone()) {
            (Some(web), Some(wry), _) => {
                let bounds_cell = self.web_bounds.clone();
                let bounds_capture =
                    canvas(move |bounds, _, _| bounds_cell.set(bounds), |_, _, _, _| {})
                        .absolute()
                        .size_full();
                // T4 IME: re-grab on every inside click. The upstream element
                // moves the focus back to GPUI only on outside clicks; after
                // such a blur nothing ever hands the GTK focus (and with it
                // the IM context) back to the page.
                let hook_bounds = self.web_bounds.clone();
                let hook_wry = wry.clone();
                let focus_hook = canvas(
                    move |_, _, _| {},
                    move |_, _, window, _| {
                        let wry = hook_wry.clone();
                        let bounds = hook_bounds.clone();
                        window.on_mouse_event(move |event: &MouseDownEvent, _, _, _| {
                            if bounds.get().contains(&event.position) {
                                #[cfg(target_os = "linux")]
                                grab_native_focus(wry.raw());
                            }
                        });
                    },
                )
                .absolute()
                .size_full();
                div()
                    .size_full()
                    .child(bounds_capture)
                    .child(focus_hook)
                    .child(web)
                    .into_any_element()
            }
            (None, _, Some(failure)) => failure_panel(cx, &failure).into_any_element(),
            _ => div().size_full().into_any_element(),
        }
    }
}

/// T4 IME: give the foreign container window the focus a window manager
/// would. The probed facts (ime2.log): the container GtkWindow is never
/// active (`toplevel active=false`), the widget never gains the FOCUSED state
/// flag, and `grab_focus` alone is a no-op on an inactive toplevel — so the
/// WebKit input-method context exists but never receives focus-in, and fcitx
/// never attaches. `gdk_window_focus` moves the X input focus onto the
/// container and delivers the FocusIn GDK needs to mark the GtkWindow active;
/// combined with `grab_focus` the IM chain then engages.
#[cfg(target_os = "linux")]
fn grab_native_focus(raw: &lb_wry::WebView) {
    use gtk::prelude::*;
    use lb_wry::WebViewExtUnix as _;

    let _ = raw.focus();
    if let Some(window) = raw
        .webview()
        .toplevel()
        .and_then(|toplevel| toplevel.window())
    {
        window.focus(0); // 0 = GDK_CURRENT_TIME
    }
}

/// T4 probe (temporary, removed once the IME hard gate closes): one-line
/// facts about the native view's focus chain and input-method context plus
/// focus-transition logging, straight to stderr (`2>/tmp/ime2.log`).
#[cfg(target_os = "linux")]
fn probe_native_view(raw: &lb_wry::WebView) {
    use gtk::prelude::*;
    use lb_wry::WebViewExtUnix as _;
    use webkit2gtk::WebViewExt as _;

    let widget = raw.webview();
    eprintln!(
        "web-host probe: view has_focus={} can_focus={} sensitive={} visible={}",
        widget.has_focus(),
        widget.can_focus(),
        widget.is_sensitive(),
        widget.is_visible(),
    );
    match widget
        .toplevel()
        .and_then(|w| w.downcast::<gtk::Window>().ok())
    {
        Some(toplevel) => eprintln!(
            "web-host probe: toplevel present active={}",
            toplevel.is_active()
        ),
        None => eprintln!("web-host probe: no GTK toplevel"),
    }
    eprintln!(
        "web-host probe: im_context={}",
        widget.input_method_context().is_some()
    );
    eprintln!(
        "web-host probe: WAYLAND_DISPLAY={:?} GTK_IM_MODULE={:?} XDG_SESSION_TYPE={:?} DMABUF_DISABLED={:?} COMPOSITING_DISABLED={:?}",
        std::env::var("WAYLAND_DISPLAY").ok(),
        std::env::var("GTK_IM_MODULE").ok(),
        std::env::var("XDG_SESSION_TYPE").ok(),
        std::env::var("WEBKIT_DISABLE_DMABUF_RENDERER").ok(),
        std::env::var("WEBKIT_DISABLE_COMPOSITING_MODE").ok(),
    );
    widget.connect_state_flags_changed(|_widget, flags| {
        eprintln!("web-host probe: state-flags changed -> {flags:?}");
    });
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
