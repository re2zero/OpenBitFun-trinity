//! Appearance command projections (r7 T14).
//!
//! The generated startup appearance manifest is a repo-wide truth owned here:
//! both product hosts (the Tauri desktop and the GPUI web host) read the same
//! built-in palettes before their window exists, so the first paint matches
//! the persisted `appearance.selection` without waiting for the config
//! service. The generator (`scripts/generate-startup-appearance-bootstrap.mjs`)
//! writes the manifest into this crate.
//!
//! Host-only concerns stay on the host: reading the config file before the
//! service exists (desktop), injecting bootstrap globals, and applying the
//! palette to native window chrome.

use serde::{Deserialize, Serialize};

const STARTUP_APPEARANCE_BOOTSTRAP_JSON: &str =
    include_str!("../generated/startup_appearance_bootstrap.json");

/// The selection value that follows the OS dark/light mode.
pub const SYSTEM_APPEARANCE_ID: &str = "system";

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartupAppearanceManifest {
    pub schema_version: u8,
    pub default_light_appearance_id: String,
    pub default_dark_appearance_id: String,
    pub appearances: Vec<StartupAppearanceEntry>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartupAppearanceEntry {
    pub id: String,
    pub bg_primary: String,
    pub bg_secondary: String,
    pub bg_scene: String,
    pub is_light: bool,
    pub text_primary: String,
    pub text_muted: String,
    pub accent_color: String,
}

/// One resolved built-in appearance plus the raw selection that produced it.
#[derive(Debug, Clone)]
pub struct ResolvedStartupAppearance {
    pub appearance: StartupAppearanceEntry,
    /// The persisted `appearance.selection` value when it names a known
    /// built-in appearance (including `system`); `None` when the value is
    /// absent or unknown, matching the desktop bootstrap's null global.
    pub selection: Option<String>,
}

/// The embedded manifest. Panics on a malformed generated file or an
/// unsupported schema version — a build-time contract, not a runtime state.
pub fn manifest() -> &'static StartupAppearanceManifest {
    static MANIFEST: std::sync::OnceLock<StartupAppearanceManifest> = std::sync::OnceLock::new();
    MANIFEST.get_or_init(|| {
        let manifest: StartupAppearanceManifest =
            serde_json::from_str(STARTUP_APPEARANCE_BOOTSTRAP_JSON)
                .expect("startup appearance bootstrap manifest must be valid JSON");
        assert_eq!(
            manifest.schema_version, 1,
            "startup appearance bootstrap manifest version is unsupported"
        );
        manifest
    })
}

/// One built-in appearance by id (no `system` resolution).
pub fn builtin_appearance(appearance_id: &str) -> Option<StartupAppearanceEntry> {
    manifest()
        .appearances
        .iter()
        .find(|appearance| appearance.id == appearance_id)
        .cloned()
}

/// Built-in appearance ids in manifest order (no `system` entry).
pub fn builtin_appearance_ids() -> Vec<String> {
    manifest()
        .appearances
        .iter()
        .map(|appearance| appearance.id.clone())
        .collect()
}

/// Resolve a persisted selection to the palette the first paint uses.
///
/// `system_is_light` is the host's OS appearance fact (the desktop queries
/// `dark_light::detect`, the web host the same crate). Unknown selections fall
/// back to the manifest defaults with `selection: None`, exactly like the
/// desktop bootstrap: the palette is applied but the raw value is not
/// advertised as an applied selection.
pub fn resolve_startup_appearance(
    selection: Option<&str>,
    system_is_light: bool,
) -> ResolvedStartupAppearance {
    let manifest = manifest();
    let default_id = if system_is_light {
        &manifest.default_light_appearance_id
    } else {
        &manifest.default_dark_appearance_id
    };
    let default_appearance =
        || builtin_appearance(default_id).unwrap_or_else(|| manifest.appearances[0].clone());

    match selection {
        None => ResolvedStartupAppearance {
            appearance: default_appearance(),
            selection: None,
        },
        Some(SYSTEM_APPEARANCE_ID) => ResolvedStartupAppearance {
            appearance: default_appearance(),
            selection: Some(SYSTEM_APPEARANCE_ID.to_string()),
        },
        Some(selection) => match builtin_appearance(selection) {
            Some(appearance) => ResolvedStartupAppearance {
                appearance,
                selection: Some(selection.to_string()),
            },
            None => ResolvedStartupAppearance {
                appearance: default_appearance(),
                selection: None,
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_exposes_both_default_appearances() {
        let manifest = manifest();
        assert_eq!(manifest.schema_version, 1);
        assert!(builtin_appearance(&manifest.default_light_appearance_id).is_some());
        assert!(builtin_appearance(&manifest.default_dark_appearance_id).is_some());
        assert!(!builtin_appearance_ids().is_empty());
    }

    #[test]
    fn system_selection_follows_the_os_mode_and_keeps_the_raw_value() {
        let light = resolve_startup_appearance(Some("system"), true);
        assert!(light.appearance.is_light);
        assert_eq!(light.selection.as_deref(), Some("system"));

        let dark = resolve_startup_appearance(Some("system"), false);
        assert!(
            !dark.appearance.is_light
                || dark.appearance.id == manifest().default_dark_appearance_id
        );
    }

    #[test]
    fn explicit_selection_resolves_to_its_palette() {
        let resolved = resolve_startup_appearance(Some("openbitfun-dark"), true);
        assert_eq!(resolved.appearance.id, "openbitfun-dark");
        assert_eq!(resolved.selection.as_deref(), Some("openbitfun-dark"));
    }

    #[test]
    fn missing_and_unknown_selections_fall_back_without_advertising_a_selection() {
        let missing = resolve_startup_appearance(None, true);
        assert_eq!(
            missing.appearance.id,
            manifest().default_light_appearance_id
        );
        assert!(missing.selection.is_none());

        let unknown = resolve_startup_appearance(Some("retired.appearance"), true);
        assert_eq!(
            unknown.appearance.id,
            manifest().default_light_appearance_id
        );
        assert!(unknown.selection.is_none());
    }
}
