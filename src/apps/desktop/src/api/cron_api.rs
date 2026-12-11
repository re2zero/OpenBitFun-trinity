//! Scheduled jobs API (r7 T16 thin shell).
//!
//! The command bodies live in `openbitfun-product-commands::commands::cron` so
//! the desktop and the GPUI web host share one projection of the core
//! `CronService`. The re-exports keep the existing `api::cron_api::*` paths
//! (the desktop `lib.rs` imports the module with a glob) and the Tauri
//! registration unchanged.

use openbitfun_core::service::cron::{CreateCronJobRequest, CronJob};

pub use openbitfun_product_commands::commands::cron::{
    DeleteCronJobRequest, ListCronJobsRequest, UpdateCronJobCommandRequest,
};

fn cron_services() -> openbitfun_product_commands::commands::cron::CronCommandServices {
    openbitfun_product_commands::commands::cron::CronCommandServices {
        workspace_service: openbitfun_core::service::workspace::get_global_workspace_service(),
    }
}

#[tauri::command]
pub async fn list_cron_jobs(request: ListCronJobsRequest) -> Result<Vec<CronJob>, String> {
    openbitfun_product_commands::commands::cron::list_cron_jobs(&cron_services(), request).await
}

#[tauri::command]
pub async fn create_cron_job(request: CreateCronJobRequest) -> Result<CronJob, String> {
    openbitfun_product_commands::commands::cron::create_cron_job(request).await
}

#[tauri::command]
pub async fn update_cron_job(request: UpdateCronJobCommandRequest) -> Result<CronJob, String> {
    openbitfun_product_commands::commands::cron::update_cron_job(request).await
}

#[tauri::command]
pub async fn delete_cron_job(request: DeleteCronJobRequest) -> Result<bool, String> {
    openbitfun_product_commands::commands::cron::delete_cron_job(request).await
}

#[tauri::command]
pub async fn notify_cron_host_ready() -> Result<(), String> {
    openbitfun_product_commands::commands::cron::notify_cron_host_ready().await
}
