//! r7-webview T11: the host plugin seams — dialog, fs, opener, clipboard and
//! notification, implemented against the real GPUI/Linux platform APIs.
//!
//! The web-ui bundle imports `@tauri-apps/plugin-*`; the vite host build
//! aliases every specifier to `src/web-ui/src/platform/gpui-host/`, whose
//! shims speak the same `invoke` wire as the Tauri desktop. This module is
//! the host half of that wire:
//!
//! - **dialog** (`plugin:dialog|open` / `save`): real portal dialogs through
//!   `App::prompt_for_paths` / `App::prompt_for_new_path` (ashpd, the same
//!   XDG portal surface the Tauri desktop reaches through rfd). The IPC hook
//!   is synchronous, so the request starts the prompt and answers an ack; the
//!   outcome arrives later as the `host:dialog-result` event carrying the
//!   shim's correlation token (`{token, result}` / `{token, error}`).
//!   `message` / `ask` / `confirm` are rendered by the shim itself (the page
//!   covers every GPUI pixel, so a window-level GPUI prompt would be
//!   invisible); the host only keeps a defensive answer for direct callers.
//! - **fs** (`plugin:fs|*`): real file IO with an `{ok, value|error}`
//!   envelope, so the shim can reject with the actual OS error instead of
//!   the bridge's fixed `unhandled by host hook` text. Binary payloads cross
//!   as base64 (the shim's contract).
//! - **opener**: `open_url` / `open_with_system` / `reveal_path` from the
//!   platform (XDG portal / xdg-open).
//! - **clipboard**: the platform clipboard (`read_from_clipboard` /
//!   `write_to_clipboard`), text entries only — the shim's contract.
//! - **notification**: `show_system_notification` (notify-rust over the XDG
//!   notifications D-Bus interface on a background thread). Linux has no
//!   permission gate, so `requestPermission` answers `granted`.
//!
//! Everything here runs on the GPUI main thread inside the IPC hook; the
//! dialog completion is the only asynchronous part.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use gpui_kit::{
    App, ClipboardItem, PathPromptOptions, SharedString, SystemNotification,
    SystemNotificationAction,
};
use serde_json::{json, Value};

use super::event_pump;

/// The page-side correlation event for [`plugin:dialog|open`] /
/// [`plugin:dialog|save`]. Payload: `{token, result}` or `{token, error}`.
pub(crate) const DIALOG_RESULT_EVENT: &str = "host:dialog-result";

/// Dispatch one plugin-seam command. `None` means "not a seam command" and
/// leaves the caller's own table in charge.
pub(crate) fn dispatch(cmd: &str, args: &Value, cx: &mut App) -> Option<Value> {
    match cmd {
        "plugin:dialog|open" => Some(dialog_request(DialogKind::Open, args, cx)),
        "plugin:dialog|save" => Some(dialog_request(DialogKind::Save, args, cx)),
        // The shim renders these inside the page; a direct caller gets the
        // neutral answer instead of a silently dead promise.
        "plugin:dialog|ask" | "plugin:dialog|confirm" => {
            tracing::debug!(target: "web_host", "{cmd} -> false (page-side dialog)");
            Some(json!(false))
        }
        "plugin:dialog|message" => {
            tracing::debug!(target: "web_host", "{cmd} -> null (page-side dialog)");
            Some(Value::Null)
        }
        "plugin:fs|readTextFile" => Some(fs_read_text_file(args)),
        "plugin:fs|readFile" => Some(fs_read_file(args)),
        "plugin:fs|writeTextFile" => Some(fs_write_text_file(args)),
        "plugin:fs|writeFile" => Some(fs_write_file(args)),
        "plugin:fs|mkdir" => Some(fs_mkdir(args)),
        "plugin:fs|remove" => Some(fs_remove(args)),
        "plugin:fs|rename" => Some(fs_rename(args)),
        "plugin:fs|exists" => Some(fs_exists(args)),
        "plugin:fs|readDir" => Some(fs_read_dir(args)),
        "plugin:opener|openUrl" => {
            let url = string_arg(args, "url");
            if url.is_empty() {
                tracing::warn!(target: "web_host", "plugin:opener|openUrl without a url");
            } else {
                cx.open_url(&url);
            }
            Some(Value::Null)
        }
        "plugin:opener|openPath" => {
            let path = string_arg(args, "path");
            if path.is_empty() {
                tracing::warn!(target: "web_host", "plugin:opener|openPath without a path");
            } else {
                cx.open_with_system(Path::new(&path));
            }
            Some(Value::Null)
        }
        "plugin:opener|revealItemInDir" => {
            let path = string_arg(args, "path");
            if path.is_empty() {
                tracing::warn!(target: "web_host", "plugin:opener|revealItemInDir without a path");
            } else {
                cx.reveal_path(Path::new(&path));
            }
            Some(Value::Null)
        }
        "plugin:clipboard|readText" => {
            let text = cx
                .read_from_clipboard()
                .and_then(|item| item.text())
                .unwrap_or_default();
            Some(json!(text))
        }
        "plugin:clipboard|writeText" => {
            let text = string_arg(args, "text");
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            Some(Value::Null)
        }
        "plugin:notification|send" => {
            show_notification(args, cx);
            Some(Value::Null)
        }
        "plugin:notification|requestPermission" => Some(json!("granted")),
        "plugin:log|log" => {
            let level = string_arg(args, "level");
            let message = string_arg(args, "message");
            match level.as_str() {
                "error" => tracing::error!(target: "web_ui", "{message}"),
                "warn" => tracing::warn!(target: "web_ui", "{message}"),
                "debug" => tracing::debug!(target: "web_ui", "{message}"),
                "trace" => tracing::trace!(target: "web_ui", "{message}"),
                _ => tracing::info!(target: "web_ui", "{message}"),
            }
            Some(Value::Null)
        }
        // Desktop command parity (`SystemAPI::sendSystemNotification`).
        "send_system_notification" => {
            let request = args.get("request").unwrap_or(args);
            show_notification(request, cx);
            Some(Value::Null)
        }
        _ => None,
    }
}

fn string_arg(args: &Value, key: &str) -> String {
    args.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

// ---------------------------------------------------------------------------
// dialog
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum DialogKind {
    Open,
    Save,
}

/// Start a portal dialog and answer an ack; the outcome is pushed later as
/// [`DIALOG_RESULT_EVENT`]. The shim subscribes before it posts the request,
/// so the reply can never race the listener.
fn dialog_request(kind: DialogKind, args: &Value, cx: &mut App) -> Value {
    let token = string_arg(args, "token");
    if token.is_empty() {
        tracing::warn!(target: "web_host", "dialog request without a correlation token");
        return Value::Null;
    }
    let options = args.get("options").cloned().unwrap_or(Value::Null);
    match kind {
        DialogKind::Open => {
            let multiple = options
                .get("multiple")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let directory = options
                .get("directory")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let title = options
                .get("title")
                .and_then(Value::as_str)
                .map(str::to_string);
            if options.get("filters").is_some() {
                tracing::debug!(
                    target: "web_host",
                    "dialog filters are not carried by the XDG portal API; ignored"
                );
            }
            let receiver = cx.prompt_for_paths(PathPromptOptions {
                files: !directory,
                directories: directory,
                multiple,
                prompt: title.map(SharedString::from),
            });
            cx.spawn(async move |_cx| {
                let outcome = match receiver.await {
                    Ok(Ok(paths)) => open_result_value(paths.as_deref(), multiple),
                    Ok(Err(error)) => Err(format!("dialog failed: {error}")),
                    Err(error) => Err(format!("dialog channel dropped: {error}")),
                };
                publish_dialog_result(&token, outcome);
            })
            .detach();
        }
        DialogKind::Save => {
            let default_path = options
                .get("defaultPath")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty());
            let (directory, suggested_name) = save_prompt_parts(default_path);
            let receiver = cx.prompt_for_new_path(&directory, suggested_name.as_deref());
            cx.spawn(async move |_cx| {
                let outcome = match receiver.await {
                    Ok(Ok(path)) => Ok(path
                        .map(|path| json!(path.to_string_lossy().into_owned()))
                        .unwrap_or(Value::Null)),
                    Ok(Err(error)) => Err(format!("dialog failed: {error}")),
                    Err(error) => Err(format!("dialog channel dropped: {error}")),
                };
                publish_dialog_result(&token, outcome);
            })
            .detach();
        }
    }
    // Ack: the shim resolves on the event, not on this reply.
    json!({ "pending": true })
}

fn publish_dialog_result(token: &str, outcome: Result<Value, String>) {
    let payload = dialog_reply_payload(token, outcome);
    if !event_pump::push_frontend_event(DIALOG_RESULT_EVENT, payload) {
        tracing::warn!(
            target: "web_host",
            "dialog finished before the web face installed its event hop; result dropped"
        );
    }
}

/// The shim's reply contract: `{token, result}` or `{token, error}`.
fn dialog_reply_payload(token: &str, outcome: Result<Value, String>) -> Value {
    match outcome {
        Ok(result) => json!({ "token": token, "result": result }),
        Err(error) => json!({ "token": token, "error": error }),
    }
}

/// Tauri `open()` reply shape: one path for a single pick, an array when
/// `multiple`, `null` on cancel.
fn open_result_value(paths: Option<&[PathBuf]>, multiple: bool) -> Result<Value, String> {
    let Some(paths) = paths else {
        return Ok(Value::Null);
    };
    if paths.is_empty() {
        return Ok(Value::Null);
    }
    let list: Vec<String> = paths
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    if multiple {
        Ok(json!(list))
    } else {
        Ok(json!(list[0]))
    }
}

/// Split the shim's `defaultPath` into the save prompt's (directory,
/// suggested name). A bare file name opens in the home directory; a full
/// path opens in its parent when that parent exists.
fn save_prompt_parts(default_path: Option<&str>) -> (PathBuf, Option<String>) {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"));
    let Some(raw) = default_path else {
        return (home, None);
    };
    let path = PathBuf::from(raw);
    if path.is_dir() {
        return (path, None);
    }
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned());
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty() && parent.is_dir())
        .map(Path::to_path_buf)
        .unwrap_or(home);
    (directory, name)
}

// ---------------------------------------------------------------------------
// fs
// ---------------------------------------------------------------------------

fn fs_ok(value: Value) -> Value {
    json!({ "ok": true, "value": value })
}

fn fs_error(error: impl ToString) -> Value {
    json!({ "ok": false, "error": error.to_string() })
}

fn fs_envelope(result: std::io::Result<Value>) -> Value {
    match result {
        Ok(value) => fs_ok(value),
        Err(error) => fs_error(error),
    }
}

fn path_arg(args: &Value) -> PathBuf {
    PathBuf::from(string_arg(args, "path"))
}

fn fs_read_text_file(args: &Value) -> Value {
    let path = path_arg(args);
    fs_envelope(std::fs::read_to_string(&path).map(|text| json!(text)))
}

fn fs_read_file(args: &Value) -> Value {
    let path = path_arg(args);
    fs_envelope(std::fs::read(&path).map(|bytes| json!(BASE64.encode(bytes))))
}

fn fs_write_text_file(args: &Value) -> Value {
    let path = path_arg(args);
    let contents = string_arg(args, "contents");
    fs_envelope(std::fs::write(&path, contents).map(|()| Value::Null))
}

fn fs_write_file(args: &Value) -> Value {
    let path = path_arg(args);
    fs_envelope(write_file_contents(&path, args.get("contents")).map(|()| Value::Null))
}

/// The shim's `writeFile` payload: `{kind:"text", text}` or
/// `{kind:"binary", base64}`; a bare string is accepted as text.
fn write_file_contents(path: &Path, contents: Option<&Value>) -> std::io::Result<()> {
    match contents {
        Some(Value::String(text)) => std::fs::write(path, text),
        Some(contents) => match contents.get("kind").and_then(Value::as_str) {
            Some("text") => {
                let text = contents.get("text").and_then(Value::as_str).unwrap_or("");
                std::fs::write(path, text)
            }
            Some("binary") => {
                let encoded = contents.get("base64").and_then(Value::as_str).unwrap_or("");
                let bytes = BASE64
                    .decode(encoded.as_bytes())
                    .map_err(|error| std::io::Error::other(format!("invalid base64: {error}")))?;
                std::fs::write(path, bytes)
            }
            other => Err(std::io::Error::other(format!(
                "unsupported contents kind: {other:?}"
            ))),
        },
        None => Err(std::io::Error::other("missing contents")),
    }
}

fn fs_mkdir(args: &Value) -> Value {
    let path = path_arg(args);
    let recursive = args
        .get("options")
        .and_then(|options| options.get("recursive"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let result = if recursive {
        std::fs::create_dir_all(&path)
    } else {
        std::fs::create_dir(&path)
    };
    fs_envelope(result.map(|()| Value::Null))
}

fn fs_remove(args: &Value) -> Value {
    let path = path_arg(args);
    let recursive = args
        .get("options")
        .and_then(|options| options.get("recursive"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    fs_envelope(remove_path(&path, recursive).map(|()| Value::Null))
}

fn remove_path(path: &Path, recursive: bool) -> std::io::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.is_dir() {
        if recursive {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_dir(path)
        }
    } else {
        std::fs::remove_file(path)
    }
}

fn fs_rename(args: &Value) -> Value {
    let old_path = PathBuf::from(string_arg(args, "oldPath"));
    let new_path = PathBuf::from(string_arg(args, "newPath"));
    fs_envelope(std::fs::rename(&old_path, &new_path).map(|()| Value::Null))
}

fn fs_exists(args: &Value) -> Value {
    let path = path_arg(args);
    fs_ok(json!(path.exists()))
}

fn fs_read_dir(args: &Value) -> Value {
    let path = path_arg(args);
    fs_envelope(read_dir_entries(&path))
}

fn read_dir_entries(path: &Path) -> std::io::Result<Value> {
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        // Follow symlinks for the directory/file split, like the plugin's
        // consumers expect; `isSymlink` still reports the link itself.
        let metadata = entry.metadata().ok();
        let is_directory = metadata
            .as_ref()
            .map(|metadata| metadata.is_dir())
            .unwrap_or_else(|| file_type.is_dir());
        let is_file = metadata
            .as_ref()
            .map(|metadata| metadata.is_file())
            .unwrap_or_else(|| file_type.is_file());
        entries.push(json!({
            "name": entry.file_name().to_string_lossy(),
            "isDirectory": is_directory,
            "isFile": is_file,
            "isSymlink": file_type.is_symlink(),
        }));
    }
    entries.sort_by(|left, right| {
        left.get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .cmp(
                right
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            )
    });
    Ok(json!(entries))
}

// ---------------------------------------------------------------------------
// notification
// ---------------------------------------------------------------------------

fn show_notification(args: &Value, cx: &mut App) {
    let title = string_arg(args, "title");
    let body = string_arg(args, "body");
    if title.is_empty() {
        tracing::warn!(target: "web_host", "notification without a title");
    }
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let tag = format!("openbitfun-{}", SEQUENCE.fetch_add(1, Ordering::Relaxed));
    cx.show_system_notification(SystemNotification {
        tag: SharedString::from(tag),
        title: SharedString::from(title),
        body: SharedString::from(body),
        actions: Vec::<SystemNotificationAction>::new(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "gpui-shell-seams-{}-{}-{name}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn open_result_shape_matches_the_tauri_plugin() {
        let paths = vec![PathBuf::from("/a.txt"), PathBuf::from("/b.txt")];
        assert_eq!(
            open_result_value(Some(&paths), false).unwrap(),
            json!("/a.txt")
        );
        assert_eq!(
            open_result_value(Some(&paths), true).unwrap(),
            json!(["/a.txt", "/b.txt"])
        );
        assert_eq!(open_result_value(None, true).unwrap(), Value::Null);
        assert_eq!(open_result_value(Some(&[]), false).unwrap(), Value::Null);
    }

    #[test]
    fn save_prompt_splits_the_default_path() {
        let dir = temp_dir("save-split");
        let file = dir.join("report.pdf");
        let (directory, name) = save_prompt_parts(Some(file.to_str().expect("utf-8 temp path")));
        assert_eq!(directory, dir);
        assert_eq!(name.as_deref(), Some("report.pdf"));

        // A bare file name opens in the home directory.
        let (directory, name) = save_prompt_parts(Some("report.pdf"));
        assert_eq!(directory, dirs::home_dir().unwrap());
        assert_eq!(name.as_deref(), Some("report.pdf"));

        // A directory is used as-is.
        let (directory, name) = save_prompt_parts(Some(dir.to_str().expect("utf-8 temp path")));
        assert_eq!(directory, dir);
        assert_eq!(name, None);
    }

    #[test]
    fn fs_envelope_carries_ok_and_error() {
        let ok = fs_envelope(Ok(json!(7)));
        assert_eq!(ok["ok"], json!(true));
        assert_eq!(ok["value"], json!(7));
        let err = fs_envelope(Err(std::io::Error::other("boom")));
        assert_eq!(err["ok"], json!(false));
        assert_eq!(err["error"], json!("boom"));
    }

    #[test]
    fn dialog_reply_payload_correlates_by_token() {
        let ok = dialog_reply_payload("t1", Ok(json!("/picked.txt")));
        assert_eq!(ok["token"], json!("t1"));
        assert_eq!(ok["result"], json!("/picked.txt"));
        assert!(ok.get("error").is_none());
        let err = dialog_reply_payload("t2", Err("portal missing".to_string()));
        assert_eq!(err["token"], json!("t2"));
        assert_eq!(err["error"], json!("portal missing"));
        assert!(err.get("result").is_none());
    }

    #[test]
    fn write_file_accepts_text_and_binary_payloads() {
        let dir = temp_dir("write-kinds");
        let text_path = dir.join("text.txt");
        write_file_contents(
            &text_path,
            Some(&json!({ "kind": "text", "text": "hello" })),
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(&text_path).unwrap(), "hello");

        let binary_path = dir.join("binary.bin");
        write_file_contents(
            &binary_path,
            Some(&json!({ "kind": "binary", "base64": BASE64.encode([0u8, 1, 2, 255]) })),
        )
        .unwrap();
        assert_eq!(std::fs::read(&binary_path).unwrap(), vec![0u8, 1, 2, 255]);

        let bare = dir.join("bare.txt");
        write_file_contents(&bare, Some(&json!("plain"))).unwrap();
        assert_eq!(std::fs::read_to_string(&bare).unwrap(), "plain");

        assert!(write_file_contents(&dir.join("bad"), Some(&json!({"kind":"other"}))).is_err());
        assert!(write_file_contents(&dir.join("missing"), None).is_err());
    }

    #[test]
    fn read_dir_entries_are_sorted_and_typed() {
        let dir = temp_dir("read-dir");
        std::fs::write(dir.join("b.txt"), "b").unwrap();
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        std::fs::create_dir(dir.join("nested")).unwrap();
        let entries = read_dir_entries(&dir).unwrap();
        let entries = entries.as_array().unwrap();
        let names: Vec<&str> = entries
            .iter()
            .map(|entry| entry["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["a.txt", "b.txt", "nested"]);
        assert_eq!(entries[2]["isDirectory"], json!(true));
        assert_eq!(entries[0]["isFile"], json!(true));
    }

    #[test]
    fn remove_path_respects_the_recursive_flag() {
        let dir = temp_dir("remove");
        let nested = dir.join("nested");
        std::fs::create_dir(&nested).unwrap();
        std::fs::write(nested.join("file.txt"), "x").unwrap();
        assert!(
            remove_path(&nested, false).is_err(),
            "non-empty dir refuses"
        );
        remove_path(&nested, true).unwrap();
        assert!(!nested.exists());
    }

    #[gpui_kit::test]
    fn fs_commands_round_trip_through_the_envelope(cx: &mut gpui_kit::TestAppContext) {
        let dir = temp_dir("fs-commands");
        let text_path = dir.join("note.txt");
        let binary_path = dir.join("blob.bin");
        let renamed = dir.join("renamed.txt");
        let nested = dir.join("a/b");
        let text_json = json!(text_path);
        let binary_json = json!(binary_path);
        let renamed_json = json!(renamed);
        let nested_json = json!(nested);
        let dir_json = json!(dir);

        cx.update(|cx| {
            let written = dispatch(
                "plugin:fs|writeTextFile",
                &json!({ "path": text_json, "contents": "hello host" }),
                cx,
            )
            .unwrap();
            assert_eq!(written["ok"], json!(true), "{written}");

            let read =
                dispatch("plugin:fs|readTextFile", &json!({ "path": text_json }), cx).unwrap();
            assert_eq!(read["value"], json!("hello host"));

            let binary = dispatch(
                "plugin:fs|writeFile",
                &json!({
                    "path": binary_json,
                    "contents": { "kind": "binary", "base64": BASE64.encode([9u8, 8, 7]) },
                }),
                cx,
            )
            .unwrap();
            assert_eq!(binary["ok"], json!(true), "{binary}");
            let read = dispatch("plugin:fs|readFile", &json!({ "path": binary_json }), cx).unwrap();
            assert_eq!(read["value"], json!(BASE64.encode([9u8, 8, 7])));

            let made = dispatch(
                "plugin:fs|mkdir",
                &json!({ "path": nested_json, "options": { "recursive": true } }),
                cx,
            )
            .unwrap();
            assert_eq!(made["ok"], json!(true), "{made}");

            let renamed_reply = dispatch(
                "plugin:fs|rename",
                &json!({ "oldPath": text_json, "newPath": renamed_json }),
                cx,
            )
            .unwrap();
            assert_eq!(renamed_reply["ok"], json!(true), "{renamed_reply}");

            let exists =
                dispatch("plugin:fs|exists", &json!({ "path": renamed_json }), cx).unwrap();
            assert_eq!(exists["ok"], json!(true));
            assert_eq!(exists["value"], json!(true));

            let entries = dispatch("plugin:fs|readDir", &json!({ "path": dir_json }), cx).unwrap();
            let names: Vec<&str> = entries["value"]
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| entry["name"].as_str().unwrap())
                .collect();
            assert!(names.contains(&"renamed.txt"), "{names:?}");
            assert!(names.contains(&"blob.bin"), "{names:?}");

            // A missing file is the error envelope, not a bridge-level error.
            let missing = dispatch(
                "plugin:fs|readTextFile",
                &json!({ "path": json!("/definitely/not/here.txt") }),
                cx,
            )
            .unwrap();
            assert_eq!(missing["ok"], json!(false), "{missing}");
            assert!(missing["error"].as_str().unwrap().contains("No such file"));
        });
    }

    #[gpui_kit::test]
    fn clipboard_round_trips_through_the_platform(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            let write = dispatch(
                "plugin:clipboard|writeText",
                &json!({ "text": "copied text" }),
                cx,
            )
            .unwrap();
            assert_eq!(write, Value::Null);
            let read = dispatch("plugin:clipboard|readText", &Value::Null, cx).unwrap();
            assert_eq!(read, json!("copied text"));
        });
    }

    #[gpui_kit::test]
    fn opener_open_url_reaches_the_platform(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            dispatch(
                "plugin:opener|openUrl",
                &json!({ "url": "https://example.com/open" }),
                cx,
            );
        });
        assert_eq!(cx.opened_url().as_deref(), Some("https://example.com/open"));
    }

    #[gpui_kit::test]
    fn notifications_reach_the_platform(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            // The test platform drops notifications without an app identity.
            cx.set_app_identity("com.openbitfun.thehost", "OpenBitFun");
            dispatch(
                "plugin:notification|send",
                &json!({ "title": "Task done", "body": "session finished" }),
                cx,
            );
            dispatch(
                "send_system_notification",
                &json!({ "request": { "title": "Direct", "body": "command" } }),
                cx,
            );
        });
        let notifications = cx.shown_system_notifications();
        assert_eq!(notifications.len(), 2, "{notifications:?}");
        assert_eq!(notifications[0].title.as_ref(), "Task done");
        assert_eq!(notifications[0].body.as_ref(), "session finished");
        assert_eq!(notifications[1].title.as_ref(), "Direct");
        assert_ne!(notifications[0].tag, notifications[1].tag);
    }

    #[gpui_kit::test]
    fn dialog_prompts_start_and_complete(cx: &mut gpui_kit::TestAppContext) {
        // The exact payload shape is covered by `dialog_reply_payload` +
        // `open_result_value`; the hop delivery path is covered by
        // `event_pump::tests::hop_channel_round_trips_deliveries` (one hop
        // per process, owned there).
        cx.update(|cx| {
            let ack = dispatch(
                "plugin:dialog|open",
                &json!({ "token": "token-open", "options": { "multiple": true, "title": "Pick" } }),
                cx,
            )
            .unwrap();
            assert_eq!(ack, json!({ "pending": true }));
        });
        assert!(cx.did_prompt_for_paths(), "the portal prompt was requested");
        cx.simulate_path_prompt_response(|options| {
            assert!(options.files);
            assert!(!options.directories);
            assert!(options.multiple);
            Some(vec![
                PathBuf::from("/tmp/one.txt"),
                PathBuf::from("/tmp/two.txt"),
            ])
        });
        cx.run_until_parked();

        // Directory picking asks the portal for directories, not files.
        cx.update(|cx| {
            dispatch(
                "plugin:dialog|open",
                &json!({ "token": "token-dir", "options": { "directory": true } }),
                cx,
            )
            .unwrap();
        });
        cx.simulate_path_prompt_response(|options| {
            assert!(options.directories);
            assert!(!options.files);
            None
        });
        cx.run_until_parked();

        // Save: the prompt starts in the defaultPath's directory.
        let dir = temp_dir("dialog-save");
        let default_path = format!("{}/report.pdf", dir.display());
        cx.update(|cx| {
            let ack = dispatch(
                "plugin:dialog|save",
                &json!({ "token": "token-save", "options": { "defaultPath": default_path } }),
                cx,
            )
            .unwrap();
            assert_eq!(ack, json!({ "pending": true }));
        });
        cx.simulate_new_path_selection(|directory| {
            assert_eq!(directory, dir);
            Some(directory.join("report.pdf"))
        });
        cx.run_until_parked();
    }
}
