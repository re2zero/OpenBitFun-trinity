//! Shared desktop resolution and access helpers for local, runtime, and remote paths.
//!
//! r7 T12 moved the resolution and file-operation bodies into
//! `openbitfun-product-commands::commands::files` (they only read service
//! handles, never Tauri state). This module keeps the desktop call
//! signatures — the `&AppState` adapters below clone the same service Arcs
//! the neutral state holds — so every existing call site keeps resolving.

use crate::api::app_state::AppState;
use openbitfun_product_commands::commands::files;
pub use openbitfun_product_commands::commands::files::DesktopPathTarget;

pub use openbitfun_product_commands::commands::files::{
    LocalFileMetadata, RemoteFileMetadata, RemotePathConnection,
};

/// The service bundle the neutral files domain reads, from the neutral state.
/// All fields are shared Arcs; nothing is copied per call beyond handles.
pub(crate) fn files_services(state: &AppState) -> files::FilesCommandServices {
    files::FilesCommandServices {
        workspace: state.workspace_service.clone(),
        filesystem: state.filesystem_service.clone(),
        remote_files: state.remote_file_service.clone(),
        active_searches: state.active_searches.clone(),
    }
}

pub async fn resolve_desktop_path_target(
    app_state: &AppState,
    raw_path: &str,
    preferred_remote_connection_id: Option<&str>,
    workspace_id: Option<&str>,
) -> Result<DesktopPathTarget, String> {
    files::resolve_path_target(
        &files_services(app_state),
        raw_path,
        preferred_remote_connection_id,
        workspace_id,
    )
    .await
}

/// Search selects the registered workspace by ID; the root is only an IO operand.
pub async fn resolve_desktop_workspace_target(
    app_state: &AppState,
    workspace_id: &str,
) -> Result<DesktopPathTarget<openbitfun_core::service::remote_ssh::RemoteWorkspaceEntry>, String> {
    files::resolve_workspace_target(&files_services(app_state), workspace_id).await
}

pub async fn read_text_file(
    app_state: &AppState,
    raw_path: &str,
    encoding: Option<&str>,
    preferred_remote_connection_id: Option<&str>,
    workspace_id: Option<&str>,
) -> Result<String, String> {
    files::read_text_file(
        &files_services(app_state),
        raw_path,
        encoding,
        preferred_remote_connection_id,
        workspace_id,
    )
    .await
}

pub async fn write_text_file(
    app_state: &AppState,
    raw_path: &str,
    content: &str,
    preferred_remote_connection_id: Option<&str>,
    workspace_id: Option<&str>,
) -> Result<(), String> {
    files::write_text_file(
        &files_services(app_state),
        raw_path,
        content,
        preferred_remote_connection_id,
        workspace_id,
    )
    .await
}

pub async fn path_exists(
    app_state: &AppState,
    raw_path: &str,
    preferred_remote_connection_id: Option<&str>,
    workspace_id: Option<&str>,
) -> Result<bool, String> {
    files::path_exists(
        &files_services(app_state),
        raw_path,
        preferred_remote_connection_id,
        workspace_id,
    )
    .await
}

pub async fn get_path_metadata(
    app_state: &AppState,
    raw_path: &str,
    preferred_remote_connection_id: Option<&str>,
    workspace_id: Option<&str>,
) -> Result<serde_json::Value, String> {
    files::get_path_metadata(
        &files_services(app_state),
        raw_path,
        preferred_remote_connection_id,
        workspace_id,
    )
    .await
}

pub async fn rename_path(
    app_state: &AppState,
    old_path: &str,
    new_path: &str,
    preferred_remote_connection_id: Option<&str>,
    workspace_id: Option<&str>,
) -> Result<(), String> {
    files::rename_path(
        &files_services(app_state),
        old_path,
        new_path,
        preferred_remote_connection_id,
        workspace_id,
    )
    .await
}

pub async fn delete_file(
    app_state: &AppState,
    raw_path: &str,
    preferred_remote_connection_id: Option<&str>,
    workspace_id: Option<&str>,
) -> Result<(), String> {
    files::delete_file(
        &files_services(app_state),
        raw_path,
        preferred_remote_connection_id,
        workspace_id,
    )
    .await
}

pub async fn delete_directory(
    app_state: &AppState,
    raw_path: &str,
    recursive: bool,
    preferred_remote_connection_id: Option<&str>,
    workspace_id: Option<&str>,
) -> Result<(), String> {
    files::delete_directory(
        &files_services(app_state),
        raw_path,
        recursive,
        preferred_remote_connection_id,
        workspace_id,
    )
    .await
}

pub async fn create_empty_file(
    app_state: &AppState,
    raw_path: &str,
    preferred_remote_connection_id: Option<&str>,
    workspace_id: Option<&str>,
) -> Result<(), String> {
    files::create_empty_file(
        &files_services(app_state),
        raw_path,
        preferred_remote_connection_id,
        workspace_id,
    )
    .await
}

pub async fn create_directory(
    app_state: &AppState,
    raw_path: &str,
    preferred_remote_connection_id: Option<&str>,
    workspace_id: Option<&str>,
) -> Result<(), String> {
    files::create_directory(
        &files_services(app_state),
        raw_path,
        preferred_remote_connection_id,
        workspace_id,
    )
    .await
}
