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

pub mod account_commands;
pub mod accounts_commands;
pub mod acp_commands;
pub mod assets;
pub mod bootstrap;
pub mod browser_control_commands;
pub mod browser_views;
pub mod clipboard_commands;
pub mod commands;
pub mod deferred;
pub mod desktop_cards;
pub mod dispatch_commands;
pub mod event_pump;
pub mod external_sources_commands;
pub mod ipc;
pub mod miniapp_commands;
pub mod miniapp_surface;
pub mod parity;
pub mod product_control;
pub mod remote_workspace_commands;
pub mod seams;
pub mod session_commands;
pub mod session_control_commands;
pub mod snapshot_commands;
pub mod speech_commands;
pub mod unsupported;
pub mod window_bridge;
pub mod window_commands;
pub mod window_events;
pub mod windows;
pub mod workspace_admin_commands;
pub mod workspace_search_commands;
pub mod worktree_commands;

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
    /// Which product window this face hosts (r7 T17).
    role: windows::WindowRole,
    /// Window event observations ([`window_events`]); dropped with the face.
    _subscriptions: Vec<gpui_kit::Subscription>,
    /// Mirrors `ShellWindow::new`: the main view keeps its own sender for the
    /// session reload action and later web-face replies. Auxiliary windows do
    /// not own the runtime event pump and carry no sender.
    _view_events: Option<mpsc::UnboundedSender<RuntimeEvent>>,
}

impl WebFace {
    pub(crate) fn new(
        view_event_tx: mpsc::UnboundedSender<RuntimeEvent>,
        runtime_events: mpsc::UnboundedReceiver<RuntimeEvent>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(
            windows::WindowRole::Main,
            Some(view_event_tx),
            Some(runtime_events),
            window,
            cx,
        )
    }

    /// An auxiliary window (pet / desktop card / spotlight, r7 T17): it hosts
    /// its own webview with the window-kind bootstrap query, but it never owns
    /// the runtime event pump — the main face broadcasts the projected events
    /// to every live window.
    pub(crate) fn new_aux(
        role: windows::WindowRole,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(role, None, None, window, cx)
    }

    fn build(
        role: windows::WindowRole,
        view_event_tx: Option<mpsc::UnboundedSender<RuntimeEvent>>,
        runtime_events: Option<mpsc::UnboundedReceiver<RuntimeEvent>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let label = role.label();
        // Mirror the native close-button semantics (quit through the setting,
        // otherwise minimize) for the main window; an auxiliary window closes
        // itself and forgets its registry entry. The web face owns no terminal
        // PTYs yet, so the quit path is direct (see
        // `window_bridge::close_requested`).
        let close_label = label.clone();
        window.on_window_should_close(cx, move |window, cx| {
            if windows::WindowRole::Main.label() == close_label {
                window_bridge::close_requested(window, cx);
                false
            } else {
                // Hidden, never destroyed (the bridge keeps its native handle
                // for the process lifetime; see windows.rs).
                windows::hide_from_callback(&close_label, window, cx);
                false
            }
        });
        // The native-frame attribute is a main-window fact: the page's #root
        // paints the opaque canvas frame for it. Auxiliary faces (pet, cards,
        // spotlight) are transparent floating windows, so advertising a native
        // frame would paint an opaque rounded square behind them.
        let bootstrap_script = bootstrap::startup_bootstrap_script(cx, role.is_main());
        let window_script = windows::window_bootstrap_script(&role);
        let scripts = vec![bootstrap_script, window_script];
        let outcome = match assets::resolve() {
            Some(assets::WebUiSource::DevUrl(url)) => Some(dtk_gpui::webview::bridge::build_with(
                ipc::bridge_options_for(&role, scripts),
                url,
                window,
                cx,
            )),
            Some(assets::WebUiSource::Dist(dir)) => {
                Some(dtk_gpui::webview::bridge::build_asset_dir(
                    ipc::bridge_options_for(&role, scripts),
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

        if let Some(web) = web.as_ref() {
            // Register before the page can deliver IPC, so `window.*`
            // requests from this face resolve against its own window.
            windows::register(role.clone(), window, web);
            // The web face draws its own window chrome: drop the WM titlebar
            // even where gpui-pre's client decorations fall back to server
            // (deepin advertises no _GTK_FRAME_EXTENTS) — motif hints, which
            // real WMs honor.
            dtk_gpui::webview::undecorate_host_window(window);
            if !role.is_main() {
                // lb-wry's builder-time transparency flag is not exposed
                // through the dtk bridge; clear the webview background (and
                // the wry GTK container, which paints an opaque theme color
                // that black-boxes transparent faces like the desktop pet)
                // at runtime instead.
                windows::apply_transparent_background(web, cx);
            }
        }

        // r7-webview T8: the pump→webview hop. Only the main face owns it —
        // auxiliary faces receive the same projected events through the
        // broadcast in `spawn_frontend_dispatch`.
        if role.is_main() {
            if let Some(runtime_events) = runtime_events {
                let (hop_tx, hop_rx) = mpsc::unbounded_channel();
                if event_pump::install_hop(hop_tx, hop_rx) {
                    if let Some(hop_rx) = event_pump::take_hop_receiver() {
                        spawn_frontend_dispatch(hop_rx, window, cx);
                    }
                    // The bootstrap's native-vocabulary channel: the web face
                    // only consumes the readiness signal that starts the pump;
                    // the rest of the native shell's vocabulary is dropped so
                    // the buffer stays flat while this face owns the receiver.
                    spawn_bootstrap_readiness(runtime_events, window, cx);
                }
            }
        }

        // r7-webview T8: push the window events the page subscribes to.
        let subscriptions = match web.as_ref() {
            Some(web) => window_events::install(web, &label, window, cx),
            None => Vec::new(),
        };

        Self {
            web,
            failure,
            role,
            _subscriptions: subscriptions,
            _view_events: view_event_tx,
        }
    }

    /// Which window role this face hosts (tests and command routing).
    pub(crate) fn role(&self) -> &windows::WindowRole {
        &self.role
    }
}

impl Render for WebFace {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match (self.web.clone(), self.failure.clone()) {
            (Some(web), _) => {
                let mut root = div().relative().size_full().child(web);
                // r7 T18: embedded browser children render as positioned
                // native views over the main page. Only the main window hosts
                // them; auxiliary faces have no browser surface.
                //
                // Paint order matters for keyboard focus: every webview
                // element registers a window-level MouseDown listener during
                // paint and the bubble phase runs them newest-first. Painting
                // the children last makes their "click outside → focus the
                // GTK window" listener run before the main DtkWebView's focus
                // arbitration, so clicking the app page keeps X input focus on
                // the main page instead of the browser child.
                if self.role.is_main() {
                    for (webview, bounds) in browser_views::renderable() {
                        root = root.child(
                            div()
                                .absolute()
                                .left(px(bounds.x))
                                .top(px(bounds.y))
                                .w(px(bounds.width))
                                .h(px(bounds.height))
                                .child(webview),
                        );
                    }
                }
                root.into_any_element()
            }
            (None, Some(failure)) => failure_panel(cx, &failure).into_any_element(),
            (None, None) => div().size_full().into_any_element(),
        }
    }
}

/// Drains the pump hop channel on the UI thread: every projected frontend
/// event the page subscribed to is dispatched into every live webview
/// (`dtk:event` CustomEvents) — the Tauri `emit` broadcast semantics that the
/// pet/card windows rely on once more than one face exists (r7 T17). Loop dies
/// with the main face entity.
fn spawn_frontend_dispatch(
    mut hop_rx: mpsc::UnboundedReceiver<event_pump::FrontendDelivery>,
    window: &Window,
    cx: &mut Context<WebFace>,
) {
    cx.spawn_in(window, async move |_this, cx| {
        while let Some((name, payload)) = hop_rx.recv().await {
            let alive = cx
                .update(|_, cx| windows::broadcast_event(&name, &payload, None, cx))
                .is_ok();
            if !alive {
                break;
            }
        }
    })
    .detach();
}

/// Drains the bootstrap's host-lifecycle channel while this face owns the
/// receiver. `Ready` starts the event pump ([`event_pump::ensure_started`])
/// against the assembled runtime; tray actions run on the GPUI thread here
/// (the tray callbacks run on the ksni thread and never touch gpui state);
/// the sleep-prevention state is read on demand by the settings domain, so it
/// is dropped. Dropping keeps the unbounded buffer flat, which a buffered
/// receiver does not.
fn spawn_bootstrap_readiness(
    mut event_rx: mpsc::UnboundedReceiver<RuntimeEvent>,
    window: &Window,
    cx: &mut Context<WebFace>,
) {
    cx.spawn_in(window, async move |this, cx| {
        while let Some(event) = event_rx.recv().await {
            match event {
                RuntimeEvent::Ready => {
                    if let Some(handle) = crate::runtime::runtime_handle() {
                        event_pump::ensure_started(handle);
                    }
                    // r7 T17: the card windows restore once the product context
                    // is assembled (their pages call the card commands and share
                    // the same web host). The pet restores through its settings
                    // sync.
                    let _ = cx.update(|_, cx| desktop_cards::restore_visible_cards(cx));
                }
                RuntimeEvent::Failed(reason) => {
                    tracing::error!("Embedded runtime bootstrap failed: {reason}");
                }
                RuntimeEvent::TrayShowWindow => {
                    // r8 close-to-tray: the tray is also the restore path -
                    // un-hide the main window (no-op when it was merely in the
                    // background), then raise and focus it. This drain runs
                    // inside the main window's own update, so the restore uses
                    // that window directly: a nested update of the same window
                    // is refused by GPUI, which left the withdrawn window
                    // unmapped while the log still said "shown".
                    let _ = cx.update(|window, cx| {
                        windows::show_main_window_from(window, cx);
                        cx.activate(true);
                    });
                }
                RuntimeEvent::TrayMarkAllRead => {
                    // The web UI owns read receipts; forward the intent with
                    // the same event name the desktop tray emits.
                    let _ = cx.update(|_, cx| {
                        windows::broadcast_event(
                            "tray://mark-all-read",
                            &serde_json::json!({}),
                            None,
                            cx,
                        )
                    });
                }
                RuntimeEvent::QuitRequested => {
                    let _ = cx.update(|_window, cx| window_bridge::quit_now(cx));
                }
                RuntimeEvent::PreventSleepState(_) => {}
            }
            let alive = cx
                .update(|_, cx| this.update(cx, |_, _| ()).is_ok())
                .unwrap_or(false);
            if !alive {
                break;
            }
        }
    })
    .detach();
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
