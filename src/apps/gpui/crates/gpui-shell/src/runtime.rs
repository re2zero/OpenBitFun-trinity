//! Embedded OpenBitFun runtime bootstrap for the GPUI webview host.
//!
//! Mirrors the CLI composition path (`src/apps/cli`:
//! `initialize_core_services_for_deployment` + `CliRuntimeContext::build`):
//! `DeliveryProfile::Cli`, the Embedded runtime deployment, the reviewed CLI
//! owner-feature closure, and `CoreProductAgentRuntime`. The desktop
//! `src/apps/desktop` api modules are intentionally not imported — they bind
//! Tauri state and cannot be reused here.
//!
//! Core async work runs on a process-lifetime tokio runtime owned by this
//! module; the small [`RuntimeEvent`] channel only carries host-lifecycle
//! signals (bootstrap readiness/failure, tray actions, sleep-prevention state)
//! into the GPUI thread. The web face's product events travel through the
//! separate `web_host::event_pump` hop (r7 T8).
//!
//! r7 T21 retirement: this module used to be the native page bridge — session
//! list/transcript/tab state, management catalogs, settings mirrors and the
//! workbench projections all moved out with the native UI. What remains is the
//! assembly the web face and the shell-owned background services need.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result};
use openbitfun_agent_runtime::sdk::AgentRuntime;
#[cfg(test)]
use openbitfun_agent_runtime::sdk::PermissionRequest;
use openbitfun_core::agentic::system::{
    init_agentic_system_for_profile_with_runtime_ownership, select_agentic_system_profile,
};
use openbitfun_core::infrastructure::ai::AIClientFactory;
use openbitfun_core::infrastructure::try_get_path_manager_arc;
use openbitfun_core::product_assembly::{DeliveryProfile, ProductAssembler, ProductAssemblyInput};
use openbitfun_core::product_runtime::{
    build_local_runtime_services, ensure_product_dialog_scheduler, CoreProductAgentRuntime,
    CoreProductEventQueueOwner, CoreRuntimeServicesProvider,
};
use openbitfun_core::runtime_ownership::{CoreRuntimeOwnership, RuntimeDeployment};
#[cfg(feature = "webview")]
use openbitfun_core::service::config::types::GlobalConfig;
use openbitfun_core::service::config::{get_global_config_service, initialize_global_config};
use openbitfun_core::service::cron::CronWorkspaceRef;
use openbitfun_core::service::review_platform::ReviewRepositoryLocator;
use openbitfun_core::service::the_host::{
    RepairLoop, RepairLoopAction, RepairLoopConfig, ReviewPlatformMainCiProbe,
    ReviewPlatformRepairPrPublisher, StandingOrderRepairStarter, TheHostService, TheHostVerifier,
    TheHostVerifierConfig,
};
use openbitfun_core::service::workspace::{
    get_global_workspace_service, set_global_workspace_service, WorkspaceInfo, WorkspaceService,
};
use tokio::sync::mpsc;

/// Matches the CLI interactive buffer (`RUNTIME_EVENT_BUFFER`).
const RUNTIME_EVENT_BUFFER: usize = 256;
const ENTRYPOINT: &str = "gpui-shell";

/// How often the in-process the-host repair loop ticks.
const THE_HOST_LOOP_TICK_SECS: u64 = 60;

/// Assembly hook for the host verifier's acceptance command.
///
/// R0 has no settings surface for the loop's acceptance command, and without
/// one the loop verifies solely on green main-CI evidence — which cannot
/// happen before the repair branch lands, so a live repair could never reach
/// its draft PR. The switch-integration run sets this env var; the default
/// stays "no command" and keeps the green-main evidence path.
const THE_HOST_ACCEPTANCE_ENV: &str = "OPENBITFUN_GPUI_THE_HOST_ACCEPTANCE";

static RUNTIME_HANDLE: OnceLock<RuntimeHandle> = OnceLock::new();

/// Event sender parked at bootstrap so service-side tasks (the sleep
/// prevention config listener) can publish lifecycle facts without holding a
/// runtime handle.
static SHELL_EVENT_TX: OnceLock<mpsc::UnboundedSender<RuntimeEvent>> = OnceLock::new();

/// Host-lifecycle events crossing from service tasks into the GPUI window.
/// The web face's own product events do not ride this channel.
#[derive(Debug)]
#[allow(dead_code)]
pub(crate) enum RuntimeEvent {
    /// The embedded assembly is complete; starts the web-face event pump.
    Ready,
    /// The bootstrap failed; the window logs the reason instead of waiting.
    Failed(String),
    /// Sleep-prevention preference changed (published by the config
    /// listener; the web settings surface reads the value on demand).
    PreventSleepState(bool),
    /// Tray menu "show window".
    TrayShowWindow,
    /// Tray menu "mark all as read": the web face owns read receipts, so the
    /// shell forwards the intent to every live face as `tray://mark-all-read`.
    TrayMarkAllRead,
    /// Tray menu "quit".
    QuitRequested,
}

/// Publishes one lifecycle event into the window channel from anywhere in the
/// process (tray thread, service tasks). Events fired before the channel is
/// wired are dropped with a warning.
pub(crate) fn publish(event: RuntimeEvent) {
    match SHELL_EVENT_TX.get() {
        Some(tx) => {
            let _ = tx.send(event);
        }
        None => tracing::warn!("Dropping a runtime event before the shell channel is wired"),
    }
}

/// r7-webview T9: prepare the real workspace startup snapshot before the web
/// face injects its bootstrap globals (the desktop's
/// `prepare_workspace_startup_bootstrap_snapshot` shape).
///
/// Runs the profile/config/workspace-service initialization the async
/// bootstrap needs anyway (all of it idempotent) and returns `None` on any
/// failure, so the page falls back to the
/// `initialize_workspace_startup_state` command instead of painting a guess.
#[cfg(feature = "webview")]
pub(crate) async fn prepare_web_startup_workspace_state() -> Option<serde_json::Value> {
    if let Err(error) = select_agentic_system_profile(DeliveryProfile::Cli) {
        tracing::warn!("Web startup snapshot: profile selection failed: {error}");
        return None;
    }
    if let Err(error) = initialize_global_config().await {
        tracing::warn!("Web startup snapshot: config initialization failed: {error}");
        return None;
    }
    prepare_web_startup_face_config().await;
    let root = match std::env::current_dir() {
        Ok(root) => root,
        Err(error) => {
            tracing::warn!("Web startup snapshot: current directory unavailable: {error}");
            return None;
        }
    };
    let service = match get_global_workspace_service() {
        Some(service) => service,
        None => match WorkspaceService::new().await {
            Ok(service) => {
                let service = Arc::new(service);
                set_global_workspace_service(service.clone());
                service
            }
            Err(error) => {
                tracing::warn!("Web startup snapshot: workspace service failed: {error}");
                return None;
            }
        },
    };
    let workspace = match service.register_local_workspace_record(root).await {
        Ok(workspace) => workspace,
        Err(error) => {
            tracing::warn!("Web startup snapshot: workspace registration failed: {error}");
            return None;
        }
    };
    let snapshot =
        openbitfun_product_commands::commands::workspace::startup_state(&service, Some(&workspace))
            .await;
    match serde_json::to_value(snapshot) {
        Ok(value) => Some(value),
        Err(error) => {
            tracing::warn!("Web startup snapshot: serialization failed: {error}");
            None
        }
    }
}

/// r7-webview T14: prepare the config-backed first-paint facts (appearance
/// selection, locale, keybindings) the desktop reads from its config file
/// before the window exists. The shared config service is initialized by
/// [`prepare_web_startup_workspace_state`]; this only reads it.
///
/// r7 T21: the same read seeds the shell's close-button policy, which the
/// window close callback consults without a GPUI context.
#[cfg(feature = "webview")]
pub(crate) async fn prepare_web_startup_face_config() {
    let service = match openbitfun_core::service::config::get_global_config_service().await {
        Ok(service) => service,
        Err(error) => {
            tracing::warn!("Web startup face config: config service unavailable: {error}");
            return;
        }
    };
    let config: GlobalConfig = match service.get_config(None).await {
        Ok(config) => config,
        Err(error) => {
            tracing::warn!("Web startup face config: config read failed: {error}");
            return;
        }
    };
    let locale = openbitfun_core::service::i18n::LocaleId::from_str(&config.app.language)
        .unwrap_or_default();
    crate::shell::set_close_behavior(&config.app.close_button_behavior);
    let installed = crate::web_host::bootstrap::install_startup_face_config(
        Some(config.appearance.selection.clone()),
        locale.as_str().to_string(),
        config.app.keybindings,
    );
    if !installed {
        tracing::warn!("Web startup face config: bootstrap already assembled");
    }
}

/// Returns the embedded runtime handle once the bootstrap has finished.
pub(crate) fn runtime_handle() -> Option<&'static RuntimeHandle> {
    RUNTIME_HANDLE.get()
}

/// Process-lifetime view of the embedded assembly: the Agent Runtime SDK
/// facade (the web face's event pump subscribes its broadcast sources through
/// it), the active workspace record, and the workspace lease guard.
pub(crate) struct RuntimeHandle {
    agent_runtime: AgentRuntime,
    /// Workspace the shell's host-side requests resolve against. Shared with
    /// in-flight switches.
    workspace: Arc<RwLock<WorkspaceInfo>>,
    /// Process ownership guard: switching to another local workspace takes
    /// the same lease check the runtime performs before a turn, so a switch
    /// fails loudly instead of on the first turn.
    ownership: Arc<CoreRuntimeOwnership>,
    tokio: tokio::runtime::Handle,
    // Keeps the runtime event source attached for the process lifetime.
    _event_queue_owner: CoreProductEventQueueOwner,
}

use std::sync::RwLock;

impl RuntimeHandle {
    /// Active workspace record (canonical root).
    pub(crate) fn workspace(&self) -> WorkspaceInfo {
        self.workspace
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Agent Runtime SDK facade for the embedded assembly. The web-face event
    /// pump subscribes its broadcast sources through this handle (r7 T8).
    pub(crate) fn agent_runtime(&self) -> &AgentRuntime {
        &self.agent_runtime
    }

    /// Process-lifetime tokio handle for spawning service-side tasks.
    pub(crate) fn tokio_handle(&self) -> tokio::runtime::Handle {
        self.tokio.clone()
    }

    /// Switches the shell's active workspace record. The process-wide Agent
    /// Runtime is not rebuilt (core registers its coordinator once); the web
    /// face drives its own per-workspace reads, so the switch only takes the
    /// same lease check the runtime performs before a turn and updates the
    /// record the host resolves through.
    pub(crate) fn switch_workspace(&self, path: PathBuf) {
        let ownership = self.ownership.clone();
        let workspace = self.workspace.clone();
        self.tokio.spawn(async move {
            let record = match register_local_workspace_record(path.clone()).await {
                Ok(record) => record,
                Err(error) => {
                    tracing::error!(
                        "Workspace switch failed to resolve {path:?}: failed to open workspace: {error}"
                    );
                    return;
                }
            };
            if let Err(error) = ownership.ensure_local_workspace(&record.root_path) {
                let message = ownership.error_message(&error);
                tracing::error!("Workspace switch rejected for {}: {message}", record.name);
                return;
            }
            {
                let mut active = workspace
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                *active = record.clone();
            }
            tracing::info!(
                "Active workspace switched: id={}, root={}",
                record.id,
                record.root_path.display()
            );
        });
    }
}

/// Spawns the embedded runtime bootstrap on the process tokio runtime.
pub(crate) fn spawn_bootstrap(
    tokio: tokio::runtime::Handle,
    tx: mpsc::UnboundedSender<RuntimeEvent>,
) {
    let bootstrap_tx = tx.clone();
    tokio.spawn(async move {
        if let Err(error) = bootstrap(bootstrap_tx.clone()).await {
            tracing::error!("Embedded runtime bootstrap failed: {error:#}");
            let _ = bootstrap_tx.send(RuntimeEvent::Failed(format!("{error:#}")));
        }
    });
}

/// Assembles the embedded runtime following the CLI order of operations.
async fn bootstrap(tx: mpsc::UnboundedSender<RuntimeEvent>) -> Result<()> {
    // Service-side tasks publish through this sender; wire it before any
    // listener can fire so nothing is dropped on the startup path.
    let _ = SHELL_EVENT_TX.set(tx.clone());
    // Delivery profile must be selected before configuration canonicalization
    // initializes the global tool registry (same as CLI).
    select_agentic_system_profile(DeliveryProfile::Cli)
        .context("Failed to select agentic system delivery profile")?;

    initialize_global_config()
        .await
        .map_err(|error| anyhow::anyhow!("Failed to initialize global config service: {error}"))?;
    tracing::info!("Global config service initialized");

    // Locale from the config for the tray copy (the web page's own i18n runs
    // through the shared command domain).
    let locale = openbitfun_core::service::config::get_app_language().await;
    tracing::debug!("Bootstrap locale resolved: {}", locale.as_str());

    // M22: the tray comes up early so it is present while the runtime boots.
    // Label resolution needs the i18n service (already initialized on the UI
    // thread before the runtime bootstrap starts).
    crate::tray::spawn(locale, tx.clone()).await;

    let workspace_root = std::env::current_dir().context("Failed to read current directory")?;
    let path_manager =
        try_get_path_manager_arc().map_err(|error| anyhow::anyhow!(error.to_string()))?;
    let runtime_ownership = CoreRuntimeOwnership::fixed_workspace(
        path_manager.as_ref(),
        ENTRYPOINT,
        &workspace_root,
        RuntimeDeployment::Embedded,
    )
    .map_err(|error| {
        anyhow::anyhow!(error.startup_message(RuntimeDeployment::Embedded, ENTRYPOINT))
    })?;
    let runtime_ownership = Arc::new(runtime_ownership);
    tracing::info!(
        "Agent runtime ownership acquired for workspace {}",
        workspace_root.display()
    );

    AIClientFactory::initialize_global()
        .await
        .map_err(|error| anyhow::anyhow!("Failed to initialize global AIClientFactory: {error}"))?;

    let agentic_system = init_agentic_system_for_profile_with_runtime_ownership(
        DeliveryProfile::Cli,
        runtime_ownership.clone(),
    )
    .await
    .context("Failed to initialize agentic system")?;
    // Same coordinator ports the CLI wrapper installs for execution paths.
    agentic_system
        .coordinator
        .set_terminal_port(CoreRuntimeServicesProvider::terminal_port());
    agentic_system
        .coordinator
        .set_remote_exec_port(CoreRuntimeServicesProvider::remote_exec_port());
    tracing::info!("Agentic system initialized");

    let workspace = register_local_workspace_record(workspace_root).await?;
    tracing::info!(
        "Workspace record registered: id={}, root={}",
        workspace.id,
        workspace.root_path.display()
    );

    let scheduler = ensure_product_dialog_scheduler(&agentic_system);

    // r7-webview T9: the web face's neutral product command projection. It
    // shares this coordinator/scheduler/token-usage stack and the process-wide
    // permission manager with the shell runtime, and its journal is the very
    // journal the web event pump records into (so the backfill command and the
    // live pump prove contiguity against one truth).
    #[cfg(feature = "webview")]
    {
        let session_event_journal = Arc::new(match try_get_path_manager_arc() {
            Ok(path_manager) => openbitfun_agent_runtime::sdk::SessionEventJournal::new()
                .with_store(Arc::new(
                openbitfun_core::service::session_projection_store::FileSessionProjectionStore::new(
                    openbitfun_core::service::session_projection_store::runtime_event_log_dir(
                        &path_manager,
                    ),
                ),
            )),
            Err(error) => {
                tracing::warn!("Web-face runtime event log disabled: {error}");
                openbitfun_agent_runtime::sdk::SessionEventJournal::new()
            }
        });
        let workspace_service = get_global_workspace_service()
            .ok_or_else(|| anyhow::anyhow!("Workspace service unavailable for the web commands"))?;
        let config_service = get_global_config_service().await.map_err(|error| {
            anyhow::anyhow!("Config service unavailable for the web commands: {error}")
        })?;
        // r7-webview T19: the MiniApp owner (catalog, drafts, JS workers) over
        // this host's user root. The in-product tab presentation registry
        // lives in the web host module; the independent Shell executable and
        // system launcher installs stay outside this build (explicit
        // unsupported, never a fake surface).
        let miniapp_manager =
            openbitfun_product_commands::commands::miniapp::initialize_process_miniapp_manager(
                path_manager.clone(),
            )
            .await;
        // The dev tree keeps the worker host beside the desktop resources; a
        // packaged layout resolves through the shared candidate list.
        let dev_worker_host = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../desktop/resources/worker_host.js");
        let js_worker_pool = openbitfun_product_commands::commands::miniapp::build_worker_pool(
            path_manager.clone(),
            Some(dev_worker_host.as_path()),
        );
        let miniapp_services =
            openbitfun_product_commands::commands::miniapp::MiniAppCommandServices::new(
                miniapp_manager,
                js_worker_pool,
            );
        if !crate::web_host::miniapp_commands::install(miniapp_services, config_service.clone()) {
            tracing::warn!("MiniApp host state installed twice; keeping the first");
        }
        // The Agent-facing surface host (desktop `miniapp_web_host` parity).
        crate::web_host::miniapp_surface::install();
        // r7-webview T20: the SSH remote-workspace stack. Same construction the
        // desktop AppState performs, so both hosts share one transport and one
        // saved-connection store; the slots feed the session runtime (remote
        // agent turns), the files/git/skills domains, and the SSH command
        // domain wired below.
        let ssh_data_dir = if openbitfun_product_commands::state::e2e_storage_guard_enabled() {
            path_manager.user_data_dir().join("ssh")
        } else {
            dirs::data_local_dir()
                .unwrap_or_else(|| std::path::PathBuf::from("."))
                .join("OpenBitFun")
                .join("ssh")
        };
        let ssh_manager =
            openbitfun_core::service::remote_ssh::SSHConnectionManager::new(ssh_data_dir.clone());
        if let Err(error) = ssh_manager.load_saved_connections().await {
            tracing::error!("Failed to load saved SSH connections: {}", error);
        }
        if let Err(error) = ssh_manager.load_known_hosts().await {
            tracing::error!("Failed to load known SSH hosts: {}", error);
        }
        let remote_workspace_slot = Arc::new(tokio::sync::RwLock::new(
            None::<openbitfun_product_commands::state::RemoteWorkspace>,
        ));
        // Restore the persisted remote-workspace pointer for the reconnect flow
        // (desktop AppState::new parity). Startup never prunes a record: a
        // temporarily unreachable host keeps its saved workspace.
        match ssh_manager.load_remote_workspace().await {
            Ok(_) => {
                let workspaces = ssh_manager.get_remote_workspaces().await;
                if let Some(first) = workspaces.first() {
                    tracing::info!("Loaded {} persisted remote workspace(s)", workspaces.len());
                    *remote_workspace_slot.write().await =
                        Some(openbitfun_product_commands::state::RemoteWorkspace {
                            connection_id: first.connection_id.clone(),
                            remote_path: first.remote_path.clone(),
                            connection_name: first.connection_name.clone(),
                            ssh_host: first.ssh_host.clone(),
                        });
                }
            }
            Err(error) => {
                tracing::warn!("Failed to load persisted remote workspaces: {}", error)
            }
        }
        let ssh_manager = Arc::new(ssh_manager);
        let ssh_slot: openbitfun_product_commands::commands::remote_workspace::SshManagerSlot =
            Arc::new(tokio::sync::RwLock::new(Some((*ssh_manager).clone())));
        let remote_files_slot = Arc::new(tokio::sync::RwLock::new(Some(
            openbitfun_core::service::remote_ssh::RemoteFileService::new(Arc::new(
                tokio::sync::RwLock::new(Some((*ssh_manager).clone())),
            )),
        )));
        let remote_terminals_slot = Arc::new(tokio::sync::RwLock::new(Some(
            openbitfun_core::service::remote_ssh::RemoteTerminalManager::new(
                (*ssh_manager).clone(),
            ),
        )));
        let port_forwards = openbitfun_core::service::remote_ssh::global_port_forward_manager();
        port_forwards.set_ssh_manager((*ssh_manager).clone()).await;
        let remote_workspace_services = openbitfun_product_commands::commands::remote_workspace::RemoteWorkspaceCommandServices::new(
            openbitfun_product_commands::commands::remote_workspace::RemoteWorkspaceStore {
                ssh: ssh_slot.clone(),
                remote_files: remote_files_slot.clone(),
                remote_terminals: remote_terminals_slot.clone(),
                current: remote_workspace_slot,
            },
            port_forwards,
            openbitfun_product_commands::commands::remote_workspace::new_transfer_registry(),
        )
        .with_transfer_events(Arc::new(
            crate::web_host::remote_workspace_commands::WebTransferEventSink,
        ));
        // Register the shared SSH/file/terminal services up-front: a remote
        // workspace record opened from the catalog resolves its file and
        // terminal lookups before an explicit `remote_open_workspace` call.
        if let Err(error) = remote_workspace_services
            .register_remote_workspace_services()
            .await
        {
            tracing::warn!("Failed to register remote workspace services: {error}");
        }
        if !crate::web_host::remote_workspace_commands::install(remote_workspace_services) {
            tracing::warn!("SSH remote services installed twice; keeping the first");
        }
        let dispatch_services =
            openbitfun_product_commands::commands::dispatch::DispatchCommandServices::new(
                ssh_slot.clone(),
                path_manager.clone(),
            );
        if !crate::web_host::dispatch_commands::install(dispatch_services) {
            tracing::warn!("Dispatch services installed twice; keeping the first");
        }
        let desktop_runtime = openbitfun_product_commands::runtime::DesktopRuntimeContext::build(
            agentic_system.coordinator.clone(),
            scheduler.clone(),
            agentic_system.token_usage_service.clone(),
            workspace_service.clone(),
            ssh_slot.clone(),
            crate::web_host::commands::new_session_host_effects(),
            session_event_journal.clone(),
        )
        .map_err(|error| anyhow::anyhow!("Failed to build the web command runtime: {error}"))?;
        let filesystem_service = Arc::new(
            openbitfun_core::service::filesystem::FileSystemServiceFactory::create_default(),
        );
        // T13: local PTYs run on the shared terminal-core singleton; the event
        // loop below forwards PTY events onto the same face hop.
        let terminal_state =
            openbitfun_product_commands::commands::terminal::TerminalCommandState::new();
        // T15: the agent domains read the same registry/tool/config services
        // the shell runtime runs on.
        let agent_tool_registry = {
            let registry = openbitfun_core::agentic::tools::registry::get_global_tool_registry();
            let lock = registry.read().await;
            Arc::new(lock.get_all_tools())
        };
        let agent_services =
            openbitfun_product_commands::commands::agents::AgentsCommandServices::new(
                openbitfun_core::agentic::agents::get_agent_registry(),
                workspace_service.clone(),
                agent_tool_registry,
                config_service.clone(),
            )
            .with_external_sources(crate::web_host::commands::web_external_sources_hook);
        let skills_services =
            openbitfun_product_commands::commands::skills::SkillsCommandServices::new(
                config_service.clone(),
                workspace_service.clone(),
                remote_files_slot.clone(),
            );
        if !crate::web_host::commands::install(crate::web_host::commands::WebCommandContext {
            runtime: Arc::new(desktop_runtime),
            config_service,
            workspace_service: workspace_service.clone(),
            ssh: ssh_slot,
            files: openbitfun_product_commands::commands::files::FilesCommandServices::web_face(
                workspace_service.clone(),
                filesystem_service.clone(),
            )
            .with_remote_files(remote_files_slot),
            terminal: terminal_state.clone(),
            skills: skills_services,
            agents: agent_services,
            initial_workspace: workspace.clone(),
            tokio: tokio::runtime::Handle::current(),
        }) {
            tracing::warn!("Web command context installed twice; keeping the first");
        }
        crate::web_host::event_pump::start_terminal_event_loop(terminal_state);
        // T12: the shared file watcher serves the files domain here too; its
        // events ride the same hop the projected runtime events use, so the
        // page's `event.listen` subscriptions see file-system-changed.
        openbitfun_core::service::file_watch::initialize_file_watch_service(Arc::new(
            crate::web_host::event_pump::WebFaceEventEmitter,
        ));
        if !crate::web_host::event_pump::install_journal(session_event_journal) {
            tracing::warn!("Web-face event journal installed twice; keeping the first");
        }
        tracing::info!("Web-face product command context attached");
    }

    let (_, services) = build_local_runtime_services(&workspace.root_path, RUNTIME_EVENT_BUFFER)
        .context("Failed to build local runtime services")?;
    let parts = ProductAssembler::new()
        .assemble(ProductAssemblyInput::new(DeliveryProfile::Cli, services))
        .context("Failed to assemble GPUI shell product runtime")?;
    tracing::info!(
        "Product runtime assembled: profile={}, services={}, plugin_runtime={:?}",
        parts.plan().profile().id(),
        parts.service_availability().len(),
        parts.plugin_runtime().availability(),
    );
    let (services, _disabled_plugin_runtime) = parts.into_runtime_parts();

    let event_queue_owner = CoreProductEventQueueOwner::new(agentic_system.event_queue.clone());
    let cron_scheduler = scheduler.clone();
    let agent_runtime = CoreProductAgentRuntime::build_with_event_source(
        agentic_system.coordinator.clone(),
        scheduler,
        agentic_system.token_usage_service.clone(),
        event_queue_owner.runtime_source(),
        services,
    )
    .map_err(anyhow::Error::msg)
    .context("Failed to build Agent Runtime SDK")?;

    // M14: the shell hosts the same cron service the desktop hosts — the
    // shared jobs.json store guarded by the scheduling lease and the runner
    // loop for due jobs. The web scheduled-jobs domain manages it.
    let cron_service = openbitfun_core::service::cron::CronService::new(
        path_manager.clone(),
        agentic_system.coordinator.clone(),
        cron_scheduler,
    )
    .await
    .context("Failed to initialize cron service")?;
    openbitfun_core::service::cron::set_global_cron_service(cron_service.clone());
    cron_service.start();
    tracing::info!("Cron service initialized and started");

    // R0 T13: the the_host subject runs inside this shell process. The ledger
    // lands under the shell isolation root (this shell's PathManager), the
    // same CronService the standing orders schedule against, and a timer
    // drives the repair loop. There is no daemon: closing the shell stops the
    // loop (and with it every automatic trigger). r7 T21 retired the native
    // workbench page; the service and loop stay — they are product behavior,
    // not UI.
    let the_host_service = Arc::new(
        TheHostService::new(path_manager.clone())
            .await
            .context("Failed to initialize the the-host work-case service")?,
    );
    openbitfun_core::service::the_host::set_global_the_host_service(the_host_service.clone());
    the_host_service
        .set_standing_order_scheduler(cron_service.clone())
        .await;
    tracing::info!(
        "TheHost service initialized under the shell isolation root; standing-order scheduler attached"
    );

    let the_host_repository = ReviewRepositoryLocator::new(
        Some(workspace.id.clone()),
        workspace.root_path.display().to_string(),
    );
    let mut the_host_config = RepairLoopConfig::new(String::new(), workspace.root_path.clone());
    the_host_config.acceptance_command =
        the_host_acceptance_command(std::env::var(THE_HOST_ACCEPTANCE_ENV).ok());
    if let Some(command) = the_host_config.acceptance_command.as_deref() {
        tracing::info!(
            "TheHost verifier acceptance command from {THE_HOST_ACCEPTANCE_ENV}: {command}"
        );
    }
    let repair_loop = Arc::new(
        RepairLoop::new(
            the_host_service.clone(),
            Arc::new(ReviewPlatformMainCiProbe::new(
                the_host_repository.clone(),
                None,
            )),
            Arc::new(StandingOrderRepairStarter::new(
                the_host_service.clone(),
                cron_service.clone(),
                CronWorkspaceRef {
                    workspace_id: Some(workspace.id.clone()),
                    workspace_path: workspace.root_path.display().to_string(),
                    project_workspace_path: None,
                    execution_target: None,
                    remote_connection_id: None,
                    remote_ssh_host: None,
                },
            )),
            Some(Arc::new(TheHostVerifier::new(
                the_host_service.clone(),
                TheHostVerifierConfig::default(),
            ))),
            Arc::new(ReviewPlatformRepairPrPublisher::for_repository(
                the_host_repository,
                None,
            )),
            the_host_config,
        )
        .context("Failed to assemble the the-host repair loop")?,
    );
    let watched_branch = repair_loop.config().branch.clone();
    tokio::spawn({
        // Deliberately process-lifetime: this timer dies with the shell,
        // which is the explicit R0 stop contract (no daemon).
        let mut interval =
            tokio::time::interval(std::time::Duration::from_secs(THE_HOST_LOOP_TICK_SECS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        async move {
            loop {
                interval.tick().await;
                match repair_loop.tick().await {
                    Ok(tick) => {
                        let quiet_hold = tick
                            .actions
                            .iter()
                            .any(|action| matches!(action, RepairLoopAction::QuietHold { .. }));
                        tracing::info!(
                            "TheHost repair loop tick: branch={} signal={} quiet_hold={} actions={:?}",
                            tick.signal.branch,
                            tick.signal.state.as_str(),
                            quiet_hold,
                            tick.actions
                        );
                    }
                    Err(error) => tracing::warn!("TheHost repair loop tick failed: {error}"),
                }
            }
        }
    });
    tracing::info!(
        "TheHost repair loop started in the shell process (branch={}, tick={}s); closing the shell stops it",
        watched_branch,
        THE_HOST_LOOP_TICK_SECS
    );

    // M16: the shell hosts the workspace search service the desktop hosts —
    // the managed daemon lifecycle (with ripgrep/scan fallbacks) behind the
    // same config gate; availability is checked per search, not here.
    openbitfun_core::service::search::set_global_workspace_search_service(Arc::new(
        openbitfun_core::service::search::WorkspaceSearchService::new(),
    ));
    tracing::info!("Workspace search service initialized");

    // M21: the shell hosts the MCP service the CLI host hosts — the global
    // manager over the shared config store, servers started off the bootstrap
    // path so a slow spawn never blocks the window.
    match get_global_config_service().await {
        Ok(config_service) => {
            match openbitfun_core::service::mcp::MCPService::new(config_service) {
                Ok(service) => {
                    let service = Arc::new(service);
                    openbitfun_core::service::mcp::set_global_mcp_service(service.clone());
                    tracing::info!("MCP service initialized");
                    tokio::spawn(async move {
                        match service.server_manager().initialize_all().await {
                            Ok(()) => tracing::info!("MCP servers initialized"),
                            Err(error) => {
                                tracing::warn!("Failed to initialize MCP servers: {error}")
                            }
                        }
                    });
                }
                Err(error) => {
                    tracing::warn!("Failed to initialize MCP service: {error}");
                }
            }
        }
        Err(error) => tracing::warn!("Config service unavailable for MCP service: {error}"),
    }

    // E3-B5: the shell hosts the ACP client service the desktop host serves —
    // the external-agent surface the ACP agents domain reads and writes. The
    // clients are not started here: the page manages the configuration, and a
    // session starts an agent when it is selected.
    match get_global_config_service().await {
        Ok(config_service) => match try_get_path_manager_arc() {
            Ok(path_manager) => {
                match openbitfun_acp::AcpClientService::new(config_service, path_manager) {
                    Ok(service) => {
                        crate::acp::set_acp_client_service(service);
                        tracing::info!("ACP client service initialized");
                    }
                    Err(error) => {
                        tracing::warn!("Failed to initialize the ACP client service: {error}")
                    }
                }
            }
            Err(error) => {
                tracing::warn!("Path manager unavailable for the ACP client service: {error}")
            }
        },
        Err(error) => {
            tracing::warn!("Config service unavailable for the ACP client service: {error}")
        }
    }

    let handle = RuntimeHandle {
        agent_runtime,
        workspace: Arc::new(RwLock::new(workspace)),
        ownership: runtime_ownership,
        tokio: tokio::runtime::Handle::current(),
        _event_queue_owner: event_queue_owner,
    };
    let _ = RUNTIME_HANDLE.set(handle);
    let _ = tx.send(RuntimeEvent::Ready);
    tracing::info!("Embedded runtime ready");

    // r7 T15: the process-global backend event bus feeds the web page's
    // `event.listen` subscriptions (ACP permission requests, tool progress,
    // user-question notices). Without it an eliciting server strands a turn
    // with an invisible ask.
    install_backend_emitter(tokio::runtime::Handle::current());
    // r8: the relay account surface (GitHub identity sign-in, the relay
    // account session, device directory/presence routing) before the web face
    // can invoke any account command.
    #[cfg(feature = "webview")]
    tokio::spawn(crate::web_host::account_commands::install_account_surface());
    // G-SE1: apply the saved sleep preference and keep following config
    // imports/reloads.
    crate::sleep_prevention::spawn_config_listener();
    Ok(())
}

/// Registers a hidden workspace record for the shell's working directory,
/// sharing the workspace catalog with the desktop and CLI without touching
/// their opened/recent selection (same contract as the CLI).
async fn register_local_workspace_record(path: PathBuf) -> Result<WorkspaceInfo> {
    let service = if let Some(service) = get_global_workspace_service() {
        service
    } else {
        let service = Arc::new(
            WorkspaceService::new()
                .await
                .map_err(|error| anyhow::anyhow!(error.to_string()))?,
        );
        set_global_workspace_service(service.clone());
        service
    };
    service
        .register_local_workspace_record(path)
        .await
        .map_err(|error| anyhow::anyhow!(error.to_string()))
}

/// Trims the configured acceptance command; blank means "not configured".
fn the_host_acceptance_command(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Installs the process-global backend event emitter. Every bus event is
/// forwarded onto the web-face hop; the page's `event.listen` filter decides
/// what it renders (r7 T15).
fn install_backend_emitter(handle: tokio::runtime::Handle) {
    handle.spawn(async move {
        openbitfun_core::infrastructure::events::event_system::get_global_event_system()
            .set_emitter(Arc::new(ShellBackendEmitter))
            .await;
        tracing::info!("Backend event emitter installed for the web face");
    });
}

/// Forwards the backend event bus onto the web-face hop.
struct ShellBackendEmitter;

#[async_trait::async_trait]
impl openbitfun_events::EventEmitter for ShellBackendEmitter {
    async fn emit(&self, event_name: &str, payload: serde_json::Value) -> anyhow::Result<()> {
        // r7-webview T15: the web page consumes the same backend-event bus the
        // desktop webview receives (ACP permission requests, tool execution
        // progress, user-question notices, MCP interaction asks).
        #[cfg(feature = "webview")]
        {
            crate::web_host::event_pump::push_frontend_event(event_name, payload);
        }
        #[cfg(not(feature = "webview"))]
        {
            let _ = (event_name, payload);
        }
        Ok(())
    }
}

/// Minimal permission request for the web-face event-pump tests.
#[cfg(test)]
pub(crate) fn test_permission_request(request_id: &str) -> PermissionRequest {
    use openbitfun_agent_runtime::sdk::{PermissionRequestSource, PermissionRequestSourceKind};
    PermissionRequest {
        request_id: request_id.to_string(),
        round_id: "round-1".to_string(),
        order: 0,
        tool_call_id: Some("call-1".to_string()),
        project_path: None,
        project_id: "project".to_string(),
        session_id: "session".to_string(),
        agent_id: "Standard".to_string(),
        action: "test.action".to_string(),
        resources: vec!["resource-a".to_string()],
        save_resources: Vec::new(),
        source: PermissionRequestSource {
            kind: PermissionRequestSourceKind::ToolCall,
            identity: "test".to_string(),
        },
        delegation: None,
        display_metadata: Default::default(),
    }
}
