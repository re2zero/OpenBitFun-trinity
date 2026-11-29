//! Shared in-memory fixtures for the_host service tests.
//!
//! Only compiled for tests that enable the cron-backed features; production
//! code never sees these types.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use async_trait::async_trait;

use crate::service::cron::{CreateCronJobRequest, CronJob, CronJobPayload, CronJobState};
use crate::util::errors::{OpenBitFunError, OpenBitFunResult};

use super::standing::StandingOrderScheduler;

/// In-memory stand-in for the cron service behind the standing-order sync.
pub(super) struct FakeScheduler {
    jobs: Mutex<HashMap<String, CronJob>>,
    fail_creates: AtomicBool,
    fail_run_now: AtomicBool,
    next_job_id: AtomicUsize,
    run_now_calls: AtomicUsize,
}

impl FakeScheduler {
    pub(super) fn new() -> Self {
        Self {
            jobs: Mutex::new(HashMap::new()),
            fail_creates: AtomicBool::new(false),
            fail_run_now: AtomicBool::new(false),
            next_job_id: AtomicUsize::new(1),
            run_now_calls: AtomicUsize::new(0),
        }
    }

    pub(super) fn drop_job(&self, job_id: &str) {
        self.jobs.lock().expect("fake jobs lock").remove(job_id);
    }

    pub(super) fn fail_creates(&self, fail: bool) {
        self.fail_creates.store(fail, Ordering::SeqCst);
    }

    pub(super) fn fail_run_now(&self, fail: bool) {
        self.fail_run_now.store(fail, Ordering::SeqCst);
    }

    pub(super) fn run_now_calls(&self) -> usize {
        self.run_now_calls.load(Ordering::SeqCst)
    }

    /// Simulates the cron worker finishing the turn of `job_id`: the pending
    /// trigger and the active turn disappear from the job runtime state.
    pub(super) fn finish_turn(&self, job_id: &str) {
        let mut jobs = self.jobs.lock().expect("fake jobs lock");
        if let Some(job) = jobs.get_mut(job_id) {
            job.state.pending_trigger_at_ms = None;
            job.state.active_turn_id = None;
            job.state.retry_at_ms = None;
        }
    }

    pub(super) fn job_for_case(&self, case_id: &str) -> Option<CronJob> {
        self.jobs
            .lock()
            .expect("fake jobs lock")
            .values()
            .find(|job| job.name.contains(case_id))
            .cloned()
    }
}

#[async_trait]
impl StandingOrderScheduler for FakeScheduler {
    async fn create_managed_job(&self, request: CreateCronJobRequest) -> OpenBitFunResult<CronJob> {
        if self.fail_creates.load(Ordering::SeqCst) {
            return Err(OpenBitFunError::service(
                "fake scheduler create failure".to_string(),
            ));
        }
        let id = format!(
            "cron_fake_{}",
            self.next_job_id.fetch_add(1, Ordering::SeqCst)
        );
        let now = super::service::now_ms();
        let job = CronJob {
            id,
            name: request.name,
            schedule: request.schedule,
            payload: request.payload,
            report_policy: request.report_policy,
            enabled: request.enabled,
            target: request.target,
            created_at_ms: now,
            config_updated_at_ms: now,
            updated_at_ms: now,
            state: CronJobState::default(),
        };
        self.jobs
            .lock()
            .expect("fake jobs lock")
            .insert(job.id.clone(), job.clone());
        Ok(job)
    }

    async fn managed_job(&self, job_id: &str) -> Option<CronJob> {
        self.jobs
            .lock()
            .expect("fake jobs lock")
            .get(job_id)
            .cloned()
    }

    async fn set_managed_job_enabled(
        &self,
        job_id: &str,
        enabled: bool,
    ) -> OpenBitFunResult<CronJob> {
        let mut jobs = self.jobs.lock().expect("fake jobs lock");
        let job = jobs
            .get_mut(job_id)
            .ok_or_else(|| OpenBitFunError::service(format!("fake cron job {job_id} not found")))?;
        job.enabled = enabled;
        Ok(job.clone())
    }

    async fn delete_managed_job(&self, job_id: &str) -> OpenBitFunResult<bool> {
        Ok(self
            .jobs
            .lock()
            .expect("fake jobs lock")
            .remove(job_id)
            .is_some())
    }

    async fn run_managed_job_now(&self, job_id: &str) -> OpenBitFunResult<CronJob> {
        if self.fail_run_now.load(Ordering::SeqCst) {
            return Err(OpenBitFunError::service(
                "fake scheduler run-now failure".to_string(),
            ));
        }
        self.run_now_calls.fetch_add(1, Ordering::SeqCst);
        let now = super::service::now_ms();
        let mut jobs = self.jobs.lock().expect("fake jobs lock");
        let job = jobs
            .get_mut(job_id)
            .ok_or_else(|| OpenBitFunError::service(format!("fake cron job {job_id} not found")))?;
        job.state.mark_manual_trigger(now);
        job.updated_at_ms = now;
        Ok(job.clone())
    }

    async fn update_managed_job_prompt(
        &self,
        job_id: &str,
        prompt: String,
    ) -> OpenBitFunResult<CronJob> {
        let mut jobs = self.jobs.lock().expect("fake jobs lock");
        let job = jobs
            .get_mut(job_id)
            .ok_or_else(|| OpenBitFunError::service(format!("fake cron job {job_id} not found")))?;
        job.payload = CronJobPayload { text: prompt };
        Ok(job.clone())
    }
}
