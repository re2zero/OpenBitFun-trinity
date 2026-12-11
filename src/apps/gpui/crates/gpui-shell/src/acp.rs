//! The core ACP client service, owned by the shell process.
//!
//! r7 T21 retired the native ACP agents page; the web ACP domain serves the
//! same external-agent surface through the shared command layer. This module
//! keeps only the process-global service registry: the bootstrap builds one
//! `AcpClientService` (the ACP crate is host agnostic) and the web command
//! domain reads it.

use openbitfun_acp::client::AcpClientService;
use std::sync::{Arc, OnceLock};

static ACP_CLIENT_SERVICE: OnceLock<Arc<AcpClientService>> = OnceLock::new();

/// Publishes the service the ACP command domain runs against.
pub(crate) fn set_acp_client_service(service: Arc<AcpClientService>) {
    if ACP_CLIENT_SERVICE.set(service).is_err() {
        tracing::warn!("ACP client service is already set");
    }
}

/// The service, when the shell finished booting.
pub(crate) fn acp_client_service() -> Option<Arc<AcpClientService>> {
    ACP_CLIENT_SERVICE.get().cloned()
}
