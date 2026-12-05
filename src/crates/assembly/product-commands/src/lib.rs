//! Neutral product command projection shared by product hosts.
//!
//! This crate is the layer-2 owner of the host-independent command projection
//! surface: application state, the session application boundary, and the
//! shared runtime context. Desktop (Tauri) and the GPUI web host both project
//! their transport commands onto the same types defined here.
//!
//! Constraints (see `src/crates/assembly/AGENTS.md`):
//! - must not depend on `src/apps/*` or any delivery host (no `tauri`);
//! - host-specific projections (window control, event emission) are injected
//!   through the ports declared next to the state they serve;
//! - interface-layer crates (for example `openbitfun-acp`) are projected
//!   through host-owned adapter state, not imported here.

pub mod commands;
pub mod dto;
pub mod event_coalescer;
pub mod event_delivery;
pub mod runtime;
pub mod state;
pub mod workspace_activation;

pub use openbitfun_agent_runtime::sdk::SessionEventJournal;

/// Product-wide plugin host launch policy for hosts that assemble the shared
/// command projection. Desktop re-exports this as
/// `crate::PLUGIN_HOST_LAUNCH_POLICY`; a host that must disable plugin launch
/// should propose its own policy constant instead of forking this crate.
pub const PLUGIN_HOST_LAUNCH_POLICY: openbitfun_core::plugin_host::PluginHostLaunchPolicy =
    openbitfun_core::plugin_host::PluginHostLaunchPolicy::Enabled;
