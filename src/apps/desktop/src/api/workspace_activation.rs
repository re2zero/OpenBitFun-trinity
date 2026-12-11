//! Desktop re-export of the neutral workspace activation warmup helpers.
//!
//! Owned by `openbitfun-product-commands` (r7 T6); the desktop import path is
//! preserved for `api::commands` and source-wiring tests.

pub use openbitfun_product_commands::workspace_activation::{
    spawn_restored_workspace_auto_index, spawn_workspace_background_warmup,
};
