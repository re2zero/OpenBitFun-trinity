//! Insights API (r7 T16 thin shell).
//!
//! The command bodies live in `openbitfun-product-commands::commands::insights`
//! so the desktop and the GPUI web host share one projection of the core
//! `InsightsService`. The re-exports keep the existing `api::insights_api::*`
//! paths and the Tauri registration unchanged.

use openbitfun_core::agentic::insights::{InsightsReport, InsightsReportMeta};

pub use openbitfun_product_commands::commands::insights::{
    CancelInsightsRequest, GenerateInsightsRequest, LoadInsightsReportRequest,
};

#[tauri::command]
pub async fn generate_insights(request: GenerateInsightsRequest) -> Result<InsightsReport, String> {
    openbitfun_product_commands::commands::insights::generate_insights(request).await
}

#[tauri::command]
pub async fn get_latest_insights() -> Result<Vec<InsightsReportMeta>, String> {
    openbitfun_product_commands::commands::insights::get_latest_insights().await
}

#[tauri::command]
pub async fn load_insights_report(
    request: LoadInsightsReportRequest,
) -> Result<InsightsReport, String> {
    openbitfun_product_commands::commands::insights::load_insights_report(request).await
}

#[tauri::command]
pub async fn has_insights_data(request: GenerateInsightsRequest) -> Result<bool, String> {
    openbitfun_product_commands::commands::insights::has_insights_data(request).await
}

#[tauri::command]
pub async fn cancel_insights_generation(
    request: Option<CancelInsightsRequest>,
) -> Result<(), String> {
    openbitfun_product_commands::commands::insights::cancel_insights_generation(request).await
}
