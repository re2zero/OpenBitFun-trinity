//! Managed standing orders: the idempotent sync between the the_host ledger
//! and ordinary cron jobs (R0 trigger seam).
//!
//! A standing order is a managed cron job: the cron job stays the scheduling
//! source of truth — it owns the schedule and the enable state — while the
//! registry here carries the managed linkage (order id, cron job id, case
//! id), the injected prompt, and a displayable schedule reference. Create,
//! enable/disable, and delete reconcile against the scheduler idempotently.
//! Writes fail loudly when the scheduler cannot serve them (a standing order
//! must never fake success), while cron-side drift discovered while reading
//! lands as a loud defect on the sync read model, never as a silent ledger
//! mutation. The scheduler is a narrow port so the sync stays testable
//! without the coordinator runtime.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use log::info;
use tokio::sync::RwLock;

use crate::service::cron::{
    CreateCronJobRequest, CronJob, CronJobPayload, CronJobTarget, CronLaunchSpec, CronSchedule,
    CronWorkspaceRef, UpdateCronJobRequest,
};
use crate::util::errors::{OpenBitFunError, OpenBitFunResult};
use openbitfun_product_domains::the_host::{StandingOrder, SubjectIdentity};

use super::service::{unknown_case_error, TheHostService};
use super::store::generate_standing_order_id;

/// Narrow scheduling seam behind the managed sync. The production adapter
/// wraps `CronService`; tests inject an in-memory fake.
#[async_trait]
pub trait StandingOrderScheduler: Send + Sync {
    async fn create_managed_job(&self, request: CreateCronJobRequest) -> OpenBitFunResult<CronJob>;
    async fn managed_job(&self, job_id: &str) -> Option<CronJob>;
    async fn set_managed_job_enabled(
        &self,
        job_id: &str,
        enabled: bool,
    ) -> OpenBitFunResult<CronJob>;
    /// `Ok(false)` when the job is already gone: deletes are idempotent.
    async fn delete_managed_job(&self, job_id: &str) -> OpenBitFunResult<bool>;
    /// Triggers one immediate run of a managed job. The repair loop calls this
    /// to start a repair turn as soon as a case opens instead of waiting for
    /// the next scheduled slot.
    async fn run_managed_job_now(&self, job_id: &str) -> OpenBitFunResult<CronJob>;
    /// Replaces the managed job's prompt payload. The repair loop refreshes the
    /// prompt before every attempt so the turn always sees the current red
    /// revision, failing checks, and attempt number.
    async fn update_managed_job_prompt(
        &self,
        job_id: &str,
        prompt: String,
    ) -> OpenBitFunResult<CronJob>;
}

#[async_trait]
impl StandingOrderScheduler for crate::service::cron::CronService {
    async fn create_managed_job(&self, request: CreateCronJobRequest) -> OpenBitFunResult<CronJob> {
        self.create_job(request).await
    }

    async fn managed_job(&self, job_id: &str) -> Option<CronJob> {
        self.get_job(job_id).await
    }

    async fn set_managed_job_enabled(
        &self,
        job_id: &str,
        enabled: bool,
    ) -> OpenBitFunResult<CronJob> {
        self.set_job_enabled(job_id, enabled).await
    }

    async fn delete_managed_job(&self, job_id: &str) -> OpenBitFunResult<bool> {
        self.delete_job(job_id).await
    }

    async fn run_managed_job_now(&self, job_id: &str) -> OpenBitFunResult<CronJob> {
        self.run_job_now(job_id).await
    }

    async fn update_managed_job_prompt(
        &self,
        job_id: &str,
        prompt: String,
    ) -> OpenBitFunResult<CronJob> {
        self.update_job(
            job_id,
            UpdateCronJobRequest {
                payload: Some(CronJobPayload { text: prompt }),
                ..Default::default()
            },
        )
        .await
    }
}

/// One standing order plus the cron-side defect observed while reconciling,
/// if any. Defects are surfaced for read models and warned; the ledger is
/// never silently mutated to hide them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandingOrderSyncState {
    pub order: StandingOrder,
    pub defect: Option<String>,
}

/// Registry state of the managed sync: orders plus the installed scheduler.
pub(super) struct StandingOrders {
    orders: Arc<RwLock<HashMap<String, StandingOrder>>>,
    scheduler: Arc<RwLock<Option<Arc<dyn StandingOrderScheduler>>>>,
}

impl StandingOrders {
    pub(super) async fn load(store: &super::store::TheHostCaseStore) -> OpenBitFunResult<Self> {
        let orders: HashMap<String, StandingOrder> = store
            .load_standing_orders()
            .await?
            .into_iter()
            .map(|order| (order.id.clone(), order))
            .collect();
        Ok(Self {
            orders: Arc::new(RwLock::new(orders)),
            scheduler: Arc::new(RwLock::new(None)),
        })
    }
}

fn unknown_standing_order_error(case_id: &str) -> OpenBitFunError {
    OpenBitFunError::validation(format!("TheHost work case {case_id} has no standing order"))
}

fn scheduler_unavailable_error() -> OpenBitFunError {
    OpenBitFunError::service(
        "Standing-order scheduler is unavailable; refusing to fake the managed operation"
            .to_string(),
    )
}

/// Displayable schedule reference used for sync reconciliation and read
/// models; the cron job remains the parseable scheduling source of truth.
fn standing_schedule_ref(schedule: &CronSchedule) -> String {
    match schedule {
        CronSchedule::At { at } => format!("at {at}"),
        CronSchedule::Every { every_ms, .. } => format!("every {every_ms}ms"),
        CronSchedule::Cron { expr, tz } => tz
            .as_ref()
            .map_or_else(|| expr.clone(), |tz| format!("{expr} ({tz})")),
    }
}

impl TheHostService {
    /// Installs the scheduling seam behind the managed sync. The production
    /// host wires the cron service adapter after both services exist.
    pub async fn set_standing_order_scheduler(&self, scheduler: Arc<dyn StandingOrderScheduler>) {
        *self.standing.scheduler.write().await = Some(scheduler);
    }

    /// Every registered standing order, ordered by id.
    pub async fn list_standing_orders(&self) -> Vec<StandingOrder> {
        let orders = self.standing.orders.read().await;
        let mut listed: Vec<StandingOrder> = orders.values().cloned().collect();
        listed.sort_by(|left, right| left.id.cmp(&right.id));
        listed
    }

    /// The standing order registered for one work case, if any.
    pub async fn standing_order_for_case(&self, case_id: &str) -> Option<StandingOrder> {
        self.standing
            .orders
            .read()
            .await
            .values()
            .find(|order| order.case_id == case_id)
            .cloned()
    }

    /// The standing order whose managed cron job is `cron_job_id`, if any.
    /// Run-attribution resolves cron turns through this lookup, so it stays a
    /// pure registry read: no scheduler involvement, usable off-line.
    pub async fn standing_order_for_cron_job(&self, cron_job_id: &str) -> Option<StandingOrder> {
        self.standing
            .orders
            .read()
            .await
            .values()
            .find(|order| order.cron_job_id == cron_job_id)
            .cloned()
    }

    /// Registers one standing order for one live work case and creates its
    /// managed cron job. The case gets at most one standing order; the cron
    /// job id becomes the case's `standing_order_id` ledger link. Scheduler
    /// failures fail loudly and create nothing.
    pub async fn create_standing_order(
        &self,
        case_id: &str,
        prompt: String,
        schedule: CronSchedule,
        workspace: CronWorkspaceRef,
    ) -> OpenBitFunResult<StandingOrder> {
        let prompt = prompt.trim().to_string();
        if prompt.is_empty() {
            return Err(OpenBitFunError::validation(
                "TheHost standing order prompt must not be empty".to_string(),
            ));
        }
        let case = self
            .get_case(case_id)
            .await
            .ok_or_else(|| unknown_case_error(case_id))?;
        if case.state.is_terminal() {
            return Err(OpenBitFunError::validation(format!(
                "TheHost work case {} is {} and can no longer take a standing order",
                case.id,
                case.state.as_str()
            )));
        }
        if case.standing_order_id.is_some() {
            return Err(OpenBitFunError::validation(format!(
                "TheHost work case {} already has a standing order",
                case.id
            )));
        }
        let scheduler = self
            .standing
            .scheduler
            .read()
            .await
            .clone()
            .ok_or_else(scheduler_unavailable_error)?;

        let request = CreateCronJobRequest {
            name: format!("the_host: {} ({})", case.title, case.id),
            schedule: schedule.clone(),
            payload: CronJobPayload {
                text: prompt.clone(),
            },
            report_policy: Default::default(),
            enabled: true,
            target: CronJobTarget::Workspace {
                workspace,
                // The cron service's own launch default ("Standard"); the
                // real loop can narrow the agent when it lands.
                launch: CronLaunchSpec {
                    agent_type: "Standard".to_string(),
                    model_id: None,
                },
            },
        };
        let job = scheduler
            .create_managed_job(request)
            .await
            .map_err(|error| {
                OpenBitFunError::service(format!(
                    "TheHost standing order cron job creation failed: {error}"
                ))
            })?;

        let order = StandingOrder {
            id: {
                let orders = self.standing.orders.read().await;
                generate_standing_order_id(&orders)
            },
            cron_job_id: job.id.clone(),
            case_id: case.id.clone(),
            prompt,
            schedule_ref: standing_schedule_ref(&schedule),
        };

        {
            let _guard = self.mutation_lock.lock().await;
            // Another create won the race while the job was being made — or
            // an earlier link write left a registry record behind: either
            // way one case keeps at most one order, and the fresh job rolls
            // back so no unmanaged trigger remains.
            let link_conflict = self
                .get_case(case_id)
                .await
                .and_then(|case| case.standing_order_id)
                .is_some();
            let registry_conflict = self
                .standing
                .orders
                .read()
                .await
                .values()
                .any(|order| order.case_id == case.id);
            if link_conflict || registry_conflict {
                if let Err(error) = scheduler.delete_managed_job(&job.id).await {
                    log::warn!(
                        "TheHost standing order rollback failed to delete the fresh cron job: job={} error={}",
                        job.id, error
                    );
                }
                return Err(OpenBitFunError::validation(format!(
                    "TheHost work case {} already has a standing order",
                    case.id
                )));
            }
            let mut persist_error = None;
            {
                let mut orders = self.standing.orders.write().await;
                orders.insert(order.id.clone(), order.clone());
                if let Err(error) = self.persist_standing_orders_locked(&orders).await {
                    orders.remove(&order.id);
                    persist_error = Some(error);
                }
            }
            if let Some(error) = persist_error {
                if let Err(error) = scheduler.delete_managed_job(&job.id).await {
                    log::warn!(
                        "TheHost standing order rollback failed to delete the fresh cron job: job={} error={}",
                        job.id, error
                    );
                }
                return Err(error);
            }
        }

        // The ledger link is recoverable from the registry, so its write is
        // best-effort: a failed link leaves the registry authoritative. The
        // link runs in tick context, so the audit note carries the constant
        // unhashed runtime identity, same as every loop-written event.
        if let Err(error) = self
            .set_standing_order(
                case_id,
                Some(job.id.clone()),
                Some(SubjectIdentity::current_unhashed()),
            )
            .await
        {
            log::warn!(
                "TheHost standing order case link write failed: case={} job={} error={}",
                case_id,
                job.id,
                error
            );
        }
        info!(
            "TheHost standing order created: order={} case={} job={} schedule={}",
            order.id, case_id, job.id, order.schedule_ref
        );
        Ok(order)
    }

    /// Enables or disables the standing order's managed cron job. The cron
    /// job owns the enable state, so a failed write fails loudly instead of
    /// pretending the request landed.
    pub async fn set_standing_order_enabled(
        &self,
        case_id: &str,
        enabled: bool,
    ) -> OpenBitFunResult<StandingOrder> {
        let order = self
            .standing_order_for_case(case_id)
            .await
            .ok_or_else(|| unknown_standing_order_error(case_id))?;
        let scheduler = self
            .standing
            .scheduler
            .read()
            .await
            .clone()
            .ok_or_else(scheduler_unavailable_error)?;
        scheduler
            .set_managed_job_enabled(&order.cron_job_id, enabled)
            .await
            .map_err(|error| {
                OpenBitFunError::service(format!(
                    "TheHost standing order enable write failed: job={} error={}",
                    order.cron_job_id, error
                ))
            })?;
        info!("TheHost standing order {}: enabled={}", order.id, enabled);
        Ok(order)
    }

    /// Deletes the standing order of one work case: removes the managed cron
    /// job first (so nothing can fire unmanaged), then the registry record
    /// and the case link. Already-deleted orders are idempotent no-ops.
    pub async fn delete_standing_order(&self, case_id: &str) -> OpenBitFunResult<bool> {
        let Some(order) = self.standing_order_for_case(case_id).await else {
            return Ok(false);
        };
        let scheduler = self
            .standing
            .scheduler
            .read()
            .await
            .clone()
            .ok_or_else(scheduler_unavailable_error)?;
        // Ok(false) simply means the cron side already lost the job; either
        // way the managed record can go.
        scheduler.delete_managed_job(&order.cron_job_id).await?;

        {
            let _guard = self.mutation_lock.lock().await;
            let persist_error;
            {
                let mut orders = self.standing.orders.write().await;
                orders.remove(&order.id);
                persist_error = self.persist_standing_orders_locked(&orders).await.err();
            }
            if let Some(error) = persist_error {
                // Keep the record readable: the job is gone but the ledger
                // must still know the order existed until the write succeeds.
                let mut orders = self.standing.orders.write().await;
                orders.insert(order.id.clone(), order.clone());
                return Err(error);
            }
        }
        // The link clear goes through the case mutation path, which takes
        // the mutation lock itself, so it stays outside the block above.
        // Tick context: the audit note carries the constant unhashed
        // runtime identity.
        if let Err(error) = self
            .set_standing_order(case_id, None, Some(SubjectIdentity::current_unhashed()))
            .await
        {
            log::warn!(
                "TheHost standing order case link clear failed: case={} error={}",
                case_id,
                error
            );
        }
        info!(
            "TheHost standing order deleted: order={} case={}",
            order.id, case_id
        );
        Ok(true)
    }

    /// Reconciles every registered order against the scheduler. Cron-side
    /// drift (scheduler absent, job missing) lands as a loud defect on the
    /// read model; nothing here mutates the ledger.
    pub async fn standing_order_sync_states(&self) -> Vec<StandingOrderSyncState> {
        let orders = self.list_standing_orders().await;
        let scheduler = self.standing.scheduler.read().await.clone();
        let mut states = Vec::with_capacity(orders.len());
        for order in orders {
            let defect = match &scheduler {
                None => {
                    let defect = "standing-order scheduler is unavailable".to_string();
                    log::warn!(
                        "TheHost standing order defect: order={} job={} defect={defect}",
                        order.id,
                        order.cron_job_id
                    );
                    Some(defect)
                }
                Some(scheduler) => match scheduler.managed_job(&order.cron_job_id).await {
                    Some(_) => None,
                    None => {
                        let defect = "managed cron job is missing from the scheduler".to_string();
                        log::warn!(
                            "TheHost standing order defect: order={} job={} defect={defect}",
                            order.id,
                            order.cron_job_id
                        );
                        Some(defect)
                    }
                },
            };
            states.push(StandingOrderSyncState { order, defect });
        }
        states
    }

    /// Serializes the registry to disk. Callers hold the service mutation
    /// lock; the lock only guards cross-store consistency, not this write.
    async fn persist_standing_orders_locked(
        &self,
        orders: &HashMap<String, StandingOrder>,
    ) -> OpenBitFunResult<()> {
        let snapshot: Vec<StandingOrder> = orders.values().cloned().collect();
        self.store.save_standing_orders(&snapshot).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    use crate::infrastructure::PathManager;
    use openbitfun_product_domains::the_host::WorkCaseState;

    use super::super::test_support::FakeScheduler;

    fn temp_user_root() -> PathBuf {
        std::env::temp_dir().join(format!(
            "openbitfun_the_host_standing_test_{}",
            uuid::Uuid::new_v4().simple()
        ))
    }

    async fn new_service_with_scheduler() -> (TheHostService, Arc<FakeScheduler>, String) {
        let service = TheHostService::new(Arc::new(PathManager::with_user_root_for_tests(
            temp_user_root(),
        )))
        .await
        .expect("the_host service creation");
        let case = service
            .create_case("keep main green".to_string(), None)
            .await
            .expect("create case");
        let scheduler = Arc::new(FakeScheduler::new());
        service
            .set_standing_order_scheduler(scheduler.clone())
            .await;
        (service, scheduler, case.id)
    }

    fn hourly_schedule() -> CronSchedule {
        CronSchedule::Every {
            every_ms: 3_600_000,
            anchor_ms: None,
        }
    }

    fn workspace_ref() -> CronWorkspaceRef {
        CronWorkspaceRef {
            workspace_id: None,
            workspace_path: "/repos/demo".to_string(),
            project_workspace_path: None,
            execution_target: None,
            remote_connection_id: None,
            remote_ssh_host: None,
        }
    }

    #[tokio::test]
    async fn the_host_standing_create_links_case_and_registry() {
        let (service, scheduler, case_id) = new_service_with_scheduler().await;

        let order = service
            .create_standing_order(
                &case_id,
                "  keep main green  ".to_string(),
                hourly_schedule(),
                workspace_ref(),
            )
            .await
            .expect("create standing order");

        // Registry carries the managed linkage, the trimmed prompt, and a
        // displayable schedule reference.
        assert!(order.id.starts_with("so_"));
        let job = scheduler
            .managed_job(&order.cron_job_id)
            .await
            .expect("managed cron job exists");
        assert!(job.enabled, "fresh orders start enabled");
        assert_eq!(job.payload.text, "keep main green");
        assert!(job.name.contains(&case_id), "managed name names the case");
        assert_eq!(order.schedule_ref, "every 3600000ms");

        // The ledger links the case to the cron job; the registry agrees.
        let case = service.get_case(&case_id).await.expect("case");
        assert_eq!(
            case.standing_order_id.as_deref(),
            Some(order.cron_job_id.as_str())
        );
        let listed = service.list_standing_orders().await;
        assert_eq!(listed, vec![order.clone()]);
        assert_eq!(service.standing_order_for_case(&case_id).await, Some(order));

        // One case, one standing order.
        let error = service
            .create_standing_order(
                &case_id,
                "again".to_string(),
                hourly_schedule(),
                workspace_ref(),
            )
            .await
            .expect_err("second order on the same case must be rejected");
        assert!(error.to_string().contains("already has a standing order"));
    }

    #[tokio::test]
    async fn the_host_standing_enable_disable_reconciles_idempotently() {
        let (service, scheduler, case_id) = new_service_with_scheduler().await;
        let order = service
            .create_standing_order(
                &case_id,
                "fix it".to_string(),
                hourly_schedule(),
                workspace_ref(),
            )
            .await
            .expect("create");

        service
            .set_standing_order_enabled(&case_id, false)
            .await
            .expect("disable");
        service
            .set_standing_order_enabled(&case_id, false)
            .await
            .expect("disable again stays idempotent");
        assert!(
            !scheduler
                .managed_job(&order.cron_job_id)
                .await
                .expect("job")
                .enabled,
            "cron job owns the enable state"
        );
        service
            .set_standing_order_enabled(&case_id, true)
            .await
            .expect("enable");
        assert!(
            scheduler
                .managed_job(&order.cron_job_id)
                .await
                .expect("job")
                .enabled
        );

        // Reconciliation sees no drift while cron agrees.
        let states = service.standing_order_sync_states().await;
        assert_eq!(states.len(), 1);
        assert_eq!(states[0].defect, None);

        // Cron-side drift: the job vanished under us. The read model warns
        // via the defect; enable writes fail loudly; nothing fakes success.
        scheduler.drop_job(&order.cron_job_id);
        let states = service.standing_order_sync_states().await;
        assert!(states[0]
            .defect
            .as_deref()
            .is_some_and(|defect| defect.contains("missing from the scheduler")));
        service
            .set_standing_order_enabled(&case_id, false)
            .await
            .expect_err("enable write against a missing job must fail loudly");
    }

    #[tokio::test]
    async fn the_host_standing_delete_is_idempotent_and_clears_case_link() {
        let (service, scheduler, case_id) = new_service_with_scheduler().await;
        let order = service
            .create_standing_order(
                &case_id,
                "fix it".to_string(),
                hourly_schedule(),
                workspace_ref(),
            )
            .await
            .expect("create");

        let deleted = service
            .delete_standing_order(&case_id)
            .await
            .expect("delete");
        assert!(deleted);
        assert!(
            scheduler.managed_job(&order.cron_job_id).await.is_none(),
            "managed cron job must be gone"
        );
        let case = service.get_case(&case_id).await.expect("case");
        assert_eq!(case.standing_order_id, None, "case link cleared");
        assert!(service.list_standing_orders().await.is_empty());

        let deleted = service
            .delete_standing_order(&case_id)
            .await
            .expect("delete again");
        assert!(!deleted, "already-deleted orders are idempotent no-ops");
    }

    #[tokio::test]
    async fn the_host_standing_create_requires_scheduler_and_live_case() {
        // No scheduler installed: creation refuses loudly, nothing appears.
        let service = TheHostService::new(Arc::new(PathManager::with_user_root_for_tests(
            temp_user_root(),
        )))
        .await
        .expect("service");
        let case = service
            .create_case("unscheduled".to_string(), None)
            .await
            .expect("create case");
        let error = service
            .create_standing_order(
                &case.id,
                "p".to_string(),
                hourly_schedule(),
                workspace_ref(),
            )
            .await
            .expect_err("missing scheduler must fail loudly");
        assert!(error.to_string().contains("scheduler is unavailable"));
        assert!(service.list_standing_orders().await.is_empty());
        assert_eq!(
            service
                .get_case(&case.id)
                .await
                .expect("case")
                .standing_order_id,
            None
        );

        // Broken scheduler: the failed create leaves nothing behind.
        let (service, scheduler, case_id) = new_service_with_scheduler().await;
        scheduler.fail_creates(true);
        let error = service
            .create_standing_order(
                &case_id,
                "p".to_string(),
                hourly_schedule(),
                workspace_ref(),
            )
            .await
            .expect_err("scheduler failure must fail loudly");
        assert!(error.to_string().contains("cron job creation failed"));
        assert!(service.list_standing_orders().await.is_empty());
        assert_eq!(
            service
                .get_case(&case_id)
                .await
                .expect("case")
                .standing_order_id,
            None
        );

        // Terminal cases and unknown cases are rejected before any job fires.
        service
            .transition_case(&case_id, WorkCaseState::Cancelled)
            .await
            .expect("cancel");
        scheduler.fail_creates(false);
        let error = service
            .create_standing_order(
                &case_id,
                "p".to_string(),
                hourly_schedule(),
                workspace_ref(),
            )
            .await
            .expect_err("terminal cases take no orders");
        assert!(error
            .to_string()
            .contains("can no longer take a standing order"));
        service
            .create_standing_order(
                "case_missing",
                "p".to_string(),
                hourly_schedule(),
                workspace_ref(),
            )
            .await
            .expect_err("unknown cases take no orders");
        let (service, _scheduler, case_id) = new_service_with_scheduler().await;
        let error = service
            .create_standing_order(
                &case_id,
                "   ".to_string(),
                hourly_schedule(),
                workspace_ref(),
            )
            .await
            .expect_err("empty prompt rejected");
        assert!(error.to_string().contains("prompt must not be empty"));
    }

    #[tokio::test]
    async fn the_host_standing_registry_survives_reload() {
        let user_root = temp_user_root();
        let order = {
            let service = TheHostService::new(Arc::new(PathManager::with_user_root_for_tests(
                user_root.clone(),
            )))
            .await
            .expect("service");
            let case = service
                .create_case("durable order".to_string(), None)
                .await
                .expect("create case");
            let scheduler = Arc::new(FakeScheduler::new());
            service
                .set_standing_order_scheduler(scheduler.clone())
                .await;
            let order = service
                .create_standing_order(
                    &case.id,
                    "keep going".to_string(),
                    hourly_schedule(),
                    workspace_ref(),
                )
                .await
                .expect("create");
            order
        };
        let service =
            TheHostService::new(Arc::new(PathManager::with_user_root_for_tests(user_root)))
                .await
                .expect("reload");
        let listed = service.list_standing_orders().await;
        assert_eq!(listed, vec![order], "registry survives the reload");
        let case = listed[0].case_id.clone();
        assert_eq!(
            service
                .get_case(&case)
                .await
                .expect("case")
                .standing_order_id,
            Some(listed[0].cron_job_id.clone())
        );
    }
}
