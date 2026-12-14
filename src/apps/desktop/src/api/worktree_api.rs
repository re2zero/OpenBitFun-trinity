//! Thin desktop adapter for product-owned managed worktrees.
//!
//! The workspace-resolution policy — the project workspace ID first, remote
//! records refused, a path-only request resolved through the workspace
//! legacy-compat boundary — lives with the shared command projection in
//! `openbitfun_product_commands::commands::worktree`, which the GPUI web host
//! answers through as well.

use openbitfun_core::service::worktree::{
    WorktreeCreateBranchRequest, WorktreeCreateRequest, WorktreeCreateResult, WorktreeListRequest,
    WorktreeMutationResult, WorktreeProjectListRequest, WorktreeProjectSummary,
    WorktreePromoteRequest, WorktreeRecreateRequest, WorktreeRemoveRequest, WorktreeRemoveResult,
    WorktreeSessionBindingRequest, WorktreeSessionBindingResult,
};
use openbitfun_core_types::{WorktreeError, WorktreeSummary};
use openbitfun_product_commands::commands::worktree;

#[tauri::command]
pub async fn worktree_list(
    request: WorktreeListRequest,
) -> Result<Vec<WorktreeSummary>, WorktreeError> {
    worktree::worktree_list(request).await
}

#[tauri::command]
pub async fn worktree_list_projects(
    request: WorktreeProjectListRequest,
) -> Result<Vec<WorktreeProjectSummary>, WorktreeError> {
    worktree::worktree_list_projects(request).await
}

#[tauri::command]
pub async fn worktree_create(
    request: WorktreeCreateRequest,
) -> Result<WorktreeCreateResult, WorktreeError> {
    worktree::worktree_create(request).await
}

#[tauri::command]
pub async fn worktree_create_branch(
    request: WorktreeCreateBranchRequest,
) -> Result<WorktreeMutationResult, WorktreeError> {
    worktree::worktree_create_branch(request).await
}

#[tauri::command]
pub async fn worktree_promote(
    request: WorktreePromoteRequest,
) -> Result<WorktreeMutationResult, WorktreeError> {
    worktree::worktree_promote(request).await
}

#[tauri::command]
pub async fn worktree_remove(
    request: WorktreeRemoveRequest,
) -> Result<WorktreeRemoveResult, WorktreeError> {
    worktree::worktree_remove(request).await
}

/// Toggle worktree isolation for a single session. The optional project
/// workspace ID lets the product layer locate view-only persisted sessions;
/// remote checks and repository resolution remain in that shared layer.
#[tauri::command]
pub async fn worktree_bind_session(
    request: WorktreeSessionBindingRequest,
) -> Result<WorktreeSessionBindingResult, WorktreeError> {
    worktree::worktree_bind_session(request).await
}

#[tauri::command]
pub async fn worktree_recreate(
    request: WorktreeRecreateRequest,
) -> Result<WorktreeMutationResult, WorktreeError> {
    worktree::worktree_recreate(request).await
}
