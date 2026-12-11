//! Shell asset source: the component library's default bundle.
//!
//! r7 T21 retired the native page family together with its extra icon set,
//! subagent avatar artwork, and harness glyphs — the web face renders the web
//! UI's own bundle, so the shell contributes nothing beyond what `gpui-kit`
//! already embeds.

use std::borrow::Cow;

use gpui_kit::AssetSource;

/// Asset source registered for the shell window. The component default icon
/// bundle is served by `gpui-kit` itself; the shell adds no assets.
pub struct ShellAssets;

impl AssetSource for ShellAssets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<Cow<'static, [u8]>>> {
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<gpui_kit::SharedString>> {
        gpui_kit::assets::Assets.list(path)
    }
}
