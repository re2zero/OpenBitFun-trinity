//! r7-webview T8: host→page window events.
//!
//! The T7 surface answered `window.*` requests; this module pushes the event
//! direction the web-ui adapter subscribes to (`window:resized`, `window:moved`,
//! `window:focus`, `window:scale`, `window:theme` — the gpui-host `window.ts`
//! `onResized`/`onMoved`/`onFocusChanged`/`onScaleChanged`/`onThemeChanged`
//! contracts). Payloads carry the Tauri shapes (physical pixels); the
//! dedup key is physical too, so a pure scale change does not read as a
//! resize.
//!
//! r7 T17: with several windows alive the same event name would carry every
//! window's bounds to every page, so auxiliary faces append their label
//! (`window:resized:agent-companion-pet`); the main face keeps the plain
//! names and the `window.ts` shim derives the same suffix from its own label.

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::{Context, Entity, Pixels, Size, Subscription, Window, WindowBounds};
use serde_json::{json, Value};

use dtk_gpui::webview::DtkWebView;

use super::ipc;
use super::WebFace;

/// The web events a bounds change carries. `last` is `None` on the first
/// observation (the page reads initial facts through `window.*` requests).
fn bounds_pushes(
    last: Option<((f64, f64), (f64, f64))>,
    size: (f64, f64),
    origin: (f64, f64),
) -> Vec<(&'static str, Value)> {
    let mut pushes = Vec::new();
    if let Some((last_size, last_origin)) = last {
        if size != last_size {
            pushes.push((
                "window:resized",
                json!({ "width": size.0, "height": size.1 }),
            ));
        }
        if origin != last_origin {
            pushes.push(("window:moved", json!({ "x": origin.0, "y": origin.1 })));
        }
    }
    pushes
}

/// The scale/theme events an appearance or display change carries, keyed on
/// (scale factor, dark mode) in physical terms.
fn appearance_pushes(
    last: Option<(f64, bool)>,
    scale: f64,
    dark: bool,
    size: (f64, f64),
) -> Vec<(&'static str, Value)> {
    let mut pushes = Vec::new();
    if let Some((last_scale, last_dark)) = last {
        if scale != last_scale {
            pushes.push((
                "window:scale",
                json!({
                    "scaleFactor": scale,
                    "size": { "width": size.0, "height": size.1 },
                }),
            ));
        }
        if dark != last_dark {
            pushes.push(("window:theme", json!(if dark { "dark" } else { "light" })));
        }
    }
    pushes
}

/// Dispatch one event into the page if the face subscribed to it.
pub(crate) fn dispatch_to_face(
    web: Option<&Entity<DtkWebView>>,
    name: &str,
    payload: &Value,
    cx: &gpui_kit::App,
) {
    let Some(web) = web else {
        return;
    };
    if !ipc::is_subscribed(name) {
        return;
    }
    web.read(cx).dispatch_event(name, payload, cx);
}

/// Logical GPUI bounds → the physical-pixel dedup key.
fn bounds_key(bounds: WindowBounds, scale_factor: f32) -> ((f64, f64), (f64, f64)) {
    let (origin, size) = match bounds {
        WindowBounds::Windowed(bounds)
        | WindowBounds::Maximized(bounds)
        | WindowBounds::Fullscreen(bounds) => (bounds.origin, bounds.size),
    };
    (
        (
            size.width.to_f64() * scale_factor as f64,
            size.height.to_f64() * scale_factor as f64,
        ),
        (
            origin.x.to_f64() * scale_factor as f64,
            origin.y.to_f64() * scale_factor as f64,
        ),
    )
}

/// Observe the face window and push every subscribed event into the page.
/// The returned subscriptions live with the face entity.
pub(crate) fn install(
    web: &Entity<DtkWebView>,
    label: &str,
    window: &mut Window,
    cx: &mut Context<WebFace>,
) -> Vec<Subscription> {
    let mut subscriptions = Vec::new();
    let scoped = |name: &str| -> String {
        if label == super::windows::MAIN_LABEL {
            name.to_string()
        } else {
            format!("{name}:{label}")
        }
    };
    let resize_event = scoped("window:resized");
    let moved_event = scoped("window:moved");
    let focus_event = scoped("window:focus");
    let scale_event = scoped("window:scale");
    let theme_event = scoped("window:theme");

    // Resize + move share one bounds observer, deduped per axis.
    let last_bounds = std::cell::Cell::new(None::<((f64, f64), (f64, f64))>);
    subscriptions.push(cx.observe_window_bounds(window, move |this, window, cx| {
        let scale_factor = window.scale_factor();
        let key = bounds_key(window.window_bounds(), scale_factor);
        let web = this.web.clone();
        for (name, payload) in bounds_pushes(last_bounds.get(), key.0, key.1) {
            let event = if name == "window:resized" {
                &resize_event
            } else {
                &moved_event
            };
            dispatch_to_face(web.as_ref(), event, &payload, cx);
        }
        last_bounds.set(Some(key));
    }));

    // Activation drives the focus contract (activate → focused=true).
    subscriptions.push(
        cx.observe_window_activation(window, move |this, window, cx| {
            let web = this.web.clone();
            dispatch_to_face(
                web.as_ref(),
                &focus_event,
                &json!({ "focused": window.is_window_active() }),
                cx,
            );
        }),
    );

    // Appearance (system theme/scale) and display (cross-monitor moves) both
    // run the same diff through one shared baseline (Rc so the closure is
    // clonable); whichever fires first updates it.
    let last_appearance: std::rc::Rc<std::cell::Cell<Option<(f64, bool)>>> = Default::default();
    let appearance_diff = {
        let last_appearance = last_appearance.clone();
        let web = web.clone();
        move |window: &mut Window, cx: &mut gpui_kit::App| {
            let scale = window.scale_factor() as f64;
            let dark = cx.theme().mode.is_dark();
            let physical = physical_size_tuple(window.viewport_size(), window.scale_factor());
            for (name, payload) in appearance_pushes(last_appearance.get(), scale, dark, physical) {
                let event = if name == "window:scale" {
                    &scale_event
                } else {
                    &theme_event
                };
                dispatch_to_face(Some(&web), event, &payload, cx);
            }
            last_appearance.set(Some((scale, dark)));
        }
    };
    subscriptions.push(window.observe_window_appearance(appearance_diff.clone()));
    subscriptions.push(window.observe_window_display(appearance_diff));

    subscriptions
}

/// Physical-pixel tuple of a logical viewport (the dedup/payload unit).
fn physical_size_tuple(size: Size<Pixels>, scale_factor: f32) -> (f64, f64) {
    (
        size.width.to_f64() * scale_factor as f64,
        size.height.to_f64() * scale_factor as f64,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_bounds_observation_pushes_nothing() {
        assert!(bounds_pushes(None, (1180.0, 760.0), (0.0, 0.0)).is_empty());
    }

    #[test]
    fn resize_and_move_are_deduped_per_axis() {
        let last = Some(((1180.0, 760.0), (100.0, 50.0)));
        // Same bounds: no events.
        assert!(bounds_pushes(last, (1180.0, 760.0), (100.0, 50.0)).is_empty());
        // Resize only.
        let pushes = bounds_pushes(last, (1400.0, 760.0), (100.0, 50.0));
        assert_eq!(pushes.len(), 1);
        assert_eq!(pushes[0].0, "window:resized");
        assert_eq!(pushes[0].1["width"], 1400.0);
        // Move only.
        let pushes = bounds_pushes(last, (1180.0, 760.0), (120.0, 50.0));
        assert_eq!(pushes.len(), 1);
        assert_eq!(pushes[0].0, "window:moved");
        assert_eq!(pushes[0].1["x"], 120.0);
        // Both.
        assert_eq!(bounds_pushes(last, (1400.0, 760.0), (120.0, 50.0)).len(), 2);
    }

    #[test]
    fn appearance_diffs_are_keyed_on_scale_and_mode() {
        assert!(appearance_pushes(None, 1.25, false, (1475.0, 950.0)).is_empty());
        // Theme flip only.
        let pushes = appearance_pushes(Some((1.25, false)), 1.25, true, (1475.0, 950.0));
        assert_eq!(pushes.len(), 1);
        assert_eq!(pushes[0].0, "window:theme");
        assert_eq!(pushes[0].1, json!("dark"));
        // Scale change only.
        let pushes = appearance_pushes(Some((1.0, true)), 2.0, true, (2360.0, 1520.0));
        assert_eq!(pushes.len(), 1);
        assert_eq!(pushes[0].0, "window:scale");
        assert_eq!(pushes[0].1["scaleFactor"], 2.0);
        assert_eq!(pushes[0].1["size"]["width"], 2360.0);
    }

    #[test]
    fn bounds_key_scales_to_physical_pixels() {
        use gpui_kit::{point, px, size};
        let bounds = WindowBounds::Windowed(gpui_kit::Bounds {
            origin: point(px(80.0), px(40.0)),
            size: size(px(1180.0), px(760.0)),
        });
        let (size, origin) = bounds_key(bounds, 2.0);
        assert_eq!(size, (2360.0, 1520.0));
        assert_eq!(origin, (160.0, 80.0));
    }
}
