//! r7-webview T17: the desktop card window surface.
//!
//! The Tauri desktop keeps desktop cards in a small JSON store and opens one
//! frameless window per visible card (`desktop-card-<id>`). This module owns
//! the GPUI host half: the same store (same file, same forward-compatible
//! shape), the card commands the card window and the overview/settings pages
//! call, and one auxiliary window per visible card.
//!
//! Scope boundary: the card **data-source domain** (command/HTTP fetching,
//! refresh timers, countdown notifications, Windows desktop pinning) stays with
//! the desktop-cards domain migration (r7 T16). `desktop_card_refresh` answers
//! an explicit unsupported error instead of a fake success, so the card footer
//! shows the real state. The record commands (list/get/set_visible/delete/
//! checklist/always_on_top) are complete: they mutate the same store the
//! desktop reads, with the same tolerant parser.
//!
//! Stacking note: GPUI 0.3.14 has no runtime always-on-top or skip-taskbar
//! API. Card windows are created as WM-managed floating windows (above their
//! parent, focusable, draggable); `always_on_top` is persisted and honored by
//! desktop hosts, but this host cannot change global Z-order at runtime — the
//! command logs the limitation instead of pretending it applied.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use gpui_kit::App;
use openbitfun_core::agentic::tools::desktop_card_host::{
    DesktopCardPosition, DesktopCardRecord, DesktopCardSize, DESKTOP_CARD_STORE_VERSION,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::windows::{self, AuxPlacement, WindowRole};

pub(crate) const CHANGED_EVENT: &str = "desktop-card://changed";
pub(crate) const STATE_EVENT: &str = "desktop-card://state";
const ENABLED_CONFIG_PATH: &str = "app.ai_experience.enable_desktop_cards";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
enum StoredCard {
    Card(Box<DesktopCardRecord>),
    Raw(Value),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CardsFile {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub cards: Vec<StoredCard>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Serializes read-modify-write cycles on the store file (single UI thread,
/// but the desktop-cards domain can also be touched from service-side tasks).
fn store_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::OnceLock<Mutex<()>> = std::sync::OnceLock::new();
    match LOCK.get_or_init(|| Mutex::new(())).lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn store_path() -> Result<PathBuf, String> {
    let manager = openbitfun_core::infrastructure::try_get_path_manager_arc()
        .map_err(|error| format!("path manager unavailable for desktop cards: {error}"))?;
    Ok(manager
        .user_data_dir()
        .join("desktop-cards")
        .join("cards.json"))
}

fn corrupt_backup_path(path: &Path) -> PathBuf {
    let stamp = chrono::Utc::now().format("%Y%m%d%H%M%S");
    path.with_extension(format!("json.corrupt-{stamp}"))
}

/// Load the store the way the desktop does: an unreadable file is moved aside
/// (never overwritten), and cards this build cannot parse are kept verbatim.
fn load_file(path: &Path) -> CardsFile {
    match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<CardsFile>(&bytes) {
            Ok(file) => file,
            Err(error) => {
                let backup = corrupt_backup_path(path);
                tracing::warn!(
                    target: "web_host",
                    "desktop card store is unreadable, moving it aside: path={}, backup={}, error={error}",
                    path.display(),
                    backup.display()
                );
                if let Err(error) = std::fs::rename(path, &backup) {
                    tracing::warn!(target: "web_host", "failed to move the unreadable card store aside: {error}");
                }
                CardsFile::default()
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => CardsFile::default(),
        Err(error) => {
            tracing::warn!(target: "web_host", "failed to read the desktop card store: {error}");
            CardsFile::default()
        }
    }
}

fn save_file(path: &Path, file: &mut CardsFile) -> Result<(), String> {
    file.version = file.version.max(DESKTOP_CARD_STORE_VERSION);
    let bytes = serde_json::to_vec_pretty(file)
        .map_err(|error| format!("failed to serialize desktop cards: {error}"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("failed to create the desktop card directory: {error}"))?;
    }
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, &bytes)
        .map_err(|error| format!("failed to write desktop cards: {error}"))?;
    std::fs::rename(&temp, path).map_err(|error| format!("failed to save desktop cards: {error}"))
}

fn records(file: &CardsFile) -> Vec<DesktopCardRecord> {
    file.cards
        .iter()
        .filter_map(|card| match card {
            StoredCard::Card(card) => Some(card.as_ref().clone()),
            StoredCard::Raw(_) => None,
        })
        .collect()
}

fn get_record(file: &CardsFile, card_id: &str) -> Option<DesktopCardRecord> {
    records(file).into_iter().find(|card| card.id == card_id)
}

fn mutate_record(
    file: &mut CardsFile,
    card_id: &str,
    mutate: impl FnOnce(&mut DesktopCardRecord) -> Result<(), String>,
) -> Result<DesktopCardRecord, String> {
    let Some(StoredCard::Card(card)) = file
        .cards
        .iter_mut()
        .find(|card| matches!(card, StoredCard::Card(card) if card.id == card_id))
    else {
        return Err(format!("Desktop card not found: {card_id}"));
    };
    mutate(card)?;
    Ok(card.as_ref().clone())
}

/// The shared AI-experience gate. Missing key = the schema default (`true`,
/// matching the desktop's `enable_desktop_cards` default). The read goes
/// through the assembled config service on the process tokio runtime (this
/// module's callers run on the GPUI main thread, which is never a tokio worker;
/// inside a runtime the gate falls back to the default instead of panicking).
fn cards_enabled() -> bool {
    let Some(context) = super::commands::context() else {
        return true;
    };
    if tokio::runtime::Handle::try_current().is_ok() {
        tracing::debug!(target: "web_host", "desktop card gate read skipped inside a tokio runtime");
        return true;
    }
    let config_service = context.config_service.clone();
    let result = context.tokio.block_on(async move {
        config_service
            .get_config::<Value>(Some(ENABLED_CONFIG_PATH))
            .await
    });
    match result {
        Ok(value) => value.as_bool().unwrap_or(true),
        Err(error) => {
            // A missing key is the documented default; any other read failure
            // keeps the gate open (the desktop appears the same way) and stays
            // visible in the log.
            tracing::debug!(target: "web_host", "desktop card gate unreadable: {error}");
            true
        }
    }
}

fn changed_payload(card_id: &str, card: Option<&DesktopCardRecord>, deleted: bool) -> Value {
    json!({
        "cardId": card_id,
        "card": card,
        "deleted": deleted,
    })
}

fn emit_changed(card_id: &str, card: Option<&DesktopCardRecord>, deleted: bool, cx: &App) {
    // The page delivered to itself if it is the acting window; the broadcast
    // covers every other window (the overview page keeps a card list).
    windows::broadcast_event(
        CHANGED_EVENT,
        &changed_payload(card_id, card, deleted),
        None,
        cx,
    );
}

fn emit_state(enabled: bool, cx: &App) {
    windows::broadcast_event(STATE_EVENT, &json!({ "enabled": enabled }), None, cx);
}

fn open_card_window(card: &DesktopCardRecord, cx: &mut App) -> Result<(), String> {
    let position = card.position.map(|position| (position.x, position.y));
    let size = card.size.map(|size| (size.width, size.height));
    windows::open(
        WindowRole::Card(card.id.clone()),
        AuxPlacement::for_card(cx, position, size),
        cx,
    )?;
    Ok(())
}

fn close_card_window(card_id: &str, cx: &mut App) {
    windows::close(&format!("{}{}", windows::CARD_LABEL_PREFIX, card_id), cx);
}

/// Restore visible card windows once the runtime is assembled (the card
/// windows need the same product context as the main face: their pages call
/// `desktop_card_get` and the file URLs resolve against the same web host).
pub(crate) fn restore_visible_cards(cx: &mut App) {
    if !cards_enabled() {
        return;
    }
    let Ok(path) = store_path() else {
        return;
    };
    let _guard = store_lock();
    let file = load_file(&path);
    let cards = records(&file);
    drop(_guard);
    for card in cards.iter().filter(|card| card.visible) {
        if let Err(error) = open_card_window(card, cx) {
            tracing::warn!(target: "web_host", "failed to restore desktop card window: card_id={}, error={error}", card.id);
        }
    }
}

fn parse_request<'a>(args: &'a Value, key: &str) -> Option<&'a Value> {
    args.get("request").unwrap_or(args).get(key)
}

fn unframe<'a>(args: &'a Value) -> &'a Value {
    args.get("request").unwrap_or(args)
}

fn require_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    parse_request(args, key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("desktop card request is missing {key}"))
}

fn list(args: &Value) -> Result<Value, String> {
    let _ = args;
    let path = store_path()?;
    let _guard = store_lock();
    let file = load_file(&path);
    let cards = records(&file);
    Ok(json!({
        "enabled": cards_enabled(),
        "cards": cards,
        // Windows-only desktop pinning is a Tauri desktop capability; the GPUI
        // host reports it explicitly so the pages keep the pin row hidden.
        "desktopPinningSupported": false,
    }))
}

fn get(args: &Value) -> Result<Value, String> {
    let card_id = require_str(args, "cardId")?;
    let path = store_path()?;
    let _guard = store_lock();
    let file = load_file(&path);
    let mut card =
        get_record(&file, card_id).ok_or_else(|| format!("Desktop card not found: {card_id}"))?;
    // Runtime capability, never persisted (same contract as the desktop).
    card.extra
        .insert("desktopPinningSupported".to_string(), json!(false));
    serde_json::to_value(card).map_err(|error| format!("desktop_card_get: {error}"))
}

fn set_visible(args: &Value, cx: &mut App) -> Result<Value, String> {
    let card_id = require_str(args, "cardId")?.to_string();
    let visible = parse_request(args, "visible")
        .and_then(Value::as_bool)
        .ok_or("desktop_card_set_visible: missing visible")?;
    if visible && !cards_enabled() {
        return Err("Desktop cards are turned off in OpenBitFun settings.".to_string());
    }
    let path = store_path()?;
    let card = {
        let _guard = store_lock();
        let mut file = load_file(&path);
        let card = mutate_record(&mut file, &card_id, |card| {
            card.visible = visible;
            Ok(())
        })?;
        save_file(&path, &mut file)?;
        card
    };
    if visible {
        if let Err(error) = open_card_window(&card, cx) {
            tracing::warn!(target: "web_host", "desktop card window failed to open: card_id={}, error={error}", card.id);
        }
    } else {
        close_card_window(&card_id, cx);
    }
    emit_changed(&card_id, Some(&card), false, cx);
    serde_json::to_value(card).map_err(|error| format!("desktop_card_set_visible: {error}"))
}

fn delete(args: &Value, cx: &mut App) -> Result<Value, String> {
    let card_id = require_str(args, "cardId")?.to_string();
    let path = store_path()?;
    {
        let _guard = store_lock();
        let mut file = load_file(&path);
        let index = file
            .cards
            .iter()
            .position(|card| matches!(card, StoredCard::Card(card) if card.id == card_id));
        let Some(index) = index else {
            return Err(format!("Desktop card not found: {card_id}"));
        };
        file.cards.remove(index);
        save_file(&path, &mut file)?;
    }
    close_card_window(&card_id, cx);
    emit_changed(&card_id, None, true, cx);
    Ok(Value::Null)
}

fn refresh(args: &Value) -> Result<Value, String> {
    let card_id = require_str(args, "cardId")?;
    Err(format!(
        "desktop card data refresh is not available in the gpui web host yet (card {card_id}); the desktop-cards data domain lands with r7 T16"
    ))
}

fn set_checklist_item(args: &Value, cx: &mut App) -> Result<Value, String> {
    let card_id = require_str(args, "cardId")?.to_string();
    let item_id = require_str(args, "itemId")?.to_string();
    let done = parse_request(args, "done")
        .and_then(Value::as_bool)
        .ok_or("desktop_card_set_checklist_item: missing done")?;
    let path = store_path()?;
    let card = {
        let _guard = store_lock();
        let mut file = load_file(&path);
        let card = mutate_record(&mut file, &card_id, |card| {
            let openbitfun_core::agentic::tools::desktop_card_host::DesktopCardTemplate::Known(
                openbitfun_core::agentic::tools::desktop_card_host::DesktopCardTemplateKind::Checklist { items },
            ) = &mut card.template
            else {
                return Err(format!("Desktop card {card_id} is not a checklist"));
            };
            let item = items
                .iter_mut()
                .find(|item| item.id == item_id)
                .ok_or_else(|| format!("Checklist item not found: {item_id}"))?;
            item.done = done;
            card.updated_at_ms = chrono::Utc::now().timestamp_millis();
            Ok(())
        })?;
        save_file(&path, &mut file)?;
        card
    };
    emit_changed(&card_id, Some(&card), false, cx);
    serde_json::to_value(card).map_err(|error| format!("desktop_card_set_checklist_item: {error}"))
}

fn set_always_on_top(args: &Value, cx: &mut App) -> Result<Value, String> {
    let card_id = require_str(args, "cardId")?.to_string();
    let always_on_top = parse_request(args, "alwaysOnTop")
        .and_then(Value::as_bool)
        .ok_or("desktop_card_set_always_on_top: missing alwaysOnTop")?;
    if parse_request(args, "desktopPinned").and_then(Value::as_bool) == Some(true) {
        return Err("Pinning cards to the desktop is supported only on Windows.".to_string());
    }
    let path = store_path()?;
    let card = {
        let _guard = store_lock();
        let mut file = load_file(&path);
        let card = mutate_record(&mut file, &card_id, |card| {
            card.always_on_top = always_on_top;
            Ok(())
        })?;
        save_file(&path, &mut file)?;
        card
    };
    tracing::warn!(
        target: "web_host",
        "desktop card always-on-top persisted but not applied at runtime: gpui has no Z-order API (card_id={card_id})"
    );
    emit_changed(&card_id, Some(&card), false, cx);
    serde_json::to_value(card).map_err(|error| format!("desktop_card_set_always_on_top: {error}"))
}

/// Card command dispatch. `None` = not a card command.
pub(crate) fn dispatch(cmd: &str, args: &Value, cx: &mut App) -> Option<Result<Value, String>> {
    match cmd {
        "desktop_card_list" => Some(list(unframe(args))),
        "desktop_card_get" => Some(get(unframe(args))),
        "desktop_card_set_visible" => Some(set_visible(unframe(args), cx)),
        "desktop_card_delete" => Some(delete(unframe(args), cx)),
        "desktop_card_refresh" => Some(refresh(unframe(args))),
        "desktop_card_set_checklist_item" => Some(set_checklist_item(unframe(args), cx)),
        "desktop_card_set_always_on_top" => Some(set_always_on_top(unframe(args), cx)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(id: &str) -> DesktopCardRecord {
        DesktopCardRecord {
            id: id.to_string(),
            title: format!("Card {id}"),
            subtitle: None,
            icon: None,
            accent: None,
            template:
                openbitfun_core::agentic::tools::desktop_card_host::DesktopCardTemplate::Unknown(
                    json!({ "kind": "note" }),
                ),
            data: json!({}),
            data_source: None,
            link: None,
            size: Some(DesktopCardSize {
                width: 320.0,
                height: 220.0,
            }),
            position: Some(DesktopCardPosition { x: 40.0, y: 50.0 }),
            visible: true,
            always_on_top: true,
            origin: Default::default(),
            created_at_ms: 1,
            updated_at_ms: 1,
            last_data: None,
            extra: Map::new(),
        }
    }

    #[test]
    fn store_round_trips_cards_and_unknown_values() {
        let dir = std::env::temp_dir().join(format!("webhost-card-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cards.json");
        let mut file = CardsFile::default();
        file.cards.push(StoredCard::Card(Box::new(card("card-a"))));
        file.cards.push(StoredCard::Raw(json!({ "future": true })));
        save_file(&path, &mut file).unwrap();

        let loaded = load_file(&path);
        let cards = records(&loaded);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].id, "card-a");
        // Unknown entries stay in the file and are written back unchanged.
        assert_eq!(loaded.cards.len(), 2);
        assert_eq!(loaded.version, DESKTOP_CARD_STORE_VERSION);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mutate_record_updates_only_the_named_card() {
        let mut file = CardsFile::default();
        file.cards.push(StoredCard::Card(Box::new(card("card-a"))));
        file.cards.push(StoredCard::Card(Box::new(card("card-b"))));
        let updated = mutate_record(&mut file, "card-b", |card| {
            card.visible = false;
            Ok(())
        })
        .unwrap();
        assert!(!updated.visible);
        assert!(get_record(&file, "card-a").unwrap().visible);
        assert!(mutate_record(&mut file, "card-missing", |_| Ok(())).is_err());
    }
}
