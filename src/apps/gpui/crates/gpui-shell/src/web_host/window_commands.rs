//! r7-webview T17: the host window commands.
//!
//! The desktop's multi-window commands are thin projections over the Tauri
//! window API; this module is their GPUI-side body. It owns the product
//! window commands that do not belong to a neutral command domain:
//!
//! - the Agent companion pet (`show_/hide_/resize_agent_companion_desktop_pet`)
//!   backed by the floating aux window in [`super::windows`];
//! - `show_main_window` / `toggle_main_window_fullscreen` against the main
//!   face;
//! - the spotlight quick window (r7 only — the Tauri desktop keeps its global
//!   search inside the main window).
//!
//! Desktop cards live in [`super::desktop_cards`] (store + window surface).
//! Every command answers `None` on a real failure so the bridge takes its
//! visible error path; a command on a window that is not open keeps the
//! desktop's tolerate-and-return contract.

use gpui_kit::App;
use serde_json::{json, Value};

use super::windows::{self, AuxPlacement, WindowRole};

gpui_kit::actions!(openbitfun_web_host, [ToggleSpotlight]);

/// Desktop `resize_agent_companion_desktop_pet` payload: top-level fields (the
/// Tauri command signature) or a wrapped `request` object.
fn size_field(args: &Value, key: &str) -> Option<f32> {
    let request = args.get("request").unwrap_or(args);
    request
        .get(key)
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite())
        .map(|value| value as f32)
}

fn show_pet(cx: &mut App) -> Result<Value, String> {
    windows::open(WindowRole::Pet, AuxPlacement::for_pet(cx), cx)?;
    Ok(Value::Null)
}

fn resize_pet(args: &Value, cx: &mut App) -> Result<Value, String> {
    let width =
        size_field(args, "width").ok_or("resize_agent_companion_desktop_pet: missing width")?;
    let height =
        size_field(args, "height").ok_or("resize_agent_companion_desktop_pet: missing height")?;
    // The desktop tolerates a missing window (the page races the hide path);
    // keep that contract.
    windows::resize(windows::PET_LABEL, width, height, cx);
    Ok(Value::Null)
}

fn show_main(cx: &mut App) -> Result<Value, String> {
    if !windows::is_live(windows::MAIN_LABEL) {
        return Err("show_main_window: the main window is not open".to_string());
    }
    // Same path as the tray restore: it also maps a withdrawn (tray-hidden)
    // window back.
    windows::show_main_window(cx);
    Ok(Value::Null)
}

fn toggle_main_fullscreen(cx: &mut App) -> Result<Value, String> {
    windows::with_window(windows::MAIN_LABEL, cx, |window, _| {
        window.toggle_fullscreen();
    })
    .ok_or_else(|| "toggle_main_window_fullscreen: the main window is not open".to_string())?;
    Ok(Value::Null)
}

/// Open (or focus) the spotlight window. The web surface renders the shared
/// global-search content; result activation is forwarded to the main window
/// (the spotlight page has no product stores of its own).
pub(crate) fn open_spotlight(cx: &mut App) -> Result<Value, String> {
    windows::open(WindowRole::Spotlight, AuxPlacement::for_spotlight(cx), cx)?;
    Ok(Value::Null)
}

pub(crate) fn close_spotlight(cx: &mut App) -> bool {
    windows::close(windows::SPOTLIGHT_LABEL, cx)
}

pub(crate) fn toggle_spotlight(cx: &mut App) {
    if windows::is_visible(windows::SPOTLIGHT_LABEL) {
        close_spotlight(cx);
        return;
    }
    if let Err(error) = open_spotlight(cx) {
        tracing::warn!(target: "web_host", "spotlight window failed to open: {error}");
    }
}

/// Host window commands. `None` = not a window command; `Some(Err)` = handled
/// failure (logged by the caller and answered through the bridge error path).
pub(crate) fn dispatch(cmd: &str, args: &Value, cx: &mut App) -> Option<Result<Value, String>> {
    match cmd {
        "show_agent_companion_desktop_pet" => Some(show_pet(cx)),
        "hide_agent_companion_desktop_pet" => {
            // Destroying (not hiding) the pet matches the desktop: the next
            // show rebuilds it, and the page always starts from fresh state.
            windows::close(windows::PET_LABEL, cx);
            Some(Ok(Value::Null))
        }
        "resize_agent_companion_desktop_pet" => Some(resize_pet(args, cx)),
        "show_main_window" => Some(show_main(cx)),
        "toggle_main_window_fullscreen" => Some(toggle_main_fullscreen(cx)),
        // r7-only host surface: the spotlight window is not a Tauri desktop
        // command (the desktop keeps its search in-window), so it is named as
        // a host capability rather than reusing a registry row. The page
        // shortcut calls the toggle because the GPUI window never sees the
        // keystroke while the webview holds keyboard focus.
        "web_host_open_spotlight" => Some(open_spotlight(cx)),
        "web_host_close_spotlight" => {
            close_spotlight(cx);
            Some(Ok(Value::Null))
        }
        "web_host_toggle_spotlight" => {
            toggle_spotlight(cx);
            Some(Ok(Value::Null))
        }
        "get_app_state" => Some(Ok(json!({
            "status": { "isInitialized": true, "hasError": false },
            "version": env!("CARGO_PKG_VERSION"),
            "uptime": 1
        }))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_fields_accept_wrapped_and_bare_payloads() {
        assert_eq!(
            size_field(&json!({ "width": 120.0, "height": 90.0 }), "width"),
            Some(120.0)
        );
        assert_eq!(
            size_field(
                &json!({ "request": { "width": 140.0, "height": 100.0 } }),
                "height"
            ),
            Some(100.0)
        );
        assert_eq!(size_field(&json!({ "width": "120" }), "width"), None);
        assert_eq!(size_field(&Value::Null, "width"), None);
    }
}
