//! r7-webview T7: the window bridge between the web face IPC surface and the
//! real GPUI window — DPI, bounds, monitor facts and window controls.
//!
//! The IPC hook runs with `&mut App`, so the face stores its
//! [`AnyWindowHandle`] at mount and every `window.*` request routes through
//! [`with_window`]. Pixels in GPUI are logical; the frontend contract (Tauri
//! shape) is physical, so every fact crosses the boundary scaled.

use std::sync::RwLock;

use gpui_kit::{AnyWindowHandle, App, Pixels, Point, ResizeEdge, Size, Window};
use serde_json::{json, Value};

/// The web face's main window. Stored at mount, before the webview bridge can
/// deliver any request.
fn web_window() -> &'static RwLock<Option<AnyWindowHandle>> {
    static WEB_WINDOW: std::sync::OnceLock<RwLock<Option<AnyWindowHandle>>> =
        std::sync::OnceLock::new();
    WEB_WINDOW.get_or_init(|| RwLock::new(None))
}

pub(crate) fn store_window_handle(window: &Window) {
    if let Ok(mut guard) = web_window().write() {
        *guard = Some(window.window_handle());
    }
}

/// Runs `f` with the face window; `None` means the window is gone (closed) or
/// not mounted yet — the bridge answers the visible error path. The root view
/// argument is swallowed; the IPC surface only needs the window and app.
pub(crate) fn with_window<R>(
    cx: &mut App,
    f: impl FnOnce(&mut Window, &mut App) -> R,
) -> Option<R> {
    let handle = web_window().read().ok().and_then(|guard| *guard)?;
    handle.update(cx, |_view, window, cx| f(window, cx)).ok()
}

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
pub(crate) fn close_requested(window: &Window, cx: &App) {
    if crate::shell::close_button_quits() {
        // The web face owns no terminal PTYs yet (the native terminal dock is
        // retired with the native pages and returns in r7 T13 through the
        // migrated terminal domain), so the quit path is direct instead of
        // going through the shell's pump.
        gpui_host::diagnostics::mark_clean_shutdown("web_face_close");
        cx.quit();
    } else {
        window.minimize_window();
    }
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
