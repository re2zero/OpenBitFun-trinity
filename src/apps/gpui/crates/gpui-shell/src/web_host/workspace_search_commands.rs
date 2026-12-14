//! Workspace search, file tools and side questions: desktop parity over the shared services.
//!
//! Mirrors the desktop handlers in src/apps/desktop/src/api/commands.rs (legacy
//! and streaming search, archive compress/decompress, workspace uploads, the
//! image-generation probe), diff_api.rs, git_agent_api.rs, tool_api.rs,
//! btw_api.rs, editor_ai_api.rs, clipboard_file_api.rs, context_upload_api.rs,
//! html_preview_api.rs, latex_api.rs, market_image_api.rs,
//! miniapp_export_api.rs and search_api.rs.
//!
//! Every command runs deferred ([`super::deferred`]): the bodies call
//! services only and never touch the GPUI `App`. Host events the desktop emits
//! through `AppHandle::emit` (`file-search://progress` / `-complete` / `-error`,
//! `editor-ai://*`) go through
//! [`super::event_pump::push_frontend_event`] instead, and the workspace
//! search service is the process global the runtime installs
//! ([`openbitfun_core::service::search::get_global_workspace_search_service`]).
//!
//! Search registration shares the files domain's active-search registry, so
//! the page's `cancel_search` reaches the searches started here.
//!
//! The archive commands refuse a remote path when the host has no SSH manager
//! instead of running the archive locally.
//!
//! Not ported (see the parity report): `html_preview_create` (no axum server +
//! peer RPC; registered as unsupported by the host), `write_clipboard_image`
//! (raw IPC body; the page never sends it here) and `miniapp_render_slide_page`
//! (needs a webview window on the GPUI `App`).

use std::collections::HashMap;
use std::future::Future;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use futures::StreamExt;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use openbitfun_core::agentic::coordination::{DialogSubmissionPolicy, DialogTriggerSource};
use openbitfun_core::agentic::core::SessionState;
use openbitfun_core::agentic::image_analysis::ImageContextData;
use openbitfun_core::agentic::session::session_model_target;
use openbitfun_core::agentic::side_question::{BtwTurnWatch, BTW_TURN_POLL_INTERVAL};
use openbitfun_core::agentic::tools::framework::ToolUseContext;
use openbitfun_core::agentic::tools::get_all_tools;
use openbitfun_core::agentic::tools::image_context::{
    self as core_image_context, ImageContextData as CoreImageContextData,
};
use openbitfun_core::agentic::tools::product_runtime::{
    build_chat_mcp_catalog, ChatMcpCatalogRequest,
};
use openbitfun_core::agentic::workspace::WorkspaceBinding;
use openbitfun_core::function_agents::{CommitMessageOptions, GitFunctionAgent};
use openbitfun_core::infrastructure::ai::AIClientFactory;
use openbitfun_core::infrastructure::{
    try_get_path_manager_arc, BatchedFileSearchProgressSink, FileSearchOutcome,
    FileSearchProgressSink, FileSearchResult, FileSearchResultGroup, SearchMatchType,
};
use openbitfun_core::product_runtime::CoreRuntimeServicesProvider;
use openbitfun_core::service::filesystem::upload::{
    self as workspace_upload, WorkspaceUploadRequest,
};
use openbitfun_core::service::filesystem::FileSearchOptions;
use openbitfun_core::service::remote_connect::host_runtime;
use openbitfun_core::service::remote_ssh::workspace_state::get_remote_workspace_manager;
use openbitfun_core::service::remote_ssh::{
    search_remote_file_names, RemoteFileNameSearch, RemoteFileService,
};
use openbitfun_core::service::search::{
    get_global_workspace_search_service, remote_workspace_search_service_for_workspace,
    search_remote_workspace_contents, workspace_search_daemon_available,
    workspace_search_feature_enabled, ContentSearchOutputMode, ContentSearchRequest,
    ContentSearchResult, RemoteContentSearch, RemoteWorkspaceSearchService, WorkspaceSearchBackend,
    WorkspaceSearchRepoPhase, WorkspaceSearchService,
};
use openbitfun_core::service::workspace::{WorkspaceInfo, WorkspaceKind, WorkspaceService};
use openbitfun_core::util::elapsed_ms_u64;
use openbitfun_core::util::types::message::Message as AIMessage;
use openbitfun_core_types::model_pool::SessionModelTarget;
use openbitfun_core_types::product_identity::hidden_data_directory;
use openbitfun_product_commands::commands::files::{self, copy_directory_recursive};
use openbitfun_runtime_ports::{AgentSessionModelSelection, AgentSessionModelTargetSelection};
use openbitfun_services_core::bounded_fs::{
    is_symlink_or_reparse, read_bounded_file, BoundedFileRead,
};
use openbitfun_services_core::process_manager::create_tokio_command;
use openbitfun_services_core::process_tree::ProcessTreeChild;
use openbitfun_services_core::workspace::local_workspace_services;
use openbitfun_services_integrations::market_image::MarketImageCache;
use openbitfun_services_integrations::miniapp_market::MarketClient;
use openbitfun_services_integrations::remote_ssh::{
    remote_workspace_services, shell_quote_posix, SSHCommandOptions,
};
use openbitfun_services_integrations::workspace_search::workspace_search_supports_local_root;

use super::commands::{block_on, parse, request, require_context, to_json, WebCommandContext};
use super::event_pump::push_frontend_event;

/// The commands this domain owns; [`super::parity`] mounts the table by this
/// list and checks it against [`dispatch`].
pub(crate) const COMMANDS: &[&str] = &[
    "apply_patch",
    "btw_ask_stream",
    "btw_cancel",
    "compile_workspace_latex",
    "compress_path",
    "compute_diff",
    "decompress_path",
    "editor_ai_cancel",
    "editor_ai_stream",
    "execute_tool",
    "generate_commit_message",
    "get_chat_mcp_catalog",
    "html_preview_release",
    "market_image_load",
    "paste_files",
    "preview_commit_message",
    "quick_commit_message",
    "save_merged_diff_content",
    "search_build_index",
    "search_file_contents",
    "search_filenames",
    "search_files",
    "search_get_repo_status",
    "search_rebuild_index",
    "start_search_file_contents_stream",
    "start_search_filenames_stream",
    "test_image_generation_service",
    "upload_image_contexts",
    "validate_tool_input",
    "workspace_file_upload",
];

pub(crate) fn dispatch(cmd: &str, args: &Value) -> Option<Result<Value, String>> {
    let outcome = match cmd {
        "apply_patch" => apply_patch(args),
        "btw_ask_stream" => btw_ask_stream(args),
        "btw_cancel" => btw_cancel(args),
        "compile_workspace_latex" => compile_workspace_latex(args),
        "compress_path" => compress_path(args),
        "compute_diff" => compute_diff(args),
        "decompress_path" => decompress_path(args),
        "editor_ai_cancel" => editor_ai_cancel(args),
        "editor_ai_stream" => editor_ai_stream(args),
        "execute_tool" => execute_tool(args),
        "generate_commit_message" => generate_commit_message(args),
        "get_chat_mcp_catalog" => get_chat_mcp_catalog(args),
        "html_preview_release" => html_preview_release(args),
        "market_image_load" => market_image_load(args),
        "paste_files" => paste_files(args),
        "preview_commit_message" => preview_commit_message(args),
        "quick_commit_message" => quick_commit_message(args),
        "save_merged_diff_content" => save_merged_diff_content(args),
        "search_build_index" => search_index_command(cmd, args, SearchIndexAction::Build),
        "search_file_contents" => search_file_contents(args),
        "search_filenames" => search_filenames(args),
        "search_files" => search_files(args),
        "search_get_repo_status" => search_index_command(cmd, args, SearchIndexAction::Status),
        "search_rebuild_index" => search_index_command(cmd, args, SearchIndexAction::Rebuild),
        "start_search_file_contents_stream" => start_search_file_contents_stream(args),
        "start_search_filenames_stream" => start_search_filenames_stream(args),
        "test_image_generation_service" => test_image_generation_service(args),
        "upload_image_contexts" => upload_image_contexts(args),
        "validate_tool_input" => validate_tool_input(args),
        "workspace_file_upload" => workspace_file_upload(args),
        _ => return None,
    };
    Some(outcome)
}

/// Parse one `request` payload, run the async body on the process runtime and
/// serialize its answer.
fn drive<T, R, F>(
    cmd: &str,
    args: &Value,
    body: impl FnOnce(&'static WebCommandContext, T) -> F,
) -> Result<Value, String>
where
    T: DeserializeOwned,
    R: Serialize,
    F: Future<Output = Result<R, String>>,
{
    let context = require_context()?;
    let payload: T = parse(cmd, request(args))?;
    let value = block_on(body(context, payload))??;
    to_json(cmd, value)
}

// ---------------------------------------------------------------------------
// Active search registry (desktop `AppState::active_searches`)
// ---------------------------------------------------------------------------

type ActiveSearchRegistry = Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>;

/// The registry the files domain's `cancel_search` reads, so an abort from the
/// page reaches the search that registered the id.
fn active_searches() -> Result<ActiveSearchRegistry, String> {
    Ok(require_context()?.files.active_searches.clone())
}

fn lock_active_searches(
    registry: &ActiveSearchRegistry,
) -> MutexGuard<'_, HashMap<String, Arc<AtomicBool>>> {
    match registry.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            tracing::warn!(
                target: "web_host",
                "Active search registry mutex was poisoned, recovering lock"
            );
            poisoned.into_inner()
        }
    }
}

fn register_search(
    registry: &ActiveSearchRegistry,
    search_id: Option<&str>,
) -> Option<Arc<AtomicBool>> {
    let search_id = search_id.filter(|value| !value.is_empty())?;

    let cancel_flag = Arc::new(AtomicBool::new(false));
    let mut active_searches = lock_active_searches(registry);
    if let Some(previous_flag) = active_searches.insert(search_id.to_string(), cancel_flag.clone())
    {
        previous_flag.store(true, Ordering::Relaxed);
    }

    Some(cancel_flag)
}

fn unregister_search(registry: &ActiveSearchRegistry, search_id: Option<&str>) {
    let Some(search_id) = search_id.filter(|value| !value.is_empty()) else {
        return;
    };

    lock_active_searches(registry).remove(search_id);
}

fn unregister_search_registry(active_searches: &ActiveSearchRegistry, search_id: Option<&str>) {
    let Some(search_id) = search_id.filter(|value| !value.is_empty()) else {
        return;
    };

    match active_searches.lock() {
        Ok(mut guard) => {
            guard.remove(search_id);
        }
        Err(poisoned) => {
            tracing::warn!(
                target: "web_host",
                "Active search registry mutex was poisoned, recovering lock"
            );
            poisoned.into_inner().remove(search_id);
        }
    }
}

// ---------------------------------------------------------------------------
// Search result projection (desktop commands.rs helpers)
// ---------------------------------------------------------------------------

fn serialize_search_result(result: &FileSearchResult) -> Value {
    json!({
        "path": result.path,
        "name": result.name,
        "isDirectory": result.is_directory,
        "matchType": match result.match_type {
            SearchMatchType::FileName => "fileName",
            SearchMatchType::Content => "content",
        },
        "lineNumber": result.line_number,
        "matchedContent": result.matched_content,
        "previewBefore": result.preview_before,
        "previewInside": result.preview_inside,
        "previewAfter": result.preview_after,
    })
}

fn serialize_search_results(results: Vec<FileSearchResult>) -> Vec<Value> {
    results
        .into_iter()
        .map(|result| serialize_search_result(&result))
        .collect::<Vec<_>>()
}

fn serialize_search_result_group(result: &FileSearchResultGroup) -> Value {
    json!({
        "path": result.path,
        "name": result.name,
        "isDirectory": result.is_directory,
        "fileNameMatch": result.file_name_match.as_ref().map(serialize_search_result),
        "contentMatches": result.content_matches.iter().map(serialize_search_result).collect::<Vec<_>>(),
    })
}

fn serialize_search_result_groups(results: Vec<FileSearchResultGroup>) -> Vec<Value> {
    results
        .iter()
        .map(serialize_search_result_group)
        .collect::<Vec<_>>()
}

fn count_search_result_groups(results: &[FileSearchResult]) -> usize {
    let mut paths = std::collections::HashSet::new();
    for result in results {
        paths.insert(result.path.as_str());
    }
    paths.len()
}

const FILE_SEARCH_PROGRESS_EVENT: &str = "file-search://progress";
const FILE_SEARCH_COMPLETE_EVENT: &str = "file-search://complete";
const FILE_SEARCH_ERROR_EVENT: &str = "file-search://error";
const FILE_SEARCH_BATCH_SIZE: usize = 32;
const FILE_SEARCH_FLUSH_INTERVAL_MS: u64 = 40;

#[derive(Debug, Clone, Copy)]
enum SearchStreamKind {
    Filenames,
    Content,
}

impl SearchStreamKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Filenames => "filenames",
            Self::Content => "content",
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SearchStreamStartResponse {
    search_id: String,
    limit: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SearchProgressEvent {
    search_id: String,
    search_kind: &'static str,
    results: Vec<Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SearchCompleteEvent {
    search_id: String,
    search_kind: &'static str,
    limit: usize,
    truncated: bool,
    total_results: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    search_metadata: Option<SearchMetadataResponse>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SearchErrorEvent {
    search_id: String,
    search_kind: &'static str,
    error: String,
}

fn generate_search_id(prefix: &str) -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    format!("{}-{}", prefix, millis)
}

fn ensure_search_id(search_id: Option<String>, prefix: &str) -> String {
    search_id
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| generate_search_id(prefix))
}

fn emit_event(event: &str, payload: Result<Value, String>) {
    let payload = match payload {
        Ok(payload) => payload,
        Err(error) => {
            tracing::warn!(
                target: "web_host",
                "Failed to serialize search event: event={}, error={}",
                event,
                error
            );
            return;
        }
    };
    if !push_frontend_event(event, payload) {
        tracing::warn!(
            target: "web_host",
            "Failed to emit search event: event={}",
            event
        );
    }
}

fn emit_search_progress(
    search_id: &str,
    search_kind: SearchStreamKind,
    results: Vec<FileSearchResultGroup>,
) {
    if results.is_empty() {
        return;
    }
    emit_event(
        FILE_SEARCH_PROGRESS_EVENT,
        serde_json::to_value(SearchProgressEvent {
            search_id: search_id.to_string(),
            search_kind: search_kind.as_str(),
            results: serialize_search_result_groups(results),
        })
        .map_err(|error| error.to_string()),
    );
}

fn emit_search_complete(
    search_id: &str,
    search_kind: SearchStreamKind,
    limit: usize,
    truncated: bool,
    total_results: usize,
    search_metadata: Option<SearchMetadataResponse>,
) {
    emit_event(
        FILE_SEARCH_COMPLETE_EVENT,
        serde_json::to_value(SearchCompleteEvent {
            search_id: search_id.to_string(),
            search_kind: search_kind.as_str(),
            limit,
            truncated,
            total_results,
            search_metadata,
        })
        .map_err(|error| error.to_string()),
    );
}

fn emit_search_error(search_id: &str, search_kind: SearchStreamKind, error_message: &str) {
    emit_event(
        FILE_SEARCH_ERROR_EVENT,
        serde_json::to_value(SearchErrorEvent {
            search_id: search_id.to_string(),
            search_kind: search_kind.as_str(),
            error: error_message.to_string(),
        })
        .map_err(|error| error.to_string()),
    );
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SearchCommandResponse {
    results: Vec<Value>,
    limit: usize,
    truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    search_metadata: Option<SearchMetadataResponse>,
}

fn serialize_search_response(
    outcome: FileSearchOutcome,
    limit: usize,
    search_metadata: Option<SearchMetadataResponse>,
) -> Value {
    serde_json::to_value(SearchCommandResponse {
        results: serialize_search_results(outcome.results),
        limit,
        truncated: outcome.truncated,
        search_metadata,
    })
    .unwrap_or_else(
        |_| json!({ "results": [], "limit": limit, "truncated": false, "searchMetadata": null }),
    )
}

// ---------------------------------------------------------------------------
// Search request DTOs (desktop commands.rs)
// ---------------------------------------------------------------------------

const DEFAULT_FILENAME_SEARCH_RESULTS: usize = 512;
const DEFAULT_CONTENT_SEARCH_RESULTS: usize = 1_000;
const HARD_MAX_SEARCH_RESULTS: usize = 2_000;

fn default_include_directories() -> bool {
    true
}

fn resolve_search_limit(requested: Option<usize>, fallback: usize) -> usize {
    requested
        .unwrap_or(fallback)
        .clamp(1, HARD_MAX_SEARCH_RESULTS)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchFilesRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    /// Upgrade-only input. Current callers send workspaceId.
    #[serde(default)]
    root_path: String,
    pattern: String,
    search_content: bool,
    #[serde(default)]
    remote_connection_id: Option<String>,
    #[serde(default)]
    search_id: Option<String>,
    #[serde(default)]
    case_sensitive: bool,
    #[serde(default)]
    use_regex: bool,
    #[serde(default)]
    whole_word: bool,
    #[serde(default)]
    max_results: Option<usize>,
    #[serde(default = "default_include_directories")]
    include_directories: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchFilenamesRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    #[serde(default)]
    root_path: String,
    pattern: String,
    #[serde(default)]
    remote_connection_id: Option<String>,
    #[serde(default)]
    search_id: Option<String>,
    #[serde(default)]
    case_sensitive: bool,
    #[serde(default)]
    use_regex: bool,
    #[serde(default)]
    whole_word: bool,
    #[serde(default)]
    max_results: Option<usize>,
    #[serde(default = "default_include_directories")]
    include_directories: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchFileContentsRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    /// Upgrade-only input. Current callers send workspaceId.
    #[serde(default)]
    root_path: String,
    pattern: String,
    #[serde(default)]
    search_id: Option<String>,
    #[serde(default)]
    case_sensitive: bool,
    #[serde(default)]
    use_regex: bool,
    #[serde(default)]
    whole_word: bool,
    #[serde(default)]
    max_results: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchRepoIndexRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    /// Upgrade-only input for pre-ID hosts/clients.
    #[serde(default)]
    root_path: String,
}

// ---------------------------------------------------------------------------
// Search workspace plumbing (desktop search_api.rs)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SearchMetadataResponse {
    backend: WorkspaceSearchBackend,
    repo_phase: WorkspaceSearchRepoPhase,
    base_advance_in_progress: bool,
    /// `true` when the daemon still owed a worktree reconcile at query time, so
    /// these results describe the worktree as of the last observation.
    workspace_probe_pending: bool,
    candidate_docs: usize,
    matched_lines: usize,
    matched_occurrences: usize,
}

#[derive(Clone)]
enum WorkspaceContentSearchRunner {
    Local(Arc<WorkspaceSearchService>),
    Remote(RemoteWorkspaceSearchService),
}

impl WorkspaceContentSearchRunner {
    async fn search_content(
        &self,
        request: ContentSearchRequest,
    ) -> Result<ContentSearchResult, String> {
        match self {
            Self::Local(service) => service.search_content(request).await.map_err(|error| {
                format!(
                    "Failed to search file contents via workspace search: {}",
                    error
                )
            }),
            Self::Remote(service) => service.search_content(request).await,
        }
    }
}

async fn resolve_search_workspace(
    workspace_service: &WorkspaceService,
    id: Option<&str>,
    legacy_root: &str,
    legacy_connection: Option<&str>,
) -> Result<WorkspaceInfo, String> {
    if let Some(id) = id {
        return workspace_service
            .require_workspace(id)
            .await
            .map_err(|e| e.to_string());
    }
    workspace_service
        .resolve_legacy_workspace_reference(None, legacy_root, legacy_connection, None)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "Legacy search workspace cannot be resolved; select its ID".into())
}

async fn remote_workspace_search_service(
    workspace: &WorkspaceInfo,
) -> Result<RemoteWorkspaceSearchService, String> {
    remote_workspace_search_service_for_workspace(&workspace.id).await
}

/// flashgrep refuses to open a directory that is not a Git worktree with a HEAD
/// commit. That is a property of the workspace, not a failure of the index, so
/// it is normalized into a stable OpenBitFun-owned sentence.
const NON_GIT_WORKSPACE_MESSAGE: &str =
    "Workspace search requires a Git worktree with a HEAD commit";

fn repo_status_error_message(error: impl std::fmt::Display) -> String {
    let message = error.to_string();
    if message.contains("requires a Git worktree with a HEAD commit") {
        return NON_GIT_WORKSPACE_MESSAGE.to_string();
    }
    format!("Failed to get search repository status: {message}")
}

async fn local_workspace_search_unavailable_message(root_path: &str) -> Option<String> {
    if !workspace_search_feature_enabled().await {
        return Some(
            "Workspace search is disabled. Enable it in Settings > Session Config to use accelerated workspace search.".to_string(),
        );
    }

    if !workspace_search_daemon_available() {
        return Some(
            "Workspace search daemon is unavailable. OpenBitFun will continue using legacy search."
                .to_string(),
        );
    }

    if !workspace_search_supports_local_root(root_path).await {
        return Some(NON_GIT_WORKSPACE_MESSAGE.to_string());
    }

    None
}

async fn workspace_search_unavailable_message(workspace: &WorkspaceInfo) -> Option<String> {
    if workspace.workspace_kind == WorkspaceKind::Remote {
        return Some("Flashgrep is not supported for remote workspaces".to_string());
    }

    local_workspace_search_unavailable_message(&workspace.root_path.to_string_lossy()).await
}

async fn should_use_workspace_search(workspace: &WorkspaceInfo) -> bool {
    workspace_search_unavailable_message(workspace)
        .await
        .is_none()
}

/// Builds the failure sentence used when a remote workspace cannot be searched
/// over SSH. The legacy content walker only sees the controller filesystem, so
/// running it for a remote root would answer a question about the wrong
/// machine.
fn remote_content_search_refusal_message(command: &str, root_path: &str, reason: &str) -> String {
    format!(
        "{} cannot search remote workspace path '{}': {}; local filesystem fallback was not attempted",
        command, root_path, reason
    )
}

/// Where a remote content search runs, resolved up front so a streaming
/// command can move it into its background task.
struct RemoteContentSearchTarget {
    connection_id: String,
    root_path: String,
}

/// The fields a content-search command already holds, minus the routing target.
struct RemoteContentSearchQuery {
    pattern: String,
    case_sensitive: bool,
    use_regex: bool,
    whole_word: bool,
    limit: usize,
    cancel_flag: Option<Arc<AtomicBool>>,
}

/// Selects the connection from the workspace record, because a POSIX root
/// alone does not identify a remote workspace when several connections expose
/// the same path.
async fn remote_content_search_target(
    context: &'static WebCommandContext,
    workspace: &WorkspaceInfo,
) -> Result<RemoteContentSearchTarget, String> {
    match files::resolve_workspace_target(&context.files, &workspace.id).await? {
        files::DesktopPathTarget::Remote {
            requested_path,
            entry,
        } => Ok(RemoteContentSearchTarget {
            connection_id: entry.connection_id,
            root_path: requested_path,
        }),
        files::DesktopPathTarget::Local { .. } => {
            Err("the workspace is not bound to a remote connection".to_string())
        }
    }
}

/// Runs a content search on the remote host. Flashgrep is never selected for a
/// remote root, and a failure stays a failure: nothing here can fall back to
/// the controller filesystem.
async fn search_remote_contents(
    target: RemoteContentSearchTarget,
    query: RemoteContentSearchQuery,
) -> Result<FileSearchOutcome, String> {
    search_remote_workspace_contents(RemoteContentSearch {
        connection_id: target.connection_id,
        root_path: target.root_path,
        pattern: query.pattern,
        case_sensitive: query.case_sensitive,
        use_regex: query.use_regex,
        whole_word: query.whole_word,
        limit: query.limit,
        cancel_flag: query.cancel_flag,
    })
    .await
}

async fn prepare_content_search_runner(
    workspace: &WorkspaceInfo,
) -> Result<WorkspaceContentSearchRunner, String> {
    if workspace.workspace_kind == WorkspaceKind::Remote {
        Ok(WorkspaceContentSearchRunner::Remote(
            remote_workspace_search_service(workspace).await?,
        ))
    } else {
        Ok(WorkspaceContentSearchRunner::Local(
            workspace_search_service()?,
        ))
    }
}

/// The process-global workspace search service the runtime installs (desktop
/// `State::workspace_search_service`).
fn workspace_search_service() -> Result<Arc<WorkspaceSearchService>, String> {
    get_global_workspace_search_service()
        .ok_or_else(|| "the workspace search service is not installed on this host".to_string())
}

fn build_content_search_request(
    root_path: &str,
    pattern: &str,
    case_sensitive: bool,
    use_regex: bool,
    whole_word: bool,
    max_results: usize,
) -> ContentSearchRequest {
    ContentSearchRequest {
        repo_root: root_path.into(),
        search_path: None,
        pattern: pattern.to_string(),
        output_mode: ContentSearchOutputMode::Content,
        case_sensitive,
        use_regex,
        whole_word,
        multiline: false,
        max_results: Some(max_results),
        globs: Vec::new(),
        file_types: Vec::new(),
        exclude_file_types: Vec::new(),
    }
}

async fn search_file_contents_via_workspace_search(
    workspace: &WorkspaceInfo,
    pattern: &str,
    case_sensitive: bool,
    use_regex: bool,
    whole_word: bool,
    max_results: usize,
) -> Result<ContentSearchResult, String> {
    prepare_content_search_runner(workspace)
        .await?
        .search_content(build_content_search_request(
            &workspace.root_path.to_string_lossy(),
            pattern,
            case_sensitive,
            use_regex,
            whole_word,
            max_results,
        ))
        .await
}

fn group_search_results(results: Vec<FileSearchResult>) -> Vec<FileSearchResultGroup> {
    let mut grouped = Vec::<FileSearchResultGroup>::new();
    let mut positions = HashMap::<String, usize>::new();

    for result in results {
        let path = result.path.clone();
        let position = if let Some(position) = positions.get(&path).copied() {
            position
        } else {
            let position = grouped.len();
            positions.insert(path.clone(), position);
            grouped.push(FileSearchResultGroup {
                path,
                name: result.name.clone(),
                is_directory: result.is_directory,
                file_name_match: None,
                content_matches: Vec::new(),
            });
            position
        };
        let group = &mut grouped[position];

        match result.match_type {
            SearchMatchType::FileName => group.file_name_match = Some(result),
            SearchMatchType::Content => group.content_matches.push(result),
        }
    }

    grouped
}

fn search_metadata_from_content_result(result: &ContentSearchResult) -> SearchMetadataResponse {
    SearchMetadataResponse {
        backend: result.backend,
        repo_phase: result.repo_status.phase,
        base_advance_in_progress: result.repo_status.base_advance_in_progress,
        workspace_probe_pending: result.repo_status.workspace_probe_pending,
        candidate_docs: result.candidate_docs,
        matched_lines: result.matched_lines,
        matched_occurrences: result.matched_occurrences,
    }
}

/// The remote file service slot the SSH domain fills once a remote workspace is
/// open (desktop `AppState::get_remote_file_service_async`).
async fn remote_file_service(
    context: &'static WebCommandContext,
) -> Result<RemoteFileService, String> {
    context
        .files
        .remote_files
        .read()
        .await
        .clone()
        .ok_or_else(|| "Remote file service not available on this host".to_string())
}

async fn index_workspace_root(
    context: &'static WebCommandContext,
    request: &SearchRepoIndexRequest,
) -> Result<String, String> {
    let workspace = if let Some(id) = request.workspace_id.as_deref() {
        context
            .workspace_service
            .require_workspace(id)
            .await
            .map_err(|e| e.to_string())?
    } else {
        context
            .workspace_service
            .resolve_legacy_workspace_reference(None, &request.root_path, None, None)
            .await
            .map_err(|e| e.to_string())?
            .ok_or("Legacy search workspace cannot be resolved; select its ID")?
    };
    if workspace.workspace_kind == WorkspaceKind::Remote {
        return Err("Flashgrep is not supported for remote workspaces".into());
    }
    let root = workspace.root_path.to_string_lossy().into_owned();
    if let Some(message) = local_workspace_search_unavailable_message(&root).await {
        return Err(message);
    }
    Ok(root)
}

// ---------------------------------------------------------------------------
// search_files
// ---------------------------------------------------------------------------

fn search_files(args: &Value) -> Result<Value, String> {
    drive("search_files", args, search_files_body)
}

async fn search_files_body(
    context: &'static WebCommandContext,
    mut request: SearchFilesRequest,
) -> Result<Value, String> {
    let workspace = resolve_search_workspace(
        &context.workspace_service,
        request.workspace_id.as_deref(),
        &request.root_path,
        request.remote_connection_id.as_deref(),
    )
    .await?;
    request.root_path = workspace.root_path.to_string_lossy().into_owned();
    request.remote_connection_id = Some(
        workspace
            .filesystem_connection_id()?
            .unwrap_or("")
            .to_owned(),
    );

    let search_id = request.search_id.clone();
    let registry = active_searches()?;
    let cancel_flag = register_search(&registry, search_id.as_deref());
    let max_results = resolve_search_limit(
        request.max_results,
        if request.search_content {
            DEFAULT_CONTENT_SEARCH_RESULTS
        } else {
            DEFAULT_FILENAME_SEARCH_RESULTS
        },
    );
    let options = FileSearchOptions {
        include_content: request.search_content,
        case_sensitive: request.case_sensitive,
        use_regex: request.use_regex,
        whole_word: request.whole_word,
        max_results: Some(max_results),
        file_extensions: None,
        include_directories: request.include_directories,
    };

    let use_workspace_search =
        request.search_content && should_use_workspace_search(&workspace).await;
    let result: Result<Vec<FileSearchResult>, String> = if request.search_content {
        if workspace.workspace_kind == WorkspaceKind::Remote {
            let outcome = match remote_content_search_target(context, &workspace).await {
                Ok(target) => {
                    search_remote_contents(
                        target,
                        RemoteContentSearchQuery {
                            pattern: request.pattern.clone(),
                            case_sensitive: request.case_sensitive,
                            use_regex: request.use_regex,
                            whole_word: request.whole_word,
                            limit: max_results,
                            cancel_flag: cancel_flag.clone(),
                        },
                    )
                    .await
                }
                Err(error) => Err(error),
            };
            outcome.map(|outcome| outcome.results).map_err(|error| {
                remote_content_search_refusal_message("search_files", &request.root_path, &error)
            })
        } else {
            let filename_outcome = context
                .parity
                .filesystem_service
                .search_file_names(
                    &request.root_path,
                    &request.pattern,
                    FileSearchOptions {
                        include_content: false,
                        include_directories: request.include_directories,
                        ..options.clone()
                    },
                    cancel_flag.clone(),
                )
                .await
                .map_err(|error| error.to_string())?;
            let mut filename_results = filename_outcome.results;

            if filename_results.len() >= max_results {
                Ok(filename_results)
            } else {
                let remaining = max_results - filename_results.len();
                let mut content_outcome = if use_workspace_search {
                    search_file_contents_via_workspace_search(
                        &workspace,
                        &request.pattern,
                        request.case_sensitive,
                        request.use_regex,
                        request.whole_word,
                        remaining,
                    )
                    .await
                    .map(|result| result.outcome)?
                } else {
                    context
                        .parity
                        .filesystem_service
                        .search_file_contents(
                            &request.root_path,
                            &request.pattern,
                            FileSearchOptions {
                                include_content: true,
                                include_directories: false,
                                max_results: Some(remaining),
                                ..options
                            },
                            cancel_flag,
                        )
                        .await
                        .map_err(|error| error.to_string())?
                };
                if filename_outcome.truncated || content_outcome.truncated {
                    tracing::debug!(
                        target: "web_host",
                        "Legacy search truncated: root_path={}, pattern={}, search_content={}, limit={}",
                        request.root_path,
                        request.pattern,
                        request.search_content,
                        max_results
                    );
                }
                filename_results.append(&mut content_outcome.results);
                Ok(filename_results)
            }
        }
    } else {
        match files::resolve_workspace_target(&context.files, &workspace.id).await {
            Ok(files::DesktopPathTarget::Remote {
                requested_path,
                entry,
            }) => match remote_file_service(context).await {
                Ok(remote_fs) => search_remote_file_names(RemoteFileNameSearch {
                    remote_fs,
                    workspace: entry,
                    root_path: requested_path,
                    pattern: request.pattern.clone(),
                    case_sensitive: request.case_sensitive,
                    use_regex: request.use_regex,
                    whole_word: request.whole_word,
                    include_directories: request.include_directories,
                    limit: max_results,
                    cancel_flag,
                    progress_sink: None,
                })
                .await
                .map(|outcome| outcome.results),
                Err(error) => Err(format!(
                    "search_files cannot list remote workspace path '{}': remote file service is unavailable ({}); local filesystem fallback was not attempted",
                    request.root_path, error
                )),
            },
            Ok(files::DesktopPathTarget::Local { .. }) => context
                .parity
                .filesystem_service
                .search_file_names(&request.root_path, &request.pattern, options, cancel_flag)
                .await
                .map(|outcome| outcome.results)
                .map_err(|error| format!("Failed to search filenames: {}", error)),
            Err(error) => Err(error),
        }
    };
    unregister_search(&registry, search_id.as_deref());

    match result {
        Ok(results) => {
            tracing::info!(
                target: "web_host",
                "Legacy search completed: root_path={}, pattern={}, search_content={}, results_count={}",
                request.root_path,
                request.pattern,
                request.search_content,
                results.len()
            );
            Ok(json!(serialize_search_results(results)))
        }
        Err(e) => {
            tracing::error!(
                target: "web_host",
                "Failed to execute legacy search: root_path={}, pattern={}, search_content={}, error={}",
                request.root_path,
                request.pattern,
                request.search_content,
                e
            );
            Err(format!("Failed to execute legacy search: {}", e))
        }
    }
}

// ---------------------------------------------------------------------------
// search_filenames
// ---------------------------------------------------------------------------

fn search_filenames(args: &Value) -> Result<Value, String> {
    drive("search_filenames", args, search_filenames_body)
}

async fn search_filenames_body(
    context: &'static WebCommandContext,
    mut request: SearchFilenamesRequest,
) -> Result<Value, String> {
    let workspace = resolve_search_workspace(
        &context.workspace_service,
        request.workspace_id.as_deref(),
        &request.root_path,
        request.remote_connection_id.as_deref(),
    )
    .await?;
    request.root_path = workspace.root_path.to_string_lossy().into_owned();
    request.remote_connection_id = Some(
        workspace
            .filesystem_connection_id()?
            .unwrap_or("")
            .to_owned(),
    );

    let search_id = request.search_id.clone();
    let registry = active_searches()?;
    let cancel_flag = register_search(&registry, search_id.as_deref());
    let limit = resolve_search_limit(request.max_results, DEFAULT_FILENAME_SEARCH_RESULTS);
    let options = FileSearchOptions {
        include_content: false,
        case_sensitive: request.case_sensitive,
        use_regex: request.use_regex,
        whole_word: request.whole_word,
        max_results: Some(limit),
        file_extensions: None,
        include_directories: request.include_directories,
    };

    let result: Result<FileSearchOutcome, String> =
        match files::resolve_workspace_target(&context.files, &workspace.id).await {
            Ok(files::DesktopPathTarget::Remote {
                requested_path,
                entry,
            }) => match remote_file_service(context).await {
                Ok(remote_fs) => search_remote_file_names(RemoteFileNameSearch {
                    remote_fs,
                    workspace: entry,
                    root_path: requested_path,
                    pattern: request.pattern.clone(),
                    case_sensitive: request.case_sensitive,
                    use_regex: request.use_regex,
                    whole_word: request.whole_word,
                    include_directories: request.include_directories,
                    limit,
                    cancel_flag,
                    progress_sink: None,
                })
                .await
                .map_err(|error| format!("Service error: {}", error)),
                Err(error) => Err(format!(
                    "Service error: Remote file service not available: {}",
                    error
                )),
            },
            Ok(files::DesktopPathTarget::Local { .. }) => context
                .parity
                .filesystem_service
                .search_file_names(&request.root_path, &request.pattern, options, cancel_flag)
                .await
                .map_err(|error| error.to_string()),
            Err(error) => Err(format!("Service error: {}", error)),
        };
    unregister_search(&registry, search_id.as_deref());

    match result {
        Ok(outcome) => {
            tracing::info!(
                target: "web_host",
                "Filename search completed: root_path={}, pattern={}, results_count={}, limit={}, truncated={}",
                request.root_path,
                request.pattern,
                outcome.results.len(),
                limit,
                outcome.truncated
            );
            Ok(serialize_search_response(outcome, limit, None))
        }
        Err(error) => {
            tracing::error!(
                target: "web_host",
                "Failed to search filenames: root_path={}, pattern={}, error={}",
                request.root_path,
                request.pattern,
                error
            );
            Err(format!("Failed to search filenames: {}", error))
        }
    }
}

// ---------------------------------------------------------------------------
// search_file_contents
// ---------------------------------------------------------------------------

fn search_file_contents(args: &Value) -> Result<Value, String> {
    drive("search_file_contents", args, search_file_contents_body)
}

async fn search_file_contents_body(
    context: &'static WebCommandContext,
    mut request: SearchFileContentsRequest,
) -> Result<Value, String> {
    let workspace = resolve_search_workspace(
        &context.workspace_service,
        request.workspace_id.as_deref(),
        &request.root_path,
        None,
    )
    .await?;
    request.root_path = workspace.root_path.to_string_lossy().into_owned();

    let remote_target = if workspace.workspace_kind == WorkspaceKind::Remote {
        Some(
            remote_content_search_target(context, &workspace)
                .await
                .map_err(|error| {
                    remote_content_search_refusal_message(
                        "search_file_contents",
                        &request.root_path,
                        &error,
                    )
                })?,
        )
    } else {
        None
    };

    let search_id = request.search_id.clone();
    let registry = active_searches()?;
    let cancel_flag = register_search(&registry, search_id.as_deref());
    let limit = resolve_search_limit(request.max_results, DEFAULT_CONTENT_SEARCH_RESULTS);
    let options = FileSearchOptions {
        include_content: true,
        case_sensitive: request.case_sensitive,
        use_regex: request.use_regex,
        whole_word: request.whole_word,
        max_results: Some(limit),
        file_extensions: None,
        include_directories: false,
    };

    let result: Result<(FileSearchOutcome, Option<SearchMetadataResponse>), String> =
        if let Some(target) = remote_target {
            search_remote_contents(
                target,
                RemoteContentSearchQuery {
                    pattern: request.pattern.clone(),
                    case_sensitive: request.case_sensitive,
                    use_regex: request.use_regex,
                    whole_word: request.whole_word,
                    limit,
                    cancel_flag,
                },
            )
            .await
            .map(|outcome| (outcome, None))
            .map_err(|error| {
                remote_content_search_refusal_message(
                    "search_file_contents",
                    &request.root_path,
                    &error,
                )
            })
        } else if should_use_workspace_search(&workspace).await {
            search_file_contents_via_workspace_search(
                &workspace,
                &request.pattern,
                request.case_sensitive,
                request.use_regex,
                request.whole_word,
                limit,
            )
            .await
            .map(|result| {
                let search_metadata = search_metadata_from_content_result(&result);
                (result.outcome, Some(search_metadata))
            })
        } else {
            context
                .parity
                .filesystem_service
                .search_file_contents(&request.root_path, &request.pattern, options, cancel_flag)
                .await
                .map(|outcome| (outcome, None))
                .map_err(|error| format!("Failed to search file contents: {}", error))
        };
    unregister_search(&registry, search_id.as_deref());

    match result {
        Ok((outcome, search_metadata)) => {
            tracing::info!(
                target: "web_host",
                "Content search completed: root_path={}, pattern={}, results_count={}, limit={}, truncated={}",
                request.root_path,
                request.pattern,
                outcome.results.len(),
                limit,
                outcome.truncated
            );
            Ok(serialize_search_response(outcome, limit, search_metadata))
        }
        Err(error) => {
            tracing::error!(
                target: "web_host",
                "Failed to search file contents: root_path={}, pattern={}, error={}",
                request.root_path,
                request.pattern,
                error
            );
            Err(format!("Failed to search file contents: {}", error))
        }
    }
}

// ---------------------------------------------------------------------------
// start_search_filenames_stream
// ---------------------------------------------------------------------------

fn start_search_filenames_stream(args: &Value) -> Result<Value, String> {
    drive(
        "start_search_filenames_stream",
        args,
        start_search_filenames_stream_body,
    )
}

async fn start_search_filenames_stream_body(
    context: &'static WebCommandContext,
    mut request: SearchFilenamesRequest,
) -> Result<Value, String> {
    let workspace = resolve_search_workspace(
        &context.workspace_service,
        request.workspace_id.as_deref(),
        &request.root_path,
        request.remote_connection_id.as_deref(),
    )
    .await?;
    request.root_path = workspace.root_path.to_string_lossy().into_owned();
    request.remote_connection_id = Some(
        workspace
            .filesystem_connection_id()?
            .unwrap_or("")
            .to_owned(),
    );

    let search_id = ensure_search_id(request.search_id.clone(), "filenames-stream");
    let registry = active_searches()?;
    let cancel_flag = register_search(&registry, Some(&search_id));
    let limit = resolve_search_limit(request.max_results, DEFAULT_FILENAME_SEARCH_RESULTS);
    let options = FileSearchOptions {
        include_content: false,
        case_sensitive: request.case_sensitive,
        use_regex: request.use_regex,
        whole_word: request.whole_word,
        max_results: Some(limit),
        file_extensions: None,
        include_directories: request.include_directories,
    };

    let remote_search_target =
        match files::resolve_workspace_target(&context.files, &workspace.id).await {
            Ok(files::DesktopPathTarget::Remote {
                requested_path,
                entry,
            }) => {
                let remote_fs = match remote_file_service(context).await {
                    Ok(remote_fs) => remote_fs,
                    Err(error) => {
                        unregister_search(&registry, Some(&search_id));
                        return Err(format!("Remote file service not available: {}", error));
                    }
                };
                Some((remote_fs, entry, requested_path))
            }
            Ok(files::DesktopPathTarget::Local { .. }) => None,
            Err(error) => {
                unregister_search(&registry, Some(&search_id));
                return Err(error);
            }
        };

    let filesystem_service = context.parity.filesystem_service.clone();
    let active_searches = registry.clone();
    let root_path = request.root_path.clone();
    let pattern = request.pattern.clone();
    let case_sensitive = request.case_sensitive;
    let use_regex = request.use_regex;
    let whole_word = request.whole_word;
    let include_directories = request.include_directories;
    let response_search_id = search_id.clone();
    let progress_search_id = search_id.clone();
    let progress_sink = Arc::new(BatchedFileSearchProgressSink::new(
        FILE_SEARCH_BATCH_SIZE,
        Duration::from_millis(FILE_SEARCH_FLUSH_INTERVAL_MS),
        move |results| {
            emit_search_progress(&progress_search_id, SearchStreamKind::Filenames, results);
        },
    ));

    context.tokio.spawn(async move {
        let result = if let Some((remote_fs, entry, requested_path)) = remote_search_target {
            search_remote_file_names(RemoteFileNameSearch {
                remote_fs,
                workspace: entry,
                root_path: requested_path,
                pattern: pattern.clone(),
                case_sensitive,
                use_regex,
                whole_word,
                include_directories,
                limit,
                cancel_flag: cancel_flag.clone(),
                progress_sink: Some(progress_sink),
            })
            .await
            .map_err(|error| format!("Service error: {}", error))
        } else {
            filesystem_service
                .search_file_names_with_progress(
                    &root_path,
                    &pattern,
                    options,
                    cancel_flag,
                    Some(progress_sink),
                )
                .await
                .map_err(|error| error.to_string())
        };

        unregister_search_registry(&active_searches, Some(&search_id));

        match result {
            Ok(outcome) => {
                tracing::info!(
                    target: "web_host",
                    "Filename search stream completed: root_path={}, pattern={}, results_count={}, limit={}, truncated={}",
                    root_path,
                    pattern,
                    outcome.results.len(),
                    limit,
                    outcome.truncated
                );
                emit_search_complete(
                    &search_id,
                    SearchStreamKind::Filenames,
                    limit,
                    outcome.truncated,
                    count_search_result_groups(&outcome.results),
                    None,
                );
            }
            Err(error) => {
                let message = format!("Failed to search filenames: {}", error);
                tracing::error!(
                    target: "web_host",
                    "Filename search stream failed: root_path={}, pattern={}, error={}",
                    root_path,
                    pattern,
                    error
                );
                emit_search_error(&search_id, SearchStreamKind::Filenames, &message);
            }
        }
    });

    Ok(serde_json::to_value(SearchStreamStartResponse {
        search_id: response_search_id,
        limit,
    })
    .unwrap_or_else(|_| json!({ "searchId": "", "limit": limit })))
}

// ---------------------------------------------------------------------------
// start_search_file_contents_stream
// ---------------------------------------------------------------------------

fn start_search_file_contents_stream(args: &Value) -> Result<Value, String> {
    drive(
        "start_search_file_contents_stream",
        args,
        start_search_file_contents_stream_body,
    )
}

async fn start_search_file_contents_stream_body(
    context: &'static WebCommandContext,
    mut request: SearchFileContentsRequest,
) -> Result<Value, String> {
    let workspace = resolve_search_workspace(
        &context.workspace_service,
        request.workspace_id.as_deref(),
        &request.root_path,
        None,
    )
    .await?;
    request.root_path = workspace.root_path.to_string_lossy().into_owned();

    let remote_target = if workspace.workspace_kind == WorkspaceKind::Remote {
        Some(
            remote_content_search_target(context, &workspace)
                .await
                .map_err(|error| {
                    remote_content_search_refusal_message(
                        "start_search_file_contents_stream",
                        &request.root_path,
                        &error,
                    )
                })?,
        )
    } else {
        None
    };

    let search_id = ensure_search_id(request.search_id.clone(), "content-stream");
    let registry = active_searches()?;
    let cancel_flag = register_search(&registry, Some(&search_id));
    let limit = resolve_search_limit(request.max_results, DEFAULT_CONTENT_SEARCH_RESULTS);
    let options = FileSearchOptions {
        include_content: true,
        case_sensitive: request.case_sensitive,
        use_regex: request.use_regex,
        whole_word: request.whole_word,
        max_results: Some(limit),
        file_extensions: None,
        include_directories: false,
    };

    let filesystem_service = context.parity.filesystem_service.clone();
    let active_searches = registry.clone();
    let root_path = request.root_path.clone();
    let pattern = request.pattern.clone();
    let case_sensitive = request.case_sensitive;
    let use_regex = request.use_regex;
    let whole_word = request.whole_word;
    let use_workspace_search = should_use_workspace_search(&workspace).await;
    let workspace_search_runner = if use_workspace_search {
        Some(
            prepare_content_search_runner(&workspace)
                .await
                .map_err(|error| format!("Failed to prepare workspace search: {}", error))?,
        )
    } else {
        None
    };
    let response_search_id = search_id.clone();
    let progress_search_id = search_id.clone();
    let progress_sink = Arc::new(BatchedFileSearchProgressSink::new(
        FILE_SEARCH_BATCH_SIZE,
        Duration::from_millis(FILE_SEARCH_FLUSH_INTERVAL_MS),
        move |results| {
            emit_search_progress(&progress_search_id, SearchStreamKind::Content, results);
        },
    ));

    context.tokio.spawn(async move {
        let result: Result<(FileSearchOutcome, Option<SearchMetadataResponse>), String> =
            if let Some(target) = remote_target {
                let result = search_remote_contents(
                    target,
                    RemoteContentSearchQuery {
                        pattern: pattern.clone(),
                        case_sensitive,
                        use_regex,
                        whole_word,
                        limit,
                        cancel_flag: cancel_flag.clone(),
                    },
                )
                .await;
                if let Ok(outcome) = &result {
                    if !cancel_flag
                        .as_ref()
                        .is_some_and(|flag| flag.load(Ordering::Relaxed))
                    {
                        for group in group_search_results(outcome.results.clone()) {
                            FileSearchProgressSink::report(progress_sink.as_ref(), group);
                        }
                        FileSearchProgressSink::flush(progress_sink.as_ref());
                    }
                }
                result
                    .map(|outcome| (outcome, None))
                    .map_err(|error| {
                        format!(
                            "Service error: {}",
                            remote_content_search_refusal_message(
                                "start_search_file_contents_stream",
                                &root_path,
                                &error,
                            )
                        )
                    })
            } else if use_workspace_search {
                // The runner is built exactly when the search path is
                // enabled; answer an error instead of a panic if that
                // invariant ever breaks.
                let result = match workspace_search_runner.as_ref() {
                    Some(runner) => runner
                        .search_content(build_content_search_request(
                            &root_path,
                            &pattern,
                            case_sensitive,
                            use_regex,
                            whole_word,
                            limit,
                        ))
                        .await
                        .map(|result| {
                            let search_metadata = search_metadata_from_content_result(&result);
                            (result.outcome, Some(search_metadata))
                        }),
                    None => Err("the workspace search runner is unavailable".to_string()),
                };

                if let Ok((outcome, _)) = &result {
                    if !cancel_flag
                        .as_ref()
                        .is_some_and(|flag| flag.load(Ordering::Relaxed))
                    {
                        for group in group_search_results(outcome.results.clone()) {
                            FileSearchProgressSink::report(progress_sink.as_ref(), group);
                        }
                        FileSearchProgressSink::flush(progress_sink.as_ref());
                    }
                }
                result.map_err(|error| {
                    format!("Service error: Failed to search file contents via workspace search: {}", error)
                })
            } else {
                filesystem_service
                    .search_file_contents_with_progress(
                        &root_path,
                        &pattern,
                        options,
                        cancel_flag.clone(),
                        Some(progress_sink),
                    )
                    .await
                    .map(|outcome| (outcome, None))
                    .map_err(|error| error.to_string())
            };

        unregister_search_registry(&active_searches, Some(&search_id));

        if cancel_flag
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
        {
            return;
        }

        match result {
            Ok((outcome, search_metadata)) => {
                tracing::info!(
                    target: "web_host",
                    "Content search stream completed: root_path={}, pattern={}, results_count={}, limit={}, truncated={}",
                    root_path,
                    pattern,
                    outcome.results.len(),
                    limit,
                    outcome.truncated
                );
                emit_search_complete(
                    &search_id,
                    SearchStreamKind::Content,
                    limit,
                    outcome.truncated,
                    count_search_result_groups(&outcome.results),
                    search_metadata,
                );
            }
            Err(error) => {
                let message = format!("Failed to search file contents: {}", error);
                tracing::error!(
                    target: "web_host",
                    "Content search stream failed: root_path={}, pattern={}, error={}",
                    root_path,
                    pattern,
                    error
                );
                emit_search_error(&search_id, SearchStreamKind::Content, &message);
            }
        }
    });

    Ok(serde_json::to_value(SearchStreamStartResponse {
        search_id: response_search_id,
        limit,
    })
    .unwrap_or_else(|_| json!({ "searchId": "", "limit": limit })))
}

// ---------------------------------------------------------------------------
// search_get_repo_status / search_build_index / search_rebuild_index
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum SearchIndexAction {
    Status,
    Build,
    Rebuild,
}

fn search_index_command(
    cmd: &str,
    args: &Value,
    action: SearchIndexAction,
) -> Result<Value, String> {
    let context = require_context()?;
    let request: SearchRepoIndexRequest = parse(cmd, request(args))?;
    block_on(async move {
        let root_path = index_workspace_root(context, &request).await?;
        let service = workspace_search_service()?;
        match action {
            SearchIndexAction::Status => service
                .get_index_status(&root_path)
                .await
                .map(|status| serde_json::to_value(status).unwrap_or_else(|_| json!({})))
                .map_err(repo_status_error_message),
            SearchIndexAction::Build => service
                .build_index(&root_path)
                .await
                .map(|task| serde_json::to_value(task).unwrap_or_else(|_| json!({})))
                .map_err(|error| format!("Failed to build workspace index: {}", error)),
            SearchIndexAction::Rebuild => service
                .rebuild_index(&root_path)
                .await
                .map(|task| serde_json::to_value(task).unwrap_or_else(|_| json!({})))
                .map_err(|error| format!("Failed to rebuild workspace index: {}", error)),
        }
    })?
}

// ---------------------------------------------------------------------------
// compress_path / decompress_path (desktop commands.rs)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CompressPathRequest {
    path: String,
    #[serde(default)]
    remote_connection_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DecompressPathRequest {
    path: String,
    #[serde(default)]
    remote_connection_id: Option<String>,
}

/// Run one archive shell command on a remote connection. A host without an SSH
/// manager refuses instead of running the archive locally.
async fn execute_remote_archive_command(
    context: &WebCommandContext,
    connection_id: &str,
    command: &str,
) -> Result<(String, String, i32), String> {
    let manager = context.ssh.read().await.clone().ok_or_else(|| {
        "No SSH connection manager is available on this host; remote archive operations are unsupported here"
            .to_string()
    })?;
    manager
        .execute_command(connection_id, command)
        .await
        .map_err(|e| e.to_string())
}

/// Compress a local file or directory into a `.zip` archive placed in the same
/// parent directory. For remote workspaces, delegates to SSH command execution
/// (tries `zip`, falls back to `tar`).
fn compress_path(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: CompressPathRequest = parse("compress_path", request(args))?;
    block_on(async move {
        let src = request.path;
        let remote_cid = request.remote_connection_id;

        // Remote: execute compress command via SSH.
        if let Some(cid) = &remote_cid {
            let (parent, base_name) = split_remote_archive_path(&src)?;

            // Run from the source's parent directory so an absolute remote path
            // is never serialized as archive member directories. Directory
            // archives contain the selected directory's contents at their root;
            // extraction therefore does not create `<name>/<name>/...`.
            let zip_out = join_remote_path(&parent, &format!("{}.zip", base_name));
            let zip_cmd = build_remote_compress_command(
                &parent,
                &base_name,
                &format!("{}.zip", base_name),
                RemoteArchiveFormat::Zip,
            );

            let (stdout, stderr, code) =
                execute_remote_archive_command(context, cid, &zip_cmd).await?;

            if code == 0 {
                return Ok(zip_out);
            }

            // zip not available or failed - try tar.
            let tar_out = join_remote_path(&parent, &format!("{}.tar.gz", base_name));
            let tar_cmd = build_remote_compress_command(
                &parent,
                &base_name,
                &format!("{}.tar.gz", base_name),
                RemoteArchiveFormat::TarGz,
            );

            let (stdout2, stderr2, code2) =
                execute_remote_archive_command(context, cid, &tar_cmd).await?;

            if code2 == 0 {
                return Ok(tar_out);
            }

            let zip_err = if stderr.is_empty() { stdout } else { stderr };
            let tar_err = if stderr2.is_empty() { stdout2 } else { stderr2 };
            let zip_not_found = remote_tool_missing(&zip_err, "zip");
            let tar_not_found = remote_tool_missing(&tar_err, "tar");
            if zip_not_found && tar_not_found {
                return Err("Remote server has neither 'zip' nor 'tar' installed. \
                     Please install at least one of them."
                    .to_string());
            }
            return Err(format!(
                "Compression failed on the remote server.\nzip: {}\ntar: {}",
                zip_err.trim(),
                tar_err.trim()
            ));
        }

        // Local: use the `zip` crate to create a .zip archive.
        let src_path = PathBuf::from(&src);
        let parent = src_path
            .parent()
            .ok_or_else(|| format!("Cannot determine parent directory of '{}'", src))?;
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        let file_name = src_path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| format!("Cannot determine file name of '{}'", src))?
            .to_string();
        let zip_path = parent.join(format!("{}.zip", file_name));

        let zip_path_clone = zip_path.clone();
        let src_path_clone = src_path.clone();
        let file_name_clone = file_name.clone();
        tokio::task::spawn_blocking(move || {
            create_local_zip_archive(&src_path_clone, &zip_path_clone, &file_name_clone)
        })
        .await
        .map_err(|e| e.to_string())??;

        Ok(zip_path.to_string_lossy().to_string())
    })?
    .and_then(|path| to_json("compress_path", path))
}

#[derive(Clone, Copy)]
enum RemoteArchiveFormat {
    Zip,
    TarGz,
}

fn split_remote_archive_path(path: &str) -> Result<(String, String), String> {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(format!("Cannot determine file name of '{}'", path));
    }

    let (parent, base_name) = match trimmed.rsplit_once('/') {
        Some(("", name)) => ("/".to_string(), name.to_string()),
        Some((parent, name)) => (parent.to_string(), name.to_string()),
        None => (".".to_string(), trimmed.to_string()),
    };

    if base_name.is_empty() || matches!(base_name.as_str(), "." | "..") {
        return Err(format!("Cannot determine file name of '{}'", path));
    }

    // The parent is `cd`-ed into before the archive command runs, so traversal
    // has to be rejected here too, not only in the file name.
    //
    // Only `..`. A `.` component is not traversal and `./name` has always been
    // accepted — the resolved parent for a bare `name` is literally "." — so
    // rejecting it would break paths that work today for no security gain.
    //
    // Checked against the input rather than the resolved parent, which is
    // synthesized for relative paths.
    if trimmed
        .split('/')
        .rev()
        .skip(1)
        .any(|component| component == "..")
    {
        return Err(format!(
            "Remote path '{}' must not contain '..' components",
            path
        ));
    }

    Ok((parent, base_name))
}

fn join_remote_path(parent: &str, name: &str) -> String {
    match parent {
        "/" => format!("/{}", name),
        "." => name.to_string(),
        _ => format!("{}/{}", parent.trim_end_matches('/'), name),
    }
}

/// Whether a remote command failed because the tool itself is absent.
///
/// Only shell-level phrasing counts. A tool that ran and then complained is not
/// a missing tool: `tar: link: Not found in archive` mentions both "tar" and
/// "not found", and treating that as absence tells the user to install
/// something they already have while hiding the real cause — a corrupt archive.
fn remote_tool_missing(message: &str, tool: &str) -> bool {
    let lower = message.to_lowercase();
    let tool = tool.to_lowercase();
    // POSIX shells: `sh: 1: tar: not found`, `bash: tar: command not found`,
    // `zsh: command not found: tar`, busybox `tar: applet not found`.
    lower.contains("command not found")
        || lower.contains("not installed")
        || lower.contains("applet not found")
        || lower.contains(&format!("{tool}: not found"))
        || lower.contains(&format!("{tool}: no such file or directory"))
}

fn build_remote_compress_command(
    parent: &str,
    base_name: &str,
    archive_name: &str,
    format: RemoteArchiveFormat,
) -> String {
    let parent = shell_quote_posix(parent);
    let source = shell_quote_posix(&format!("./{}", base_name));
    let archive = shell_quote_posix(&format!("./{}", archive_name));
    let archive_from_source = shell_quote_posix(&format!("../{}", archive_name));

    let compress = match format {
        RemoteArchiveFormat::Zip => format!(
            "if [ -d {source} ]; then \
                 (cd -- {source} && zip -r -q {archive_from_source} .); \
             else \
                 zip -q {archive} {source}; \
             fi"
        ),
        RemoteArchiveFormat::TarGz => format!(
            "if [ -d {source} ]; then \
                 (cd -- {source} && tar -czf {archive_from_source} .); \
             else \
                 tar -czf {archive} {source}; \
             fi"
        ),
    };

    format!(
        "cd -- {parent} || exit 1; \
         rm -f {archive}; \
         {compress}; \
         status=$?; \
         if [ \"$status\" -ne 0 ]; then rm -f {archive}; fi; \
         exit \"$status\""
    )
}

fn create_local_zip_archive(
    source_path: &Path,
    zip_path: &Path,
    source_name: &str,
) -> Result<(), String> {
    let result = (|| {
        let file = std::fs::File::create(zip_path)
            .map_err(|e| format!("Failed to create '{}': {}", zip_path.display(), e))?;
        let mut zip_writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);

        if source_path.is_dir() {
            // The destination folder created by extraction already carries the
            // archive stem, so archive only the directory's children.
            add_dir_contents_to_zip(&mut zip_writer, source_path, "", options)?;
        } else {
            add_file_to_zip(&mut zip_writer, source_path, source_name, options)?;
        }

        zip_writer
            .finish()
            .map_err(|e| format!("Failed to finalize zip archive: {}", e))?;
        Ok(())
    })();

    if result.is_err() {
        let _ = std::fs::remove_file(zip_path);
    }
    result
}

/// Recursively add a directory's children to a zip archive.
fn add_dir_contents_to_zip(
    zip: &mut zip::ZipWriter<std::fs::File>,
    dir: &Path,
    archive_prefix: &str,
    options: zip::write::SimpleFileOptions,
) -> Result<(), String> {
    for entry in std::fs::read_dir(dir)
        .map_err(|e| format!("Failed to read directory '{}': {}", dir.display(), e))?
    {
        let entry = entry.map_err(|e| format!("Failed to read directory entry: {}", e))?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let archive_path = if archive_prefix.is_empty() {
            name
        } else {
            format!("{}/{}", archive_prefix, name)
        };

        if path.is_dir() {
            zip.add_directory(format!("{}/", archive_path.replace('\\', "/")), options)
                .map_err(|e| format!("Failed to add directory '{}' to zip: {}", archive_path, e))?;
            add_dir_contents_to_zip(zip, &path, &archive_path, options)?;
        } else if path.is_file() {
            add_file_to_zip(zip, &path, &archive_path, options)?;
        }
    }
    Ok(())
}

/// Add a single file to a zip archive.
fn add_file_to_zip(
    zip: &mut zip::ZipWriter<std::fs::File>,
    source_path: &Path,
    archive_path: &str,
    options: zip::write::SimpleFileOptions,
) -> Result<(), String> {
    let mut file = std::fs::File::open(source_path)
        .map_err(|e| format!("Failed to open '{}': {}", source_path.display(), e))?;
    zip.start_file(archive_path.replace('\\', "/"), options)
        .map_err(|e| format!("Failed to add '{}' to zip: {}", archive_path, e))?;
    let mut buffer = [0u8; 16 * 1024];
    loop {
        let n = file
            .read(&mut buffer)
            .map_err(|e| format!("Failed to read '{}': {}", source_path.display(), e))?;
        if n == 0 {
            break;
        }
        zip.write_all(&buffer[..n])
            .map_err(|e| format!("Failed to write to zip: {}", e))?;
    }
    Ok(())
}

/// Decompress an archive into a new folder named after the archive (without
/// extension) in the same parent directory.
///
/// Supported formats: `.zip`, `.tar.gz`/`.tgz`, `.tar.bz2`/`.tbz2`,
/// `.tar.xz`/`.txz`, `.tar.zst`/`.tzst`, `.tar`.
/// For remote workspaces, delegates to SSH.
fn decompress_path(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: DecompressPathRequest = parse("decompress_path", request(args))?;
    block_on(async move {
        let src = request.path;
        let remote_cid = request.remote_connection_id;

        // Remote: execute decompress command via SSH.
        if let Some(cid) = &remote_cid {
            let (remote_parent, remote_file_name) = split_remote_archive_path(&src)?;
            let remote_dest_dir_name = archive_destination_name(&remote_file_name)?;

            let lower = remote_file_name.to_lowercase();
            let (extract_command, required_tool, label, legacy_wrapper_relative) =
                if lower.ends_with(".zip") {
                    (
                        format!(
                            "unzip -o -q {} -d \"$stage\"",
                            shell_quote_posix(&format!("./{}", remote_file_name))
                        ),
                        "unzip",
                        "zip",
                        legacy_remote_zip_wrapper_path(&remote_parent, &remote_dest_dir_name),
                    )
                } else if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
                    (
                        format!(
                            "tar -xzf {} -C \"$stage\"",
                            shell_quote_posix(&format!("./{}", remote_file_name))
                        ),
                        "tar",
                        "tar.gz",
                        None,
                    )
                } else if lower.ends_with(".tar.bz2") || lower.ends_with(".tbz2") {
                    (
                        format!(
                            "tar -xjf {} -C \"$stage\"",
                            shell_quote_posix(&format!("./{}", remote_file_name))
                        ),
                        "tar",
                        "tar.bz2",
                        None,
                    )
                } else if lower.ends_with(".tar.xz") || lower.ends_with(".txz") {
                    (
                        format!(
                            "tar -xJf {} -C \"$stage\"",
                            shell_quote_posix(&format!("./{}", remote_file_name))
                        ),
                        "tar",
                        "tar.xz",
                        None,
                    )
                } else if lower.ends_with(".tar.zst") || lower.ends_with(".tzst") {
                    (
                        format!(
                            "tar --zstd -xf {} -C \"$stage\"",
                            shell_quote_posix(&format!("./{}", remote_file_name))
                        ),
                        "tar",
                        "tar.zst",
                        None,
                    )
                } else if lower.ends_with(".tar") {
                    (
                        format!(
                            "tar -xf {} -C \"$stage\"",
                            shell_quote_posix(&format!("./{}", remote_file_name))
                        ),
                        "tar",
                        "tar",
                        None,
                    )
                } else {
                    return Err(format!(
                        "Unsupported archive format: '{}'",
                        remote_file_name
                    ));
                };

            let cmd = build_remote_extract_command(
                &remote_parent,
                &remote_dest_dir_name,
                &extract_command,
                legacy_wrapper_relative.as_deref(),
            );
            let (stdout, stderr, code) =
                execute_remote_archive_command(context, cid, &cmd).await?;
            if code != 0 {
                let err = if stderr.is_empty() { stdout } else { stderr };
                let trimmed = err.trim();
                if remote_tool_missing(trimmed, required_tool) {
                    return Err(format!(
                        "Remote server does not have '{}' installed, which is required for {} files.",
                        required_tool, label
                    ));
                }
                return Err(format!("Extraction failed: {}", trimmed));
            }

            return Ok(join_remote_path(&remote_parent, &remote_dest_dir_name));
        }

        // Local decompression.
        let src_path = PathBuf::from(&src);
        let parent = src_path
            .parent()
            .ok_or_else(|| format!("Cannot determine parent directory of '{}'", src))?;
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        let file_name = src_path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| format!("Cannot determine file name of '{}'", src))?
            .to_string();
        let dest_dir = parent.join(archive_destination_name(&file_name)?);

        let dest_dir_clone = dest_dir.clone();
        let src_clone = src_path;
        let file_name_clone = file_name.clone();
        tokio::task::spawn_blocking(move || {
            extract_local_archive(&src_clone, &dest_dir_clone, &file_name_clone)
        })
        .await
        .map_err(|e| e.to_string())??;

        Ok(dest_dir.to_string_lossy().to_string())
    })?
    .and_then(|path| to_json("decompress_path", path))
}

fn build_remote_extract_command(
    parent: &str,
    dest_dir_name: &str,
    extract_command: &str,
    legacy_wrapper_relative: Option<&str>,
) -> String {
    let parent = shell_quote_posix(parent);
    let dest_path = shell_quote_posix(&format!("./{}", dest_dir_name));
    let legacy_wrapper_relative = shell_quote_posix(legacy_wrapper_relative.unwrap_or(""));
    let staging_template =
        shell_quote_posix(&format!("./{}-extract.XXXXXXXX", hidden_data_directory()));

    format!(
        r#"cd -- {parent} || exit 1
dest_path={dest_path}
legacy_wrapper_rel={legacy_wrapper_relative}
if [ -L "$dest_path" ] || {{ [ -e "$dest_path" ] && [ ! -d "$dest_path" ]; }}; then
    echo "Extraction destination is not a directory: $dest_path" >&2
    exit 1
fi
stage=$(mktemp -d {staging_template}) || exit 1
{extract_command}
status=$?
if [ "$status" -ne 0 ]; then
    rm -rf "$stage"
    exit "$status"
fi
source_root=$stage
if [ -n "$legacy_wrapper_rel" ]; then
    cursor=$stage
    relative_chain=
    while :; do
        count=0
        only=
        for child in "$cursor"/.[!.]* "$cursor"/..?* "$cursor"/*; do
            if [ -e "$child" ] || [ -L "$child" ]; then
                count=$((count + 1))
                only=$child
                if [ "$count" -gt 1 ]; then
                    break
                fi
            fi
        done
        if [ "$count" -ne 1 ] || [ ! -d "$only" ] || [ -L "$only" ]; then
            break
        fi
        cursor=$only
        component=${{only##*/}}
        if [ -n "$relative_chain" ]; then
            relative_chain="$relative_chain/$component"
        else
            relative_chain=$component
        fi
        if [ "$relative_chain" = "$legacy_wrapper_rel" ]; then
            source_root=$cursor
            break
        fi
        case "$legacy_wrapper_rel/" in
            "$relative_chain/"*) ;;
            *)
                break
                ;;
        esac
    done
fi
if [ ! -e "$dest_path" ]; then
    mv "$source_root" "$dest_path"
    status=$?
else
    mkdir -p "$dest_path"
    status=$?
    if [ "$status" -eq 0 ]; then
        cp -a "$source_root"/. "$dest_path"/
        status=$?
    fi
fi
rm -rf "$stage"
exit "$status""#
    )
}

fn legacy_remote_zip_wrapper_path(parent: &str, dest_dir_name: &str) -> Option<String> {
    let relative_parent = parent.strip_prefix('/')?.trim_matches('/');
    if relative_parent.is_empty() {
        return None;
    }

    let components = relative_parent
        .split('/')
        .filter(|component| !component.is_empty())
        .collect::<Vec<_>>();
    if components
        .iter()
        .any(|component| matches!(*component, "." | ".."))
    {
        return None;
    }

    Some(format!("{}/{}", components.join("/"), dest_dir_name))
}

struct ExtractionStagingDirectory {
    path: PathBuf,
}

impl ExtractionStagingDirectory {
    fn create(parent: &Path) -> Result<Self, String> {
        let path = parent.join(format!(
            "{}-extract-{}",
            hidden_data_directory(),
            unique_file_suffix()
        ));
        std::fs::create_dir(&path)
            .map_err(|e| format!("Failed to create extraction staging directory: {}", e))?;
        Ok(Self { path })
    }
}

impl Drop for ExtractionStagingDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn extract_local_archive(
    source_path: &Path,
    dest_dir: &Path,
    file_name: &str,
) -> Result<(), String> {
    let parent = dest_dir
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let staging = ExtractionStagingDirectory::create(parent)?;
    let lower = file_name.to_lowercase();

    if lower.ends_with(".zip") {
        extract_zip_to_staging(source_path, &staging.path)?;
    } else if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        let file = std::fs::File::open(source_path)
            .map_err(|e| format!("Failed to open '{}': {}", source_path.display(), e))?;
        unpack_tar_to_staging(
            flate2::read::GzDecoder::new(file),
            &staging.path,
            source_path,
            "tar.gz",
        )?;
    } else if lower.ends_with(".tar.bz2") || lower.ends_with(".tbz2") {
        let file = std::fs::File::open(source_path)
            .map_err(|e| format!("Failed to open '{}': {}", source_path.display(), e))?;
        unpack_tar_to_staging(
            bzip2::read::BzDecoder::new(file),
            &staging.path,
            source_path,
            "tar.bz2",
        )?;
    } else if lower.ends_with(".tar.xz") || lower.ends_with(".txz") {
        let file = std::fs::File::open(source_path)
            .map_err(|e| format!("Failed to open '{}': {}", source_path.display(), e))?;
        unpack_tar_to_staging(
            xz2::read::XzDecoder::new(file),
            &staging.path,
            source_path,
            "tar.xz",
        )?;
    } else if lower.ends_with(".tar.zst") || lower.ends_with(".tzst") {
        let file = std::fs::File::open(source_path)
            .map_err(|e| format!("Failed to open '{}': {}", source_path.display(), e))?;
        let zst = zstd::Decoder::new(file).map_err(|e| {
            format!(
                "Failed to init zstd decoder for '{}': {}",
                source_path.display(),
                e
            )
        })?;
        unpack_tar_to_staging(zst, &staging.path, source_path, "tar.zst")?;
    } else if lower.ends_with(".tar") {
        let file = std::fs::File::open(source_path)
            .map_err(|e| format!("Failed to open '{}': {}", source_path.display(), e))?;
        unpack_tar_to_staging(file, &staging.path, source_path, "tar")?;
    } else {
        return Err(format!("Unsupported archive format: '{}'", file_name));
    }

    archive_destination_name(file_name)?;
    merge_extracted_directory(&staging.path, dest_dir)
}

fn extract_zip_to_staging(source_path: &Path, staging_path: &Path) -> Result<(), String> {
    let file = std::fs::File::open(source_path)
        .map_err(|e| format!("Failed to open '{}': {}", source_path.display(), e))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| format!("Failed to read zip '{}': {}", source_path.display(), e))?;

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("Failed to read zip entry {}: {}", i, e))?;
        let entry_name = entry.name().to_string();
        let Some(enclosed_name) = entry.enclosed_name() else {
            tracing::warn!(
                target: "web_host",
                "Skipping unsafe zip entry path: {}",
                entry_name
            );
            continue;
        };
        let out_path = staging_path.join(enclosed_name);

        if entry.is_dir() {
            std::fs::create_dir_all(&out_path)
                .map_err(|e| format!("Failed to create dir '{}': {}", out_path.display(), e))?;
        } else {
            if let Some(parent) = out_path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed to create parent dir: {}", e))?;
            }
            let mut out_file = std::fs::File::create(&out_path)
                .map_err(|e| format!("Failed to create '{}': {}", out_path.display(), e))?;
            std::io::copy(&mut entry, &mut out_file)
                .map_err(|e| format!("Failed to extract '{}': {}", entry_name, e))?;
        }
    }

    Ok(())
}

fn unpack_tar_to_staging<R: Read>(
    reader: R,
    staging_path: &Path,
    source_path: &Path,
    format_label: &str,
) -> Result<(), String> {
    let mut archive = tar::Archive::new(reader);
    archive.set_overwrite(true);
    archive.unpack(staging_path).map_err(|e| {
        format!(
            "Failed to extract {} '{}': {}",
            format_label,
            source_path.display(),
            e
        )
    })
}

fn merge_extracted_directory(source_dir: &Path, dest_dir: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(dest_dir) {
        Ok(metadata) => {
            if !metadata.file_type().is_dir() || metadata.file_type().is_symlink() {
                return Err(format!(
                    "Extraction destination is not a directory: '{}'",
                    dest_dir.display()
                ));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return std::fs::rename(source_dir, dest_dir).map_err(|e| {
                format!(
                    "Failed to move extracted content to '{}': {}",
                    dest_dir.display(),
                    e
                )
            });
        }
        Err(error) => {
            return Err(format!(
                "Failed to inspect extraction destination '{}': {}",
                dest_dir.display(),
                error
            ));
        }
    }

    for entry in std::fs::read_dir(source_dir)
        .map_err(|e| format!("Failed to read extracted content: {}", e))?
    {
        let entry = entry.map_err(|e| format!("Failed to read extracted entry: {}", e))?;
        let source_path = entry.path();
        let target_path = dest_dir.join(entry.file_name());
        let source_type = entry
            .file_type()
            .map_err(|e| format!("Failed to inspect extracted entry: {}", e))?;

        if source_type.is_dir() && !source_type.is_symlink() {
            match std::fs::symlink_metadata(&target_path) {
                Ok(target_metadata)
                    if target_metadata.file_type().is_dir()
                        && !target_metadata.file_type().is_symlink() =>
                {
                    merge_extracted_directory(&source_path, &target_path)?;
                    std::fs::remove_dir(&source_path).map_err(|e| {
                        format!(
                            "Failed to remove extraction staging directory '{}': {}",
                            source_path.display(),
                            e
                        )
                    })?;
                }
                Ok(_) => {
                    remove_existing_extraction_target(&target_path)?;
                    std::fs::rename(&source_path, &target_path).map_err(|e| {
                        format!(
                            "Failed to move extracted directory to '{}': {}",
                            target_path.display(),
                            e
                        )
                    })?;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    std::fs::rename(&source_path, &target_path).map_err(|e| {
                        format!(
                            "Failed to move extracted directory to '{}': {}",
                            target_path.display(),
                            e
                        )
                    })?;
                }
                Err(error) => {
                    return Err(format!(
                        "Failed to inspect extraction target '{}': {}",
                        target_path.display(),
                        error
                    ));
                }
            }
        } else {
            if std::fs::symlink_metadata(&target_path).is_ok() {
                remove_existing_extraction_target(&target_path)?;
            }
            std::fs::rename(&source_path, &target_path).map_err(|e| {
                format!(
                    "Failed to move extracted file to '{}': {}",
                    target_path.display(),
                    e
                )
            })?;
        }
    }

    Ok(())
}

fn remove_existing_extraction_target(path: &Path) -> Result<(), String> {
    let metadata = std::fs::symlink_metadata(path).map_err(|e| {
        format!(
            "Failed to inspect existing path '{}': {}",
            path.display(),
            e
        )
    })?;
    if metadata.file_type().is_dir() && !metadata.file_type().is_symlink() {
        std::fs::remove_dir_all(path)
            .map_err(|e| format!("Failed to replace directory '{}': {}", path.display(), e))
    } else {
        std::fs::remove_file(path)
            .map_err(|e| format!("Failed to replace file '{}': {}", path.display(), e))
    }
}

/// Determine the stem of an archive file name by stripping known extensions.
fn archive_stem(file_name: &str) -> String {
    let lower = file_name.to_lowercase();
    // Double extensions (7 chars for .tar.gz / .tar.xz / etc., 6 for .tar.zst).
    if lower.ends_with(".tar.gz") || lower.ends_with(".tar.xz") {
        file_name[..file_name.len() - 7].to_string()
    } else if lower.ends_with(".tar.bz2") || lower.ends_with(".tar.zst") {
        file_name[..file_name.len() - 8].to_string()
    // Short aliases (5 chars for .tbz2 / .txz, 5 for .tzst).
    } else if lower.ends_with(".tgz") || lower.ends_with(".txz") {
        file_name[..file_name.len() - 4].to_string()
    } else if lower.ends_with(".tbz2") || lower.ends_with(".tzst") {
        file_name[..file_name.len() - 5].to_string()
    // Single extensions (4 chars).
    } else if lower.ends_with(".tar") || lower.ends_with(".zip") {
        file_name[..file_name.len() - 4].to_string()
    } else {
        // Unknown extension — strip the last extension if present.
        match file_name.rfind('.') {
            Some(pos) if pos > 0 => file_name[..pos].to_string(),
            _ => file_name.to_string(),
        }
    }
}

fn archive_destination_name(file_name: &str) -> Result<String, String> {
    let stem = archive_stem(file_name);
    if stem.is_empty() || matches!(stem.as_str(), "." | "..") {
        Err(format!(
            "Cannot determine extraction folder name from '{}'",
            file_name
        ))
    } else {
        Ok(stem)
    }
}

// ---------------------------------------------------------------------------
// compute_diff (desktop diff_api.rs)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ComputeDiffRequest {
    #[serde(rename = "oldContent")]
    old_content: String,
    #[serde(rename = "newContent")]
    new_content: String,
    options: Option<DesktopDiffOptions>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DesktopDiffOptions {
    #[allow(dead_code)]
    ignore_whitespace: Option<bool>,
    context_lines: Option<usize>,
}

/// The desktop's line diff over the workspace `DiffService` (enabled on
/// openbitfun-services-core for this host). The desktop's `ignore_whitespace`
/// option is accepted but
/// unused there too, and `context_lines: Some(0)` really means no context, so
/// the resolved value becomes the service default and the per-call option
/// stays 0 (the service reads 0 as "use the default").
fn compute_diff(args: &Value) -> Result<Value, String> {
    let request: ComputeDiffRequest = parse("compute_diff", request(args))?;
    let context_lines = request
        .options
        .as_ref()
        .and_then(|o| o.context_lines)
        .unwrap_or(3);
    let service = openbitfun_services_core::diff::DiffService::new(
        openbitfun_services_core::diff::DiffConfig {
            default_context_lines: context_lines,
            ..openbitfun_services_core::diff::DiffConfig::new()
        },
    );
    let result = service.compute_diff_with_options(
        &request.old_content,
        &request.new_content,
        &openbitfun_services_core::diff::DiffOptions {
            ignore_whitespace: false,
            context_lines: 0,
        },
    );
    to_json("compute_diff", result)
}

// ---------------------------------------------------------------------------
// apply_patch / save_merged_diff_content (desktop diff_api.rs)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ApplyPatchRequest {
    content: String,
    #[allow(dead_code)]
    patch: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SaveMergedContentRequest {
    #[serde(rename = "filePath")]
    file_path: String,
    content: String,
}

/// The desktop handler is stateless: the merged content is already applied by
/// the page, so the host echoes it back.
fn apply_patch(args: &Value) -> Result<Value, String> {
    let request: ApplyPatchRequest = parse("apply_patch", request(args))?;
    Ok(Value::String(request.content))
}

fn save_merged_diff_content(args: &Value) -> Result<Value, String> {
    require_context()?;
    let request: SaveMergedContentRequest = parse("save_merged_diff_content", request(args))?;
    block_on(async move {
        let path = PathBuf::from(&request.file_path);

        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| format!("Failed to create directory: {}", e))?;
        }

        tokio::fs::write(&path, &request.content)
            .await
            .map_err(|e| format!("Failed to write file: {}", e))?;

        Ok::<(), String>(())
    })??;
    Ok(Value::Null)
}

// ---------------------------------------------------------------------------
// workspace_file_upload
// ---------------------------------------------------------------------------

fn workspace_file_upload(args: &Value) -> Result<Value, String> {
    require_context()?;
    let request: WorkspaceUploadRequest = parse("workspace_file_upload", request(args))?;
    block_on(async move {
        let account = host_runtime::account_status_impl()
            .await?
            .user_id
            .ok_or("Sign in to use workspace transfers")?;
        let status = workspace_upload::workspace_file_upload(account, request).await?;
        serde_json::to_value(status).map_err(|error| error.to_string())
    })?
}

// ---------------------------------------------------------------------------
// paste_files (desktop clipboard_file_api.rs)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PasteFilesRequest {
    #[serde(default)]
    controller_local: bool,
    #[serde(default)]
    workspace_id: Option<String>,
    source_paths: Vec<String>,
    target_directory: String,
    is_cut: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct PasteFilesResponse {
    success_count: usize,
    failed_files: Vec<FailedFile>,
    directory_count: usize,
}

#[derive(Debug, Serialize)]
struct FailedFile {
    path: String,
    error: String,
}

/// Returns the first path in `paths` that belongs to a registered remote
/// workspace.
async fn first_remote_path<'a>(
    workspace_id: Option<&str>,
    controller_local: bool,
    paths: impl Iterator<Item = &'a str>,
) -> Result<Option<String>, String> {
    for path in paths {
        if openbitfun_core::service::workspace::remote_io_for_legacy_or_id(
            workspace_id,
            controller_local,
            path.trim(),
        )
        .await
        .map_err(|e| e.to_string())?
        {
            return Ok(Some(path.to_string()));
        }
    }
    Ok(None)
}

fn generate_unique_path(path: &Path) -> PathBuf {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let extension = path.extension().and_then(|s| s.to_str());

    let mut counter = 1;
    loop {
        let new_name = if let Some(ext) = extension {
            format!("{} ({}).{}", stem, counter, ext)
        } else {
            format!("{} ({})", stem, counter)
        };

        let new_path = parent.join(&new_name);
        if !new_path.exists() {
            return new_path;
        }
        counter += 1;
    }
}

fn paste_files(args: &Value) -> Result<Value, String> {
    require_context()?;
    let request: PasteFilesRequest = parse("paste_files", request(args))?;
    block_on(async move { paste_files_body(request).await })?
        .and_then(|response| to_json("paste_files", response))
}

async fn paste_files_body(request: PasteFilesRequest) -> Result<PasteFilesResponse, String> {
    if let Some(remote_path) = first_remote_path(
        request.workspace_id.as_deref(),
        request.controller_local,
        std::iter::once(request.target_directory.as_str())
            .chain(request.source_paths.iter().map(String::as_str)),
    )
    .await?
    {
        return Err(format!(
            "paste_files cannot copy remote workspace path '{}': the remote file provider has no copy primitive; local filesystem fallback was not attempted",
            remote_path
        ));
    }

    let target_dir = Path::new(&request.target_directory);

    if !target_dir.exists() {
        return Err(format!(
            "Target directory does not exist: {}",
            request.target_directory
        ));
    }

    if !target_dir.is_dir() {
        return Err(format!(
            "Target path is not a directory: {}",
            request.target_directory
        ));
    }

    let mut success_count = 0;
    let mut directory_count = 0;
    let mut failed_files = Vec::new();

    for source_path in &request.source_paths {
        let source = Path::new(source_path);

        if !source.exists() {
            failed_files.push(FailedFile {
                path: source_path.clone(),
                error: "Source file does not exist".to_string(),
            });
            continue;
        }

        let file_name = match source.file_name() {
            Some(name) => name,
            None => {
                failed_files.push(FailedFile {
                    path: source_path.clone(),
                    error: "Failed to get file name".to_string(),
                });
                continue;
            }
        };

        let target_path = target_dir.join(file_name);

        let final_target = if target_path.exists() {
            generate_unique_path(&target_path)
        } else {
            target_path
        };

        let is_dir = source.is_dir();
        let result = if is_dir {
            copy_directory_recursive(source, &final_target)
        } else {
            std::fs::copy(source, &final_target)
                .map(|_| ())
                .map_err(|e| e.to_string())
        };

        match result {
            Ok(_) => {
                success_count += 1;
                if is_dir {
                    directory_count += 1;
                }

                if request.is_cut {
                    if is_dir {
                        if let Err(e) = std::fs::remove_dir_all(source) {
                            tracing::warn!(
                                target: "web_host",
                                "Failed to remove source directory after cut: {}",
                                e
                            );
                        }
                    } else if let Err(e) = std::fs::remove_file(source) {
                        tracing::warn!(
                            target: "web_host",
                            "Failed to remove source file after cut: {}",
                            e
                        );
                    }
                }
            }
            Err(e) => {
                failed_files.push(FailedFile {
                    path: source_path.clone(),
                    error: e,
                });
            }
        }
    }

    Ok(PasteFilesResponse {
        success_count,
        failed_files,
        directory_count,
    })
}

// ---------------------------------------------------------------------------
// Git agent commit messages (desktop git_agent_api.rs)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GenerateCommitMessageRequest {
    repo_path: String,
    options: Option<CommitMessageOptions>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct QuickCommitMessageRequest {
    repo_path: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PreviewCommitMessageRequest {
    repo_path: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PreviewCommitMessageResponse {
    title: String,
    commit_type: String,
    scope: Option<String>,
    confidence: f32,
    files_changed: u32,
    additions: u32,
    deletions: u32,
}

/// The commit-message agent over the process-global AI client factory (the
/// desktop's `AppState::ai_client_factory` is that same global).
async fn git_function_agent() -> Result<GitFunctionAgent, String> {
    let factory = AIClientFactory::get_global()
        .await
        .map_err(|error| error.to_string())?;
    Ok(GitFunctionAgent::new(factory))
}

fn generate_commit_message(args: &Value) -> Result<Value, String> {
    require_context()?;
    let request: GenerateCommitMessageRequest = parse("generate_commit_message", request(args))?;
    block_on(async move {
        let agent = git_function_agent().await?;
        let opts = request.options.unwrap_or_default();
        agent
            .generate_commit_message(Path::new(&request.repo_path), opts)
            .await
            .map_err(|e| e.to_string())
    })?
    .and_then(|message| to_json("generate_commit_message", message))
}

fn quick_commit_message(args: &Value) -> Result<Value, String> {
    require_context()?;
    let request: QuickCommitMessageRequest = parse("quick_commit_message", request(args))?;
    block_on(async move {
        let agent = git_function_agent().await?;
        agent
            .quick_commit_message(Path::new(&request.repo_path))
            .await
            .map_err(|e| {
                tracing::error!(
                    target: "web_host",
                    "Failed to generate quick commit message: repo_path={}, error={}",
                    request.repo_path,
                    e
                );
                e.to_string()
            })
    })?
    .and_then(|message| to_json("quick_commit_message", message))
}

fn preview_commit_message(args: &Value) -> Result<Value, String> {
    require_context()?;
    let request: PreviewCommitMessageRequest = parse("preview_commit_message", request(args))?;
    block_on(async move {
        let agent = git_function_agent().await?;
        let message = agent
            .quick_commit_message(Path::new(&request.repo_path))
            .await
            .map_err(|e| e.to_string())?;

        Ok(PreviewCommitMessageResponse {
            title: message.title,
            commit_type: format!("{:?}", message.commit_type),
            scope: message.scope,
            confidence: message.confidence,
            files_changed: message.changes_summary.files_changed,
            additions: message.changes_summary.total_additions,
            deletions: message.changes_summary.total_deletions,
        })
    })?
    .and_then(|response| to_json("preview_commit_message", response))
}

// ---------------------------------------------------------------------------
// execute_tool / validate_tool_input (desktop tool_api.rs)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolExecutionRequest {
    tool_name: String,
    input: Value,
    #[serde(default)]
    workspace_id: Option<String>,
    /// Upgrade-only old-client payload; converted once before tool execution.
    #[serde(default)]
    workspace_path: Option<String>,
    #[allow(dead_code)]
    context: Option<HashMap<String, String>>,
    #[allow(dead_code)]
    safe_mode: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolValidationRequest {
    tool_name: String,
    input: Value,
    #[serde(default)]
    workspace_id: Option<String>,
    /// Upgrade-only old-client payload; converted once before tool execution.
    #[serde(default)]
    workspace_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ToolValidationResponse {
    tool_name: String,
    valid: bool,
    message: Option<String>,
    error_code: Option<i32>,
    meta: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ToolExecutionResponse {
    tool_name: String,
    success: bool,
    result: Option<Value>,
    error: Option<String>,
    validation_error: Option<String>,
    duration_ms: u64,
}

/// Builds the tool context for a direct tool call. A remote workspace whose
/// SSH provider cannot be built is an error: a context without workspace
/// services would otherwise resolve remote paths against this machine.
async fn build_tool_context(
    workspace_id: Option<&str>,
    legacy_path: Option<&str>,
) -> Result<ToolUseContext, String> {
    let id = if let Some(id) = workspace_id {
        Some(id.to_owned())
    } else if let Some(path) = legacy_path.filter(|path| !path.trim().is_empty()) {
        let service = openbitfun_core::service::workspace::get_global_workspace_service()
            .ok_or_else(|| "Workspace service is unavailable".to_string())?;
        let record = service
            .resolve_legacy_workspace_reference(None, path, None, None)
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "Legacy workspace reference is unavailable".to_string())?;
        Some(record.id)
    } else {
        None
    };
    let workspace = match id {
        Some(id) => Some(
            WorkspaceBinding::resolve(&id)
                .await
                .map_err(|error| error.to_string())?,
        ),
        None => None,
    };

    let workspace_services = match workspace.as_ref() {
        Some(binding) if binding.is_remote() => {
            let root = binding.root_path_string();
            let unavailable = |reason: &str| {
                format!(
                    "Remote workspace services are unavailable for {root}: {reason}; no controller-local fallback was attempted"
                )
            };
            let connection_id = binding
                .connection_id()
                .map(str::to_string)
                .ok_or_else(|| unavailable("the workspace binding has no connection id"))?;
            let manager = get_remote_workspace_manager()
                .ok_or_else(|| unavailable("remote workspace state is not initialized"))?;
            let file_service = manager
                .get_file_service()
                .await
                .ok_or_else(|| unavailable("the remote file service is not available"))?;
            let ssh_manager = manager
                .get_ssh_manager()
                .await
                .ok_or_else(|| unavailable("the SSH connection manager is not available"))?;
            Some(remote_workspace_services(
                connection_id,
                file_service,
                ssh_manager,
                root,
            ))
        }
        Some(binding) => Some(local_workspace_services(binding.root_path_string())),
        None => None,
    };

    let remote_exec_port = workspace
        .as_ref()
        .is_some_and(WorkspaceBinding::is_remote)
        .then(CoreRuntimeServicesProvider::remote_exec_port);

    Ok(ToolUseContext::for_tool_listing_with_remote_exec_port(
        workspace,
        workspace_services,
        remote_exec_port,
    ))
}

fn has_explicit_workspace_path(workspace_path: Option<&str>) -> bool {
    workspace_path.is_some_and(|path| !path.trim().is_empty())
}

fn is_relative_path(value: Option<&Value>) -> bool {
    value
        .and_then(|v| v.as_str())
        .is_some_and(|path| !path.is_empty() && !PathBuf::from(path).is_absolute())
}

fn write_file_path(input: &Value) -> Option<&str> {
    let value = input.get("payload")?.as_str()?;
    let first_line = value
        .split_once('\n')
        .map_or(value, |(file_path, _)| file_path);
    let first_line = first_line.strip_suffix('\r').unwrap_or(first_line);
    let file_path = first_line.strip_prefix("+++ ")?;
    (!file_path.trim().is_empty()).then_some(file_path)
}

fn tool_requires_workspace_path(tool_name: &str, input: &Value) -> bool {
    match tool_name {
        "ExecCommand" => true,
        "Glob" | "Grep" => input.get("path").is_none() || is_relative_path(input.get("path")),
        "Write" => write_file_path(input).map_or_else(
            || input.get("payload").is_some(),
            |path| !PathBuf::from(path).is_absolute(),
        ),
        "Read" | "Edit" | "GetFileDiff" => is_relative_path(input.get("file_path")),
        _ => false,
    }
}

fn ensure_workspace_requirement(
    tool_name: &str,
    input: &Value,
    workspace_path: Option<&str>,
) -> Result<(), String> {
    if tool_requires_workspace_path(tool_name, input)
        && !has_explicit_workspace_path(workspace_path)
    {
        return Err(format!(
            "workspacePath is required to execute tool '{}' with workspace-relative input",
            tool_name
        ));
    }

    Ok(())
}

fn validate_tool_input(args: &Value) -> Result<Value, String> {
    require_context()?;
    let request: ToolValidationRequest = parse("validate_tool_input", request(args))?;
    block_on(async move {
        let tools = get_all_tools().await;

        for tool in tools {
            if tool.name() == request.tool_name {
                ensure_workspace_requirement(
                    &request.tool_name,
                    &request.input,
                    request
                        .workspace_id
                        .as_deref()
                        .or(request.workspace_path.as_deref()),
                )?;

                let tool_context = build_tool_context(
                    request.workspace_id.as_deref(),
                    request.workspace_path.as_deref(),
                )
                .await?;

                let validation_result = tool
                    .validate_input(&request.input, Some(&tool_context))
                    .await;

                return Ok(ToolValidationResponse {
                    tool_name: request.tool_name,
                    valid: validation_result.result,
                    message: validation_result.message,
                    error_code: validation_result.error_code,
                    meta: validation_result.meta,
                });
            }
        }

        Err(format!("Tool '{}' not found", request.tool_name))
    })?
    .and_then(|response| to_json("validate_tool_input", response))
}

fn execute_tool(args: &Value) -> Result<Value, String> {
    require_context()?;
    let request: ToolExecutionRequest = parse("execute_tool", request(args))?;
    block_on(async move {
        let start_time = Instant::now();

        let tools = get_all_tools().await;

        for tool in tools {
            if tool.name() == request.tool_name {
                ensure_workspace_requirement(
                    &request.tool_name,
                    &request.input,
                    request
                        .workspace_id
                        .as_deref()
                        .or(request.workspace_path.as_deref()),
                )?;

                let tool_context = build_tool_context(
                    request.workspace_id.as_deref(),
                    request.workspace_path.as_deref(),
                )
                .await?;

                let validation_result = tool
                    .validate_input(&request.input, Some(&tool_context))
                    .await;
                if !validation_result.result {
                    return Ok(ToolExecutionResponse {
                        tool_name: request.tool_name,
                        success: false,
                        result: None,
                        error: None,
                        validation_error: validation_result.message,
                        duration_ms: elapsed_ms_u64(start_time),
                    });
                }

                match tool.call(&request.input, &tool_context).await {
                    Ok(results) => {
                        let combined_result = if results.len() == 1 {
                            match &results[0] {
                                openbitfun_core::agentic::tools::framework::ToolResult::Result {
                                    data,
                                    ..
                                } => Some(data.clone()),
                                openbitfun_core::agentic::tools::framework::ToolResult::Progress {
                                    content,
                                    ..
                                } => Some(content.clone()),
                                openbitfun_core::agentic::tools::framework::ToolResult::StreamChunk {
                                    data,
                                    ..
                                } => Some(data.clone()),
                            }
                        } else {
                            Some(json!({
                                "results": results.iter().map(|r| match r {
                                    openbitfun_core::agentic::tools::framework::ToolResult::Result { data, .. } => data.clone(),
                                    openbitfun_core::agentic::tools::framework::ToolResult::Progress { content, .. } => content.clone(),
                                    openbitfun_core::agentic::tools::framework::ToolResult::StreamChunk { data, .. } => data.clone(),
                                }).collect::<Vec<_>>()
                            }))
                        };

                        return Ok(ToolExecutionResponse {
                            tool_name: request.tool_name,
                            success: true,
                            result: combined_result,
                            error: None,
                            validation_error: None,
                            duration_ms: elapsed_ms_u64(start_time),
                        });
                    }
                    Err(e) => {
                        return Ok(ToolExecutionResponse {
                            tool_name: request.tool_name,
                            success: false,
                            result: None,
                            error: Some(format!("Tool execution failed: {}", e)),
                            validation_error: None,
                            duration_ms: elapsed_ms_u64(start_time),
                        });
                    }
                }
            }
        }

        Err(format!("Tool '{}' not found", request.tool_name))
    })?
    .and_then(|response| to_json("execute_tool", response))
}

// ---------------------------------------------------------------------------
// get_chat_mcp_catalog
// ---------------------------------------------------------------------------

fn get_chat_mcp_catalog(args: &Value) -> Result<Value, String> {
    require_context()?;
    let request: ChatMcpCatalogRequest = parse("get_chat_mcp_catalog", request(args))?;
    block_on(build_chat_mcp_catalog(request))?
        .and_then(|catalog| to_json("get_chat_mcp_catalog", catalog))
}

// ---------------------------------------------------------------------------
// btw_ask_stream / btw_cancel (desktop btw_api.rs)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BtwAskStreamRequest {
    request_id: String,
    session_id: String,
    question: String,
    child_session_id: String,
    child_session_name: Option<String>,
    parent_dialog_turn_id: Option<String>,
    parent_turn_index: Option<usize>,
    /// Optional model id override. Supports "fast"/"primary" aliases.
    model_id: Option<String>,
    #[serde(default)]
    image_contexts: Option<Vec<ImageContextData>>,
    /// Optional presentation metadata. The question remains readable by older
    /// hosts.
    #[serde(default)]
    user_message_metadata: Option<Value>,
    #[serde(default)]
    initial_model_selection: Option<AgentSessionModelSelection>,
    /// Requires btw_model_pool_selection_v1; omitted uses the host BTW default.
    #[serde(default)]
    initial_model_target: Option<AgentSessionModelTargetSelection>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BtwAskStreamResponse {
    ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model_target: Option<SessionModelTarget>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BtwCancelRequest {
    request_id: String,
}

fn desktop_btw_submission_policy() -> DialogSubmissionPolicy {
    DialogSubmissionPolicy::for_source(DialogTriggerSource::DesktopUi)
}

fn btw_ask_stream(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: BtwAskStreamRequest = parse("btw_ask_stream", request(args))?;
    block_on(async move {
        if request.request_id.trim().is_empty() {
            return Err("requestId is required".to_string());
        }
        if request.session_id.trim().is_empty() {
            return Err("sessionId is required".to_string());
        }
        if request.question.trim().is_empty() {
            return Err("question is required".to_string());
        }
        let child_session_id = request.child_session_id.trim();
        if child_session_id.is_empty() {
            return Err("childSessionId is required".to_string());
        }
        let child_session_id = child_session_id.to_string();
        let child_session_name = request.child_session_name.clone();
        let model_id = request.model_id.clone();
        let image_contexts = request.image_contexts;

        let coordinator = context.runtime.coordinator().clone();
        let turn_id = coordinator
            .start_btw_turn(
                &request.request_id,
                &request.session_id,
                &child_session_id,
                child_session_name.as_deref(),
                &request.question,
                desktop_btw_submission_policy(),
                model_id.as_deref(),
                image_contexts,
                request.parent_dialog_turn_id.as_deref(),
                request.parent_turn_index,
                request.user_message_metadata,
                request.initial_model_selection,
                request.initial_model_target,
            )
            .await
            .map_err(|e| e.to_string())?;

        let model_target = coordinator
            .get_session_manager()
            .get_session(&child_session_id)
            .map(session_model_target);
        let runtime = context.parity.side_question_runtime.clone();
        runtime
            .register_btw_turn(
                request.request_id.clone(),
                child_session_id.clone(),
                turn_id.clone(),
            )
            .await;
        let request_id = request.request_id.clone();
        let tokio = context.tokio.clone();
        tokio.spawn(async move {
            let mut watch = BtwTurnWatch::new();
            loop {
                let processing = matches!(
                    coordinator.get_session_manager().get_session_state(&child_session_id),
                    Some(SessionState::Processing {
                        current_turn_id,
                        ..
                    }) if current_turn_id == turn_id
                );
                if watch.should_release(processing) {
                    runtime.remove(&request_id).await;
                    break;
                }
                tokio::time::sleep(BTW_TURN_POLL_INTERVAL).await;
            }
        });

        Ok(BtwAskStreamResponse {
            ok: true,
            model_target,
        })
    })?
    .and_then(|response| to_json("btw_ask_stream", response))
}

fn btw_cancel(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: BtwCancelRequest = parse("btw_cancel", request(args))?;
    block_on(async move {
        if request.request_id.trim().is_empty() {
            return Err("requestId is required".to_string());
        }

        let runtime = context.parity.side_question_runtime.clone();
        runtime.cancel(&request.request_id).await;
        if let Some(active_turn) = runtime.get_btw_turn(&request.request_id).await {
            context
                .runtime
                .coordinator()
                .cancel_dialog_turn(&active_turn.session_id, &active_turn.turn_id)
                .await
                .map_err(|e| e.to_string())?;
            runtime.remove(&request.request_id).await;
        }
        Ok(())
    })?
    .map(|()| Value::Null)
}

// ---------------------------------------------------------------------------
// editor_ai_cancel (desktop editor_ai_api.rs)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EditorAiCancelRequest {
    request_id: String,
}

fn editor_ai_cancel(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: EditorAiCancelRequest = parse("editor_ai_cancel", request(args))?;
    block_on(async move {
        if request.request_id.trim().is_empty() {
            return Err("requestId is required".to_string());
        }

        context
            .parity
            .side_question_runtime
            .cancel(&request.request_id)
            .await;
        Ok(())
    })?
    .map(|()| Value::Null)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EditorAiStreamRequest {
    request_id: String,
    prompt: String,
    /// Optional model id override. Supports "fast"/"primary" aliases.
    model_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct EditorAiStreamResponse {
    ok: bool,
}

const EDITOR_AI_TEXT_CHUNK_EVENT: &str = "editor-ai://text-chunk";
const EDITOR_AI_COMPLETED_EVENT: &str = "editor-ai://completed";
const EDITOR_AI_ERROR_EVENT: &str = "editor-ai://error";

fn editor_ai_system_prompt() -> &'static str {
    "You are an in-editor AI writing assistant.\n\
Follow the user's prompt exactly.\n\
- Return only the requested document content.\n\
- Do not add wrapper text or explanations unless the prompt explicitly asks for them.\n\
- Do not call tools.\n"
}

fn emit_editor_ai_event(event: &str, payload: Value, failure: &str) {
    if !push_frontend_event(event, payload) {
        tracing::warn!(
            target: "web_host",
            "{}: no face hop to deliver event {}",
            failure,
            event
        );
    }
}

/// Ephemeral streaming AI call for in-editor experiences such as Markdown
/// continuation: no session or dialog turn, no persistence writes, streaming
/// output and cancellation by request id.
fn editor_ai_stream(args: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let request: EditorAiStreamRequest = parse("editor_ai_stream", request(args))?;
    block_on(async move {
        if request.request_id.trim().is_empty() {
            return Err("requestId is required".to_string());
        }
        if request.prompt.trim().is_empty() {
            return Err("prompt is required".to_string());
        }

        let model_id = request
            .model_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("primary")
            .to_string();

        let factory = AIClientFactory::get_global()
            .await
            .map_err(|error| error.to_string())?;
        let client = factory
            .get_client_resolved(&model_id)
            .await
            .map_err(|error| format!("Failed to create AI client: {}", error))?;

        let cancel_token = context
            .parity
            .side_question_runtime
            .register(request.request_id.clone())
            .await;

        let request_id = request.request_id.clone();
        let prompt = request.prompt.clone();
        let runtime = context.parity.side_question_runtime.clone();
        let tokio = context.tokio.clone();

        tokio.spawn(async move {
            let messages = vec![
                AIMessage::system(editor_ai_system_prompt().to_string()),
                AIMessage::user(prompt),
            ];

            let mut full_text = String::new();
            let mut last_finish_reason: Option<String> = None;

            let mut stream = match client.send_message_stream(messages, None, None).await {
                Ok(response) => response.stream,
                Err(error) => {
                    runtime.remove(&request_id).await;
                    emit_editor_ai_event(
                        EDITOR_AI_ERROR_EVENT,
                        json!({ "requestId": request_id, "error": format!("AI call failed: {}", error) }),
                        "Failed to emit editor AI error",
                    );
                    return;
                }
            };

            while let Some(chunk_result) = stream.next().await {
                if cancel_token.is_cancelled() {
                    runtime.remove(&request_id).await;
                    return;
                }

                match chunk_result {
                    Ok(chunk) => {
                        if let Some(reason) = chunk.finish_reason.clone() {
                            last_finish_reason = Some(reason);
                        }

                        if let Some(text) = chunk.text {
                            if text.is_empty() {
                                continue;
                            }

                            full_text.push_str(&text);
                            emit_editor_ai_event(
                                EDITOR_AI_TEXT_CHUNK_EVENT,
                                json!({ "requestId": request_id.clone(), "text": text }),
                                "Failed to emit editor AI text chunk",
                            );
                        }
                    }
                    Err(error) => {
                        runtime.remove(&request_id).await;
                        emit_editor_ai_event(
                            EDITOR_AI_ERROR_EVENT,
                            json!({ "requestId": request_id, "error": format!("Stream error: {}", error) }),
                            "Failed to emit editor AI error",
                        );
                        return;
                    }
                }
            }

            runtime.remove(&request_id).await;

            if cancel_token.is_cancelled() {
                return;
            }

            emit_editor_ai_event(
                EDITOR_AI_COMPLETED_EVENT,
                json!({
                    "requestId": request_id,
                    "fullText": full_text.trim(),
                    "finishReason": last_finish_reason,
                }),
                "Failed to emit editor AI completion",
            );
        });

        Ok(EditorAiStreamResponse { ok: true })
    })?
    .and_then(|response| to_json("editor_ai_stream", response))
}

// ---------------------------------------------------------------------------
// upload_image_contexts (desktop context_upload_api.rs)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LocalImageContextData {
    id: String,
    image_path: Option<String>,
    data_url: Option<String>,
    mime_type: String,
    image_name: String,
    file_size: usize,
    width: Option<u32>,
    height: Option<u32>,
    source: String,
}

impl From<LocalImageContextData> for CoreImageContextData {
    fn from(data: LocalImageContextData) -> Self {
        CoreImageContextData {
            id: data.id,
            image_path: data.image_path,
            data_url: data.data_url,
            mime_type: data.mime_type,
            image_name: data.image_name,
            file_size: data.file_size,
            width: data.width,
            height: data.height,
            source: data.source,
        }
    }
}

#[derive(Debug, Deserialize)]
struct UploadImageContextRequest {
    images: Vec<LocalImageContextData>,
}

#[derive(Debug, Serialize)]
struct UploadedImageContextResponse {
    id: String,
    image_path: Option<String>,
}

fn upload_image_contexts(args: &Value) -> Result<Value, String> {
    let request: UploadImageContextRequest = parse("upload_image_contexts", request(args))?;
    block_on(async move {
        let mut images = Vec::with_capacity(request.images.len());
        for image in request.images {
            images.push(prepare_image_context_for_storage(image).await?);
        }
        let response: Vec<UploadedImageContextResponse> = images
            .iter()
            .map(|image| UploadedImageContextResponse {
                id: image.id.clone(),
                image_path: image
                    .image_path
                    .as_ref()
                    .filter(|path| !path.trim().is_empty())
                    .cloned(),
            })
            .collect();
        let images: Vec<CoreImageContextData> = images.into_iter().map(Into::into).collect();
        core_image_context::store_image_contexts(images);
        Ok(response)
    })?
    .and_then(|response| to_json("upload_image_contexts", response))
}

async fn prepare_image_context_for_storage(
    mut image: LocalImageContextData,
) -> Result<LocalImageContextData, String> {
    if has_text(image.image_path.as_deref()) {
        return Ok(image);
    }

    let Some(data_url) = image
        .data_url
        .as_deref()
        .filter(|value| has_text(Some(value)))
    else {
        return Ok(image);
    };

    match persist_uploaded_image(data_url, &image).await {
        Ok(path) => {
            image.image_path = Some(path.to_string_lossy().to_string());
        }
        Err(error) => {
            tracing::warn!(
                target: "web_host",
                "Failed to persist uploaded image to temp storage: image_id={}, error={}",
                image.id,
                error
            );
            return Err(error);
        }
    }

    Ok(image)
}

async fn persist_uploaded_image(
    data_url: &str,
    image: &LocalImageContextData,
) -> Result<PathBuf, String> {
    let (bytes, mime_type) = decode_data_url(data_url)?;
    let ext = image_extension(
        mime_type.as_deref().or(Some(image.mime_type.as_str())),
        &image.image_name,
    );
    let file_name = format!(
        "{}-{}.{}",
        safe_file_stem(&image.id),
        unique_file_suffix(),
        ext
    );
    let dir = uploaded_image_dir()?;
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|error| format!("Failed to create image attachment directory: {error}"))?;
    let path = dir.join(file_name);
    tokio::fs::write(&path, bytes)
        .await
        .map_err(|error| format!("Failed to write image attachment: {error}"))?;
    Ok(path)
}

/// The desktop names temp files and directories with `Uuid::new_v4()`; `uuid`
/// is not a gpui-shell dependency, so the suffix is a process/time/counter
/// triple with the same uniqueness intent.
fn unique_file_suffix() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    format!(
        "{}-{}-{}",
        std::process::id(),
        nanos,
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn uploaded_image_dir() -> Result<PathBuf, String> {
    let root = try_get_path_manager_arc()
        .map(|manager| manager.temp_dir())
        .unwrap_or_else(|_| {
            std::env::temp_dir().join(openbitfun_core_types::product_identity::data_namespace())
        });
    Ok(root.join("attachments").join("images"))
}

fn decode_data_url(data_url: &str) -> Result<(Vec<u8>, Option<String>), String> {
    if !data_url.starts_with("data:") {
        return Err("Invalid image data URL".to_string());
    }

    let (header, payload) = data_url
        .split_once(',')
        .ok_or_else(|| "Invalid image data URL format".to_string())?;
    if !header.contains(";base64") {
        return Err("Only base64 image data URLs are supported".to_string());
    }

    let mime_type = header
        .strip_prefix("data:")
        .and_then(|value| value.split(';').next())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string);
    let bytes = BASE64
        .decode(payload)
        .map_err(|error| format!("Failed to decode image data URL: {error}"))?;
    Ok((bytes, mime_type))
}

fn image_extension(mime_type: Option<&str>, image_name: &str) -> String {
    match mime_type.unwrap_or_default().to_ascii_lowercase().as_str() {
        "image/jpeg" | "image/jpg" => "jpg".to_string(),
        "image/png" => "png".to_string(),
        "image/gif" => "gif".to_string(),
        "image/webp" => "webp".to_string(),
        "image/bmp" => "bmp".to_string(),
        _ => Path::new(image_name)
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.to_ascii_lowercase())
            .and_then(|ext| match ext.as_str() {
                "jpg" | "jpeg" => Some("jpg".to_string()),
                "png" => Some("png".to_string()),
                "gif" => Some("gif".to_string()),
                "webp" => Some("webp".to_string()),
                "bmp" => Some("bmp".to_string()),
                _ => None,
            })
            .unwrap_or_else(|| "png".to_string()),
    }
}

fn safe_file_stem(value: &str) -> String {
    let mut out = String::with_capacity(value.len().min(64));
    for ch in value.chars().take(64) {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "image".to_string()
    } else {
        out
    }
}

fn has_text(value: Option<&str>) -> bool {
    value.is_some_and(|value| !value.trim().is_empty())
}

// ---------------------------------------------------------------------------
// html_preview_release (desktop html_preview_api.rs)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HtmlPreviewReleaseRequest {
    session_id: String,
}

/// Preview sessions started by `html_preview_create`. The create command is not
/// served on this host (it needs the desktop's axum gateway and peer RPC), so
/// the registry can only ever be empty here; a release is then the desktop's
/// own no-op answer for an unknown session.
fn preview_sessions() -> &'static Mutex<HashMap<String, tokio::sync::watch::Sender<bool>>> {
    static SESSIONS: std::sync::OnceLock<Mutex<HashMap<String, tokio::sync::watch::Sender<bool>>>> =
        std::sync::OnceLock::new();
    SESSIONS.get_or_init(Default::default)
}

fn html_preview_release(args: &Value) -> Result<Value, String> {
    let request: HtmlPreviewReleaseRequest = parse("html_preview_release", request(args))?;
    if let Some(shutdown) = preview_sessions()
        .lock()
        .map_err(|_| "HTML preview registry poisoned")?
        .remove(&request.session_id)
    {
        let _ = shutdown.send(true);
    }
    Ok(Value::Null)
}

// ---------------------------------------------------------------------------
// compile_workspace_latex (desktop latex_api.rs)
// ---------------------------------------------------------------------------

const COMPILE_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_PDF_BYTES: usize = 8 * 1024 * 1024;
const MAX_LOG_BYTES: usize = 16 * 1024;
const MISSING_COMPILER: &str = "latexmk is required on the machine that owns this workspace.";
const MISSING_PDF: &str = "LaTeX did not produce a PDF.";

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum LatexEngine {
    PdfLatex,
    XeLatex,
}

impl LatexEngine {
    fn arguments(self) -> [&'static str; 6] {
        [
            "-norc",
            match self {
                Self::PdfLatex => "-pdf",
                Self::XeLatex => "-xelatex",
            },
            "-no-shell-escape",
            "-interaction=nonstopmode",
            "-halt-on-error",
            "-file-line-error",
        ]
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CompileWorkspaceLatexRequest {
    workspace_id: String,
    file_path: String,
    engine: LatexEngine,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CompileWorkspaceLatexResponse {
    pdf_base64: String,
    log: String,
}

#[derive(Debug)]
struct CompiledLatex {
    pdf: Vec<u8>,
    log: String,
}

fn compile_workspace_latex(args: &Value) -> Result<Value, String> {
    let request: CompileWorkspaceLatexRequest = parse("compile_workspace_latex", request(args))?;
    block_on(async move {
        let workspace = WorkspaceBinding::resolve(&request.workspace_id)
            .await
            .map_err(|error| error.to_string())?;
        let (pdf_base64, log) = if workspace.is_remote() {
            let connection_id = workspace
                .connection_id()
                .ok_or("Remote workspace is disconnected.")?;
            compile_remote(connection_id, &workspace.root_path_string(), &request).await?
        } else {
            let output = compile_local(workspace.root_path(), &request).await?;
            (BASE64.encode(output.pdf), output.log)
        };
        Ok(CompileWorkspaceLatexResponse { pdf_base64, log })
    })?
    .and_then(|response| to_json("compile_workspace_latex", response))
}

/// A private build directory removed on drop (the desktop uses
/// `tempfile::tempdir`, which gpui-shell does not depend on).
struct LatexBuildDirectory {
    path: PathBuf,
}

impl LatexBuildDirectory {
    fn create() -> Result<Self, String> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        let path = std::env::temp_dir().join(format!(
            "openbitfun-latex-{}-{}-{}",
            std::process::id(),
            nanos,
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).map_err(|error| error.to_string())?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for LatexBuildDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Poll two futures to completion concurrently: the `tokio::try_join!` shape
/// without the tokio macros feature gpui-shell does not declare.
async fn join2<A: Future, B: Future>(first: A, second: B) -> (A::Output, B::Output) {
    let mut first = std::pin::pin!(first);
    let mut second = std::pin::pin!(second);
    let mut first_out = None;
    let mut second_out = None;
    std::future::poll_fn(move |cx| {
        if first_out.is_none() {
            if let std::task::Poll::Ready(value) = first.as_mut().poll(cx) {
                first_out = Some(value);
            }
        }
        if second_out.is_none() {
            if let std::task::Poll::Ready(value) = second.as_mut().poll(cx) {
                second_out = Some(value);
            }
        }
        match (first_out.as_ref(), second_out.as_ref()) {
            (Some(_), Some(_)) => {
                std::task::Poll::Ready((first_out.take().unwrap(), second_out.take().unwrap()))
            }
            _ => std::task::Poll::Pending,
        }
    })
    .await
}

// latexmk invokes TeX and bibliography programs via their command templates.
// Avoid names that are shell syntax in either a POSIX or Windows invocation.
fn source_stem(file_name: &str) -> Result<&str, String> {
    let (stem, extension) = file_name.rsplit_once('.').unwrap_or_default();
    if stem.is_empty() || !extension.eq_ignore_ascii_case("tex") {
        return Err("Select the main .tex file.".into());
    }
    if file_name
        .chars()
        .any(|c| c.is_control() || "'\"\\`$%!*?[]{}|&;<>".contains(c))
    {
        return Err("The LaTeX source filename contains unsupported characters.".into());
    }
    Ok(stem)
}

async fn compile_local(
    root: &Path,
    request: &CompileWorkspaceLatexRequest,
) -> Result<CompiledLatex, String> {
    let source = root.join(&request.file_path);
    let root = tokio::fs::canonicalize(root)
        .await
        .map_err(|error| error.to_string())?;
    let source = tokio::fs::canonicalize(source)
        .await
        .map_err(|error| error.to_string())?;
    if !source.starts_with(root)
        || !tokio::fs::metadata(&source)
            .await
            .is_ok_and(|entry| entry.is_file())
    {
        return Err("The main .tex file must be inside this workspace.".into());
    }
    let file_name = source
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("The LaTeX source filename is invalid.")?;
    let stem = source_stem(file_name)?;
    let directory = source
        .parent()
        .ok_or("The LaTeX source directory is invalid.")?;
    let build = LatexBuildDirectory::create()?;
    let mut command = create_tokio_command("latexmk");
    #[cfg(target_os = "macos")]
    if let Some(path) = openbitfun_services_core::process_manager::platform_path_env() {
        let entries = std::env::split_paths(&path).chain([Path::new("/Library/TeX/texbin").into()]);
        command.env(
            "PATH",
            std::env::join_paths(entries).map_err(|error| error.to_string())?,
        );
    }
    command
        .current_dir(directory)
        .args(request.engine.arguments())
        .arg(format!("-outdir={}", build.path().display()))
        .arg(format!("./{file_name}"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    let mut child = ProcessTreeChild::spawn(&mut command)
        .await
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                MISSING_COMPILER.into()
            } else {
                format!("Could not start latexmk: {error}")
            }
        })?;
    let stdout = child
        .take_stdout()
        .ok_or("Could not capture LaTeX output.")?;
    let stderr = child
        .take_stderr()
        .ok_or("Could not capture LaTeX errors.")?;
    let (status, stdout, stderr) = tokio::time::timeout(COMPILE_TIMEOUT, async {
        let (status, (stdout, stderr)) = join2(
            child.wait(),
            join2(read_log_tail(stdout), read_log_tail(stderr)),
        )
        .await;
        let status = status?;
        Ok::<_, std::io::Error>((status, stdout?, stderr?))
    })
    .await
    .map_err(|_| "LaTeX compilation timed out.")?
    .map_err(|error| error.to_string())?;
    let log = format!("{stdout}\n{stderr}");
    if !status.success() {
        return Err(format!("latexmk exited with {status}.\n{}", log.trim()));
    }
    drop(child);

    let pdf = build.path().join(format!("{stem}.pdf"));
    let pdf = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
        let _build = build;
        let metadata = std::fs::symlink_metadata(&pdf).map_err(|_| MISSING_PDF)?;
        if !metadata.is_file() || is_symlink_or_reparse(&metadata) {
            return Err(MISSING_PDF.into());
        }
        match read_bounded_file(&pdf, MAX_PDF_BYTES).map_err(|error| error.to_string())? {
            BoundedFileRead::Content(bytes) if bytes.starts_with(b"%PDF-") => Ok(bytes),
            BoundedFileRead::Content(_) => Err(MISSING_PDF.into()),
            BoundedFileRead::TooLarge => Err("The PDF exceeds the 8 MiB preview limit.".into()),
        }
    })
    .await
    .map_err(|error| error.to_string())??;
    Ok(CompiledLatex { pdf, log })
}

async fn read_log_tail(mut reader: impl tokio::io::AsyncRead + Unpin) -> std::io::Result<String> {
    use tokio::io::AsyncReadExt;
    let mut tail = Vec::with_capacity(MAX_LOG_BYTES);
    let mut chunk = [0; 4096];
    loop {
        let size = reader.read(&mut chunk).await?;
        if size == 0 {
            return Ok(String::from_utf8_lossy(&tail).into_owned());
        }
        let overflow = (tail.len() + size).saturating_sub(MAX_LOG_BYTES);
        tail.drain(..overflow);
        tail.extend_from_slice(&chunk[..size]);
    }
}

fn remote_build_command(root: &str, path: &str, engine: LatexEngine) -> Result<String, String> {
    if path.chars().any(char::is_control) || path.split('/').any(|part| part == "..") {
        return Err("The main .tex file must be inside this workspace.".into());
    }
    let root = root.trim_end_matches('/');
    let relative = if path.starts_with('/') {
        path.strip_prefix(root)
            .and_then(|value| value.strip_prefix('/'))
            .ok_or("The main .tex file must be inside this workspace.")?
    } else {
        path
    };
    let (directory, file_name) = relative.rsplit_once('/').unwrap_or(("", relative));
    let stem = source_stem(file_name)?;
    let root_path = format!("{root}/");
    let directory_path = format!("{root_path}{directory}");
    let script = format!(
        r#"set -eu
root=$(CDPATH= cd -P -- {root} && pwd -P)
CDPATH= cd -P -- {directory}
case "$PWD/" in
    "${{root%/}}/"*) ;;
    *) echo "The main .tex file must be inside this workspace." >&2; exit 1 ;;
esac
source={source}
[ -f "$source" ] && [ ! -L "$source" ] || {{ echo "The main .tex file is unavailable." >&2; exit 1; }}
PATH="$PATH:/Library/TeX/texbin"
export PATH
command -v latexmk >/dev/null || {{ echo "{MISSING_COMPILER}" >&2; exit 127; }}
build=$(mktemp -d /tmp/openbitfun-latex.XXXXXXXX)
trap 'rm -rf -- "$build"' EXIT
trap 'exit 124' HUP INT TERM
if latexmk {arguments} "-outdir=$build" "$source" </dev/null >"$build/compile.log" 2>&1; then
    pdf="$build/"{pdf}
    [ -f "$pdf" ] && [ ! -L "$pdf" ] || {{ echo "{MISSING_PDF}" >&2; exit 1; }}
    [ "$(wc -c < "$pdf")" -le {MAX_PDF_BYTES} ] || {{ echo "The PDF exceeds the 8 MiB preview limit." >&2; exit 1; }}
    tail -c {MAX_LOG_BYTES} "$build/compile.log" >&2
    base64 < "$pdf"
else
    tail -c {MAX_LOG_BYTES} "$build/compile.log" >&2
    exit 1
fi"#,
        root = shell_quote_posix(&root_path),
        directory = shell_quote_posix(&directory_path),
        source = shell_quote_posix(&format!("./{file_name}")),
        arguments = engine.arguments().join(" "),
        pdf = shell_quote_posix(&format!("{stem}.pdf")),
    );
    Ok(format!("sh -c {}", shell_quote_posix(&script)))
}

async fn compile_remote(
    connection_id: &str,
    root: &str,
    request: &CompileWorkspaceLatexRequest,
) -> Result<(String, String), String> {
    let command = remote_build_command(root, &request.file_path, request.engine)?;
    let manager = get_remote_workspace_manager().ok_or("Remote workspace is unavailable.")?;
    let ssh = manager
        .get_ssh_manager()
        .await
        .ok_or("Remote workspace is disconnected.")?;
    let result = ssh
        .execute_command_with_options(
            connection_id,
            &command,
            SSHCommandOptions {
                timeout_ms: Some(COMPILE_TIMEOUT.as_millis() as u64),
                ..Default::default()
            },
        )
        .await
        .map_err(|error| error.to_string())?;
    if result.timed_out {
        return Err("LaTeX compilation timed out on the workspace host.".into());
    }
    if result.interrupted || result.exit_code != 0 {
        return Err(format!(
            "Remote LaTeX compilation failed.\n{}",
            result.stderr.trim()
        ));
    }
    let encoded: String = result
        .stdout
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    // The remote shell limits the output before encoding it. Recheck it before
    // accepting the result from the workspace host.
    if encoded.len() > MAX_PDF_BYTES.div_ceil(3) * 4 {
        return Err("The PDF exceeds the 8 MiB preview limit.".into());
    }
    let pdf = BASE64.decode(&encoded).map_err(|_| MISSING_PDF)?;
    if pdf.len() > MAX_PDF_BYTES || !pdf.starts_with(b"%PDF-") {
        return Err(MISSING_PDF.into());
    }
    Ok((encoded, result.stderr))
}

// ---------------------------------------------------------------------------
// test_image_generation_service (desktop commands.rs)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct TestImageGenerationServiceRequest {
    /// Draft service, not necessarily saved yet.
    service: openbitfun_core::service::config::types::ImageServiceConfig,
    /// Optional subject override for the check prompt.
    prompt: Option<String>,
}

fn test_image_generation_service(args: &Value) -> Result<Value, String> {
    let request: TestImageGenerationServiceRequest =
        parse("test_image_generation_service", request(args))?;
    block_on(async move {
        const DEFAULT_PROMPT: &str =
            "A cute minimalist mascot icon with a rounded-rectangle body, two small friendly oval eyes, and a short top antenna ending in a round joystick knob. Use a playful, harmonious color palette selected randomly for each generation, with no fixed colors. Centered composition, clean uncluttered background, polished product illustration.";

        let prompt = request
            .prompt
            .as_deref()
            .map(str::trim)
            .filter(|prompt| !prompt.is_empty())
            .unwrap_or(DEFAULT_PROMPT);
        let dialect = request.service.dialect;
        let service_id = request.service.id.clone();

        let outcome =
            openbitfun_core::agentic::image_generation::test_service(&request.service, prompt).await;

        tracing::info!(
            target: "web_host",
            "Image generation service test completed: service={}, dialect={:?}, success={}, elapsed={}ms",
            service_id,
            dialect,
            outcome.success,
            outcome.elapsed_ms
        );

        Ok(outcome)
    })?
    .and_then(|outcome| to_json("test_image_generation_service", outcome))
}

// ---------------------------------------------------------------------------
// market_image_load (desktop market_image_api.rs)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MarketImageRequest {
    source: String,
}

/// The desktop answers a raw `tauri::ipc::Response`; this bridge only carries
/// JSON, so the bytes cross as a JSON number array, which the page's
/// `new Uint8Array(bytes)` path accepts.
fn market_image_load(args: &Value) -> Result<Value, String> {
    let request: MarketImageRequest = parse("market_image_load", request(args))?;
    block_on(async move {
        static CACHE: tokio::sync::OnceCell<MarketImageCache> = tokio::sync::OnceCell::const_new();
        let cache = CACHE
            .get_or_try_init(|| async {
                let root = try_get_path_manager_arc()
                    .map_err(|error| error.to_string())?
                    .cache_root()
                    .join("market-images-v1");
                MarketImageCache::new(root, &MarketClient::configured_base_url())
            })
            .await?;
        cache.load(&request.source).await
    })?
    .and_then(|bytes| {
        serde_json::to_value(bytes).map_err(|error| format!("market_image_load: {error}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_sorted_unique() {
        let mut sorted = COMMANDS.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted, COMMANDS);
        assert_eq!(COMMANDS.len(), 30);
    }

    #[test]
    fn every_listed_command_is_owned_for_any_argument_shape() {
        for cmd in COMMANDS {
            for args in [Value::Null, json!({}), json!({ "request": {} })] {
                assert!(dispatch(cmd, &args).is_some(), "{cmd}: {args}");
            }
        }
    }

    #[test]
    fn an_unlisted_command_is_not_owned() {
        // Assigned but not served here: the axum preview gateway, the raw-body
        // clipboard write and the window-bound slide renderer.
        for cmd in [
            "html_preview_create",
            "write_clipboard_image",
            "miniapp_render_slide_page",
            "definitely_not_a_command",
        ] {
            assert!(dispatch(cmd, &Value::Null).is_none(), "{cmd}");
        }
    }

    macro_rules! accepts_and_rejects {
        ($ty:ty, $valid:expr, $invalid:expr $(,)?) => {{
            let parsed: $ty = serde_json::from_value($valid).unwrap_or_else(|error| {
                panic!("{} rejects the page payload: {error}", stringify!($ty))
            });
            drop(parsed);
            assert!(
                serde_json::from_value::<$ty>($invalid).is_err(),
                "{} accepts a malformed payload",
                stringify!($ty)
            );
        }};
    }

    #[test]
    fn search_requests_parse_the_payloads_the_page_sends() {
        // WorkspaceAPI.ts `workspaceSearchRequest`: current hosts send
        // workspaceId, pre-ID hosts send rootPath + remoteConnectionId.
        accepts_and_rejects!(
            SearchFilesRequest,
            json!({
                "workspaceId": "w-1", "pattern": "todo", "searchContent": true,
                "searchId": "legacy-content-1", "caseSensitive": false, "useRegex": false,
                "wholeWord": false, "maxResults": 100, "includeDirectories": true,
            }),
            json!({ "workspaceId": "w-1" }),
        );
        let legacy: SearchFilesRequest = serde_json::from_value(json!({
            "rootPath": "/workspace", "pattern": "todo", "searchContent": false,
        }))
        .expect("legacy payload");
        assert!(legacy.workspace_id.is_none());
        assert!(legacy.include_directories, "the desktop default");

        accepts_and_rejects!(
            SearchFilenamesRequest,
            json!({
                "workspaceId": "w-1", "pattern": "src", "searchId": "filenames-1",
                "caseSensitive": true, "useRegex": false, "wholeWord": false,
                "maxResults": 50, "includeDirectories": true,
            }),
            json!({ "workspaceId": "w-1", "pattern": 7 }),
        );
        accepts_and_rejects!(
            SearchFileContentsRequest,
            json!({
                "workspaceId": "w-1", "pattern": "todo", "searchId": "content-1",
                "caseSensitive": false, "useRegex": true, "wholeWord": false,
            }),
            json!({ "pattern": "todo", "maxResults": "many" }),
        );
        accepts_and_rejects!(
            SearchRepoIndexRequest,
            json!({ "workspaceId": "w-1" }),
            json!({ "workspaceId": 1 }),
        );
    }

    #[test]
    fn file_and_clipboard_requests_parse_the_payloads_the_page_sends() {
        // controllerFiles.ts / WorkspaceAPI.ts upload cursor contract.
        accepts_and_rejects!(
            WorkspaceUploadRequest,
            json!({
                "action": "begin", "transferId": "t-1", "path": "/workspace/file.bin",
                "workspaceId": "w-1", "totalBytes": 10, "sha256": "ab", "expectedHash": "",
            }),
            json!({ "action": "begin" }),
        );
        // WorkspaceAPI.pasteFiles.
        accepts_and_rejects!(
            PasteFilesRequest,
            json!({
                "sourcePaths": ["/tmp/a.txt"], "targetDirectory": "/tmp",
                "isCut": false, "workspaceId": "w-1", "controllerLocal": false,
            }),
            json!({ "sourcePaths": "not-a-list" }),
        );
        // DiffAPI.ts.
        accepts_and_rejects!(
            ApplyPatchRequest,
            json!({ "content": "merged", "patch": "--- a\n+++ b" }),
            json!({ "content": 7 }),
        );
        accepts_and_rejects!(
            SaveMergedContentRequest,
            json!({ "filePath": "/tmp/merged.txt", "content": "merged" }),
            json!({ "filePath": "/tmp/merged.txt" }),
        );
    }

    #[test]
    fn archive_requests_parse_the_payloads_the_page_sends() {
        // WorkspaceAPI.compressPath / decompressPath.
        accepts_and_rejects!(
            CompressPathRequest,
            json!({ "path": "/tmp/project", "remoteConnectionId": null }),
            json!({}),
        );
        accepts_and_rejects!(
            DecompressPathRequest,
            json!({ "path": "/tmp/project.zip", "remoteConnectionId": "conn-1" }),
            json!({ "path": 7 }),
        );
        // The remote path splitter keeps the desktop's POSIX semantics and
        // traversal refusal.
        assert_eq!(
            split_remote_archive_path("/home/developer/project/").expect("absolute path"),
            ("/home/developer".to_string(), "project".to_string())
        );
        assert!(split_remote_archive_path("/home/../etc/project.zip").is_err());
        // Extension rules: a .tar.gz drops the whole double extension.
        assert_eq!(
            archive_destination_name("project.tar.gz").expect("double extension"),
            "project"
        );
        assert!(archive_destination_name(".zip").is_err());
    }

    #[test]
    fn local_zip_round_trip_does_not_create_duplicate_root() {
        let temp = std::env::temp_dir().join(format!(
            "openbitfun-workspace-search-test-{}",
            unique_file_suffix()
        ));
        let source = temp.join("project");
        std::fs::create_dir_all(source.join("src")).expect("create source directory");
        std::fs::write(source.join("src/main.rs"), "fn main() {}").expect("write source file");
        let archive_path = temp.join("project.zip");

        create_local_zip_archive(&source, &archive_path, "project").expect("create archive");
        std::fs::remove_dir_all(&source).expect("remove source before extraction");
        extract_local_archive(&archive_path, &source, "project.zip").expect("extract archive");

        assert_eq!(
            std::fs::read_to_string(source.join("src/main.rs")).expect("read extracted file"),
            "fn main() {}"
        );
        assert!(!source.join("project").exists(), "no duplicate root");
        let _ = std::fs::remove_dir_all(&temp);
    }

    #[test]
    fn compute_diff_reports_the_desktop_hunk_shape() {
        // DiffAPI.ts sends `{ request: { oldContent, newContent, options } }`;
        // the command is pure, so it answers without a service context.
        accepts_and_rejects!(
            ComputeDiffRequest,
            json!({
                "oldContent": "a\nb\n", "newContent": "a\nc\n",
                "options": { "ignore_whitespace": false, "context_lines": 3 },
            }),
            json!({ "oldContent": 7 }),
        );
        let value = dispatch(
            "compute_diff",
            &json!({ "request": { "oldContent": "a\nb\n", "newContent": "a\nc\n" } }),
        )
        .expect("owned")
        .expect("diff computed without services");
        assert_eq!(value["additions"], 1);
        assert_eq!(value["deletions"], 1);
        assert_eq!(value["changes"], 2);
        let hunks = value["hunks"].as_array().expect("hunks");
        assert_eq!(hunks.len(), 1);
        assert_eq!(hunks[0]["old_start"], 1);
        assert_eq!(hunks[0]["old_lines"], 2);
        let line_types = hunks[0]["lines"]
            .as_array()
            .expect("lines")
            .iter()
            .map(|line| line["line_type"].as_str().unwrap_or_default())
            .collect::<Vec<_>>();
        assert_eq!(line_types, ["context", "delete", "add"]);
    }

    #[test]
    fn editor_ai_stream_requests_parse_the_payloads_the_page_sends() {
        // EditorAiAPI.ts.
        accepts_and_rejects!(
            EditorAiStreamRequest,
            json!({ "requestId": "r-1", "prompt": "continue the document", "modelId": "primary" }),
            json!({ "requestId": "r-1" }),
        );
    }

    #[test]
    fn commit_message_requests_parse_the_payloads_the_page_sends() {
        // GitAgentAPI.ts.
        accepts_and_rejects!(
            GenerateCommitMessageRequest,
            json!({ "repoPath": "/repo", "options": null }),
            json!({ "repoPath": 5 }),
        );
        accepts_and_rejects!(
            QuickCommitMessageRequest,
            json!({ "repoPath": "/repo" }),
            json!({}),
        );
        accepts_and_rejects!(
            PreviewCommitMessageRequest,
            json!({ "repoPath": "/repo" }),
            json!({ "repoPath": null }),
        );
    }

    #[test]
    fn tool_requests_parse_the_payloads_the_page_sends() {
        // ToolAPI.ts.
        accepts_and_rejects!(
            ToolExecutionRequest,
            json!({
                "toolName": "Read", "input": { "file_path": "a.rs" }, "workspaceId": "w-1",
            }),
            json!({ "input": {} }),
        );
        accepts_and_rejects!(
            ToolValidationRequest,
            json!({ "toolName": "Read", "input": {}, "workspaceId": "w-1" }),
            json!({ "toolName": null, "input": {} }),
        );
        accepts_and_rejects!(
            ChatMcpCatalogRequest,
            json!({ "modeId": "m-1", "workspaceId": "w-1" }),
            json!({ "workspaceId": "w-1" }),
        );
    }

    #[test]
    fn side_question_and_editor_requests_parse_the_payloads_the_page_sends() {
        // BtwAPI.ts.
        accepts_and_rejects!(
            BtwAskStreamRequest,
            json!({
                "requestId": "r-1", "sessionId": "s-1", "question": "why?",
                "childSessionId": "c-1", "childSessionName": "side",
                "parentDialogTurnId": null, "parentTurnIndex": null, "modelId": "fast",
            }),
            json!({ "requestId": "r-1" }),
        );
        accepts_and_rejects!(BtwCancelRequest, json!({ "requestId": "r-1" }), json!({}));
        // EditorAiAPI.ts.
        accepts_and_rejects!(
            EditorAiCancelRequest,
            json!({ "requestId": "r-1" }),
            json!({ "requestId": 1 }),
        );
    }

    #[test]
    fn image_context_requests_parse_the_payloads_the_page_sends() {
        // flow_chat/utils/imagePayload.ts sends the desktop's snake_case
        // ImageContextData fields.
        accepts_and_rejects!(
            UploadImageContextRequest,
            json!({
                "images": [{
                    "id": "i-1", "image_path": null, "data_url": "data:image/png;base64,AA==",
                    "mime_type": "image/png", "image_name": "a.png", "file_size": 1,
                    "width": null, "height": null, "source": "clipboard",
                }],
            }),
            json!({ "images": [{ "id": "i-1" }] }),
        );
        // MediaApi.testImageGenerationService.
        accepts_and_rejects!(
            TestImageGenerationServiceRequest,
            json!({
                "service": {
                    "id": "img-1", "name": "draft", "dialect": "openai_images",
                    "baseUrl": "https://api.example.com", "modelName": "m",
                    "apiKey": "k", "enabled": true, "params": {}, "skipSslVerify": false,
                },
                "prompt": "a cat",
            }),
            json!({ "service": "not-an-object" }),
        );
    }

    #[test]
    fn preview_and_market_requests_parse_the_payloads_the_page_sends() {
        // htmlPreviewApi.ts.
        accepts_and_rejects!(
            HtmlPreviewReleaseRequest,
            json!({ "sessionId": "preview-1" }),
            json!({}),
        );
        // LatexAPI.ts.
        accepts_and_rejects!(
            CompileWorkspaceLatexRequest,
            json!({ "workspaceId": "w-1", "filePath": "main.tex", "engine": "pdflatex" }),
            json!({ "workspaceId": "w-1", "filePath": "main.tex", "engine": "latex" }),
        );
        // MarketImageCache.ts.
        accepts_and_rejects!(
            MarketImageRequest,
            json!({ "source": "https://market.example.com/screenshots/abc" }),
            json!({}),
        );
    }
}
