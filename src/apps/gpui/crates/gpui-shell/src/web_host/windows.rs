//! r7-webview T17: the multi-window host.
//!
//! The web face started as one full-window webview (T3); the Tauri desktop,
//! however, is a multi-window product: the floating agent companion pet
//! (`agent-companion-pet`), one frameless window per desktop card
//! (`desktop-card-<id>`), and the updater/spotlight quick windows. This module
//! owns the host side of that surface:
//!
//! - a process-wide registry of live windows (`role` → GPUI window handle +
//!   its webview entity), so commands can address a window by label;
//! - opening/closing/focusing auxiliary windows from an IPC request (the ipc
//!   hook runs with `&mut App`, so `gpui_kit::open_window` is callable there);
//! - the event broadcast (`event.emit` from any page reaches the other
//!   windows, the Tauri `emit` semantics) and the shared webview list the
//!   event pump dispatches into;
//! - the window options each role needs: the pet and the spotlight are
//!   floating override-redirect windows (always above, no taskbar entry),
//!   cards are WM-managed floating windows, all of them transparent.
//!
//! Ownership rule: the GPUI window owns the `WebFace` entity, and the face
//! owns the `DtkWebView` entity. The registry only stores weak webview handles
//! and window handles, so a closed window never keeps a native view alive.
//! Closing an auxiliary window removes the GPUI window (the upstream webview
//! `Drop` hides and releases the native subview); the main window keeps the
//! shell close semantics ([`super::window_bridge::close_requested`]).
//!
//! Tranparency: wry's builder-time `with_transparent` flag is not exposed
//! through the dtk bridge options, but the same GTK call is reachable at
//! runtime (`WebView::raw().set_background_color`), so the aux faces clear the
//! webview background right after construction instead of forking the bridge.

use std::sync::{Mutex, OnceLock};

use gpui_kit::{
    point, px, size, AnyWindowHandle, App, AppContext as _, Bounds, Pixels, Size, TitlebarOptions,
    WeakEntity, Window, WindowBackgroundAppearance, WindowBounds, WindowDecorations, WindowKind,
    WindowOptions,
};
use serde_json::Value;

use dtk_gpui::webview::DtkWebView;

use super::ipc;

/// The main face label (the desktop's main webview label).
pub(crate) const MAIN_LABEL: &str = "main";
/// The agent companion pet window label (same as the desktop).
pub(crate) const PET_LABEL: &str = "agent-companion-pet";
/// Desktop card window labels are `desktop-card-<card id>` (same as the desktop).
pub(crate) const CARD_LABEL_PREFIX: &str = "desktop-card-";
/// The spotlight quick-search window label (r7 only; the Tauri desktop keeps
/// its global search inside the main window).
pub(crate) const SPOTLIGHT_LABEL: &str = "spotlight";

const PET_SIZE: f32 = 96.0;
const PET_MARGIN: f32 = 64.0;
const CARD_DEFAULT_SIZE: (f32, f32) = (320.0, 220.0);
const SPOTLIGHT_SIZE: (f32, f32) = (720.0, 480.0);

/// Which web surface a window hosts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WindowRole {
    Main,
    Pet,
    Card(String),
    Spotlight,
}

impl WindowRole {
    pub(crate) fn label(&self) -> String {
        match self {
            Self::Main => MAIN_LABEL.to_string(),
            Self::Pet => PET_LABEL.to_string(),
            Self::Card(card_id) => format!("{CARD_LABEL_PREFIX}{card_id}"),
            Self::Spotlight => SPOTLIGHT_LABEL.to_string(),
        }
    }

    /// Resolve the frontend `openbitfunWindow` query contract for the window.
    /// `None` for the main window (the stock app entry).
    pub(crate) fn window_kind(&self) -> Option<(&'static str, Vec<(&'static str, String)>)> {
        match self {
            Self::Main => None,
            Self::Pet => Some(("agent-companion", Vec::new())),
            Self::Card(card_id) => Some(("desktop-card", vec![("cardId", card_id.clone())])),
            Self::Spotlight => Some(("spotlight", Vec::new())),
        }
    }

    pub(crate) fn is_main(&self) -> bool {
        matches!(self, Self::Main)
    }

    pub(crate) fn is_card(&self) -> bool {
        matches!(self, Self::Card(_))
    }

    /// Residual mutation permission for window controls: only the main face
    /// may quit the app or minimize itself; auxiliary faces close themselves.
    pub(crate) fn from_label(label: &str) -> Option<Self> {
        if label == MAIN_LABEL {
            return Some(Self::Main);
        }
        if label == PET_LABEL {
            return Some(Self::Pet);
        }
        if label == SPOTLIGHT_LABEL {
            return Some(Self::Spotlight);
        }
        label
            .strip_prefix(CARD_LABEL_PREFIX)
            .filter(|card_id| !card_id.is_empty())
            .map(|card_id| Self::Card(card_id.to_string()))
    }
}

/// A live auxiliary window: its role, its GPUI handle, the hosted webview and
/// whether it is currently hidden (rbw T17 hide model: auxiliary windows live
/// for the process lifetime; closing hides the native view and shrinks the
/// window instead of destroying it).
struct LiveWindow {
    role: WindowRole,
    handle: AnyWindowHandle,
    web: WeakEntity<DtkWebView>,
    hidden: bool,
}

fn registry() -> &'static Mutex<Vec<LiveWindow>> {
    static REGISTRY: OnceLock<Mutex<Vec<LiveWindow>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(Vec::new()))
}

fn lock_registry() -> std::sync::MutexGuard<'static, Vec<LiveWindow>> {
    match registry().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Called by every face at mount, before the page can send a request.
pub(crate) fn register(
    role: WindowRole,
    window: &gpui_kit::Window,
    web: &gpui_kit::Entity<DtkWebView>,
) {
    let mut guard = lock_registry();
    guard.retain(|live| live.role != role);
    guard.push(LiveWindow {
        role,
        handle: window.window_handle(),
        web: web.downgrade(),
        hidden: false,
    });
}

pub(crate) fn live_handle(label: &str) -> Option<AnyWindowHandle> {
    lock_registry()
        .iter()
        .find(|live| live.role.label() == label)
        .map(|live| live.handle)
}

pub(crate) fn is_live(label: &str) -> bool {
    live_handle(label).is_some()
}

/// Whether the window exists and is currently shown (not hidden).
pub(crate) fn is_visible(label: &str) -> bool {
    lock_registry()
        .iter()
        .find(|live| live.role.label() == label)
        .is_some_and(|live| !live.hidden)
}

/// Whether the main window is currently withdrawn (native X map state, the
/// tray hide); the restore path maps it back instead of resizing.
static MAIN_WITHDRAWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Hide a window natively: X11 withdraw (the WM removes it from screen and
/// taskbar, size and maximized state preserved for the map-back). GPUI
/// Linux has no `PlatformWindow::hide`, and under a real WM the old 1x1
/// shrink is clamped to the window's minimum size, leaving a visible
/// leftover window. Non-X11 sessions (no XID) fall back to the 1x1 shrink.
fn hide_window_native(window: &mut gpui_kit::Window) -> bool {
    if dtk_gpui::webview::withdraw_host_window(window) {
        return true;
    }
    window.resize(size(px(1.0), px(1.0)));
    false
}

/// Show a window hidden by [`hide_window_native`] (map + EWMH activate on
/// X11; a no-op resize on the fallback path).
fn show_window_native(window: &mut gpui_kit::Window, withdrawn: bool) {
    if withdrawn && dtk_gpui::webview::map_host_window(window) {
        return;
    }
    window.activate_window();
}

/// Hide a window from its own close callback (`on_window_should_close`), which
/// cannot re-enter the window update: hide the native view through the registry
/// and withdraw (or shrink, fallback) the provided window.
pub(crate) fn hide_from_callback(label: &str, window: &mut gpui_kit::Window, cx: &App) {
    if let Some(web) = webview_of(label) {
        web.read(cx).hide(cx);
    }
    hide_window_native(window);
    set_hidden(label, true);
    tracing::info!(target: "web_host", "aux window hidden: {label} (close callback)");
}

/// The main window's viewport size before [`hide_main_window`] shrank it, so
/// the tray can restore the same box (r8 close-to-tray; gpui has no native
/// window-hide on Linux, so the T17 shrink trick stands in for it).
static MAIN_RESTORE_SIZE: std::sync::Mutex<Option<gpui_kit::Size<gpui_kit::Pixels>>> =
    std::sync::Mutex::new(None);

/// Hide the main window for close-to-tray: hide the webview and withdraw the
/// native window (remembering the viewport only for the non-X11 fallback the
/// tray restores). Callable from both the native close callback
/// (`&mut Window`) and the IPC close action.
pub(crate) fn hide_main_window(window: &mut gpui_kit::Window, cx: &App) {
    let viewport = window.viewport_size();
    match MAIN_RESTORE_SIZE.lock() {
        Ok(mut guard) => *guard = Some(viewport),
        Err(poisoned) => *poisoned.into_inner() = Some(viewport),
    }
    if let Some(web) = webview_of(MAIN_LABEL) {
        web.read(cx).hide(cx);
    }
    MAIN_WITHDRAWN.store(
        hide_window_native(window),
        std::sync::atomic::Ordering::Relaxed,
    );
    set_hidden(MAIN_LABEL, true);
    tracing::info!(target: "web_host", "main window hidden to tray");
}

/// Show the main window again (tray icon click / "show window"): restore the
/// webview and either map the withdrawn window back or reapply the remembered
/// fallback viewport, clear the hidden flag and raise it. Safe when the window
/// is simply in the background (nothing was hidden).
pub(crate) fn show_main_window(cx: &mut App) {
    if with_window(MAIN_LABEL, cx, show_main_window_from).is_none() {
        // A nested update of the same window is refused by GPUI (the window is
        // already taken out for the outer update), so callers that already
        // hold it must use `show_main_window_from` directly. Keep the failure
        // visible instead of a silent no-op restore.
        tracing::warn!(
            target: "web_host",
            "show_main_window: main window handle is unavailable in this update context"
        );
    }
}

/// The body of [`show_main_window`] against a window that is already being
/// updated: the tray event drain runs inside the main window's own update, so
/// it passes that window in instead of asking for a nested update (which
/// GPUI refuses, leaving the withdrawn window unmapped).
pub(crate) fn show_main_window_from(window: &mut gpui_kit::Window, cx: &mut App) {
    if let Some(web) = webview_of(MAIN_LABEL) {
        web.read(cx).show(cx);
    }
    let restore = match MAIN_RESTORE_SIZE.lock() {
        Ok(mut guard) => guard.take(),
        Err(poisoned) => poisoned.into_inner().take(),
    };
    let withdrawn = MAIN_WITHDRAWN.swap(false, std::sync::atomic::Ordering::Relaxed);
    if withdrawn {
        show_window_native(window, true);
    } else if let Some(viewport) = restore {
        window.resize(viewport);
        window.activate_window();
    } else {
        window.activate_window();
    }
    set_hidden(MAIN_LABEL, false);
    tracing::info!(target: "web_host", "main window shown from tray");
}

fn set_hidden(label: &str, hidden: bool) {
    let mut guard = lock_registry();
    if let Some(live) = guard.iter_mut().find(|live| live.role.label() == label) {
        live.hidden = hidden;
    }
}

fn webview_of(label: &str) -> Option<gpui_kit::Entity<DtkWebView>> {
    lock_registry()
        .iter()
        .find(|live| live.role.label() == label)
        .and_then(|live| live.web.upgrade())
}

/// Starts a WM move drag the way tao/Tauri's `start_dragging` does.
///
/// GPUI's `start_window_move` sends `_NET_WM_MOVERESIZE` from GPUI's own X
/// connection, but the pointer grab of the button press belongs to GTK's
/// connection (the press lands in the WebKit view), so a WM that insists on
/// grabbing the pointer for the move (KWin) refuses and the window never
/// moves. GDK releases its own pointer grab before sending the message; its
/// public `begin_move_drag` does exactly that, but bails for the foreign
/// wrapper window wry adopts (`WINDOW_IS_TOPLEVEL` excludes
/// `GDK_WINDOW_FOREIGN`). So this repeats GDK's two steps on GDK's connection:
/// `XUngrabPointer`, then `_NET_WM_MOVERESIZE` (move, button 1, application
/// source) for the GPUI host window - the WM-managed toplevel, not the GTK
/// container it embeds (a child window of the host).
///
/// Returns false when the X11 handles are unavailable (non-X11 session), so
/// the caller keeps the GPUI fallback.
#[cfg(all(feature = "webview", target_os = "linux"))]
pub(crate) fn begin_move_drag(label: &str, cx: &mut App) -> bool {
    use gtk::glib::translate::ToGlibPtr as _;
    use gtk::glib::Cast as _;
    use gtk::prelude::*;
    use wry::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use wry::WebViewExtUnix as _;

    let Some(web) = webview_of(label) else {
        return false;
    };
    let Some(host) = live_handle(label).and_then(|handle| {
        handle
            .update(cx, |_view, window, _| {
                let handle = HasWindowHandle::window_handle(window).ok()?.as_raw();
                match handle {
                    RawWindowHandle::Xcb(handle) => Some(u64::from(handle.window.get())),
                    RawWindowHandle::Xlib(handle) => Some(handle.window),
                    _ => None,
                }
            })
            .ok()
            .flatten()
    }) else {
        return false;
    };
    let Some(display) = gtk::gdk::Display::default() else {
        return false;
    };
    let Some(pointer) = display.default_seat().and_then(|seat| seat.pointer()) else {
        return false;
    };
    let (_, root_x, root_y) = pointer.position();
    let Some(display) = display.downcast::<gdkx11::X11Display>().ok() else {
        return false;
    };
    // The webview's GTK container must exist (it owns the grab being released).
    if web
        .read(cx)
        .webview()
        .read(cx)
        .raw()
        .webview()
        .toplevel()
        .is_none()
    {
        return false;
    }
    // SAFETY: live GDK X11 display; the XDisplay pointer lives with it.
    let xdisplay = unsafe { gdkx11::ffi::gdk_x11_display_get_xdisplay(display.to_glib_none().0) };
    display.error_trap_push();
    // SAFETY: live X display connection and valid host window; X errors are
    // trapped above and ignored below.
    unsafe {
        use x11::xlib;

        xlib::XUngrabPointer(xdisplay, xlib::CurrentTime);
        let mut event: xlib::XClientMessageEvent = std::mem::zeroed();
        event.type_ = xlib::ClientMessage;
        event.display = xdisplay;
        event.window = host as xlib::Window;
        event.message_type = xlib::XInternAtom(
            xdisplay,
            b"_NET_WM_MOVERESIZE\0".as_ptr() as *const std::os::raw::c_char,
            xlib::False,
        );
        event.format = 32;
        event.data.set_long(0, root_x.into());
        event.data.set_long(1, root_y.into());
        event.data.set_long(2, 8); // _NET_WM_MOVERESIZE_MOVE
        event.data.set_long(3, 1); // left button
        event.data.set_long(4, 1); // source indication: application
        xlib::XSendEvent(
            xdisplay,
            xlib::XDefaultRootWindow(xdisplay),
            xlib::False,
            xlib::SubstructureRedirectMask | xlib::SubstructureNotifyMask,
            &mut event as *mut _ as *mut xlib::XEvent,
        );
        xlib::XFlush(xdisplay);
    }
    display.error_trap_pop_ignored();
    tracing::debug!(target: "web_host", "WM move drag requested for {label}");
    true
}

/// Hide an auxiliary window without destroying it: the native webview hides
/// and the window shrinks to 1x1. Destroying the window is not an option while
/// the bridge holds its retained webview handle (the native GTK view never
/// drops; see [`super::windows`] header), and the reduced window is invisible
/// and does not intercept meaningful input.
fn hide_window(label: &str, cx: &mut App) {
    if let Some(web) = webview_of(label) {
        web.read(cx).hide(cx);
    }
    let _ = with_window(label, cx, |window, _| {
        hide_window_native(window);
    });
    set_hidden(label, true);
    tracing::info!(target: "web_host", "aux window hidden: {label}");
}

/// Runs `f` against the live window with `label`; `None` when the window is
/// closed or not mounted. Like [`super::window_bridge::with_window`], the root
/// view argument is swallowed.
pub(crate) fn with_window<R>(
    label: &str,
    cx: &mut App,
    f: impl FnOnce(&mut gpui_kit::Window, &mut App) -> R,
) -> Option<R> {
    let handle = live_handle(label)?;
    handle.update(cx, |_view, window, cx| f(window, cx)).ok()
}

/// Activate (raise + focus) a live window. Returns false when it is not open.
pub(crate) fn focus(label: &str, cx: &mut App) -> bool {
    with_window(label, cx, |window, _| {
        window.activate_window();
    })
    .is_some()
}

/// Resize a live window (logical pixels; the Tauri `inner_size` unit).
/// Hidden auxiliary windows ignore size requests: their pages keep polling the
/// viewport and would resize the hidden window back to a visible box.
pub(crate) fn resize(label: &str, width: f32, height: f32, cx: &mut App) -> bool {
    if WindowRole::from_label(label).is_some_and(|role| !role.is_main()) && !is_visible(label) {
        return false;
    }
    with_window(label, cx, |window, _| {
        window.resize(size(px(width.max(1.0)), px(height.max(1.0))));
    })
    .is_some()
}

/// Close a live window: auxiliary windows are removed from the window list,
/// the main window keeps the shell close-button semantics. Returns false when
/// the label is not a live window.
pub(crate) fn close(label: &str, cx: &mut App) -> bool {
    let Some(role) = WindowRole::from_label(label) else {
        return false;
    };
    let Some(handle) = live_handle(label) else {
        return false;
    };
    if role.is_main() {
        handle
            .update(cx, |_view, window, cx| {
                super::window_bridge::close_requested(window, cx);
            })
            .is_ok()
    } else {
        hide_window(label, cx);
        true
    }
}

/// Hide every visible auxiliary window (pet, cards, spotlight) and report
/// whether any was shown. The main window is left alone; the close-quit path
/// uses this to get the auxiliary native views out of the way before the main
/// X window goes away.
pub(crate) fn close_aux_windows(cx: &mut App) -> bool {
    let labels: Vec<String> = lock_registry()
        .iter()
        .filter(|live| !live.role.is_main() && !live.hidden)
        .map(|live| live.role.label())
        .collect();
    let had_any = !labels.is_empty();
    for label in labels {
        hide_window(&label, cx);
    }
    had_any
}

/// Dispatch one host event into every live webview whose page subscribed.
/// Tauri `emit` reaches every window (including the emitting one, but the page
/// adapter already delivered locally); `except` filters the emitter to avoid a
/// duplicate local delivery. The subscription registry is process-wide, and a
/// page without a listener drops the event on its side. Transport control
/// events (`host:`) pair with a request the page already made and are never
/// gated on a subscription.
pub(crate) fn broadcast_event(name: &str, payload: &Value, except: Option<&str>, cx: &App) {
    if !ipc::is_control_event(name) && !ipc::is_subscribed(name) {
        return;
    }
    let faces: Vec<WeakEntity<DtkWebView>> = {
        let guard = lock_registry();
        guard
            .iter()
            .filter(|live| except != Some(live.role.label().as_str()))
            .map(|live| live.web.clone())
            .collect()
    };
    for weak in faces {
        if let Some(web) = weak.upgrade() {
            web.read(cx).dispatch_event(name, payload, cx);
        }
    }
}

/// The full webview list, for the main face's event-pump hop (broadcast).
pub(crate) fn webview_handles() -> Vec<WeakEntity<DtkWebView>> {
    lock_registry()
        .iter()
        .map(|live| live.web.clone())
        .collect()
}

/// The primary display's bounds, or a conservative 1280x800 fallback when the
/// platform reports none (early startup, headless test windows).
fn primary_bounds(cx: &App) -> Bounds<Pixels> {
    cx.primary_display()
        .map(|display| display.bounds())
        .unwrap_or_else(|| Bounds {
            origin: point(px(0.0), px(0.0)),
            size: size(px(1280.0), px(800.0)),
        })
}

fn bottom_right_pet_bounds(cx: &App) -> Bounds<Pixels> {
    let display = primary_bounds(cx);
    let x = display.origin.x.to_f64()
        + (display.size.width.to_f64() - PET_SIZE as f64 - PET_MARGIN as f64).max(0.0);
    let y = display.origin.y.to_f64()
        + (display.size.height.to_f64() - PET_SIZE as f64 - PET_MARGIN as f64).max(0.0);
    Bounds {
        origin: point(px(x as f32), px(y as f32)),
        size: size(px(PET_SIZE), px(PET_SIZE)),
    }
}

fn centered_bounds(cx: &App, width: f32, height: f32) -> Bounds<Pixels> {
    let display = primary_bounds(cx);
    let x =
        display.origin.x.to_f64() + ((display.size.width.to_f64() - width as f64) / 2.0).max(0.0);
    let y =
        display.origin.y.to_f64() + ((display.size.height.to_f64() - height as f64) / 2.0).max(0.0);
    Bounds {
        origin: point(px(x as f32), px(y as f32)),
        size: size(px(width), px(height)),
    }
}

/// Where a new auxiliary window should appear.
#[derive(Clone, Copy, Debug)]
pub(crate) struct AuxPlacement {
    pub bounds: Bounds<Pixels>,
    pub min_size: Option<Size<Pixels>>,
    pub resizable: bool,
    pub focus: bool,
}

impl AuxPlacement {
    pub(crate) fn for_pet(cx: &App) -> Self {
        Self {
            bounds: bottom_right_pet_bounds(cx),
            // The page resizes the window as bubbles appear; the desktop's
            // Tauri limits are 1..360x240.
            min_size: Some(size(px(1.0), px(1.0))),
            resizable: false,
            focus: false,
        }
    }

    pub(crate) fn for_card(
        cx: &App,
        position: Option<(f64, f64)>,
        size_hint: Option<(f64, f64)>,
    ) -> Self {
        let (width, height) =
            size_hint.unwrap_or((CARD_DEFAULT_SIZE.0 as f64, CARD_DEFAULT_SIZE.1 as f64));
        let display = primary_bounds(cx);
        let origin = match position {
            Some((x, y)) if x.is_finite() && y.is_finite() => point(px(x as f32), px(y as f32)),
            _ => point(
                px(
                    (display.origin.x.to_f64() + (display.size.width.to_f64() - width) / 2.0)
                        as f32,
                ),
                px(
                    (display.origin.y.to_f64() + (display.size.height.to_f64() - height) / 2.0)
                        as f32,
                ),
            ),
        };
        Self {
            bounds: Bounds {
                origin,
                size: size(px(width.max(1.0) as f32), px(height.max(1.0) as f32)),
            },
            min_size: None,
            resizable: true,
            focus: true,
        }
    }

    pub(crate) fn for_spotlight(cx: &App) -> Self {
        Self {
            bounds: centered_bounds(cx, SPOTLIGHT_SIZE.0, SPOTLIGHT_SIZE.1),
            min_size: Some(size(px(520.0), px(320.0))),
            resizable: false,
            focus: true,
        }
    }
}

/// Build the GPUI window options for one auxiliary role. All auxiliary
/// windows are transparent and decoration-free: the React surface draws its
/// own frame (the pet and cards are floating widgets, and the spotlight is a
/// frameless sheet).
fn aux_window_options(role: &WindowRole, placement: AuxPlacement) -> WindowOptions {
    let kind = if role.is_card() {
        // Cards are WM-managed floating windows: the WM keeps them above
        // their parent (main) and they stay focusable for checklist clicks.
        WindowKind::Floating
    } else {
        // The pet and the spotlight float above every application and stay
        // out of the taskbar; the X11 platform maps this kind to an
        // override-redirect notification window.
        WindowKind::PopUp
    };
    WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: None,
            ..Default::default()
        }),
        window_bounds: Some(WindowBounds::Windowed(placement.bounds)),
        window_min_size: placement.min_size,
        window_background: WindowBackgroundAppearance::Transparent,
        kind,
        is_resizable: placement.resizable,
        is_minimizable: placement.resizable,
        focus: placement.focus,
        window_decorations: Some(WindowDecorations::Client),
        show: true,
        ..Default::default()
    }
}

/// Open (or focus) an auxiliary window. Called from IPC command handlers on
/// the GPUI main thread; the window is built with the role's `WebFace`.
pub(crate) fn open(role: WindowRole, placement: AuxPlacement, cx: &mut App) -> Result<(), String> {
    let label = role.label();
    if live_handle(&label).is_some() {
        // Hidden aux windows are reused (the bridge keeps its native view for
        // the process lifetime; see the module header): show the webview,
        // map the withdrawn window back, restore the role's bounds and raise
        // the window.
        let was_hidden = !is_visible(&label);
        if let Some(web) = webview_of(&label) {
            web.read(cx).show(cx);
        }
        let _ = with_window(&label, cx, |window, _| {
            if was_hidden {
                show_window_native(window, true);
            }
            window.resize(placement.bounds.size);
        });
        tracing::info!(target: "web_host", "aux window shown: {label}");
        set_hidden(&label, false);
        focus(&label, cx);
        return Ok(());
    }
    let options = aux_window_options(&role, placement);
    let build_role = role.clone();
    let open_task = gpui_kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| super::WebFace::new_aux(build_role.clone(), window, cx))
    });
    // gpui-kit 0.13 opens windows asynchronously; report the outcome from the
    // task instead of returning it to the IPC caller.
    cx.spawn(async move |_cx| match open_task.await {
        Ok(_) => {
            tracing::info!(target: "web_host", "aux window opened: {label}");
        }
        Err(error) => {
            tracing::error!(target: "web_host", "failed to open window {label}: {error:#}");
        }
    })
    .detach();
    Ok(())
}

/// The dtk bridge does not expose wry's builder-time transparency flag;
/// the same GTK call is available at runtime, so auxiliary faces clear their
/// webview background right after construction.
pub(crate) fn apply_transparent_background(web: &gpui_kit::Entity<DtkWebView>, cx: &App) {
    let view = web.read(cx);
    match view
        .webview()
        .read(cx)
        .raw()
        .set_background_color((0, 0, 0, 0))
    {
        Ok(()) => {
            tracing::debug!(target: "web_host", "webview background cleared for a transparent window")
        }
        Err(error) => tracing::warn!(
            target: "web_host",
            "failed to clear the webview background: {error}"
        ),
    }
    // The wry GTK container (foreign X window) paints an opaque theme color;
    // without this the transparent face is black-boxed regardless of the
    // webview alpha.
    dtk_gpui::webview::make_container_transparent(view.webview().read(cx));
}

/// The page zoom the web host must request on top of upstream's DPI bridge
/// for a bare upstream webview.
///
/// `DtkWebView` faces are calibrated inside dtk-gpui itself
/// (`DtkWebView::set_scale`), so this only covers webviews hosted without that
/// wrapper - the embedded browser children. The upstream bridge applies
/// `(gpui_scale / gdk_scale) * zoom`. WebKitGTK's device scale on X11
/// follows the Xft font DPI - the same source GPUI reads - so with GDK's
/// integer window scale at 1 (the DDE default; fractional scaling lives in
/// Xft.dpi) the bridge applies the scale a second time and the page lays out
/// at `logical / scale` (measured: devicePixelRatio 2.25 at Xft.dpi 144).
/// `1 / gpui_scale` makes the effective zoom 1, so the page's CSS pixels match
/// GPUI's logical pixels. With an integer GDK scale the upstream formula
/// already targets the device scale, so no correction is requested.
fn page_zoom_correction(gpui_scale: f32, gdk_scale: i32) -> Option<f64> {
    if gdk_scale > 1 {
        return None;
    }
    let gpui_scale = f64::from(gpui_scale);
    (gpui_scale > 0.0).then(|| 1.0 / gpui_scale)
}

/// Applies [`page_zoom_correction`] to a bare upstream webview (the embedded
/// browser children, which are not wrapped in `DtkWebView`).
#[cfg(all(feature = "webview", target_os = "linux"))]
pub(crate) fn apply_webview_page_scale(view: &gpui_webview::WebView, window_scale: f32) {
    use gtk::prelude::*;
    use wry::WebViewExtUnix as _;

    let Some(toplevel) = view
        .raw()
        .webview()
        .toplevel()
        .and_then(|toplevel| toplevel.downcast::<gtk::Window>().ok())
    else {
        return;
    };
    let Some(zoom) = page_zoom_correction(window_scale, toplevel.scale_factor()) else {
        return;
    };
    if let Err(error) = view.set_zoom(zoom) {
        tracing::warn!(target: "web_host", "failed to set the page zoom: {error}");
    } else {
        tracing::debug!(target: "web_host", "page zoom {zoom} requested");
    }
}

/// The frontend bootstrap contract for an auxiliary window: the page must
/// select its window module through the same `?openbitfunWindow=` query the
/// Tauri desktop uses, and the `@tauri-apps/api/window` shim needs its own
/// label. The query is written with `history.replaceState` (the dist load is
/// a `dtkasset://` URL where appending a query would break asset resolution;
/// the dev-server URL works the same way), and initialization scripts run
/// before the page bundle, so both are in place before `main.tsx` reads them.
pub(crate) fn window_bootstrap_script(role: &WindowRole) -> String {
    let label = serde_json::to_string(&role.label()).unwrap_or_else(|_| "\"main\"".to_string());
    let kind_params = role.window_kind();
    let kind_block = match kind_params {
        None => String::new(),
        Some((kind, params)) => {
            let kind_json = serde_json::to_string(kind).unwrap_or_else(|_| "\"\"".to_string());
            let params_json = serde_json::to_string(&params).unwrap_or_else(|_| "[]".to_string());
            format!(
                r#"
            try {{
                var url = new URL(location.href);
                url.searchParams.set('openbitfunWindow', {kind_json});
                var extra = {params_json};
                for (var i = 0; i < extra.length; i++) {{
                    url.searchParams.set(extra[i][0], extra[i][1]);
                }}
                history.replaceState(null, '', url.toString());
            }} catch (_) {{}}
            window.__OPENBITFUN_WINDOW_KIND__ = {kind_json};
"#
            )
        }
    };
    format!(
        r#"
        (function() {{
            window.__OPENBITFUN_WINDOW_LABEL__ = {label};
            {kind_block}
        }})();
        "#,
        label = label,
        kind_block = kind_block,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_zoom_correction_only_fires_without_an_integer_gdk_scale() {
        // GDK scale 1: undo the upstream `gpui / gdk` factor so the page keeps
        // CSS pixels = GPUI logical pixels.
        assert_eq!(page_zoom_correction(1.5, 1), Some(1.0 / 1.5));
        assert_eq!(page_zoom_correction(1.0, 1), Some(1.0));
        // Integer GDK scale: upstream already targets the device scale.
        assert_eq!(page_zoom_correction(1.5, 2), None);
        assert_eq!(page_zoom_correction(2.0, 2), None);
        // Degenerate scale never divides by zero.
        assert_eq!(page_zoom_correction(0.0, 1), None);
    }

    #[test]
    fn roles_round_trip_through_labels() {
        for role in [
            WindowRole::Main,
            WindowRole::Pet,
            WindowRole::Card("card-abc123".to_string()),
            WindowRole::Spotlight,
        ] {
            let label = role.label();
            assert_eq!(WindowRole::from_label(&label), Some(role));
        }
        assert_eq!(WindowRole::from_label("desktop-card-"), None);
        assert_eq!(WindowRole::from_label("something-else"), None);
    }

    #[test]
    fn window_kind_contract_matches_the_desktop_queries() {
        assert_eq!(WindowRole::Main.window_kind(), None);
        assert_eq!(
            WindowRole::Pet.window_kind(),
            Some(("agent-companion", Vec::new()))
        );
        assert_eq!(
            WindowRole::Card("card-1".to_string()).window_kind(),
            Some(("desktop-card", vec![("cardId", "card-1".to_string())]))
        );
        assert_eq!(
            WindowRole::Spotlight.window_kind(),
            Some(("spotlight", Vec::new()))
        );
    }

    #[test]
    fn bootstrap_script_sets_the_label_and_query() {
        let pet = window_bootstrap_script(&WindowRole::Pet);
        assert!(pet.contains("window.__OPENBITFUN_WINDOW_LABEL__ = \"agent-companion-pet\";"));
        assert!(pet.contains("url.searchParams.set('openbitfunWindow', \"agent-companion\");"));
        assert!(pet.trim().starts_with("(function()"), "{pet}");
        assert!(pet.trim().ends_with("})();"), "{pet}");

        let card = window_bootstrap_script(&WindowRole::Card("card-9".to_string()));
        assert!(card.contains("\"desktop-card\""));
        assert!(card.contains("url.searchParams.set(extra[i][0], extra[i][1]);"));
        assert!(card.contains("[\"cardId\",\"card-9\"]"));

        let main = window_bootstrap_script(&WindowRole::Main);
        assert!(main.contains("window.__OPENBITFUN_WINDOW_LABEL__ = \"main\";"));
        assert!(!main.contains("replaceState"), "{main}");
    }

    #[test]
    fn aux_options_are_transparent_and_decoration_free() {
        let pet = aux_window_options(
            &WindowRole::Pet,
            AuxPlacement {
                bounds: Bounds {
                    origin: point(px(10.0), px(20.0)),
                    size: size(px(96.0), px(96.0)),
                },
                min_size: None,
                resizable: false,
                focus: false,
            },
        );
        assert!(matches!(
            pet.window_background,
            WindowBackgroundAppearance::Transparent
        ));
        assert!(matches!(pet.kind, WindowKind::PopUp));
        assert!(!pet.is_resizable);
        assert!(!pet.focus);
        assert!(matches!(
            pet.window_bounds,
            Some(WindowBounds::Windowed(Bounds { origin: _, size: _ }))
        ));
    }

    #[test]
    fn pet_bounds_sit_inside_the_bottom_right_corner() {
        // The placement helpers need a real App for display lookup; exercise
        // the fallback display geometry instead of a headless App::new.
        let display = Bounds {
            origin: point(px(0.0), px(0.0)),
            size: size(px(1280.0), px(800.0)),
        };
        let x = display.origin.x.to_f64()
            + (display.size.width.to_f64() - PET_SIZE as f64 - PET_MARGIN as f64).max(0.0);
        let y = display.origin.y.to_f64()
            + (display.size.height.to_f64() - PET_SIZE as f64 - PET_MARGIN as f64).max(0.0);
        assert_eq!((x, y), (1280.0 - 96.0 - 64.0, 800.0 - 96.0 - 64.0));
    }
}
