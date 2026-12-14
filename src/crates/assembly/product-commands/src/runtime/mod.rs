//! Neutral runtime context projected from the desktop runtime.
//!
//! Core remains the sole owner of the coordinator, scheduler, sessions, tool
//! pipeline, and Agentic event queue. This context exposes only the
//! interaction ports used by product host commands; it does not claim that the
//! complete delivery profile or its product services have been assembled.
//! Host-specific projection (Tauri event emission, web frontend channels) is
//! injected through [`PermissionEventSink`].

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use openbitfun_agent_runtime::sdk::{AgentRuntime, PermissionRequestEvent, RuntimeError};
use openbitfun_core::agentic::coordination::{ConversationCoordinator, DialogScheduler};
use openbitfun_core::service::remote_ssh::SSHConnectionManager;
use openbitfun_core::service::token_usage::TokenUsageService;
use openbitfun_core::service::workspace::WorkspaceService;
use tokio::sync::RwLock;

pub mod session_application;

pub use session_application::{
    DesktopSessionApplication, DesktopSessionApplicationError, DesktopSessionApplicationResult,
    DesktopSessionExecutionSnapshot, DesktopSessionHostEffects, DesktopSessionScopeRequest,
    DesktopSessionViewRestore, DesktopSessionWithTurnsRestore, UiSessionMetadataField,
};

/// Host projection port for Agent permission events.
///
/// The shared pump owns subscription, lag recovery, and stream-closed
/// reconciliation; each host projects events onto its own surface (the desktop
/// host emits over Tauri and fans out to remote peers, the web host bridges to
/// its frontend event channel).
pub trait PermissionEventSink: Send + Sync + 'static {
    /// Project one permission event onto the driving host surface.
    fn project(&self, event: &PermissionRequestEvent);

    /// The permission event stream closed; reconcile any still-tracked
    /// requests so a dead stream cannot strand a permission mailbox.
    fn on_stream_closed(&self);
}

/// Host-neutral access to the Agent Runtime SDK interaction facade.
pub struct DesktopRuntimeContext {
    session_application: DesktopSessionApplication,
    permission_events_started: AtomicBool,
}

impl DesktopRuntimeContext {
    pub fn build(
        coordinator: Arc<ConversationCoordinator>,
        scheduler: Arc<DialogScheduler>,
        token_usage_service: Arc<TokenUsageService>,
        workspace_service: Arc<WorkspaceService>,
        ssh_manager: Arc<RwLock<Option<SSHConnectionManager>>>,
        host_effects: Arc<dyn DesktopSessionHostEffects>,
        session_event_journal: Arc<crate::SessionEventJournal>,
    ) -> Result<Self, String> {
        let session_application = DesktopSessionApplication::build(
            coordinator,
            scheduler,
            token_usage_service,
            workspace_service,
            ssh_manager,
            host_effects,
            session_event_journal,
        )?;
        Ok(Self {
            session_application,
            permission_events_started: AtomicBool::new(false),
        })
    }

    pub fn agent_runtime(&self) -> &AgentRuntime {
        self.session_application.agent_runtime()
    }

    pub fn session_application(&self) -> &DesktopSessionApplication {
        &self.session_application
    }

    /// The conversation coordinator behind the session application.
    pub fn coordinator(&self) -> &Arc<ConversationCoordinator> {
        self.session_application.coordinator()
    }

    /// Start forwarding permission events to the host projection.
    ///
    /// `pump` is the async runtime that owns the forwarding task; hosts pass
    /// their own runtime handle (for example `tauri::async_runtime::handle()
    /// .inner().clone()` on the desktop). Idempotent: later calls are no-ops.
    pub fn start_permission_event_forwarding(
        &self,
        pump: tokio::runtime::Handle,
        sink: Arc<dyn PermissionEventSink>,
    ) -> Result<(), RuntimeError> {
        if self.permission_events_started.swap(true, Ordering::AcqRel) {
            return Ok(());
        }

        let mut receiver = match self.agent_runtime().subscribe_permission_requests() {
            Ok(receiver) => receiver,
            Err(error) => {
                self.permission_events_started
                    .store(false, Ordering::Release);
                return Err(error);
            }
        };
        let runtime = self.agent_runtime().clone();
        pump.spawn(async move {
            loop {
                match receiver.recv().await {
                    Ok(event) => sink.project(&event),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        // Replay what is still pending so the host mailbox
                        // survives dropped broadcasts.
                        if let Ok(requests) = runtime.pending_permission_requests() {
                            for request in requests {
                                sink.project(&PermissionRequestEvent::Asked { request });
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        sink.on_stream_closed();
                        break;
                    }
                }
            }
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn runtime_wiring_reuses_existing_core_owners() {
        let runtime_source = include_str!("mod.rs");
        let coordinator_constructor = ["ConversationCoordinator", "::new"].concat();
        let scheduler_constructor = ["DialogScheduler", "::new"].concat();
        assert!(!runtime_source.contains(&coordinator_constructor));
        assert!(!runtime_source.contains(&scheduler_constructor));
        assert!(runtime_source.contains("DesktopSessionApplication::build("));

        let session_application = include_str!("session_application.rs");
        assert!(session_application.contains("save_persisted_dialog_turn"));
        assert!(session_application.contains("export_persisted_session_transcript"));

        let sdk_source = include_str!("../../../../../crates/execution/agent-runtime/src/sdk.rs");
        assert!(!sdk_source.contains("LocalWorkspaceSnapshot"));
    }

    #[test]
    fn interaction_runtime_does_not_claim_unimplemented_product_services() {
        let runtime_source = include_str!("mod.rs");
        let product_assembler = ["Product", "Assembler"].concat();
        let runtime_services = ["Runtime", "Services"].concat();
        let desktop_services_provider = ["DesktopRuntime", "ServicesProvider"].concat();

        assert!(!runtime_source.contains(&product_assembler));
        assert!(!runtime_source.contains(&runtime_services));
        assert!(!runtime_source.contains(&desktop_services_provider));
    }

    #[test]
    fn session_application_writes_reuse_the_coordinator_ownership_owner() {
        let application = include_str!("session_application.rs");
        let workspace_activation = include_str!("../workspace_activation.rs");

        assert!(
            !workspace_activation.contains("initialize_snapshot_manager_for_workspace"),
            "read-only workspace activation must not attach the snapshot Runtime"
        );

        assert!(
            application
                .matches(".ensure_workspace_runtime_ownership(")
                .count()
                == 1,
            "Product application must delegate ownership to one Coordinator gate"
        );
        assert!(
            application
                .matches("self.ensure_runtime_ownership(&scope)")
                .count()
                >= 6,
            "Product attach and mutation paths must reuse one application helper"
        );
        assert!(
            !application.contains("RuntimeOwnershipKey")
                && !application.contains("WorkspaceRuntimeOwnership"),
            "Product application must not duplicate ownership primitives"
        );
    }
}
