//! Desktop re-export of the neutral stream coalescer (r7-webview T8).
//!
//! The text-chunk coalescer moved to `openbitfun-product-commands` so the GPUI
//! web face drives the same delivery pipeline as this host; every
//! `crate::api::event_coalescer::…` path stays valid through this shim.

pub use openbitfun_product_commands::event_coalescer::*;
