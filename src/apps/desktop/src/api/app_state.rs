//! Desktop re-export of the neutral application state.
//!
//! The state owner moved to `openbitfun-product-commands` (r7 T6) so the GPUI
//! web host serves the same command surface; every `crate::api::app_state`
//! import path keeps resolving through this module.

pub use openbitfun_product_commands::state::{
    e2e_storage_guard_enabled, AppState, AppStatistics, EditMenuMode, HealthStatus,
    RemoteWorkspace, SSHServiceError,
};
