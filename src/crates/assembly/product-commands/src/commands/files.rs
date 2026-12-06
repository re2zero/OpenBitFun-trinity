//! Files command projections (r7 T12).
//!
//! The desktop Tauri handlers and the GPUI web host share one body per
//! command: every path first resolves through [`resolve_path_target`] — the
//! workspace ID is the identity authority, `openbitfun://` runtime URIs
//! resolve against the per-workspace runtime root, and a workspace with a
//! saved filesystem connection routes to the remote file service — then the
//! local arm calls the shared [`FileSystemService`]. The remote file service
//! lives in a host-owned slot: hosts without remote scenarios (the web face
//! today) keep it empty and the remote arm reports that instead of silently
//! answering from the controller filesystem.
//!
//! Host-owned parts that stay behind: `reveal_in_explorer` (the desktop uses
//! its platform opener; the web face uses the GPUI platform API), the OS
//! clipboard file readers (GTK/Win32/pasteboard, desktop-owned), and the
//! close-workspace product side effects (active-context window updates,
//! warmup) — [`close_workspace`] here is exactly the catalog mutation and
//! returns the closed record for the host to react to.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use log::{debug, error, info};
use openbitfun_core::agentic::tools::workspace_paths::{
    is_openbitfun_runtime_uri, parse_openbitfun_runtime_uri,
};
use openbitfun_core::infrastructure::{get_path_manager_arc, FileTreeNode};
use openbitfun_core::service::file_watch;
use openbitfun_core::service::filesystem::{sort_directory_nodes, FileSystemService};
use openbitfun_core::service::remote_ssh::workspace_state::{
    remote_workspace_runtime_root, ssh_workspace_identity_host,
};
use openbitfun_core::service::remote_ssh::{normalize_remote_workspace_path, RemoteFileService};
use openbitfun_core::service::workspace::{WorkspaceInfo, WorkspaceKind, WorkspaceService};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::RwLock;

/// The cancellation flags of in-process searches, keyed by search ID.
pub type ActiveSearchRegistry = Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>;

fn new_active_search_registry() -> ActiveSearchRegistry {
    Arc::new(Mutex::new(HashMap::new()))
}

/// The service bundle the files command domain reads. Desktop assembles it
/// from the neutral `AppState` fields; the GPUI web host assembles its own
/// against the same service types. Cheap to clone (all handles are Arcs).
#[derive(Clone)]
pub struct FilesCommandServices {
    pub workspace: Arc<WorkspaceService>,
    pub filesystem: Arc<FileSystemService>,
    /// Host-owned remote file service slot; `None` on hosts without remote
    /// scenarios.
    pub remote_files: Arc<RwLock<Option<RemoteFileService>>>,
    pub active_searches: ActiveSearchRegistry,
}

impl FilesCommandServices {
    /// A bundle over the shared workspace catalog with fresh local-only file
    /// services (the web-face shape: remote scenarios stay closed).
    pub fn web_face(workspace: Arc<WorkspaceService>, filesystem: Arc<FileSystemService>) -> Self {
        Self {
            workspace,
            filesystem,
            remote_files: Arc::new(RwLock::new(None)),
            active_searches: new_active_search_registry(),
        }
    }

    /// Install the host's remote file service (r7 T20: hosts that do serve
    /// remote workspaces fill the slot instead of leaving it empty).
    pub fn with_remote_files(
        mut self,
        remote_files: Arc<RwLock<Option<RemoteFileService>>>,
    ) -> Self {
        self.remote_files = remote_files;
        self
    }

    async fn remote_file_service(&self) -> Result<RemoteFileService, String> {
        self.remote_files
            .read()
            .await
            .clone()
            .ok_or_else(|| "Remote file service not available on this host".to_string())
    }
}

// ---------------------------------------------------------------------------
// Path-target resolution (moved from the desktop api/path_target.rs)
// ---------------------------------------------------------------------------

/// Resolved file routing identity, independent of workspace registration.
#[derive(Debug, Clone)]
pub struct RemotePathConnection {
    pub connection_id: String,
}

#[derive(Debug, Clone)]
pub enum DesktopPathTarget<T = RemotePathConnection> {
    Local {
        requested_path: String,
        resolved_path: PathBuf,
        is_runtime_artifact: bool,
    },
    Remote {
        requested_path: String,
        entry: T,
    },
}

impl<T> DesktopPathTarget<T> {
    pub fn requested_path(&self) -> &str {
        match self {
            Self::Local { requested_path, .. } | Self::Remote { requested_path, .. } => {
                requested_path.as_str()
            }
        }
    }

    pub fn as_local_path(&self) -> Option<&Path> {
        match self {
            Self::Local { resolved_path, .. } => Some(resolved_path.as_path()),
            Self::Remote { .. } => None,
        }
    }

    pub fn is_runtime_artifact(&self) -> bool {
        matches!(
            self,
            Self::Local {
                is_runtime_artifact: true,
                ..
            }
        )
    }
}

fn runtime_root_for_workspace_info(workspace: &WorkspaceInfo) -> Result<PathBuf, String> {
    if workspace.workspace_kind == WorkspaceKind::Remote {
        let ssh_host = workspace
            .metadata
            .get("sshHost")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                format!(
                    "Remote workspace '{}' is missing sshHost metadata",
                    workspace.id
                )
            })?;

        let remote_root = normalize_remote_workspace_path(&workspace.root_path.to_string_lossy());
        let identity_host = ssh_workspace_identity_host(
            ssh_host,
            workspace.remote_ssh_connection_id(),
            &remote_root,
        );
        return Ok(remote_workspace_runtime_root(&identity_host, &remote_root));
    }

    Ok(get_path_manager_arc().project_runtime_root(&workspace.root_path))
}

async fn resolve_runtime_artifact_path(
    services: &FilesCommandServices,
    raw_path: &str,
    workspace_id: Option<&str>,
) -> Result<Option<PathBuf>, String> {
    if !is_openbitfun_runtime_uri(raw_path) {
        return Ok(None);
    }

    let parsed = parse_openbitfun_runtime_uri(raw_path).map_err(|e| e.to_string())?;
    let id = if parsed.workspace_scope == "current" {
        match workspace_id {
            Some(id) => id.to_owned(),
            None => {
                services
                    .workspace
                    .get_current_workspace()
                    .await
                    .ok_or("Runtime URI has no selected workspace")?
                    .id
            }
        }
    } else {
        if workspace_id.is_some_and(|id| id != parsed.workspace_scope) {
            return Err("Runtime URI belongs to a different workspace ID".into());
        }
        parsed.workspace_scope.to_owned()
    };
    let workspace = services
        .workspace
        .require_workspace(&id)
        .await
        .map_err(|error| error.to_string())?;

    let mut resolved = runtime_root_for_workspace_info(&workspace)?;
    for segment in parsed.relative_path.split('/') {
        resolved.push(segment);
    }

    Ok(Some(resolved))
}

/// Search selects the registered workspace by ID; the root is only an IO operand.
pub async fn resolve_workspace_target(
    services: &FilesCommandServices,
    workspace_id: &str,
) -> Result<DesktopPathTarget<openbitfun_core::service::remote_ssh::RemoteWorkspaceEntry>, String> {
    let workspace = services
        .workspace
        .require_workspace(workspace_id)
        .await
        .map_err(|error| error.to_string())?;
    workspace_path_target(&workspace)
}

fn workspace_path_target(
    workspace: &WorkspaceInfo,
) -> Result<DesktopPathTarget<openbitfun_core::service::remote_ssh::RemoteWorkspaceEntry>, String> {
    let requested_path = workspace.root_path.to_string_lossy().into_owned();
    match workspace.filesystem_connection_id()? {
        None => Ok(DesktopPathTarget::Local {
            requested_path,
            resolved_path: workspace.root_path.clone(),
            is_runtime_artifact: false,
        }),
        Some(connection_id) => Ok(DesktopPathTarget::Remote {
            requested_path: requested_path.clone(),
            entry: openbitfun_core::service::remote_ssh::RemoteWorkspaceEntry {
                connection_id: connection_id.to_owned(),
                connection_name: workspace.name.clone(),
                ssh_host: workspace
                    .metadata
                    .get("sshHost")
                    .and_then(|value| value.as_str())
                    .filter(|value| !value.is_empty())
                    .ok_or("Remote workspace is missing SSH host metadata")?
                    .to_owned(),
                remote_root: normalize_remote_workspace_path(&requested_path),
            },
        }),
    }
}

pub async fn resolve_path_target(
    services: &FilesCommandServices,
    raw_path: &str,
    preferred_remote_connection_id: Option<&str>,
    workspace_id: Option<&str>,
) -> Result<DesktopPathTarget, String> {
    if let Some(resolved_path) =
        resolve_runtime_artifact_path(services, raw_path, workspace_id).await?
    {
        return Ok(DesktopPathTarget::Local {
            requested_path: raw_path.to_string(),
            resolved_path,
            is_runtime_artifact: true,
        });
    }

    let connection = match workspace_id {
        Some(id) => services
            .workspace
            .require_workspace(id)
            .await
            .map_err(|error| error.to_string())?
            .filesystem_connection_id()?
            .map(str::to_owned),
        None => services
            .workspace
            .upgrade_legacy_file_connection(raw_path, None, preferred_remote_connection_id)
            .await
            .map_err(|error| error.to_string())?,
    };
    if let Some(id) = connection {
        let connection_id = openbitfun_core::service::filesystem::path_operations::resolve_explicit_path_connection(raw_path, &id).await?;
        return Ok(DesktopPathTarget::Remote {
            requested_path: raw_path.to_string(),
            entry: RemotePathConnection { connection_id },
        });
    }

    Ok(DesktopPathTarget::Local {
        requested_path: raw_path.to_string(),
        resolved_path: PathBuf::from(raw_path),
        is_runtime_artifact: false,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalFileMetadata {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_path: Option<String>,
    pub modified: u64,
    pub size: u64,
    pub is_file: bool,
    pub is_dir: bool,
    pub is_symlink: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_remote: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_runtime_artifact: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteFileMetadata {
    pub path: String,
    pub modified: u64,
    pub size: u64,
    pub is_file: bool,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub is_remote: bool,
}

pub fn stat_local_path_metadata(
    requested_path: &str,
    resolved_path: &Path,
    is_runtime_artifact: bool,
) -> Result<LocalFileMetadata, String> {
    let link_metadata = std::fs::symlink_metadata(resolved_path).map_err(|e| {
        format!(
            "Failed to inspect local file type '{}': {}",
            resolved_path.display(),
            e
        )
    })?;
    let metadata = std::fs::metadata(resolved_path).map_err(|e| {
        format!(
            "Failed to stat local file '{}': {}",
            resolved_path.display(),
            e
        )
    })?;

    // Not collapsible: on Windows a junction/reparse point is not reported as a
    // symlink by `file_type()`, so the extra attribute check is load-bearing.
    // Clippy only sees the `#[cfg(not(windows))] { false }` arm on other targets.
    #[allow(clippy::needless_bool)]
    let is_symlink = if link_metadata.file_type().is_symlink() {
        true
    } else {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
            link_metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        }
        #[cfg(not(windows))]
        {
            false
        }
    };

    let modified = metadata
        .modified()
        .unwrap_or(SystemTime::UNIX_EPOCH)
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;

    Ok(LocalFileMetadata {
        path: requested_path.to_string(),
        resolved_path: is_runtime_artifact.then(|| resolved_path.to_string_lossy().to_string()),
        modified,
        size: metadata.len(),
        is_file: metadata.is_file(),
        is_dir: metadata.is_dir(),
        is_symlink,
        is_remote: Some(false),
        is_runtime_artifact: is_runtime_artifact.then_some(true),
    })
}

fn encode_remote_file_bytes(bytes: Vec<u8>, encoding: Option<&str>) -> Result<String, String> {
    if encoding.is_some_and(|value| value.eq_ignore_ascii_case("base64")) {
        return Ok(BASE64.encode(bytes));
    }

    String::from_utf8(bytes).map_err(|e| format!("File is not valid UTF-8: {}", e))
}

pub async fn read_text_file(
    services: &FilesCommandServices,
    raw_path: &str,
    encoding: Option<&str>,
    preferred_remote_connection_id: Option<&str>,
    workspace_id: Option<&str>,
) -> Result<String, String> {
    let target = resolve_path_target(
        services,
        raw_path,
        preferred_remote_connection_id,
        workspace_id,
    )
    .await?;
    match &target {
        DesktopPathTarget::Local { resolved_path, .. } => {
            if encoding.is_some_and(|value| value.eq_ignore_ascii_case("base64")) {
                let bytes = services
                    .filesystem
                    .read_file_bytes(&resolved_path.to_string_lossy())
                    .await
                    .map_err(|e| format!("Failed to read file content: {}", e))?;
                return Ok(BASE64.encode(bytes));
            }

            let result = services
                .filesystem
                .read_file(&resolved_path.to_string_lossy())
                .await
                .map_err(|e| format!("Failed to read file content: {}", e))?;
            Ok(result.content)
        }
        DesktopPathTarget::Remote {
            requested_path,
            entry,
        } => {
            let remote_fs = services.remote_file_service().await?;
            let bytes = remote_fs
                .read_file(&entry.connection_id, requested_path)
                .await
                .map_err(|e| format!("Failed to read remote file: {}", e))?;
            encode_remote_file_bytes(bytes, encoding)
        }
    }
}

pub async fn write_text_file(
    services: &FilesCommandServices,
    raw_path: &str,
    content: &str,
    preferred_remote_connection_id: Option<&str>,
    workspace_id: Option<&str>,
) -> Result<(), String> {
    match resolve_path_target(
        services,
        raw_path,
        preferred_remote_connection_id,
        workspace_id,
    )
    .await?
    {
        DesktopPathTarget::Local { resolved_path, .. } => {
            let options = openbitfun_core::infrastructure::FileOperationOptions {
                backup_on_overwrite: false,
                ..Default::default()
            };
            services
                .filesystem
                .write_file_with_options(&resolved_path.to_string_lossy(), content, options)
                .await
                .map(|_| ())
                .map_err(|e| format!("Failed to write file {}: {}", raw_path, e))
        }
        DesktopPathTarget::Remote {
            requested_path,
            entry,
        } => {
            let remote_fs = services.remote_file_service().await?;
            remote_fs
                .write_file(&entry.connection_id, &requested_path, content.as_bytes())
                .await
                .map_err(|e| format!("Failed to write remote file: {}", e))
        }
    }
}

pub async fn path_exists(
    services: &FilesCommandServices,
    raw_path: &str,
    preferred_remote_connection_id: Option<&str>,
    workspace_id: Option<&str>,
) -> Result<bool, String> {
    match resolve_path_target(
        services,
        raw_path,
        preferred_remote_connection_id,
        workspace_id,
    )
    .await?
    {
        DesktopPathTarget::Local { resolved_path, .. } => Ok(resolved_path.exists()),
        DesktopPathTarget::Remote {
            requested_path,
            entry,
        } => {
            let remote_fs = services.remote_file_service().await?;
            remote_fs
                .exists(&entry.connection_id, &requested_path)
                .await
                .map_err(|e| format!("Failed to check remote path: {}", e))
        }
    }
}

pub async fn get_path_metadata(
    services: &FilesCommandServices,
    raw_path: &str,
    preferred_remote_connection_id: Option<&str>,
    workspace_id: Option<&str>,
) -> Result<Value, String> {
    match resolve_path_target(
        services,
        raw_path,
        preferred_remote_connection_id,
        workspace_id,
    )
    .await?
    {
        DesktopPathTarget::Local {
            requested_path,
            resolved_path,
            is_runtime_artifact,
        } => {
            let metadata =
                stat_local_path_metadata(&requested_path, &resolved_path, is_runtime_artifact)?;
            serde_json::to_value(metadata)
                .map_err(|e| format!("Failed to serialize file metadata: {}", e))
        }
        DesktopPathTarget::Remote {
            requested_path,
            entry,
        } => {
            let remote_fs = services.remote_file_service().await?;

            let stat_entry = remote_fs
                .stat(&entry.connection_id, &requested_path)
                .await
                .map_err(|e| format!("Failed to stat remote file: {}", e))?;

            let (is_file, is_dir, is_symlink, size, modified) = match stat_entry {
                Some(entry) => (
                    entry.is_file,
                    entry.is_dir,
                    entry.is_symlink,
                    entry.size.unwrap_or(0),
                    entry.modified.unwrap_or(0),
                ),
                None => (false, false, false, 0, 0),
            };

            serde_json::to_value(RemoteFileMetadata {
                path: requested_path,
                modified,
                size,
                is_file,
                is_dir,
                is_symlink,
                is_remote: true,
            })
            .map_err(|e| format!("Failed to serialize remote file metadata: {}", e))
        }
    }
}

pub async fn rename_path(
    services: &FilesCommandServices,
    old_path: &str,
    new_path: &str,
    preferred_remote_connection_id: Option<&str>,
    workspace_id: Option<&str>,
) -> Result<(), String> {
    match resolve_path_target(
        services,
        old_path,
        preferred_remote_connection_id,
        workspace_id,
    )
    .await?
    {
        DesktopPathTarget::Local {
            resolved_path: old_resolved_path,
            ..
        } => {
            let new_resolved_path = match resolve_path_target(
                services,
                new_path,
                preferred_remote_connection_id,
                workspace_id,
            )
            .await?
            {
                DesktopPathTarget::Local { resolved_path, .. } => resolved_path,
                DesktopPathTarget::Remote { .. } => {
                    return Err(format!(
                        "Cannot rename local path '{}' to remote destination '{}'",
                        old_path, new_path
                    ))
                }
            };

            services
                .filesystem
                .move_file(
                    &old_resolved_path.to_string_lossy(),
                    &new_resolved_path.to_string_lossy(),
                )
                .await
                .map_err(|e| format!("Failed to rename file: {}", e))
        }
        DesktopPathTarget::Remote { entry, .. } => {
            let remote_fs = services.remote_file_service().await?;
            remote_fs
                .rename(&entry.connection_id, old_path, new_path)
                .await
                .map_err(|e| format!("Failed to rename remote file: {}", e))
        }
    }
}

pub async fn delete_file(
    services: &FilesCommandServices,
    raw_path: &str,
    preferred_remote_connection_id: Option<&str>,
    workspace_id: Option<&str>,
) -> Result<(), String> {
    match resolve_path_target(
        services,
        raw_path,
        preferred_remote_connection_id,
        workspace_id,
    )
    .await?
    {
        DesktopPathTarget::Local { resolved_path, .. } => services
            .filesystem
            .delete_file(&resolved_path.to_string_lossy())
            .await
            .map_err(|e| format!("Failed to delete file: {}", e)),
        DesktopPathTarget::Remote {
            requested_path,
            entry,
        } => {
            let remote_fs = services.remote_file_service().await?;
            remote_fs
                .remove_file(&entry.connection_id, &requested_path)
                .await
                .map_err(|e| format!("Failed to delete remote file: {}", e))
        }
    }
}

pub async fn delete_directory(
    services: &FilesCommandServices,
    raw_path: &str,
    recursive: bool,
    preferred_remote_connection_id: Option<&str>,
    workspace_id: Option<&str>,
) -> Result<(), String> {
    match resolve_path_target(
        services,
        raw_path,
        preferred_remote_connection_id,
        workspace_id,
    )
    .await?
    {
        DesktopPathTarget::Local { resolved_path, .. } => services
            .filesystem
            .delete_directory(&resolved_path.to_string_lossy(), recursive)
            .await
            .map_err(|e| format!("Failed to delete directory: {}", e)),
        DesktopPathTarget::Remote {
            requested_path,
            entry,
        } => {
            let remote_fs = services.remote_file_service().await?;
            if recursive {
                remote_fs
                    .remove_dir_all(&entry.connection_id, &requested_path)
                    .await
                    .map_err(|e| format!("Failed to delete remote directory: {}", e))
            } else {
                remote_fs
                    .remove_dir(&entry.connection_id, &requested_path)
                    .await
                    .map_err(|e| format!("Failed to delete remote directory: {}", e))
            }
        }
    }
}

pub async fn create_empty_file(
    services: &FilesCommandServices,
    raw_path: &str,
    preferred_remote_connection_id: Option<&str>,
    workspace_id: Option<&str>,
) -> Result<(), String> {
    match resolve_path_target(
        services,
        raw_path,
        preferred_remote_connection_id,
        workspace_id,
    )
    .await?
    {
        DesktopPathTarget::Local { resolved_path, .. } => {
            let options = openbitfun_core::infrastructure::FileOperationOptions::default();
            services
                .filesystem
                .write_file_with_options(&resolved_path.to_string_lossy(), "", options)
                .await
                .map(|_| ())
                .map_err(|e| format!("Failed to create file: {}", e))
        }
        DesktopPathTarget::Remote {
            requested_path,
            entry,
        } => {
            let remote_fs = services.remote_file_service().await?;
            remote_fs
                .write_file(&entry.connection_id, &requested_path, b"")
                .await
                .map_err(|e| format!("Failed to create remote file: {}", e))
        }
    }
}

pub async fn create_directory(
    services: &FilesCommandServices,
    raw_path: &str,
    preferred_remote_connection_id: Option<&str>,
    workspace_id: Option<&str>,
) -> Result<(), String> {
    match resolve_path_target(
        services,
        raw_path,
        preferred_remote_connection_id,
        workspace_id,
    )
    .await?
    {
        DesktopPathTarget::Local { resolved_path, .. } => services
            .filesystem
            .create_directory(&resolved_path.to_string_lossy())
            .await
            .map_err(|e| format!("Failed to create directory: {}", e)),
        DesktopPathTarget::Remote {
            requested_path,
            entry,
        } => {
            let remote_fs = services.remote_file_service().await?;
            remote_fs
                .create_dir_all(&entry.connection_id, &requested_path)
                .await
                .map_err(|e| format!("Failed to create remote directory: {}", e))
        }
    }
}

// ---------------------------------------------------------------------------
// Request DTOs (the desktop wire shapes, moved verbatim)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanWorkspaceInfoRequest {
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Upgrade-only: removed after pre-ID clients are no longer supported.
    #[serde(default)]
    pub workspace_path: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloseWorkspaceRequest {
    pub workspace_id: String,
}

#[derive(Debug, Deserialize)]
pub struct ReadFileContentRequest {
    #[serde(default, rename = "workspaceId", alias = "workspace_id")]
    pub workspace_id: Option<String>,
    #[serde(rename = "filePath")]
    pub file_path: String,
    pub encoding: Option<String>,
    #[serde(default, rename = "remoteConnectionId")]
    pub remote_connection_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteFileContentRequest {
    #[serde(default, rename = "workspaceId", alias = "workspace_id")]
    pub workspace_id: Option<String>,
    #[serde(default, rename = "workspacePath")]
    pub workspace_path: Option<String>,
    #[serde(rename = "filePath")]
    pub file_path: String,
    pub content: String,
    #[serde(default, rename = "remoteConnectionId")]
    pub remote_connection_id: Option<String>,
    #[serde(default, rename = "expectedHash")]
    pub expected_hash: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CheckPathExistsRequest {
    #[serde(default, rename = "workspaceId", alias = "workspace_id")]
    pub workspace_id: Option<String>,
    pub path: String,
    #[serde(default, rename = "remoteConnectionId")]
    pub remote_connection_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct GetFileMetadataRequest {
    #[serde(default, rename = "workspaceId", alias = "workspace_id")]
    pub workspace_id: Option<String>,
    pub path: String,
    #[serde(default, rename = "remoteConnectionId")]
    pub remote_connection_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GetFileTreeRequest {
    #[serde(default, rename = "workspaceId", alias = "workspace_id")]
    pub workspace_id: Option<String>,
    pub path: String,
    #[serde(default, rename = "maxDepth")]
    pub max_depth: Option<usize>,
    #[serde(default, rename = "remoteConnectionId")]
    pub remote_connection_id: Option<String>,
}

/// The explorer provider posts the same payload under its own command name.
pub type ExplorerGetFileTreeRequest = GetFileTreeRequest;

#[derive(Debug, Clone, Deserialize)]
pub struct GetDirectoryChildrenRequest {
    #[serde(default, rename = "workspaceId", alias = "workspace_id")]
    pub workspace_id: Option<String>,
    pub path: String,
    #[serde(default, rename = "remoteConnectionId")]
    pub remote_connection_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetDirectoryChildrenPaginatedRequest {
    #[serde(default, rename = "workspaceId", alias = "workspace_id")]
    pub workspace_id: Option<String>,
    pub path: String,
    #[serde(default, rename = "offset")]
    pub offset: Option<usize>,
    #[serde(default, rename = "limit")]
    pub limit: Option<usize>,
    #[serde(default, rename = "remoteConnectionId")]
    pub remote_connection_id: Option<String>,
    #[serde(default, rename = "sortBy")]
    pub sort_by: Option<String>,
    #[serde(default, rename = "sortOrder")]
    pub sort_order: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelSearchRequest {
    pub search_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenameFileRequest {
    #[serde(default, rename = "workspaceId", alias = "workspace_id")]
    pub workspace_id: Option<String>,
    pub old_path: String,
    pub new_path: String,
    #[serde(default)]
    pub remote_connection_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportLocalFileRequest {
    #[serde(default)]
    pub controller_local: bool,
    #[serde(default)]
    pub workspace_id: Option<String>,
    pub source_path: String,
    pub destination_path: String,
}

#[derive(Debug, Deserialize)]
pub struct DeleteFileRequest {
    #[serde(default, rename = "workspaceId", alias = "workspace_id")]
    pub workspace_id: Option<String>,
    pub path: String,
    #[serde(default, rename = "remoteConnectionId")]
    pub remote_connection_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct DeleteDirectoryRequest {
    #[serde(default, rename = "workspaceId", alias = "workspace_id")]
    pub workspace_id: Option<String>,
    pub path: String,
    pub recursive: Option<bool>,
    #[serde(default, rename = "remoteConnectionId")]
    pub remote_connection_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CreateFileRequest {
    #[serde(default, rename = "workspaceId", alias = "workspace_id")]
    pub workspace_id: Option<String>,
    pub path: String,
    #[serde(default, rename = "remoteConnectionId")]
    pub remote_connection_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CreateDirectoryRequest {
    #[serde(default, rename = "workspaceId", alias = "workspace_id")]
    pub workspace_id: Option<String>,
    pub path: String,
    #[serde(default, rename = "remoteConnectionId")]
    pub remote_connection_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RevealInExplorerRequest {
    #[serde(default, rename = "workspaceId", alias = "workspace_id")]
    pub workspace_id: Option<String>,
    pub path: String,
}

#[derive(Debug, Deserialize)]
pub struct ListDirectoryFilesRequest {
    #[serde(default, rename = "workspaceId", alias = "workspace_id")]
    pub workspace_id: Option<String>,
    pub path: String,
    pub extensions: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceFileWatchRequest {
    pub workspace_id: String,
    pub path: String,
    pub recursive: Option<bool>,
}

// ---------------------------------------------------------------------------
// Command projections
// ---------------------------------------------------------------------------

/// Re-read one workspace record through the service's own scan.
pub async fn scan_workspace_info(
    services: &FilesCommandServices,
    request: ScanWorkspaceInfoRequest,
) -> Result<Option<crate::dto::WorkspaceInfoDto>, String> {
    let service = &services.workspace;
    let record = if let Some(id) = request.workspace_id.as_deref() {
        service.require_workspace(id).await
    } else {
        service
            .resolve_legacy_workspace_reference(None, &request.workspace_path, None, None)
            .await
            .and_then(|record| {
                record.ok_or_else(|| {
                    openbitfun_core::OpenBitFunError::service(
                        "Workspace ID is required for scanning",
                    )
                })
            })
    }
    .map_err(|error| error.to_string())?;
    service
        .rescan_workspace(&record.id)
        .await
        .map(|workspace| {
            Some(crate::dto::WorkspaceInfoDto::from_workspace_info(
                &workspace,
            ))
        })
        .map_err(|error| error.to_string())
}

/// Close one workspace in the shared catalog. Returns the closed record so the
/// host can run its own side effects (remote unregistration, selection
/// context, warmup) — the catalog mutation itself is the neutral part.
pub async fn close_workspace(
    services: &FilesCommandServices,
    request: CloseWorkspaceRequest,
) -> Result<Option<WorkspaceInfo>, String> {
    let closing = services
        .workspace
        .get_workspace(&request.workspace_id)
        .await;
    services
        .workspace
        .close_workspace(&request.workspace_id)
        .await
        .map(|_| {
            info!("Workspace closed: workspace_id={}", request.workspace_id);
            closing
        })
        .map_err(|e| {
            error!("Failed to close workspace: {}", e);
            format!("Failed to close workspace: {}", e)
        })
}

/// Copy a local file or directory to another local path (binary-safe).
///
/// Both endpoints are controller-side: there is no remote copy primitive behind
/// this command, so a remote workspace path is refused rather than served from
/// a same-looking controller path.
pub async fn export_local_file_to_path(request: ExportLocalFileRequest) -> Result<(), String> {
    for (role, path) in [
        ("source", request.source_path.as_str()),
        ("destination", request.destination_path.as_str()),
    ] {
        if openbitfun_core::service::workspace::remote_io_for_legacy_or_id(
            request.workspace_id.as_deref(),
            request.controller_local,
            path.trim(),
        )
        .await
        .map_err(|e| e.to_string())?
        {
            return Err(format!(
                "export_local_file_to_path cannot use remote workspace path '{}' as {}: this command only copies between controller-local paths; local filesystem fallback was not attempted",
                path, role
            ));
        }
    }

    let src = request.source_path;
    let dst = request.destination_path;
    tokio::task::spawn_blocking(move || {
        let dst_path = Path::new(&dst);
        if let Some(parent) = dst_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
        }
        let src_path = Path::new(&src);
        let src_metadata = std::fs::metadata(src_path).map_err(|e| {
            format!(
                "Failed to inspect export source '{}': {e}",
                src_path.display()
            )
        })?;
        if src_metadata.is_dir() {
            let canonical_source = std::fs::canonicalize(src_path).map_err(|e| {
                format!(
                    "Failed to resolve export source '{}': {e}",
                    src_path.display()
                )
            })?;
            let destination_parent = dst_path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let canonical_parent = std::fs::canonicalize(destination_parent).map_err(|e| {
                format!(
                    "Failed to resolve export destination '{}': {e}",
                    destination_parent.display()
                )
            })?;
            let resolved_destination = if dst_path.exists() {
                std::fs::canonicalize(dst_path).map_err(|e| {
                    format!(
                        "Failed to resolve existing export destination '{}': {e}",
                        dst_path.display()
                    )
                })?
            } else {
                canonical_parent.join(
                    dst_path
                        .file_name()
                        .ok_or_else(|| "Export destination has no directory name".to_string())?,
                )
            };
            if resolved_destination == canonical_source
                || resolved_destination.starts_with(&canonical_source)
            {
                return Err("Cannot export a directory into itself".to_string());
            }
            copy_directory_recursive(src_path, dst_path)?;
        } else {
            std::fs::copy(src_path, dst_path)
                .map_err(|e| format!("Failed to copy export file: {e}"))?;
        }
        Ok::<(), String>(())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Recursive local directory copy (binary-safe). Also the desktop clipboard
/// paste primitive for directories.
pub fn copy_directory_recursive(source: &Path, target: &Path) -> Result<(), String> {
    std::fs::create_dir_all(target).map_err(|e| format!("Failed to create directory: {}", e))?;

    for entry in
        std::fs::read_dir(source).map_err(|e| format!("Failed to read directory: {}", e))?
    {
        let entry = entry.map_err(|e| format!("Failed to read directory entry: {}", e))?;
        let source_path = entry.path();
        let target_path = target.join(entry.file_name());

        if source_path.is_dir() {
            copy_directory_recursive(&source_path, &target_path)?;
        } else {
            std::fs::copy(&source_path, &target_path)
                .map_err(|e| format!("Failed to copy file: {}", e))?;
        }
    }

    Ok(())
}

/// Cancel one in-process search by setting its flag; the runner observes it
/// between result batches.
pub fn cancel_search(services: &FilesCommandServices, request: CancelSearchRequest) {
    cancel_search_in_registry(&services.active_searches, request);
}

pub fn cancel_search_in_registry(registry: &ActiveSearchRegistry, request: CancelSearchRequest) {
    if let Ok(mut active_searches) = registry.lock() {
        if let Some(cancel_flag) = active_searches.remove(&request.search_id) {
            cancel_flag.store(true, Ordering::Relaxed);
        }
    }
}

// ---------------------------------------------------------------------------
// File tree / directory children
// ---------------------------------------------------------------------------

async fn ensure_directory_request_path(
    path: &str,
    remote_connection_id: Option<&str>,
) -> Result<(), String> {
    if let Some(id) = remote_connection_id.filter(|id| !id.trim().is_empty()) {
        openbitfun_core::service::filesystem::path_operations::resolve_explicit_path_connection(
            path,
            id.trim(),
        )
        .await?;
        return Ok(());
    }

    let path_buf = Path::new(path);
    if !path_buf.exists() {
        return Err("Directory does not exist".to_string());
    }
    if !path_buf.is_dir() {
        return Err("Path is not a directory".to_string());
    }

    Ok(())
}

fn file_tree_node_to_json(node: FileTreeNode) -> Value {
    let mut json = serde_json::json!({
        "path": node.path,
        "name": node.name,
        "isDirectory": node.is_directory,
        "size": node.size,
        "extension": node.extension,
        "lastModified": node.last_modified
    });

    if let Some(children) = node.children {
        json["children"] =
            serde_json::Value::Array(children.into_iter().map(file_tree_node_to_json).collect());
    }

    json
}

fn directory_nodes_to_json(nodes: Vec<FileTreeNode>) -> Vec<Value> {
    nodes
        .into_iter()
        .map(|node| {
            serde_json::json!({
                "path": node.path,
                "name": node.name,
                "isDirectory": node.is_directory,
                "size": node.size,
                "extension": node.extension,
                "lastModified": node.last_modified
            })
        })
        .collect()
}

/// `Some("")` = explicit-local scope, `Some(non-empty)` = remote connection ID.
async fn directory_connection(
    services: &FilesCommandServices,
    workspace_id: Option<&str>,
    path: &str,
    legacy_connection: Option<&str>,
) -> Result<Option<String>, String> {
    if let Some(id) = workspace_id {
        let record = services
            .workspace
            .require_workspace(id)
            .await
            .map_err(|e| e.to_string())?;
        return record
            .filesystem_connection_id()
            .map(|id| id.map(str::to_owned));
    }
    services
        .workspace
        .upgrade_legacy_file_connection(path, None, legacy_connection)
        .await
        .map_err(|e| e.to_string())
}

pub async fn get_file_tree(
    services: &FilesCommandServices,
    request: GetFileTreeRequest,
) -> Result<Value, String> {
    let connection = directory_connection(
        services,
        request.workspace_id.as_deref(),
        &request.path,
        request.remote_connection_id.as_deref(),
    )
    .await?;
    let preferred = connection.as_deref();
    ensure_directory_request_path(&request.path, preferred).await?;
    match services
        .filesystem
        .build_file_tree_on_connection(&request.path, preferred)
        .await
    {
        Ok(nodes) => {
            let root_name = Path::new(&request.path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&request.path);

            let root_node = serde_json::json!({
                "path": request.path,
                "name": root_name,
                "isDirectory": true,
                "size": null,
                "extension": null,
                "lastModified": null,
                "children": nodes.into_iter().map(file_tree_node_to_json).collect::<Vec<_>>()
            });

            Ok(serde_json::json!([root_node]))
        }
        Err(e) => {
            error!("Failed to build file tree: {}", e);
            Err(format!("Failed to build file tree: {}", e))
        }
    }
}

pub async fn get_directory_children(
    services: &FilesCommandServices,
    request: GetDirectoryChildrenRequest,
) -> Result<Value, String> {
    let connection = directory_connection(
        services,
        request.workspace_id.as_deref(),
        &request.path,
        request.remote_connection_id.as_deref(),
    )
    .await?;
    let preferred = connection.as_deref();
    ensure_directory_request_path(&request.path, preferred).await?;
    match services
        .filesystem
        .get_directory_contents_on_connection(&request.path, preferred)
        .await
    {
        Ok(nodes) => Ok(serde_json::json!(directory_nodes_to_json(nodes))),
        Err(e) => {
            error!("Failed to get directory children: {}", e);
            Err(format!("Failed to get directory children: {}", e))
        }
    }
}

pub async fn get_directory_children_paginated(
    services: &FilesCommandServices,
    request: GetDirectoryChildrenPaginatedRequest,
) -> Result<Value, String> {
    let offset = request.offset.unwrap_or(0);
    let limit = request.limit.unwrap_or(100);

    let connection = directory_connection(
        services,
        request.workspace_id.as_deref(),
        &request.path,
        request.remote_connection_id.as_deref(),
    )
    .await?;
    let preferred = connection.as_deref();
    ensure_directory_request_path(&request.path, preferred).await?;
    match services
        .filesystem
        .get_directory_contents_on_connection(&request.path, preferred)
        .await
    {
        Ok(mut nodes) => {
            sort_directory_nodes(
                &mut nodes,
                request.sort_by.as_deref(),
                request.sort_order.as_deref(),
            )?;
            let total = nodes.len();
            debug!(
                "Directory page read: explicit_local={}, remote_scope={}, offset={}, limit={}, total={}",
                preferred == Some(""),
                preferred.is_some_and(|value| !value.is_empty()),
                offset,
                limit,
                total
            );
            let has_more = total > offset.saturating_add(limit);
            let page_nodes: Vec<_> = nodes.into_iter().skip(offset).take(limit).collect();

            Ok(serde_json::json!({
                "children": directory_nodes_to_json(page_nodes),
                "total": total,
                "hasMore": has_more,
                "offset": offset,
                "limit": limit
            }))
        }
        Err(e) => {
            error!("Failed to get paginated directory children: {}", e);
            Err(format!("Failed to get paginated directory children: {}", e))
        }
    }
}

// ---------------------------------------------------------------------------
// Editor/CRUD command bodies over the path helpers
// ---------------------------------------------------------------------------

pub async fn read_file_content(
    services: &FilesCommandServices,
    request: ReadFileContentRequest,
) -> Result<String, String> {
    read_text_file(
        services,
        &request.file_path,
        request.encoding.as_deref(),
        request.remote_connection_id.as_deref(),
        request.workspace_id.as_deref(),
    )
    .await
}

pub async fn write_file_content(
    services: &FilesCommandServices,
    request: WriteFileContentRequest,
) -> Result<(), String> {
    let target = resolve_path_target(
        services,
        &request.file_path,
        request.remote_connection_id.as_deref(),
        request.workspace_id.as_deref(),
    )
    .await?;
    use openbitfun_core::service::filesystem::path_operations::{
        write_local_text_checked, write_text_checked,
    };
    match target {
        DesktopPathTarget::Local { resolved_path, .. } => {
            write_local_text_checked(
                &services.filesystem,
                &resolved_path.to_string_lossy(),
                &request.content,
                request.expected_hash.as_deref(),
            )
            .await
        }
        DesktopPathTarget::Remote {
            requested_path,
            entry,
        } => {
            write_text_checked(
                &services.filesystem,
                &requested_path,
                &request.content,
                Some(&entry.connection_id),
                request.expected_hash.as_deref(),
            )
            .await
        }
    }
}

pub async fn check_path_exists(
    services: &FilesCommandServices,
    request: CheckPathExistsRequest,
) -> Result<bool, String> {
    path_exists(
        services,
        &request.path,
        request.remote_connection_id.as_deref(),
        request.workspace_id.as_deref(),
    )
    .await
}

pub async fn get_file_metadata(
    services: &FilesCommandServices,
    request: GetFileMetadataRequest,
) -> Result<Value, String> {
    get_path_metadata(
        services,
        &request.path,
        request.remote_connection_id.as_deref(),
        request.workspace_id.as_deref(),
    )
    .await
}

/// The optimistic-concurrency hash the editor save flow checks against
/// `write_file_content`'s `expectedHash`.
pub async fn get_file_editor_sync_hash(
    services: &FilesCommandServices,
    request: GetFileMetadataRequest,
) -> Result<Value, String> {
    match resolve_path_target(
        services,
        &request.path,
        request.remote_connection_id.as_deref(),
        request.workspace_id.as_deref(),
    )
    .await?
    {
        DesktopPathTarget::Remote {
            requested_path,
            entry,
        } => {
            let remote_fs = services.remote_file_service().await?;
            let bytes = remote_fs
                .read_file(&entry.connection_id, &requested_path)
                .await
                .map_err(|e| format!("Failed to read remote file: {}", e))?;
            let hash = services
                .filesystem
                .editor_sync_sha256_hex_from_raw_bytes(&bytes);
            Ok(serde_json::json!({
                "path": requested_path,
                "hash": hash,
                "is_remote": true
            }))
        }
        DesktopPathTarget::Local { resolved_path, .. } => {
            let hash = services
                .filesystem
                .editor_sync_content_sha256_hex(&resolved_path.to_string_lossy())
                .await
                .map_err(|e| e.to_string())?;

            Ok(serde_json::json!({
                "path": request.path,
                "hash": hash
            }))
        }
    }
}

pub async fn rename_file(
    services: &FilesCommandServices,
    request: RenameFileRequest,
) -> Result<(), String> {
    rename_path(
        services,
        &request.old_path,
        &request.new_path,
        request.remote_connection_id.as_deref(),
        request.workspace_id.as_deref(),
    )
    .await
}

pub async fn delete_file_command(
    services: &FilesCommandServices,
    request: DeleteFileRequest,
) -> Result<(), String> {
    delete_file(
        services,
        &request.path,
        request.remote_connection_id.as_deref(),
        request.workspace_id.as_deref(),
    )
    .await
}

pub async fn delete_directory_command(
    services: &FilesCommandServices,
    request: DeleteDirectoryRequest,
) -> Result<(), String> {
    delete_directory(
        services,
        &request.path,
        request.recursive.unwrap_or(false),
        request.remote_connection_id.as_deref(),
        request.workspace_id.as_deref(),
    )
    .await
}

pub async fn create_file(
    services: &FilesCommandServices,
    request: CreateFileRequest,
) -> Result<(), String> {
    create_empty_file(
        services,
        &request.path,
        request.remote_connection_id.as_deref(),
        request.workspace_id.as_deref(),
    )
    .await
}

/// The DTO-level create-directory command; the path-level helper above keeps
/// the path_target name.
pub async fn create_directory_command(
    services: &FilesCommandServices,
    request: CreateDirectoryRequest,
) -> Result<(), String> {
    create_directory(
        services,
        &request.path,
        request.remote_connection_id.as_deref(),
        request.workspace_id.as_deref(),
    )
    .await
}

pub async fn list_directory_files(
    services: &FilesCommandServices,
    request: ListDirectoryFilesRequest,
) -> Result<Vec<String>, String> {
    match resolve_path_target(
        services,
        &request.path,
        None,
        request.workspace_id.as_deref(),
    )
    .await?
    {
        DesktopPathTarget::Remote {
            requested_path,
            entry,
        } => {
            let remote_fs = services.remote_file_service().await?;
            let entries = remote_fs
                .read_dir(&entry.connection_id, &requested_path)
                .await
                .map_err(|e| format!("Failed to read remote directory: {}", e))?;
            let mut files: Vec<String> = entries
                .into_iter()
                .filter(|e| !e.is_dir)
                .filter(|e| {
                    if let Some(ref extensions) = request.extensions {
                        if let Some(ext) = Path::new(&e.name).extension().and_then(|x| x.to_str()) {
                            extensions.iter().any(|x| x.eq_ignore_ascii_case(ext))
                        } else {
                            false
                        }
                    } else {
                        true
                    }
                })
                .map(|e| e.name)
                .collect();
            files.sort();
            Ok(files)
        }
        DesktopPathTarget::Local { resolved_path, .. } => {
            let dir_path = resolved_path.as_path();
            if !dir_path.exists() {
                return Ok(Vec::new());
            }

            if !dir_path.is_dir() {
                return Err("Path is not a directory".to_string());
            }

            let mut files = Vec::new();
            let entries = std::fs::read_dir(dir_path)
                .map_err(|e| format!("Failed to read directory: {}", e))?;

            for entry in entries {
                let entry = entry.map_err(|e| format!("Failed to read entry: {}", e))?;
                let path = entry.path();

                if path.is_file() {
                    if let Some(file_name) = path.file_name().and_then(|n| n.to_str()) {
                        if let Some(ref extensions) = request.extensions {
                            if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                                if extensions.iter().any(|e| e.eq_ignore_ascii_case(ext)) {
                                    files.push(file_name.to_string());
                                }
                            }
                        } else {
                            files.push(file_name.to_string());
                        }
                    }
                }
            }

            files.sort();
            Ok(files)
        }
    }
}

// ---------------------------------------------------------------------------
// Filesystem watching (the shared host-side watcher; remote workspaces own IO)
// ---------------------------------------------------------------------------

fn ensure_workspace_watch_supported(kind: WorkspaceKind) -> Result<(), String> {
    if kind == WorkspaceKind::Remote {
        return Err("Filesystem watching is not available for remote workspaces".into());
    }
    Ok(())
}

async fn file_watch_target(
    services: &FilesCommandServices,
    request: Option<WorkspaceFileWatchRequest>,
    legacy_path: Option<String>,
) -> Result<(String, Option<bool>), String> {
    if let Some(request) = request {
        let record = services
            .workspace
            .require_workspace(&request.workspace_id)
            .await
            .map_err(|e| e.to_string())?;
        ensure_workspace_watch_supported(record.workspace_kind)?;
        return Ok((request.path, request.recursive));
    }
    // Temporary 1.0.0 wire ingress; current callers must send the structured ID request.
    let path = legacy_path.ok_or("Workspace ID is required for filesystem watching")?;
    if services
        .workspace
        .upgrade_legacy_file_connection(&path, None, None)
        .await
        .map_err(|e| e.to_string())?
        .is_some()
    {
        return Err("Filesystem watching is not available for remote workspaces".into());
    }
    Ok((path, None))
}

pub async fn start_file_watch(
    services: &FilesCommandServices,
    request: Option<WorkspaceFileWatchRequest>,
    legacy_path: Option<String>,
    recursive: Option<bool>,
) -> Result<(), String> {
    let (path, scoped_recursive) = file_watch_target(services, request, legacy_path).await?;
    file_watch::start_file_watch(path, scoped_recursive.or(recursive)).await
}

pub async fn stop_file_watch(
    services: &FilesCommandServices,
    request: Option<WorkspaceFileWatchRequest>,
    legacy_path: Option<String>,
) -> Result<(), String> {
    let (path, _) = file_watch_target(services, request, legacy_path).await?;
    file_watch::stop_file_watch(path).await
}

pub async fn get_watched_paths() -> Result<Vec<String>, String> {
    file_watch::get_watched_paths().await
}

/// Whether filesystem changes still reach product surfaces, and why not.
/// `LocalOnly`: the watcher is a host-side resource and is not used for remote
/// workspaces, which do their own remote IO.
pub fn get_file_watch_status() -> file_watch::FileWatchStatus {
    file_watch::get_file_watch_status()
}

/// Re-registers every watched root on a fresh native watcher so a surface can
/// recover from a backend failure after the user fixes its cause.
pub async fn retry_file_watch() -> Result<(), String> {
    file_watch::retry_file_watch().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_requests_accept_the_frontend_wire_shapes() {
        let read: ReadFileContentRequest = serde_json::from_value(serde_json::json!({
            "workspaceId": "ws-1", "filePath": "/tmp/a.txt", "encoding": "base64"
        }))
        .expect("ID wire deserializes");
        assert_eq!(read.workspace_id.as_deref(), Some("ws-1"));

        let legacy: ReadFileContentRequest = serde_json::from_value(serde_json::json!({
            "workspace_id": "legacy-id", "filePath": "/tmp/a.txt"
        }))
        .expect("snake_case alias still deserializes");
        assert_eq!(legacy.workspace_id.as_deref(), Some("legacy-id"));

        let paginated: GetDirectoryChildrenPaginatedRequest = serde_json::from_value(
            serde_json::json!({ "workspaceId": "ws-1", "path": "/tmp", "sortBy": "name" }),
        )
        .expect("paginated wire deserializes");
        assert_eq!(paginated.offset, None);
        assert_eq!(paginated.sort_by.as_deref(), Some("name"));

        let watch: WorkspaceFileWatchRequest = serde_json::from_value(serde_json::json!({
            "workspaceId": "ws-1", "path": "/tmp", "recursive": true
        }))
        .expect("watch wire deserializes");
        assert_eq!(watch.recursive, Some(true));
    }

    #[test]
    fn write_request_keeps_the_hash_and_legacy_path_fields() {
        let write: WriteFileContentRequest = serde_json::from_value(serde_json::json!({
            "workspaceId": "ws-1", "filePath": "/tmp/a.txt", "content": "x",
            "expectedHash": "abc123"
        }))
        .expect("write wire deserializes");
        assert_eq!(write.expected_hash.as_deref(), Some("abc123"));
        assert!(write.workspace_path.is_none());
    }

    #[test]
    fn local_metadata_serializes_the_frontend_contract() {
        let metadata = LocalFileMetadata {
            path: "/tmp/a.txt".to_string(),
            resolved_path: None,
            modified: 1,
            size: 2,
            is_file: true,
            is_dir: false,
            is_symlink: false,
            is_remote: Some(false),
            is_runtime_artifact: None,
        };
        let value = serde_json::to_value(&metadata).expect("serializable");
        assert_eq!(value["path"], "/tmp/a.txt");
        assert_eq!(value["isFile"], true);
        assert_eq!(value["isRemote"], false);
        assert!(value.get("resolvedPath").is_none());
        assert!(value.get("isRuntimeArtifact").is_none());
    }

    #[test]
    fn file_tree_node_json_keeps_the_flat_wire_shape() {
        let node: FileTreeNode = serde_json::from_value(serde_json::json!({
            "id": "node-1",
            "path": "/tmp/a.txt",
            "name": "a.txt",
            "isDirectory": false,
            "size": 3,
            "extension": "txt"
        }))
        .expect("tree node wire deserializes");
        let value = file_tree_node_to_json(node);
        assert_eq!(value["name"], "a.txt");
        assert_eq!(value["isDirectory"], false);
        assert!(value.get("children").is_none());
    }

    #[test]
    fn cancel_search_sets_the_flag_of_a_known_search() {
        let registry: ActiveSearchRegistry = Arc::new(Mutex::new(HashMap::new()));
        let flag = Arc::new(AtomicBool::new(false));
        registry
            .lock()
            .unwrap()
            .insert("search-1".to_string(), flag.clone());
        cancel_search_in_registry(
            &registry,
            CancelSearchRequest {
                search_id: "search-1".to_string(),
            },
        );
        assert!(flag.load(Ordering::Relaxed));
    }

    fn workspace_record(id: &str, kind: &str, metadata: serde_json::Value) -> WorkspaceInfo {
        serde_json::from_value(serde_json::json!({
            "id": id, "name": "Workspace", "rootPath": "/same/repo",
            "workspaceType": "Other", "workspaceKind": kind, "status": "Inactive",
            "languages": [], "openedAt": "2026-09-16T00:00:00Z", "lastAccessed": "2026-09-16T00:00:00Z",
            "description": null, "tags": [], "statistics": null,
            "metadata": metadata
        }))
        .expect("workspace record deserializes")
    }

    #[test]
    fn workspace_search_target_uses_record_kind_even_for_identical_roots() {
        let mut record = workspace_record(
            "local-id",
            "normal",
            serde_json::json!({ "sshHost": "localhost", "connectionId": "saved-ssh" }),
        );
        assert!(matches!(
            workspace_path_target(&record).unwrap(),
            DesktopPathTarget::Local { .. }
        ));
        record.id = "remote-id".into();
        record.workspace_kind = WorkspaceKind::Remote;
        match workspace_path_target(&record).unwrap() {
            DesktopPathTarget::Remote { entry, .. } => {
                assert_eq!(entry.connection_id, "saved-ssh");
                assert_eq!(entry.remote_root, "/same/repo");
            }
            _ => panic!("remote workspace must remain remote"),
        }
        record.metadata.remove("connectionId");
        assert!(workspace_path_target(&record).is_err());
    }

    #[test]
    fn remote_file_bytes_support_explicit_base64_encoding() {
        let png_header = vec![0x89, b'P', b'N', b'G'];
        assert_eq!(
            encode_remote_file_bytes(png_header, Some("base64")).expect("base64 should encode"),
            "iVBORw=="
        );
    }

    #[test]
    fn remote_file_bytes_preserve_text_default() {
        assert_eq!(
            encode_remote_file_bytes(b"hello".to_vec(), None).expect("text should decode"),
            "hello"
        );
        assert!(encode_remote_file_bytes(vec![0xff], None).is_err());
    }

    #[test]
    fn file_watch_routing_uses_record_kind() {
        ensure_workspace_watch_supported(WorkspaceKind::Normal).unwrap();
        let error = ensure_workspace_watch_supported(WorkspaceKind::Remote).unwrap_err();
        assert!(error.contains("not available for remote workspaces"));
    }

    #[test]
    fn assistant_kind_controls_io_even_with_a_saved_ssh_projection() {
        let mut record = workspace_record(
            "assistant-id",
            "assistant",
            serde_json::json!({ "connectionId": "stale-ssh", "sshHost": "remote-host" }),
        );
        assert!(matches!(
            workspace_path_target(&record).unwrap(),
            DesktopPathTarget::Local { .. }
        ));
        record.workspace_kind = WorkspaceKind::Remote;
        assert!(matches!(
            workspace_path_target(&record).unwrap(),
            DesktopPathTarget::Remote { .. }
        ));
    }
}
