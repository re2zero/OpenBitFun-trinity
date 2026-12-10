//! GPUI webview host for OpenBitFun.
//!
//! r7 T21 retired the native page family: the shell is now a window that
//! hosts the stock OpenBitFun web-ui bundle plus the product backend. This
//! crate owns:
//!
//! - [`web_host`]: the full-window `DtkWebView` root, the IPC command
//!   projection over `openbitfun-product-commands`, the event pump, the seam
//!   implementations, and the auxiliary window roles (pet/cards/spotlight,
//!   embedded browser children, MiniApp tabs).
//! - [`runtime`]: the embedded product assembly (Agent Runtime, cron,
//!   the_host service, MCP/ACP services) both the window and the background
//!   loops run on.
//! - [`shell`]: the process entry (tracing, window options, close policy).
//! - [`tray`] and [`sleep_prevention`]: shell-owned host capabilities.
//!
//! [`acp`] keeps the process-global ACP client service the web ACP domain
//! reads.

// Without the `webview` feature the shell still compiles its host services
// (tray, sleep prevention, the embedded runtime assembly) but no window
// mounts them — the launcher opens an explicit unsupported-build notice. The
// public surface is therefore unreachable in that build, which is a deliberate
// degrade, not rot.
#![cfg_attr(not(feature = "webview"), allow(dead_code))]

pub mod acp;
pub mod runtime;
// r9: X11 scale selection (GPUI reads Xft.dpi, GDK/GTK use the integer window
// scale; the web face follows GDK so it matches the Tauri desktop).
#[cfg(all(feature = "webview", target_os = "linux"))]
pub mod scale;
pub mod shell;
pub mod sleep_prevention;
pub mod tray;
// r7-webview T3: the web hosting face (feature-gated like dtk-gpui's own
// webview crate; default builds never touch the webkit stack and open an
// explicit unsupported-build notice instead).
#[cfg(feature = "webview")]
pub mod web_host;
