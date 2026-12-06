//! r7-webview T7: the window bridge between the web face IPC surface and the
//! real GPUI window — DPI, bounds, monitor facts and window controls.
//!
//! r7 T17 moved the window-handle lookup to the multi-window registry
//! ([`super::windows`]): every face registers its own handle under its label,
//! so `window.*` requests resolve against the requesting window instead of a
//! process-wide "main" handle. This module keeps the pure conversions and the
//! main-window close semantics.
//!
//! Pixels in GPUI are logical; the frontend contract (Tauri shape) is
//! physical, so every fact crosses the boundary scaled.

use gpui_kit::{App, Pixels, Point, ResizeEdge, Size, Window};
use serde_json::{json, Value};

/// GPUI logical size → Tauri physical pixels.
pub(crate) fn physical_size(size: Size<Pixels>, scale_factor: f32) -> Value {
    json!({
        "width": (size.width.to_f64() * scale_factor as f64).round(),
        "height": (size.height.to_f64() * scale_factor as f64).round(),
    })
}

/// GPUI logical point → Tauri physical pixels.
pub(crate) fn physical_point(point: Point<Pixels>, scale_factor: f32) -> Value {
    json!({
        "x": (point.x.to_f64() * scale_factor as f64).round(),
        "y": (point.y.to_f64() * scale_factor as f64).round(),
    })
}

/// Frontend `startResizeDragging(direction)` → GPUI [`ResizeEdge`].
pub(crate) fn resize_edge(direction: Option<&str>) -> ResizeEdge {
    match direction
        .unwrap_or("east")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "north" => ResizeEdge::Top,
        "northeast" => ResizeEdge::TopRight,
        "east" => ResizeEdge::Right,
        "southeast" => ResizeEdge::BottomRight,
        "south" => ResizeEdge::Bottom,
        "southwest" => ResizeEdge::BottomLeft,
        "west" => ResizeEdge::Left,
        "northwest" => ResizeEdge::TopLeft,
        _ => ResizeEdge::Right,
    }
}

/// What the host should do when the page asks to close the window: the shell
/// mirrors the shared close-button setting, so the face follows it too.
///
/// r7 T17: when auxiliary webview windows (pet/cards/spotlight) are alive, they
/// are closed first and the quit is deferred one foreground turn. Destroying a
/// foreign GTK webview window in the same turn as the main X window made GTK
/// `ConfigureWindow` a destroyed window (fatal `BadWindow`); giving the aux
/// teardown its own turn keeps the quit path clean.
pub(crate) fn close_requested(window: &mut Window, cx: &mut App) {
    if crate::shell::close_button_quits() {
        // r7 T13: the web face owns local PTYs now. Best-effort shutdown on the
        // process runtime before the quit; the deferred foreground turn below
        // also covers the aux-window teardown (r7 T17).
        shutdown_host_terminals();
        let _ = super::windows::close_aux_windows(cx);
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(120))
                .await;
            cx.update(|cx| {
                gpui_host::diagnostics::mark_clean_shutdown("web_face_close");
                cx.quit();
            });
        })
        .detach();
    } else {
        // r8 close-to-tray: hide the window (webview + shrink, the T17 model)
        // and keep the process running; the tray icon restores it. A taskbar
        // minimize is not tray behavior — the desktop hides the window here
        // too (desktop parity for `minimize_to_tray`, the shared default).
        super::windows::hide_main_window(window, cx);
    }
}

/// Unconditional quit for host-owned triggers (tray "quit"): PTYs shut down,
/// auxiliary windows close, and the process leaves on its own foreground
/// turn. The close-button preference only governs the window control, not an
/// explicit quit request.
pub(crate) fn quit_now(cx: &mut App) {
    shutdown_host_terminals();
    let _ = super::windows::close_aux_windows(cx);
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(std::time::Duration::from_millis(120))
            .await;
        cx.update(|cx| {
            gpui_host::diagnostics::mark_clean_shutdown("tray_quit");
            cx.quit();
        });
    })
    .detach();
}

/// Stop every PTY this host owns before the process leaves. A missing command
/// context or runtime means no terminal was ever initialized, so there is
/// nothing to stop.
fn shutdown_host_terminals() {
    let Some(context) = super::commands::context() else {
        return;
    };
    let Some(handle) = crate::runtime::runtime_handle() else {
        return;
    };
    let terminal = context.terminal.clone();
    handle.tokio_handle().spawn(async move {
        if let Err(error) =
            openbitfun_product_commands::commands::terminal::terminal_shutdown_all(&terminal).await
        {
            tracing::warn!("Failed to shut down terminal sessions on web-face quit: {error}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{point, px, size};

    #[test]
    fn physical_scaling_rounds_half_away() {
        let size = size(px(1180.4), px(760.6));
        let value = physical_size(size, 1.25);
        assert_eq!(value["width"], json!(1475.5_f64.round()));
        assert_eq!(value["height"], json!(950.75_f64.round()));
    }

    #[test]
    fn physical_points_scale_both_axes() {
        let value = physical_point(point(px(80.0), px(80.0)), 2.0);
        assert_eq!(value["x"], json!(160.0));
        assert_eq!(value["y"], json!(160.0));
    }

    #[test]
    fn resize_edges_map_from_frontend_directions() {
        assert!(matches!(resize_edge(None), ResizeEdge::Right));
        assert!(matches!(resize_edge(Some("north")), ResizeEdge::Top));
        // The wire values are Tauri's PascalCase ResizeDirection.
        assert!(matches!(
            resize_edge(Some("SouthWest")),
            ResizeEdge::BottomLeft
        ));
        assert!(matches!(resize_edge(Some("East")), ResizeEdge::Right));
        // Unknown directions fall back to the Tauri default (east).
        assert!(matches!(resize_edge(Some("diagonal")), ResizeEdge::Right));
    }
}
