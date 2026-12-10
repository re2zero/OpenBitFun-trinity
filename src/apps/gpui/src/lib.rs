//! OpenBitFun GPUI webview host. The former native-page crate family under
//! `crates/` was retired in r7 T21; this target is the thin library facade the
//! binary and integration tests consume.
//!
//! - `gpui_foundation`: assets, i18n locale state, DTK bridge, theme.
//! - `gpui_host`: host capabilities that never touch gpui state (CLI flags,
//!   diagnostics, single-instance lock, storage roots, self-update).
//! - `gpui_shell`: the window (web face), the embedded product runtime, the
//!   tray, and sleep prevention.

pub use gpui_foundation::{assets, i18n, theme};
pub use gpui_host::{cli, diagnostics, instance, storage, update};
#[cfg(all(feature = "webview", target_os = "linux"))]
pub use gpui_shell::scale;
#[cfg(feature = "webview")]
pub use gpui_shell::web_host;
pub use gpui_shell::{acp, runtime, shell, sleep_prevention, tray};
