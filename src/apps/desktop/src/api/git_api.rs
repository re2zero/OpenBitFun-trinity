//! Git API — desktop transport wrappers over the neutral command projection.
//!
//! r7 T12 moved the bodies (workspace-identity resolution, remote SSH
//! transport, local `GitService` calls, trust classification, request DTOs)
//! into `openbitfun-product-commands::commands::git`; the Tauri handlers here
//! keep the command surface, the desktop startup trace, and the SSH manager
//! slot wiring. The DTOs and types re-export below keep every existing import
//! path (`crate::api::git_api::*`) resolving.

use crate::api::app_state::AppState;
use crate::startup_trace::DesktopStartupTrace;
use std::time::Instant;
use tauri::State;

pub use openbitfun_product_commands::commands::git;
pub use openbitfun_product_commands::commands::git::{
    GitAddFilesRequest, GitAddWorktreeRequest, GitBranchesRequest, GitChangedFilesRequest,
    GitCheckoutBranchRequest, GitCherryPickRequest, GitCommitRequest, GitCommitsRequest,
    GitCreateBranchRequest, GitDeleteBranchRequest, GitDiffRequest, GitGetFileContentRequest,
    GitPullRequest, GitPushRequest, GitRemoveWorktreeRequest, GitRepoHistory, GitRepoHistoryData,
    GitRepositoryRequest, GitResetFilesRequest, GitResetToCommitRequest, GitResolveRevisionRequest,
    GitTrackedChangeCountRequest, SaveGitRepoHistoryRequest,
};

#[tauri::command]
pub async fn git_get_repository_trust(
    state: State<'_, AppState>,
    request: GitRepositoryRequest,
) -> Result<openbitfun_core::service::git::GitTrustReport, String> {
    git::git_get_repository_trust(&state.workspace_service, &state.ssh_manager, request).await
}

#[tauri::command]
pub async fn git_trust_repository(
    state: State<'_, AppState>,
    request: GitRepositoryRequest,
) -> Result<openbitfun_core::service::git::GitTrustOutcome, String> {
    git::git_trust_repository(&state.workspace_service, &state.ssh_manager, request).await
}

#[tauri::command]
pub async fn git_is_repository(
    state: State<'_, AppState>,
    startup_trace: State<'_, DesktopStartupTrace>,
    request: GitRepositoryRequest,
) -> Result<bool, String> {
    let trace_started = Instant::now();
    let result =
        git::git_is_repository(&state.workspace_service, &state.ssh_manager, request).await;
    startup_trace.record_tauri_command_elapsed("git_is_repository", None, trace_started);
    result
}

#[tauri::command]
pub async fn git_get_repository(
    state: State<'_, AppState>,
    request: GitRepositoryRequest,
) -> Result<openbitfun_core::service::git::GitRepository, String> {
    git::git_get_repository(&state.workspace_service, &state.ssh_manager, request).await
}

#[tauri::command]
pub async fn git_get_repository_basic(
    state: State<'_, AppState>,
    startup_trace: State<'_, DesktopStartupTrace>,
    request: GitRepositoryRequest,
) -> Result<openbitfun_core::service::git::GitRepository, String> {
    let trace_started = Instant::now();
    let result =
        git::git_get_repository_basic(&state.workspace_service, &state.ssh_manager, request).await;
    startup_trace.record_tauri_command_elapsed("git_get_repository_basic", None, trace_started);
    result
}

#[tauri::command]
pub async fn git_resolve_revision(
    state: State<'_, AppState>,
    request: GitResolveRevisionRequest,
) -> Result<String, String> {
    git::git_resolve_revision(&state.workspace_service, &state.ssh_manager, request).await
}

#[tauri::command]
pub async fn git_get_tracked_change_count(
    state: State<'_, AppState>,
    request: GitTrackedChangeCountRequest,
) -> Result<Option<usize>, String> {
    git::git_get_tracked_change_count(&state.workspace_service, &state.ssh_manager, request).await
}

#[tauri::command]
pub async fn git_get_status(
    state: State<'_, AppState>,
    request: GitRepositoryRequest,
) -> Result<openbitfun_core::service::git::GitStatus, String> {
    git::git_get_status(&state.workspace_service, &state.ssh_manager, request).await
}

#[tauri::command]
pub async fn git_get_branches(
    state: State<'_, AppState>,
    request: GitBranchesRequest,
) -> Result<Vec<openbitfun_core::service::git::GitBranch>, String> {
    git::git_get_branches(&state.workspace_service, &state.ssh_manager, request).await
}

#[tauri::command]
pub async fn git_get_enhanced_branches(
    state: State<'_, AppState>,
    request: GitBranchesRequest,
) -> Result<Vec<openbitfun_core::service::git::GitBranch>, String> {
    git::git_get_enhanced_branches(&state.workspace_service, &state.ssh_manager, request).await
}

#[tauri::command]
pub async fn git_get_commits(
    state: State<'_, AppState>,
    request: GitCommitsRequest,
) -> Result<Vec<openbitfun_core::service::git::GitCommit>, String> {
    git::git_get_commits(&state.workspace_service, &state.ssh_manager, request).await
}

#[tauri::command]
pub async fn git_add_files(
    state: State<'_, AppState>,
    request: GitAddFilesRequest,
) -> Result<openbitfun_core::service::git::GitOperationResult, String> {
    git::git_add_files(&state.workspace_service, &state.ssh_manager, request).await
}

#[tauri::command]
pub async fn git_commit(
    state: State<'_, AppState>,
    request: GitCommitRequest,
) -> Result<openbitfun_core::service::git::GitOperationResult, String> {
    git::git_commit(&state.workspace_service, &state.ssh_manager, request).await
}

#[tauri::command]
pub async fn git_push(
    state: State<'_, AppState>,
    request: GitPushRequest,
) -> Result<openbitfun_core::service::git::GitOperationResult, String> {
    git::git_push(&state.workspace_service, &state.ssh_manager, request).await
}

#[tauri::command]
pub async fn git_pull(
    state: State<'_, AppState>,
    request: GitPullRequest,
) -> Result<openbitfun_core::service::git::GitOperationResult, String> {
    git::git_pull(&state.workspace_service, &state.ssh_manager, request).await
}

#[tauri::command]
pub async fn git_checkout_branch(
    state: State<'_, AppState>,
    request: GitCheckoutBranchRequest,
) -> Result<openbitfun_core::service::git::GitOperationResult, String> {
    git::git_checkout_branch(&state.workspace_service, &state.ssh_manager, request).await
}

#[tauri::command]
pub async fn git_create_branch(
    state: State<'_, AppState>,
    request: GitCreateBranchRequest,
) -> Result<openbitfun_core::service::git::GitOperationResult, String> {
    git::git_create_branch(&state.workspace_service, &state.ssh_manager, request).await
}

#[tauri::command]
pub async fn git_delete_branch(
    state: State<'_, AppState>,
    request: GitDeleteBranchRequest,
) -> Result<openbitfun_core::service::git::GitOperationResult, String> {
    git::git_delete_branch(&state.workspace_service, &state.ssh_manager, request).await
}

#[tauri::command]
pub async fn git_get_diff(
    state: State<'_, AppState>,
    request: GitDiffRequest,
) -> Result<String, String> {
    git::git_get_diff(&state.workspace_service, &state.ssh_manager, request).await
}

#[tauri::command]
pub async fn git_get_changed_files(
    state: State<'_, AppState>,
    request: GitChangedFilesRequest,
) -> Result<Vec<openbitfun_core::service::git::GitChangedFile>, String> {
    git::git_get_changed_files(&state.workspace_service, &state.ssh_manager, request).await
}

#[tauri::command]
pub async fn git_reset_files(
    state: State<'_, AppState>,
    request: GitResetFilesRequest,
) -> Result<openbitfun_core::service::git::GitOperationResult, String> {
    git::git_reset_files(&state.workspace_service, &state.ssh_manager, request).await
}

#[tauri::command]
pub async fn git_get_file_content(
    state: State<'_, AppState>,
    request: GitGetFileContentRequest,
) -> Result<String, String> {
    git::git_get_file_content(&state.workspace_service, &state.ssh_manager, request).await
}

#[tauri::command]
pub async fn git_reset_to_commit(
    state: State<'_, AppState>,
    request: GitResetToCommitRequest,
) -> Result<openbitfun_core::service::git::GitOperationResult, String> {
    git::git_reset_to_commit(&state.workspace_service, &state.ssh_manager, request).await
}

#[tauri::command]
pub async fn git_get_graph(
    state: State<'_, AppState>,
    repository_path: Option<String>,
    workspace_id: Option<String>,
    max_count: Option<usize>,
    branch_name: Option<String>,
) -> Result<openbitfun_core::service::git::GitGraph, String> {
    git::git_get_graph(
        &state.workspace_service,
        repository_path,
        workspace_id,
        max_count,
        branch_name,
    )
    .await
}

#[tauri::command]
pub async fn git_cherry_pick(
    state: State<'_, AppState>,
    request: GitCherryPickRequest,
) -> Result<openbitfun_core::service::git::GitOperationResult, String> {
    git::git_cherry_pick(&state.workspace_service, &state.ssh_manager, request).await
}

#[tauri::command]
pub async fn git_cherry_pick_abort(
    state: State<'_, AppState>,
    request: GitRepositoryRequest,
) -> Result<openbitfun_core::service::git::GitOperationResult, String> {
    git::git_cherry_pick_abort(&state.workspace_service, &state.ssh_manager, request).await
}

#[tauri::command]
pub async fn git_cherry_pick_continue(
    state: State<'_, AppState>,
    request: GitRepositoryRequest,
) -> Result<openbitfun_core::service::git::GitOperationResult, String> {
    git::git_cherry_pick_continue(&state.workspace_service, &state.ssh_manager, request).await
}

#[tauri::command]
pub async fn git_list_worktrees(
    state: State<'_, AppState>,
    request: GitRepositoryRequest,
) -> Result<Vec<openbitfun_core::service::git::GitWorktreeInfo>, String> {
    git::git_list_worktrees(&state.workspace_service, request).await
}

#[tauri::command]
pub async fn git_add_worktree(
    state: State<'_, AppState>,
    request: GitAddWorktreeRequest,
) -> Result<openbitfun_core::service::git::GitWorktreeInfo, String> {
    git::git_add_worktree(&state.workspace_service, request).await
}

#[tauri::command]
pub async fn git_remove_worktree(
    state: State<'_, AppState>,
    request: GitRemoveWorktreeRequest,
) -> Result<openbitfun_core::service::git::GitOperationResult, String> {
    git::git_remove_worktree(&state.workspace_service, request).await
}

#[tauri::command]
pub async fn save_git_repo_history(
    state: State<'_, AppState>,
    request: SaveGitRepoHistoryRequest,
) -> Result<(), String> {
    git::save_git_repo_history(&state.workspace_service, request).await
}

#[tauri::command]
pub async fn load_git_repo_history(
    state: State<'_, AppState>,
) -> Result<Vec<GitRepoHistory>, String> {
    git::load_git_repo_history(&state.workspace_service).await
}
