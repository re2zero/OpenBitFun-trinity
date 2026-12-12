//! The host clipboard commands the web-ui paste path needs.
//!
//! WebKitGTK delivers pasted OS clipboard content with empty `DataTransfer`
//! items, so the page can never see a pasted image or file by itself; the
//! Tauri desktop answers `get_clipboard_image` / `get_clipboard_files` from the
//! host and the GPUI web host serves the same wire contract:
//!
//! - `get_clipboard_image` -> `{base64, mimeType}` (PNG, both `null` when the
//!   clipboard holds no image).
//! - `get_clipboard_files` -> `{files, isCut}` (UTF-8 paths of the clipboard's
//!   file list).
//!
//! The clipboard is read with `arboard` on a short-lived worker thread while
//! the IPC hook waits on the result with a timeout. GTK's synchronous
//! clipboard read pumps a nested main loop, which would re-enter the GPUI
//! update the hook is already running inside; arboard talks to the display
//! server on its own connection, so the main thread never runs foreign event
//! loops.
//!
//! `write_clipboard_image` stays unsupported here: the desktop receives the
//! PNG as the raw IPC body, and the dtk bridge only carries JSON params, so
//! the page-side write path keeps using its own clipboard API.

use std::sync::mpsc;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use serde_json::{json, Value};

/// The desktop's clipboard read timeout (`clipboard_file_api.rs`): a clipboard
/// owner that never answers must not stall the paste path indefinitely.
const READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Dispatch one clipboard command. `None` means "not a clipboard command" and
/// leaves the caller's own table in charge.
pub(crate) fn dispatch(cmd: &str) -> Option<Result<Value, String>> {
    match cmd {
        "get_clipboard_image" => Some(read_image()),
        "get_clipboard_files" => Some(read_files()),
        _ => None,
    }
}

/// Runs one clipboard read on a worker thread and waits for it with the
/// timeout. arboard opens its own display connection there, so the caller
/// thread runs no nested event loop.
fn with_worker<T: Send + 'static>(
    read: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let (sender, receiver) = mpsc::channel();
    std::thread::Builder::new()
        .name("clipboard-read".to_string())
        .spawn(move || {
            let _ = sender.send(read());
        })
        .map_err(|error| format!("clipboard_read_spawn_failed: {error}"))?;
    receiver
        .recv_timeout(READ_TIMEOUT)
        .map_err(|_| "clipboard_read_timeout".to_string())?
}

fn open_clipboard() -> Result<arboard::Clipboard, String> {
    arboard::Clipboard::new().map_err(|error| format!("clipboard_unavailable: {error}"))
}

fn read_image() -> Result<Value, String> {
    let png = with_worker(|| {
        let mut clipboard = open_clipboard()?;
        match clipboard.get_image() {
            Ok(image) => encode_png(&image).map(Some),
            Err(arboard::Error::ContentNotAvailable) => Ok(None),
            Err(error) => Err(format!("clipboard_image_read_failed: {error}")),
        }
    })?;
    Ok(match png {
        Some(png) => json!({ "base64": BASE64.encode(png), "mimeType": "image/png" }),
        None => json!({ "base64": Value::Null, "mimeType": Value::Null }),
    })
}

fn read_files() -> Result<Value, String> {
    let files = with_worker(|| {
        let mut clipboard = open_clipboard()?;
        match clipboard.get().file_list() {
            Ok(paths) => Ok(paths),
            Err(arboard::Error::ContentNotAvailable) => Ok(Vec::new()),
            Err(error) => Err(format!("clipboard_files_read_failed: {error}")),
        }
    })?;
    Ok(json!({
        "files": files
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect::<Vec<_>>(),
        "isCut": false,
    }))
}

/// RGBA clipboard pixels -> PNG. The desktop re-encodes through GTK so one
/// payload format crosses the bridge; here the pixels come from arboard and
/// are encoded with the `image` crate.
fn encode_png(image: &arboard::ImageData<'_>) -> Result<Vec<u8>, String> {
    let width = u32::try_from(image.width)
        .map_err(|_| "clipboard image width does not fit in u32".to_string())?;
    let height = u32::try_from(image.height)
        .map_err(|_| "clipboard image height does not fit in u32".to_string())?;
    let buffer = image::RgbaImage::from_raw(width, height, image.bytes.clone().into_owned())
        .ok_or_else(|| "clipboard image dimensions do not match its bytes".to_string())?;
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(buffer)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|error| format!("clipboard image encode failed: {error}"))?;
    Ok(png)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgba(width: usize, height: usize, bytes: Vec<u8>) -> arboard::ImageData<'static> {
        arboard::ImageData {
            width,
            height,
            bytes: bytes.into(),
        }
    }

    #[test]
    fn png_encoding_round_trips_rgba_pixels() {
        let image = rgba(2, 1, vec![255, 0, 0, 255, 0, 255, 0, 128]);
        let png = encode_png(&image).unwrap();
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G']), "PNG magic");
        let decoded = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!(decoded.dimensions(), (2, 1));
        assert_eq!(decoded.get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(decoded.get_pixel(1, 0).0, [0, 255, 0, 128]);
    }

    #[test]
    fn mismatched_dimensions_take_the_error_path() {
        let image = rgba(3, 2, vec![0; 8]);
        assert!(encode_png(&image).is_err());
    }

    #[test]
    fn dispatch_claims_only_the_clipboard_reads() {
        assert!(dispatch("get_clipboard_image").is_some());
        assert!(dispatch("get_clipboard_files").is_some());
        // The write needs the raw IPC body and stays with the page clipboard.
        assert!(dispatch("write_clipboard_image").is_none());
        assert!(dispatch("plugin:clipboard|readText").is_none());
    }

    #[test]
    fn image_round_trips_through_the_real_clipboard_when_a_display_exists() {
        if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return; // Headless CI: the clipboard bridge needs a display server.
        }
        // The writer owns the selection, so it must outlive the read.
        let mut writer = match arboard::Clipboard::new() {
            Ok(clipboard) => clipboard,
            Err(_) => return,
        };
        let pixel = [10, 20, 30, 255];
        if writer.set_image(rgba(1, 1, pixel.to_vec())).is_err() {
            return;
        }
        let answer = read_image().unwrap();
        assert_eq!(answer["mimeType"], "image/png");
        let png = BASE64.decode(answer["base64"].as_str().unwrap()).unwrap();
        let decoded = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!(decoded.get_pixel(0, 0).0, pixel);
    }
}
