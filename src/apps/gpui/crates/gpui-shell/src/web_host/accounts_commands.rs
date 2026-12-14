//! Subscription accounts, companion pets, model pools, the review platform
//! and published pages: desktop parity over the shared services.
//!
//! Mirrors the desktop handlers in src/apps/desktop/src/api/commands.rs
//! (subscription accounts, companion pets), model_pool_api.rs,
//! review_platform_api.rs and pages_api.rs. Every command runs deferred
//! ([`super::deferred`]): the bodies call services only and never touch the
//! GPUI `App`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use openbitfun_core::infrastructure::subscription_auth::{
    self, SubscriptionHttpOptions, SubscriptionLoginMethod, SubscriptionProvider,
};
use openbitfun_core::service::config::GlobalConfig;
use openbitfun_core::service::remote_connect::host_runtime;
use openbitfun_core::service::review_platform::{
    untrusted_repository_error_message, ReviewPlatformDetailSection, ReviewPlatformError,
    ReviewPlatformKind, ReviewPlatformListState, ReviewPlatformService, ReviewRepositoryLocator,
};
use openbitfun_product_commands::runtime::{
    DesktopRuntimeContext, DesktopSessionApplicationError, DesktopSessionScopeRequest,
};
use openbitfun_services_core::pet_packages::{self, PetCatalog, PetPackage};
use openbitfun_services_integrations::remote_connect::{
    create_page_open_link_on_relay, delete_page_from_relay, delete_page_version_on_relay,
    deploy_page_version_on_relay, list_page_versions_from_relay, list_pages_from_relay,
    unpublish_page_from_relay, update_page_on_relay,
};

use super::commands::{block_on, parse, request, require_context, to_json};

/// The commands this domain owns; [`super::parity`] mounts the table by this
/// list and checks it against [`dispatch`].
pub(crate) const COMMANDS: &[&str] = &[
    "cancel_subscription_login",
    "delete_agent_companion_pet_package",
    "delete_model_pool",
    "get_model_pool_status",
    "get_subscription_account_quota",
    "get_subscription_login_status",
    "import_agent_companion_pet_package",
    "initialize_ai",
    "list_agent_companion_pets",
    "list_subscription_account_instances",
    "load_agent_companion_pet_spritesheet",
    "logout_subscription_account",
    "logout_subscription_account_instance",
    "page_create_open_link",
    "page_delete",
    "page_delete_version",
    "page_deploy",
    "page_list",
    "page_list_versions",
    "page_unpublish",
    "page_update",
    "refresh_subscription_account",
    "refresh_subscription_account_instance",
    "retry_model_pool_member",
    "review_platform_clear_auth_token",
    "review_platform_get_issue",
    "review_platform_get_pull_request_ci_log",
    "review_platform_get_pull_request_detail",
    "review_platform_get_pull_request_detail_page",
    "review_platform_get_pull_request_review_target",
    "review_platform_get_pull_request_review_target_by_identity",
    "review_platform_get_workspace_context",
    "review_platform_get_workspace_snapshot",
    "review_platform_update_auth_token",
    "save_model_pool",
    "start_subscription_account_login",
    "start_subscription_login",
    "test_ai_connection",
    "update_session_model_target",
];

pub(crate) fn dispatch(cmd: &str, args: &Value) -> Option<Result<Value, String>> {
    let payload = request(args);
    let outcome = match cmd {
        // ── subscription accounts (desktop commands.rs) ──
        "start_subscription_login" => start_subscription_login(payload),
        "cancel_subscription_login" => cancel_subscription_login(payload),
        "get_subscription_login_status" => get_subscription_login_status(payload),
        "import_agent_companion_pet_package" => import_agent_companion_pet_package(payload),
        "logout_subscription_account" => logout_subscription_account(payload),
        "refresh_subscription_account" => refresh_subscription_account(payload),
        "start_subscription_account_login" => start_subscription_account_login(payload),
        "logout_subscription_account_instance" => logout_subscription_account_instance(payload),
        "refresh_subscription_account_instance" => refresh_subscription_account_instance(payload),
        "get_subscription_account_quota" => get_subscription_account_quota(payload),
        "list_subscription_account_instances" => list_subscription_account_instances(payload),
        // ── companion pets (desktop commands.rs) ──
        "delete_agent_companion_pet_package" => delete_agent_companion_pet_package(payload),
        "load_agent_companion_pet_spritesheet" => load_agent_companion_pet_spritesheet(payload),
        // ── chat client (desktop commands.rs) ──
        "initialize_ai" => initialize_ai(payload),
        "list_agent_companion_pets" => list_agent_companion_pets(args),
        "test_ai_connection" => test_ai_connection(payload),
        // ── model pools (desktop model_pool_api.rs) ──
        "save_model_pool" => save_model_pool(payload),
        "delete_model_pool" => delete_model_pool(payload),
        "get_model_pool_status" => get_model_pool_status(payload),
        "retry_model_pool_member" => retry_model_pool_member(payload),
        "update_session_model_target" => update_session_model_target(payload),
        // ── review platform (desktop review_platform_api.rs) ──
        "review_platform_get_workspace_snapshot" => review_platform_get_workspace_snapshot(payload),
        "review_platform_get_workspace_context" => review_platform_get_workspace_context(payload),
        "review_platform_get_pull_request_detail" => {
            review_platform_get_pull_request_detail(payload)
        }
        "review_platform_get_pull_request_review_target" => {
            review_platform_get_pull_request_review_target(payload)
        }
        "review_platform_get_issue" => review_platform_get_issue(payload),
        "review_platform_get_pull_request_review_target_by_identity" => {
            review_platform_get_pull_request_review_target_by_identity(payload)
        }
        "review_platform_get_pull_request_detail_page" => {
            review_platform_get_pull_request_detail_page(payload)
        }
        "review_platform_get_pull_request_ci_log" => {
            review_platform_get_pull_request_ci_log(payload)
        }
        "review_platform_update_auth_token" => review_platform_update_auth_token(payload),
        "review_platform_clear_auth_token" => review_platform_clear_auth_token(payload),
        // ── published pages (desktop pages_api.rs) ──
        "page_list" => page_list(payload),
        "page_list_versions" => page_list_versions(payload),
        "page_create_open_link" => page_create_open_link(payload),
        "page_deploy" => page_deploy(payload),
        "page_update" => page_update(payload),
        "page_delete_version" => page_delete_version(payload),
        "page_unpublish" => page_unpublish(payload),
        "page_delete" => page_delete(payload),
        _ => return None,
    };
    Some(outcome)
}

/// Flatten `block_on`'s outer context error and the body's own result into one
/// answer, then serialize it. Without the flatten a body failure would be
/// serialized as an `{"Err": ...}` shape instead of failing the invoke.
fn drive<T: Serialize>(
    cmd: &str,
    result: Result<Result<T, String>, String>,
) -> Result<Value, String> {
    match result {
        Ok(Ok(value)) => to_json(cmd, value),
        Ok(Err(error)) | Err(error) => Err(error),
    }
}

// ---------------------------------------------------------------------------
// subscription accounts
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct SubscriptionProviderRequest {
    provider: SubscriptionProvider,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubscriptionLoginRequest {
    provider: SubscriptionProvider,
    session_id: String,
    #[serde(default)]
    method: Option<SubscriptionLoginMethod>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubscriptionAccountInstanceRequest {
    provider: SubscriptionProvider,
    account_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubscriptionAccountLoginRequest {
    provider: SubscriptionProvider,
    account_id: String,
    session_id: String,
    #[serde(default)]
    method: Option<SubscriptionLoginMethod>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct SubscriptionAccountQuotaRequest {
    provider: SubscriptionProvider,
    account_id: String,
    /// Saved API-key configuration on this host; absent retains account-slot
    /// lookup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model_id: Option<String>,
    #[serde(default)]
    force_refresh: bool,
}

/// Desktop `configured_ai_proxy`: the persisted proxy only when enabled.
fn configured_ai_proxy(
) -> Result<Option<openbitfun_core::service::config::types::ProxyConfig>, String> {
    let context = require_context()?;
    block_on(async {
        let global_config: GlobalConfig = context
            .config_service
            .get_config(None)
            .await
            .map_err(|error| format!("Failed to get configuration: {error}"))?;
        Ok(global_config
            .ai
            .proxy
            .enabled
            .then_some(global_config.ai.proxy))
    })?
}

/// Desktop `list_subscription_account_instances` (commands.rs): every signed
/// subscription account instance from the subscription auth store.
fn list_subscription_account_instances(_payload: &Value) -> Result<Value, String> {
    let instances =
        block_on(openbitfun_core::infrastructure::subscription_auth::list_account_instances())?
            .map_err(|error| format!("Failed to list subscription account instances: {error:#}"))?;
    to_json("list_subscription_account_instances", instances)
}

fn start_subscription_login(payload: &Value) -> Result<Value, String> {
    let request: SubscriptionLoginRequest = parse("start_subscription_login", payload)?;
    let proxy_config = configured_ai_proxy()?;
    let options = SubscriptionHttpOptions::new(proxy_config, false);
    drive(
        "start_subscription_login",
        block_on(async move {
            subscription_auth::start_login_with_method_and_options(
                request.provider,
                request.session_id,
                request.method,
                options,
            )
            .await
            .map_err(|error| format!("Failed to start subscription login: {error:#}"))
        }),
    )
}

fn get_subscription_login_status(payload: &Value) -> Result<Value, String> {
    let request: SubscriptionLoginRequest = parse("get_subscription_login_status", payload)?;
    drive(
        "get_subscription_login_status",
        block_on(async move {
            subscription_auth::login_status(request.provider, &request.session_id)
                .await
                .map_err(|error| format!("Failed to get subscription login status: {error:#}"))
        }),
    )
}

fn cancel_subscription_login(payload: &Value) -> Result<Value, String> {
    let request: SubscriptionLoginRequest = parse("cancel_subscription_login", payload)?;
    drive(
        "cancel_subscription_login",
        block_on(async move {
            subscription_auth::cancel_login(request.provider, &request.session_id)
                .await
                .map_err(|error| format!("Failed to cancel subscription login: {error:#}"))
        }),
    )
}

fn logout_subscription_account(payload: &Value) -> Result<Value, String> {
    let request: SubscriptionProviderRequest = parse("logout_subscription_account", payload)?;
    drive(
        "logout_subscription_account",
        block_on(async move {
            subscription_auth::logout(request.provider)
                .await
                .map_err(|error| format!("Failed to logout subscription account: {error:#}"))
        }),
    )
}

fn refresh_subscription_account(payload: &Value) -> Result<Value, String> {
    let request: SubscriptionProviderRequest = parse("refresh_subscription_account", payload)?;
    let proxy_config = configured_ai_proxy()?;
    let options = SubscriptionHttpOptions::new(proxy_config, false);
    drive(
        "refresh_subscription_account",
        block_on(async move {
            subscription_auth::refresh_account_with_options(request.provider, &options)
                .await
                .map_err(|error| format!("Failed to refresh subscription account: {error:#}"))
        }),
    )
}

fn start_subscription_account_login(payload: &Value) -> Result<Value, String> {
    let request: SubscriptionAccountLoginRequest =
        parse("start_subscription_account_login", payload)?;
    let proxy_config = configured_ai_proxy()?;
    let options = SubscriptionHttpOptions::new(proxy_config, false);
    drive(
        "start_subscription_account_login",
        block_on(async move {
            subscription_auth::start_account_login_with_options(
                request.provider,
                request.account_id,
                request.session_id,
                request.method,
                options,
            )
            .await
            .map_err(|error| format!("Failed to start subscription account login: {error:#}"))
        }),
    )
}

fn logout_subscription_account_instance(payload: &Value) -> Result<Value, String> {
    let request: SubscriptionAccountInstanceRequest =
        parse("logout_subscription_account_instance", payload)?;
    drive(
        "logout_subscription_account_instance",
        block_on(async move {
            subscription_auth::logout_account(request.provider, &request.account_id)
                .await
                .map_err(|error| {
                    format!("Failed to logout subscription account instance: {error:#}")
                })
        }),
    )
}

fn refresh_subscription_account_instance(payload: &Value) -> Result<Value, String> {
    let request: SubscriptionAccountInstanceRequest =
        parse("refresh_subscription_account_instance", payload)?;
    let proxy_config = configured_ai_proxy()?;
    let options = SubscriptionHttpOptions::new(proxy_config, false);
    drive(
        "refresh_subscription_account_instance",
        block_on(async move {
            subscription_auth::refresh_account_instance_with_options(
                request.provider,
                &request.account_id,
                &options,
            )
            .await
            .map_err(|error| format!("Failed to refresh subscription account instance: {error:#}"))
        }),
    )
}

fn get_subscription_account_quota(payload: &Value) -> Result<Value, String> {
    let request: SubscriptionAccountQuotaRequest =
        parse("get_subscription_account_quota", payload)?;
    let proxy_config = configured_ai_proxy()?;
    let options = SubscriptionHttpOptions::new(proxy_config, false);
    if let Some(model_id) = request.model_id.as_ref() {
        use openbitfun_core::infrastructure::subscription_auth::{
            opencode_quota, SubscriptionProvider,
        };
        use openbitfun_core::service::config::types::AuthConfig;
        let context = require_context()?;
        if request.provider != SubscriptionProvider::Opencode
            || request.account_id != format!("model:{model_id}")
        {
            return Err("Invalid model quota binding".into());
        }
        let model = block_on(context.config_service.get_ai_models())?
            .map_err(|_| "Could not read model configuration")?
            .into_iter()
            .find(|model| model.id == *model_id)
            .ok_or("Model configuration is unavailable")?;
        if !matches!(model.auth, AuthConfig::ApiKey) {
            return Err("OpenCode Go allowance requires API-key authentication".into());
        }
        if model.custom_headers.as_ref().is_some_and(|headers| {
            (!headers.is_empty() && model.custom_headers_mode.as_deref() == Some("replace"))
                || headers.keys().any(|name| {
                    name.eq_ignore_ascii_case("authorization")
                        || name.eq_ignore_ascii_case("x-api-key")
                })
        }) {
            return to_json(
                "get_subscription_account_quota",
                opencode_quota::unavailable(&request.account_id, "opencode_custom_auth"),
            );
        }
        let observation = block_on(opencode_quota::read_api_key_quota(
            &model.base_url,
            &model.api_key,
            &request.account_id,
            &options,
        ))?
        .map_err(|_| "Could not read OpenCode allowance")?;
        let current = block_on(context.config_service.get_ai_models())?
            .map_err(|_| "Could not revalidate model configuration")?;
        if !current.iter().any(|entry| {
            entry.id == model.id
                && entry.api_key == model.api_key
                && entry.base_url == model.base_url
                && entry.auth == model.auth
                && entry.custom_headers == model.custom_headers
                && entry.custom_headers_mode == model.custom_headers_mode
        }) {
            return Err(
                "Model authorization changed while querying allowance; refresh again".into(),
            );
        }
        return to_json("get_subscription_account_quota", observation);
    }
    drive(
        "get_subscription_account_quota",
        block_on(async move {
            subscription_auth::read_account_quota_with_options(
                request.provider,
                &request.account_id,
                request.force_refresh,
                &options,
            )
            .await
            .map_err(|error| format!("Failed to read subscription account quota: {error:#}"))
        }),
    )
}

// ---------------------------------------------------------------------------
// companion pets
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeleteAgentCompanionPetPackageRequest {
    package_path: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoadAgentCompanionPetSpritesheetRequest {
    spritesheet_path: String,
}

/// Upper bound for a single pet spritesheet (desktop parity).
const MAX_AGENT_COMPANION_SPRITESHEET_BYTES: u64 = 16 * 1024 * 1024;

/// Desktop `companion_user_packages_dir`: the managed directory every user pet
/// package is imported into.
fn companion_user_packages_dir() -> Result<PathBuf, String> {
    Ok(require_context()?
        .workspace_service
        .path_manager()
        .user_data_dir()
        .join("agent-companions"))
}

fn load_agent_companion_pet_spritesheet(payload: &Value) -> Result<Value, String> {
    let request: LoadAgentCompanionPetSpritesheetRequest =
        parse("load_agent_companion_pet_spritesheet", payload)?;
    let packages_root = companion_user_packages_dir()?;
    let spritesheet_path = request.spritesheet_path;
    let bytes = block_on(tokio::task::spawn_blocking(move || {
        read_agent_companion_pet_spritesheet(&packages_root, Path::new(&spritesheet_path))
    }))?
    .map_err(|error| error.to_string())?;
    // The Tauri host answers raw IPC bytes; this host's invoke channel is JSON,
    // so the array of byte values is the projection the page's
    // `new Uint8Array(response)` already accepts.
    to_json("load_agent_companion_pet_spritesheet", bytes)
}

fn read_agent_companion_pet_spritesheet(
    packages_root: &Path,
    spritesheet_path: &Path,
) -> Result<Vec<u8>, String> {
    let root = packages_root.canonicalize().map_err(|error| {
        format!(
            "Companion pet directory is unavailable ({}): {}",
            packages_root.display(),
            error
        )
    })?;
    let requested = spritesheet_path.canonicalize().map_err(|error| {
        format!(
            "Failed to resolve {}: {}",
            spritesheet_path.display(),
            error
        )
    })?;
    if !requested.starts_with(&root) {
        return Err(format!(
            "Refused to read {} outside the companion pet directory",
            spritesheet_path.display()
        ));
    }
    let metadata = std::fs::metadata(&requested)
        .map_err(|error| format!("Failed to read {}: {}", requested.display(), error))?;
    if !metadata.is_file() {
        return Err(format!(
            "Not a companion pet spritesheet file: {}",
            requested.display()
        ));
    }
    if metadata.len() > MAX_AGENT_COMPANION_SPRITESHEET_BYTES {
        return Err(format!(
            "Companion pet spritesheet is too large: {} bytes",
            metadata.len()
        ));
    }
    std::fs::read(&requested)
        .map_err(|error| format!("Failed to read {}: {}", requested.display(), error))
}

fn delete_agent_companion_pet_package(payload: &Value) -> Result<Value, String> {
    let request: DeleteAgentCompanionPetPackageRequest =
        parse("delete_agent_companion_pet_package", payload)?;
    let root = companion_user_packages_dir()?;
    if !root.exists() {
        return Err("Agent companion packages directory does not exist".to_string());
    }
    let root = root
        .canonicalize()
        .map_err(|e| format!("Failed to resolve Agent companion packages root: {}", e))?;

    let candidate = PathBuf::from(&request.package_path);
    let resolved = candidate
        .canonicalize()
        .map_err(|e| format!("Pet package path not found: {}", e))?;

    if resolved.parent() != Some(root.as_path()) {
        return Err(
            "Refusing to delete path outside imported Agent companion packages".to_string(),
        );
    }
    if !resolved.is_dir() {
        return Err("Pet package is not a directory".to_string());
    }

    std::fs::remove_dir_all(&resolved)
        .map_err(|e| format!("Failed to delete pet package: {}", e))?;

    tracing::info!(
        target: "web_host",
        "Deleted Agent companion pet package at {}",
        resolved.display()
    );
    Ok(Value::Null)
}

// ---------------------------------------------------------------------------
// chat client
// ---------------------------------------------------------------------------

fn test_ai_connection(_payload: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let connected = block_on(async { context.parity.ai_client.read().await.is_some() })?;
    to_json("test_ai_connection", connected)
}

fn initialize_ai(_payload: &Value) -> Result<Value, String> {
    let context = require_context()?;
    let message = block_on(async {
        let global_config: GlobalConfig = context
            .config_service
            .get_config(None)
            .await
            .map_err(|error| format!("Failed to get configuration: {error}"))?;
        let primary_model_id =
            global_config
                .ai
                .default_models
                .primary
                .clone()
                .ok_or_else(|| {
                    "Primary model not configured, please configure it in settings".to_string()
                })?;
        let model_config = global_config
            .ai
            .models
            .iter()
            .find(|m| m.id == primary_model_id)
            .ok_or_else(|| format!("Primary model '{primary_model_id}' does not exist"))?;
        let ai_client =
            openbitfun_product_commands::commands::ai_models::create_transient_ai_client_for_config(
                &context.config_service,
                model_config.clone(),
            )
            .await?;

        {
            let mut ai_client_guard = context.parity.ai_client.write().await;
            *ai_client_guard = Some(ai_client);
        }

        tracing::info!(
            target: "web_host",
            "AI client initialized: model={}",
            model_config.name
        );
        Ok::<String, String>(format!(
            "AI client initialized successfully: {}",
            model_config.name
        ))
    })??;
    to_json("initialize_ai", message)
}

// ---------------------------------------------------------------------------
// model pools
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveModelPoolRequest {
    pool: openbitfun_core::service::config::model_pool_store::ModelPoolDefinition,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelPoolRequest {
    pool_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionModelTargetRequest {
    session_id: String,
    #[serde(default)]
    selection: Option<openbitfun_core_types::model_pool::ModelSelection>,
    #[serde(default)]
    workspace_id: Option<String>,
    #[serde(default)]
    workspace_path: Option<String>,
    #[serde(default)]
    remote_connection_id: Option<String>,
    #[serde(default)]
    remote_ssh_host: Option<String>,
    #[serde(default)]
    include_internal: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RetryModelPoolMemberRequest {
    model_id: String,
}

fn save_model_pool(payload: &Value) -> Result<Value, String> {
    let request: SaveModelPoolRequest = parse("save_model_pool", payload)?;
    drive(
        "save_model_pool",
        block_on(async move {
            let service = openbitfun_core::service::config::get_global_config_service()
                .await
                .map_err(|error| error.to_string())?;
            service
                .model_pool_store()
                .await
                .save(request.pool)
                .await
                .map_err(|error| error.to_string())
        }),
    )
}

fn delete_model_pool(payload: &Value) -> Result<Value, String> {
    let request: ModelPoolRequest = parse("delete_model_pool", payload)?;
    drive(
        "delete_model_pool",
        block_on(async move {
            let service = openbitfun_core::service::config::get_global_config_service()
                .await
                .map_err(|error| error.to_string())?;
            service
                .model_pool_store()
                .await
                .delete(&request.pool_id)
                .await
                .map_err(|error| error.to_string())
        }),
    )
}

fn get_model_pool_status(payload: &Value) -> Result<Value, String> {
    let request: ModelPoolRequest = parse("get_model_pool_status", payload)?;
    let context = require_context()?;
    drive(
        "get_model_pool_status",
        block_on(async move {
            context
                .runtime
                .coordinator()
                .model_pool_statuses(&request.pool_id)
                .await
                .map_err(|error| error.to_string())
        }),
    )
}

fn retry_model_pool_member(payload: &Value) -> Result<Value, String> {
    let request: RetryModelPoolMemberRequest = parse("retry_model_pool_member", payload)?;
    let context = require_context()?;
    drive(
        "retry_model_pool_member",
        block_on(async move {
            context
                .runtime
                .coordinator()
                .retry_model_pool_member(&request.model_id)
                .await
                .map_err(|error| error.to_string())
        }),
    )
}

fn update_session_model_target(payload: &Value) -> Result<Value, String> {
    let request: SessionModelTargetRequest = parse("update_session_model_target", payload)?;
    let runtime = require_context()?.runtime.clone();
    drive(
        "update_session_model_target",
        block_on(async move {
            openbitfun_core_types::validate_session_id(&request.session_id)?;
            ensure_session_loaded_for_selector_update(
                &runtime,
                &request.session_id,
                request.workspace_id,
                request.workspace_path,
                request.remote_connection_id,
                request.remote_ssh_host,
                request.include_internal,
            )
            .await?;
            let selection = request
                .selection
                .ok_or_else(|| "selection is required".to_string())?;
            runtime
                .agent_runtime()
                .update_session_model_target(&request.session_id, selection)
                .await
                .map_err(|error| error.into_message())
        }),
    )
}

/// Desktop `ensure_session_loaded_for_selector_update` (agentic_api.rs): an
/// ID-first restore only when the request names a workspace, with the
/// selector-update context kept on the failure.
async fn ensure_session_loaded_for_selector_update(
    runtime: &DesktopRuntimeContext,
    session_id: &str,
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    remote_connection_id: Option<String>,
    remote_ssh_host: Option<String>,
    include_internal: bool,
) -> Result<(), String> {
    let workspace_id = workspace_id
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty());
    let workspace_path = workspace_path
        .map(|path| path.trim().to_string())
        .filter(|path| !path.is_empty());
    if workspace_id.is_none() && workspace_path.is_none() {
        return Ok(());
    }
    runtime
        .session_application()
        .ensure_session_loaded(
            DesktopSessionScopeRequest {
                workspace_id,
                workspace_path: workspace_path.unwrap_or_default(),
                remote_connection_id,
                remote_ssh_host,
            },
            session_id,
            include_internal,
        )
        .await
        .map_err(selector_update_restore_error)?;
    Ok(())
}

/// Keeps a Session restore failure readable without burying its stable code
/// (desktop parity: `session_in_use` / `outcome_unknown` prefixes are parsed by
/// the page).
fn selector_update_restore_error(error: DesktopSessionApplicationError) -> String {
    let carries_stable_code = matches!(
        error,
        DesktopSessionApplicationError::SessionInUse(_)
            | DesktopSessionApplicationError::OutcomeUnknown(_)
    );
    let message = error.to_string();
    if carries_stable_code {
        return message;
    }
    format!("Failed to restore session before selector update: {message}")
}

// ---------------------------------------------------------------------------
// review platform
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewPlatformWorkspaceSnapshotRequest {
    /// Owning workspace ID; authoritative for local/remote Git routing.
    #[serde(default)]
    workspace_id: Option<String>,
    repository_path: String,
    remote_id: Option<String>,
    page: Option<u32>,
    per_page: Option<u32>,
    #[serde(default)]
    state: ReviewPlatformListState,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewPlatformWorkspaceContextRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    repository_path: String,
    remote_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewPlatformPullRequestDetailRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    repository_path: String,
    remote_id: String,
    pull_request_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewPlatformPullRequestDetailPageRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    repository_path: String,
    remote_id: String,
    pull_request_id: String,
    section: ReviewPlatformDetailSection,
    page: Option<u32>,
    per_page: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewPlatformPullRequestCiLogRequest {
    #[serde(default)]
    workspace_id: Option<String>,
    repository_path: String,
    remote_id: String,
    pull_request_id: String,
    ci_item_id: String,
    ci_item_name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewPlatformUpdateAuthTokenRequest {
    platform: ReviewPlatformKind,
    host: String,
    token: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewPlatformClearAuthTokenRequest {
    platform: ReviewPlatformKind,
    host: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewPlatformIssueRequest {
    platform: ReviewPlatformKind,
    host: String,
    project_path: String,
    issue_id: String,
    page: Option<u32>,
    per_page: Option<u32>,
    #[serde(default)]
    workspace_id: Option<String>,
    repository_path: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewPlatformPullRequestIdentityRequest {
    platform: ReviewPlatformKind,
    host: String,
    project_path: String,
    pull_request_id: String,
    #[serde(default)]
    workspace_id: Option<String>,
    repository_path: Option<String>,
}

fn review_repository(
    workspace_id: &Option<String>,
    repository_path: &str,
) -> ReviewRepositoryLocator {
    ReviewRepositoryLocator::new(workspace_id.clone(), repository_path)
}

fn optional_review_repository(
    workspace_id: &Option<String>,
    repository_path: Option<&str>,
) -> Option<ReviewRepositoryLocator> {
    repository_path.map(|path| ReviewRepositoryLocator::new(workspace_id.clone(), path))
}

fn review_platform_get_workspace_snapshot(payload: &Value) -> Result<Value, String> {
    let request: ReviewPlatformWorkspaceSnapshotRequest =
        parse("review_platform_get_workspace_snapshot", payload)?;
    let repository = review_repository(&request.workspace_id, &request.repository_path);
    drive(
        "review_platform_get_workspace_snapshot",
        block_on(async move {
            ReviewPlatformService::workspace_snapshot_with_state(
                &repository,
                request.remote_id.as_deref(),
                request.page,
                request.per_page,
                request.state,
            )
            .await
            .map_err(|error| {
                tracing::error!(
                    target: "web_host",
                    "Failed to get review platform workspace snapshot: path={}, remote_id={:?}, error={}",
                    request.repository_path,
                    request.remote_id,
                    error
                );
                review_platform_ui_error(&error)
            })
        }),
    )
}

fn review_platform_get_workspace_context(payload: &Value) -> Result<Value, String> {
    let request: ReviewPlatformWorkspaceContextRequest =
        parse("review_platform_get_workspace_context", payload)?;
    let repository = review_repository(&request.workspace_id, &request.repository_path);
    drive(
        "review_platform_get_workspace_context",
        block_on(async move {
            ReviewPlatformService::workspace_context(&repository, request.remote_id.as_deref())
                .await
                .map_err(|error| {
                    tracing::error!(
                        target: "web_host",
                        "Failed to get review platform workspace context: path={}, remote_id={:?}, error={}",
                        request.repository_path,
                        request.remote_id,
                        error
                    );
                    review_platform_ui_error(&error)
                })
        }),
    )
}

fn review_platform_get_pull_request_detail(payload: &Value) -> Result<Value, String> {
    let request: ReviewPlatformPullRequestDetailRequest =
        parse("review_platform_get_pull_request_detail", payload)?;
    let repository = review_repository(&request.workspace_id, &request.repository_path);
    drive(
        "review_platform_get_pull_request_detail",
        block_on(async move {
            ReviewPlatformService::pull_request_detail(
                &repository,
                &request.remote_id,
                &request.pull_request_id,
            )
            .await
            .map_err(|error| {
                tracing::error!(
                    target: "web_host",
                    "Failed to get review platform pull request detail: path={}, remote_id={}, pull_request_id={}, error={}",
                    request.repository_path,
                    request.remote_id,
                    request.pull_request_id,
                    error
                );
                review_platform_ui_error(&error)
            })
        }),
    )
}

fn review_platform_get_pull_request_review_target(payload: &Value) -> Result<Value, String> {
    let request: ReviewPlatformPullRequestDetailRequest =
        parse("review_platform_get_pull_request_review_target", payload)?;
    let repository = review_repository(&request.workspace_id, &request.repository_path);
    drive(
        "review_platform_get_pull_request_review_target",
        block_on(async move {
            ReviewPlatformService::pull_request_review_target(
                &repository,
                &request.remote_id,
                &request.pull_request_id,
            )
            .await
            .map_err(|error| {
                tracing::error!(
                    target: "web_host",
                    "Failed to prepare review platform pull request target: path={}, remote_id={}, pull_request_id={}, error={}",
                    request.repository_path,
                    request.remote_id,
                    request.pull_request_id,
                    error
                );
                review_platform_ui_error(&error)
            })
        }),
    )
}

fn review_platform_get_issue(payload: &Value) -> Result<Value, String> {
    let request: ReviewPlatformIssueRequest = parse("review_platform_get_issue", payload)?;
    let repository =
        optional_review_repository(&request.workspace_id, request.repository_path.as_deref());
    drive(
        "review_platform_get_issue",
        block_on(async move {
            ReviewPlatformService::issue(
                request.platform,
                &request.host,
                &request.project_path,
                &request.issue_id,
                request.page,
                request.per_page,
                repository.as_ref(),
            )
            .await
            .map_err(|error| {
                let safe_error = safe_review_platform_error(&error);
                tracing::error!(
                    target: "web_host",
                    "Failed to get review platform Issue: platform={:?}, host={}, project_path={}, issue_id={}, error={}",
                    request.platform,
                    request.host,
                    request.project_path,
                    request.issue_id,
                    safe_error
                );
                review_platform_ui_error(&error)
            })
        }),
    )
}

fn review_platform_get_pull_request_review_target_by_identity(
    payload: &Value,
) -> Result<Value, String> {
    let request: ReviewPlatformPullRequestIdentityRequest = parse(
        "review_platform_get_pull_request_review_target_by_identity",
        payload,
    )?;
    let repository =
        optional_review_repository(&request.workspace_id, request.repository_path.as_deref());
    drive(
        "review_platform_get_pull_request_review_target_by_identity",
        block_on(async move {
            ReviewPlatformService::pull_request_review_target_by_identity(
                request.platform,
                &request.host,
                &request.project_path,
                &request.pull_request_id,
                repository.as_ref(),
            )
            .await
            .map_err(|error| {
                let safe_error = safe_review_platform_error(&error);
                tracing::error!(
                    target: "web_host",
                    "Failed to prepare review platform pull request target by identity: platform={:?}, host={}, project_path={}, pull_request_id={}, error={}",
                    request.platform,
                    request.host,
                    request.project_path,
                    request.pull_request_id,
                    safe_error
                );
                review_platform_ui_error(&error)
            })
        }),
    )
}

fn review_platform_get_pull_request_detail_page(payload: &Value) -> Result<Value, String> {
    let request: ReviewPlatformPullRequestDetailPageRequest =
        parse("review_platform_get_pull_request_detail_page", payload)?;
    let repository = review_repository(&request.workspace_id, &request.repository_path);
    drive(
        "review_platform_get_pull_request_detail_page",
        block_on(async move {
            ReviewPlatformService::pull_request_detail_page(
                &repository,
                &request.remote_id,
                &request.pull_request_id,
                request.section,
                request.page,
                request.per_page,
            )
            .await
            .map_err(|error| {
                tracing::error!(
                    target: "web_host",
                    "Failed to get review platform pull request detail page: path={}, remote_id={}, pull_request_id={}, section={:?}, page={:?}, per_page={:?}, error={}",
                    request.repository_path,
                    request.remote_id,
                    request.pull_request_id,
                    request.section,
                    request.page,
                    request.per_page,
                    error
                );
                review_platform_ui_error(&error)
            })
        }),
    )
}

fn review_platform_get_pull_request_ci_log(payload: &Value) -> Result<Value, String> {
    let request: ReviewPlatformPullRequestCiLogRequest =
        parse("review_platform_get_pull_request_ci_log", payload)?;
    let repository = review_repository(&request.workspace_id, &request.repository_path);
    drive(
        "review_platform_get_pull_request_ci_log",
        block_on(async move {
            ReviewPlatformService::pull_request_ci_log(
                &repository,
                &request.remote_id,
                &request.pull_request_id,
                &request.ci_item_id,
                &request.ci_item_name,
            )
            .await
            .map_err(|error| {
                tracing::error!(
                    target: "web_host",
                    "Failed to get review platform CI log: path={}, remote_id={}, pull_request_id={}, ci_item_id={}, error={}",
                    request.repository_path,
                    request.remote_id,
                    request.pull_request_id,
                    request.ci_item_id,
                    error
                );
                review_platform_ui_error(&error)
            })
        }),
    )
}

fn review_platform_update_auth_token(payload: &Value) -> Result<Value, String> {
    let request: ReviewPlatformUpdateAuthTokenRequest =
        parse("review_platform_update_auth_token", payload)?;
    drive(
        "review_platform_update_auth_token",
        block_on(async move {
            ReviewPlatformService::update_auth_token(
                request.platform,
                &request.host,
                &request.token,
            )
            .await
            .map_err(|error| {
                tracing::error!(
                    target: "web_host",
                    "Failed to update review platform auth token: platform={:?}, host={}, error={}",
                    request.platform,
                    request.host,
                    error
                );
                review_platform_ui_error(&error)
            })
        }),
    )
}

fn review_platform_clear_auth_token(payload: &Value) -> Result<Value, String> {
    let request: ReviewPlatformClearAuthTokenRequest =
        parse("review_platform_clear_auth_token", payload)?;
    drive(
        "review_platform_clear_auth_token",
        block_on(async move {
            ReviewPlatformService::clear_auth_token(request.platform, &request.host)
                .await
                .map_err(|error| {
                    tracing::error!(
                        target: "web_host",
                        "Failed to clear review platform auth token: platform={:?}, host={}, error={}",
                        request.platform,
                        request.host,
                        error
                    );
                    review_platform_ui_error(&error)
                })
        }),
    )
}

/// Desktop `review_platform_ui_error`: the page parses the stable code after
/// `review_platform_error:`, and repository trust failures keep their own
/// `git_repository_untrusted: <path>` message.
fn review_platform_ui_error(error: &ReviewPlatformError) -> String {
    let code = match error {
        ReviewPlatformError::RepositoryUntrusted {
            repository_path, ..
        } => {
            return untrusted_repository_error_message(repository_path);
        }
        ReviewPlatformError::GitUnavailable => return error.to_string(),
        ReviewPlatformError::InvalidRepository(_) => "invalidRepository",
        ReviewPlatformError::RemoteNotFound(_) => "remoteNotFound",
        ReviewPlatformError::UnsupportedPlatform(_) => "unsupportedPlatform",
        ReviewPlatformError::Api(_) => "providerFailed",
        ReviewPlatformError::Http { status: 401, .. } => "authenticationRequired",
        ReviewPlatformError::Http { status: 403, .. } => "permissionDenied",
        ReviewPlatformError::Http { status: 404, .. } => "notFound",
        ReviewPlatformError::Http { .. } => "providerFailed",
        ReviewPlatformError::Network(_) => "networkFailed",
        ReviewPlatformError::Parse(_) => "invalidResponse",
        ReviewPlatformError::StaleTarget(_) => "staleTarget",
        ReviewPlatformError::EvidenceTooLarge { .. } => "evidenceTooLarge",
        ReviewPlatformError::TargetIsPullRequest { .. } => "targetIsPullRequest",
    };
    format!(
        "review_platform_error:{code}: {}",
        safe_review_platform_error(error)
    )
}

fn safe_review_platform_error(error: &ReviewPlatformError) -> String {
    match error {
        ReviewPlatformError::Http { status, .. } => format!("provider returned HTTP {status}"),
        ReviewPlatformError::Network(_) => "provider network request failed".to_string(),
        ReviewPlatformError::Parse(_) => "provider response could not be parsed".to_string(),
        ReviewPlatformError::StaleTarget(_) => {
            "provider target changed during evidence acquisition".to_string()
        }
        ReviewPlatformError::EvidenceTooLarge { .. } => {
            "provider evidence exceeded the allowed size".to_string()
        }
        ReviewPlatformError::TargetIsPullRequest { .. } => {
            "requested Issue is a pull request".to_string()
        }
        ReviewPlatformError::GitUnavailable => "Git is unavailable".to_string(),
        ReviewPlatformError::InvalidRepository(_) => "invalid repository".to_string(),
        ReviewPlatformError::RepositoryUntrusted { .. } => {
            "repository ownership is not trusted".to_string()
        }
        ReviewPlatformError::RemoteNotFound(_) => "provider remote was not found".to_string(),
        ReviewPlatformError::UnsupportedPlatform(_) => "unsupported provider".to_string(),
        ReviewPlatformError::Api(_) => "provider request was rejected".to_string(),
    }
}

// ---------------------------------------------------------------------------
// published pages
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct PageSlugRequest {
    slug: String,
    generation: String,
}

#[derive(Debug, Deserialize)]
struct PageUpdateRequest {
    slug: String,
    generation: String,
    visibility: Option<String>,
    title: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PageDeployRequest {
    slug: String,
    generation: String,
    version_id: String,
}

#[derive(Debug, Deserialize)]
struct PageDeleteVersionRequest {
    slug: String,
    generation: String,
    version_id: String,
}

#[derive(Debug, Deserialize)]
struct PageOpenRequest {
    slug: String,
    generation: String,
    version_id: Option<String>,
}

fn ensure_page_account_is_current(generation: u64) -> Result<(), String> {
    if host_runtime::account_context_is_current(generation) {
        Ok(())
    } else {
        Err("Account changed while the Page operation was in progress; retry for the current account"
            .to_string())
    }
}

fn page_list(_payload: &Value) -> Result<Value, String> {
    drive(
        "page_list",
        block_on(async {
            let generation = host_runtime::account_context_generation();
            let (session, relay_url) =
                host_runtime::read_account_context_for_generation(generation).await?;
            let result = list_pages_from_relay(&relay_url, &session.token).await;
            ensure_page_account_is_current(generation)?;
            result.map_err(|error| error.to_string())
        }),
    )
}

fn page_list_versions(payload: &Value) -> Result<Value, String> {
    let request: PageSlugRequest = parse("page_list_versions", payload)?;
    drive(
        "page_list_versions",
        block_on(async move {
            let generation = host_runtime::account_context_generation();
            let (session, relay_url) =
                host_runtime::read_account_context_for_generation(generation).await?;
            let result = list_page_versions_from_relay(
                &relay_url,
                &session.token,
                &request.slug,
                &request.generation,
            )
            .await;
            ensure_page_account_is_current(generation)?;
            result.map_err(|error| error.to_string())
        }),
    )
}

fn page_create_open_link(payload: &Value) -> Result<Value, String> {
    let request: PageOpenRequest = parse("page_create_open_link", payload)?;
    drive(
        "page_create_open_link",
        block_on(async move {
            let generation = host_runtime::account_context_generation();
            let (session, relay_url) =
                host_runtime::read_account_context_for_generation(generation).await?;
            let result = create_page_open_link_on_relay(
                &relay_url,
                &session.token,
                &request.slug,
                request.version_id.as_deref(),
                &request.generation,
            )
            .await;
            ensure_page_account_is_current(generation)?;
            result.map_err(|error| error.to_string())
        }),
    )
}

fn page_deploy(payload: &Value) -> Result<Value, String> {
    let request: PageDeployRequest = parse("page_deploy", payload)?;
    drive(
        "page_deploy",
        block_on(async move {
            let generation = host_runtime::account_context_generation();
            let (session, relay_url) =
                host_runtime::read_account_context_for_generation(generation).await?;
            let result = deploy_page_version_on_relay(
                &relay_url,
                &session.token,
                &request.slug,
                &request.version_id,
                &request.generation,
            )
            .await;
            ensure_page_account_is_current(generation)?;
            result.map_err(|error| error.to_string())
        }),
    )
}

fn page_update(payload: &Value) -> Result<Value, String> {
    let request: PageUpdateRequest = parse("page_update", payload)?;
    drive(
        "page_update",
        block_on(async move {
            let generation = host_runtime::account_context_generation();
            let (session, relay_url) =
                host_runtime::read_account_context_for_generation(generation).await?;
            let result = update_page_on_relay(
                &relay_url,
                &session.token,
                &request.slug,
                &request.generation,
                request.visibility.as_deref(),
                request.title.as_deref(),
            )
            .await;
            ensure_page_account_is_current(generation)?;
            result.map_err(|error| error.to_string())
        }),
    )
}

fn page_delete_version(payload: &Value) -> Result<Value, String> {
    let request: PageDeleteVersionRequest = parse("page_delete_version", payload)?;
    drive(
        "page_delete_version",
        block_on(async move {
            let generation = host_runtime::account_context_generation();
            let (session, relay_url) =
                host_runtime::read_account_context_for_generation(generation).await?;
            let result = delete_page_version_on_relay(
                &relay_url,
                &session.token,
                &request.slug,
                &request.version_id,
                &request.generation,
            )
            .await;
            ensure_page_account_is_current(generation)?;
            result.map_err(|error| error.to_string())
        }),
    )
}

fn page_unpublish(payload: &Value) -> Result<Value, String> {
    let request: PageSlugRequest = parse("page_unpublish", payload)?;
    drive(
        "page_unpublish",
        block_on(async move {
            let generation = host_runtime::account_context_generation();
            let (session, relay_url) =
                host_runtime::read_account_context_for_generation(generation).await?;
            let result = unpublish_page_from_relay(
                &relay_url,
                &session.token,
                &request.slug,
                &request.generation,
            )
            .await;
            ensure_page_account_is_current(generation)?;
            result.map_err(|error| error.to_string())
        }),
    )
}

fn page_delete(payload: &Value) -> Result<Value, String> {
    let request: PageSlugRequest = parse("page_delete", payload)?;
    drive(
        "page_delete",
        block_on(async move {
            let generation = host_runtime::account_context_generation();
            let (session, relay_url) =
                host_runtime::read_account_context_for_generation(generation).await?;
            let result = delete_page_from_relay(
                &relay_url,
                &session.token,
                &request.slug,
                &request.generation,
            )
            .await;
            ensure_page_account_is_current(generation)?;
            result.map_err(|error| error.to_string())
        }),
    )
}

// ---------------------------------------------------------------------------
// companion pet packages (desktop commands.rs)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListAgentCompanionPetsRequest {
    #[serde(default)]
    include_external: bool,
    #[serde(default)]
    builtin_import_version: Option<u32>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ListAgentCompanionPetsResponse {
    pets: Vec<PetPackage>,
    import_operations_version: u32,
    builtin_import_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    external: Option<PetCatalog>,
}

fn scan_pet_package_dirs(root: &Path, source: &str) -> Vec<PetPackage> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut pets = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_name().to_string_lossy().starts_with('.')
            || !entry.file_type().is_ok_and(|kind| kind.is_dir())
            || !path.join("pet.json").is_file()
        {
            continue;
        }
        match pet_package_dto_from_dir(&path, source) {
            Ok(dto) => pets.push(dto),
            Err(error) => {
                tracing::warn!(
                    target: "web_host",
                    "Skipping invalid Agent companion pet package: {error}"
                );
            }
        }
    }
    pets.sort_by(|a, b| {
        a.display_name
            .to_lowercase()
            .cmp(&b.display_name.to_lowercase())
    });
    pets
}

fn pet_package_dto_from_dir(dir: &Path, source: &str) -> Result<PetPackage, String> {
    let pet_json_path = dir.join("pet.json");
    let pet_json = std::fs::read(&pet_json_path)
        .map_err(|error| format!("Failed to read {}: {}", pet_json_path.display(), error))?;
    let (manifest, spritesheet_rel_path) = load_pet_manifest_from_bytes(&pet_json)?;
    let raw_id = manifest
        .get("id")
        .and_then(|value| value.as_str())
        .unwrap_or_else(|| {
            dir.file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("pet")
        });
    let display_name = manifest
        .get("displayName")
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(raw_id)
        .trim()
        .to_string();
    let description = manifest
        .get("description")
        .and_then(|value| value.as_str())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let spritesheet_path = dir.join(&spritesheet_rel_path);
    if !spritesheet_path.is_file() {
        return Err(format!(
            "Spritesheet not found: {}",
            spritesheet_path.display()
        ));
    }
    let spritesheet_file_name = spritesheet_rel_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("spritesheet.webp");
    Ok(PetPackage {
        id: sanitize_pet_id(raw_id),
        display_name,
        description,
        source: source.to_string(),
        package_path: dir.to_string_lossy().to_string(),
        spritesheet_path: spritesheet_path.to_string_lossy().to_string(),
        spritesheet_mime_type: spritesheet_mime_type(spritesheet_file_name).to_string(),
        sprite_version_number: pet_sprite_version(&manifest)?,
    })
}

fn sanitize_pet_id(id: &str) -> String {
    let sanitized: String = id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = sanitized.trim_matches('-');
    if trimmed.is_empty() {
        "custom-pet".to_string()
    } else {
        trimmed.to_string()
    }
}

fn spritesheet_mime_type(file_name: &str) -> &'static str {
    match Path::new(file_name)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        _ => "image/webp",
    }
}

fn load_pet_manifest_from_bytes(bytes: &[u8]) -> Result<(Value, PathBuf), String> {
    let manifest: Value = serde_json::from_slice(bytes)
        .map_err(|error| format!("Failed to parse pet.json: {error}"))?;
    pet_sprite_version(&manifest)?;
    let spritesheet_path = manifest
        .get("spritesheetPath")
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| "pet.json is missing spritesheetPath".to_string())?
        .to_string();
    Ok((manifest, PathBuf::from(spritesheet_path)))
}

fn pet_sprite_version(manifest: &Value) -> Result<u32, String> {
    match manifest.get("spriteVersionNumber") {
        None => Ok(1),
        Some(value) => match value.as_u64() {
            Some(1) => Ok(1),
            Some(2) => Ok(2),
            _ => Err(format!("Unsupported pet spriteVersionNumber: {value}")),
        },
    }
}

async fn list_agent_companion_pets_impl() -> Result<ListAgentCompanionPetsResponse, String> {
    let pets = scan_pet_package_dirs(&companion_user_packages_dir()?, "user");
    Ok(ListAgentCompanionPetsResponse {
        pets,
        import_operations_version: 1,
        builtin_import_version: 1,
        external: None,
    })
}

fn list_agent_companion_pets(args: &Value) -> Result<Value, String> {
    // The page sends no argument at all or `{request: {...}}`; a null request
    // means "defaults", like the desktop's `Option<..>` Tauri argument.
    let request: Option<ListAgentCompanionPetsRequest> = match args.get("request") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            serde_json::from_value(value.clone())
                .map_err(|error| format!("list_agent_companion_pets: invalid request: {error}"))?,
        ),
    };
    let include_builtins = request
        .as_ref()
        .is_some_and(|r| r.builtin_import_version == Some(1));
    let mut response = block_on(list_agent_companion_pets_impl())??;
    if request.is_some_and(|r| r.include_external) {
        let source_root = openbitfun_core::external_sources::external_pet_source_root("codex")
            .ok_or("Pet source is unavailable")?;
        let installed_root = companion_user_packages_dir()?;
        response.external = Some(
            block_on(tokio::task::spawn_blocking(move || {
                let mut catalog = pet_packages::catalog(&source_root, &installed_root);
                if !include_builtins {
                    return catalog;
                }
                let bundled =
                    openbitfun_core::external_sources::external_builtin_pet_sources("codex", None);
                catalog.diagnostics.extend(bundled.diagnostics);
                for source in bundled.pets {
                    let identity = format!("codex:builtin:{}", source.id);
                    match pet_packages::candidate_from_bytes(
                        &installed_root,
                        &identity,
                        &source.archive_path,
                        &source.manifest,
                        source.image,
                    ) {
                        Ok(mut candidate) => {
                            candidate.builtin_id = Some(source.id);
                            catalog.candidates.push(candidate);
                        }
                        Err(error) => catalog
                            .diagnostics
                            .push(format!("Codex built-in pet {}: {error}", source.id)),
                    }
                }
                catalog
            }))?
            .map_err(|error| error.to_string())?,
        );
    }
    to_json("list_agent_companion_pets", response)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImportAgentCompanionPetPackageRequest {
    path: String,
    #[serde(default)]
    expected_fingerprint: Option<String>,
    #[serde(default)]
    builtin_id: Option<String>,
}

fn import_agent_companion_pet_package(payload: &Value) -> Result<Value, String> {
    let request: ImportAgentCompanionPetPackageRequest =
        parse("import_agent_companion_pet_package", payload)?;
    let root = companion_user_packages_dir()?;
    let pet = block_on(tokio::task::spawn_blocking(move || {
        import_pet_request(&root, request)
    }))?
    .map_err(|error| error.to_string())??;
    to_json("import_agent_companion_pet_package", pet)
}

fn import_pet_request(
    root: &Path,
    request: ImportAgentCompanionPetPackageRequest,
) -> Result<PetPackage, String> {
    if let Some(id) = request.builtin_id {
        let expected = request
            .expected_fingerprint
            .as_deref()
            .ok_or("Built-in pet import requires a reviewed fingerprint")?;
        let mut catalog =
            openbitfun_core::external_sources::external_builtin_pet_sources("codex", Some(&id));
        let source = catalog.pets.pop().ok_or_else(|| {
            if catalog.diagnostics.is_empty() {
                "Built-in pet is unavailable".to_string()
            } else {
                catalog.diagnostics.join("; ")
            }
        })?;
        return pet_packages::import_bytes(
            root,
            &format!("codex:builtin:{id}"),
            &source.manifest,
            source.image,
            expected,
        );
    }
    pet_packages::import(
        root,
        Path::new(&request.path),
        request.expected_fingerprint.as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_table_is_sorted_unique() {
        let mut sorted = COMMANDS.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted, COMMANDS);
    }

    #[test]
    fn every_listed_command_is_owned_for_any_argument_shape() {
        for cmd in COMMANDS {
            for args in [
                Value::Null,
                serde_json::json!({}),
                serde_json::json!({ "request": {} }),
            ] {
                assert!(dispatch(cmd, &args).is_some(), "{cmd}: {args}");
            }
        }
    }

    #[test]
    fn an_unlisted_command_is_not_owned() {
        assert!(dispatch("accounts_telemetry", &Value::Null).is_none());
        // The pet package commands are served now that `pet-packages` is enabled.
        assert!(dispatch("list_agent_companion_pets", &Value::Null).is_some());
        assert!(dispatch("import_agent_companion_pet_package", &Value::Null).is_some());
    }

    /// The commands that declare no request: the whole argument object is
    /// ignored, exactly like the desktop handlers (`initialize_ai`,
    /// `test_ai_connection`, `page_list`) and the existing instance list.
    const NO_REQUEST: &[&str] = &[
        "initialize_ai",
        "list_subscription_account_instances",
        "page_list",
        "test_ai_connection",
    ];

    macro_rules! accepts {
        ($ty:ty, $cmd:expr, $args:expr) => {{
            let args = $args;
            let parsed = parse::<$ty>($cmd, request(&args));
            assert!(
                parsed.is_ok(),
                "{} must accept the page payload {args}: {parsed:?}",
                $cmd
            );
        }};
    }

    macro_rules! rejects {
        ($ty:ty, $cmd:expr, $args:expr) => {{
            let args = $args;
            assert!(
                parse::<$ty>($cmd, request(&args)).is_err(),
                "{} must reject the malformed payload {args}",
                $cmd
            );
        }};
    }

    /// Every request-taking command: the payload the page really sends
    /// (src/web-ui/src), and a malformed payload of the same type.
    #[test]
    fn every_request_command_parses_the_page_payload_and_rejects_malformed_ones() {
        // Subscription accounts (AIApi.ts).
        accepts!(
            SubscriptionLoginRequest,
            "start_subscription_login",
            json!({ "request": { "provider": "codex", "sessionId": "session-1", "method": "browser" } })
        );
        rejects!(
            SubscriptionLoginRequest,
            "start_subscription_login",
            json!({ "request": { "provider": 7 } })
        );
        accepts!(
            SubscriptionLoginRequest,
            "get_subscription_login_status",
            json!({ "request": { "provider": "codex", "sessionId": "session-1" } })
        );
        rejects!(
            SubscriptionLoginRequest,
            "get_subscription_login_status",
            json!({ "request": { "sessionId": 3 } })
        );
        accepts!(
            SubscriptionLoginRequest,
            "cancel_subscription_login",
            json!({ "request": { "provider": "codex", "sessionId": "session-1" } })
        );
        rejects!(
            SubscriptionLoginRequest,
            "cancel_subscription_login",
            json!({ "request": [] })
        );
        accepts!(
            SubscriptionProviderRequest,
            "logout_subscription_account",
            json!({ "request": { "provider": "codex" } })
        );
        rejects!(
            SubscriptionProviderRequest,
            "logout_subscription_account",
            json!({ "request": {} })
        );
        accepts!(
            SubscriptionProviderRequest,
            "refresh_subscription_account",
            json!({ "request": { "provider": "opencode" } })
        );
        rejects!(
            SubscriptionProviderRequest,
            "refresh_subscription_account",
            json!({ "request": { "provider": "not-a-provider" } })
        );
        accepts!(
            SubscriptionAccountLoginRequest,
            "start_subscription_account_login",
            json!({ "request": { "provider": "codex", "accountId": "slot-1", "sessionId": "session-1", "method": "browser" } })
        );
        rejects!(
            SubscriptionAccountLoginRequest,
            "start_subscription_account_login",
            json!({ "request": { "provider": "codex", "sessionId": "session-1" } })
        );
        accepts!(
            SubscriptionAccountInstanceRequest,
            "logout_subscription_account_instance",
            json!({ "request": { "provider": "codex", "accountId": "slot-1" } })
        );
        rejects!(
            SubscriptionAccountInstanceRequest,
            "logout_subscription_account_instance",
            json!({ "request": { "provider": "codex" } })
        );
        accepts!(
            SubscriptionAccountInstanceRequest,
            "refresh_subscription_account_instance",
            json!({ "request": { "provider": "codex", "accountId": "slot-1" } })
        );
        rejects!(
            SubscriptionAccountInstanceRequest,
            "refresh_subscription_account_instance",
            json!({ "request": { "accountId": 1 } })
        );
        accepts!(
            SubscriptionAccountQuotaRequest,
            "get_subscription_account_quota",
            json!({ "request": { "provider": "codex", "accountId": "codex", "forceRefresh": true } })
        );
        accepts!(
            SubscriptionAccountQuotaRequest,
            "get_subscription_account_quota",
            json!({ "request": { "provider": "opencode", "accountId": "model:gpt-5", "modelId": "gpt-5" } })
        );
        rejects!(
            SubscriptionAccountQuotaRequest,
            "get_subscription_account_quota",
            json!({ "request": { "provider": "codex", "forceRefresh": "yes" } })
        );

        // Companion pets (AgentCompanionPetService.ts).
        accepts!(
            LoadAgentCompanionPetSpritesheetRequest,
            "load_agent_companion_pet_spritesheet",
            json!({ "request": { "spritesheetPath": "/data/agent-companions/pet-1/spritesheet.webp" } })
        );
        rejects!(
            LoadAgentCompanionPetSpritesheetRequest,
            "load_agent_companion_pet_spritesheet",
            json!({ "request": {} })
        );
        accepts!(
            DeleteAgentCompanionPetPackageRequest,
            "delete_agent_companion_pet_package",
            json!({ "request": { "packagePath": "/data/agent-companions/pet-1" } })
        );
        rejects!(
            DeleteAgentCompanionPetPackageRequest,
            "delete_agent_companion_pet_package",
            json!({ "request": { "packagePath": 12 } })
        );

        // Model pools (ModelPoolAPI.ts sends the fields flat).
        accepts!(
            SaveModelPoolRequest,
            "save_model_pool",
            json!({ "pool": { "id": "pool-1", "name": "Pool", "strategy": "ordered", "member_model_ids": ["model-1"] } })
        );
        rejects!(
            SaveModelPoolRequest,
            "save_model_pool",
            json!({ "pool": "pool-1" })
        );
        accepts!(
            ModelPoolRequest,
            "delete_model_pool",
            json!({ "poolId": "pool-1" })
        );
        rejects!(
            ModelPoolRequest,
            "delete_model_pool",
            json!({ "poolId": 4 })
        );
        accepts!(
            ModelPoolRequest,
            "get_model_pool_status",
            json!({ "poolId": "pool-1" })
        );
        rejects!(ModelPoolRequest, "get_model_pool_status", json!({}));
        accepts!(
            RetryModelPoolMemberRequest,
            "retry_model_pool_member",
            json!({ "modelId": "model-1" })
        );
        rejects!(
            RetryModelPoolMemberRequest,
            "retry_model_pool_member",
            json!({ "modelId": null })
        );
        accepts!(
            SessionModelTargetRequest,
            "update_session_model_target",
            json!({
                "sessionId": "session-1",
                "workspaceId": "workspace-1",
                "workspacePath": "",
                "remoteConnectionId": null,
                "remoteSshHost": null,
                "includeInternal": false,
                "selection": { "kind": "pool", "pool_id": "pool-1" }
            })
        );
        rejects!(
            SessionModelTargetRequest,
            "update_session_model_target",
            json!({ "workspaceId": "workspace-1" })
        );

        // Review platform (ReviewPlatformAPI.ts).
        accepts!(
            ReviewPlatformWorkspaceSnapshotRequest,
            "review_platform_get_workspace_snapshot",
            json!({ "request": { "workspaceId": "workspace-1", "repositoryPath": "/repo", "remoteId": "origin", "page": 1, "perPage": 20, "state": "open" } })
        );
        rejects!(
            ReviewPlatformWorkspaceSnapshotRequest,
            "review_platform_get_workspace_snapshot",
            json!({ "request": { "workspaceId": "workspace-1" } })
        );
        accepts!(
            ReviewPlatformWorkspaceContextRequest,
            "review_platform_get_workspace_context",
            json!({ "request": { "workspaceId": "workspace-1", "repositoryPath": "/repo", "remoteId": "origin" } })
        );
        rejects!(
            ReviewPlatformWorkspaceContextRequest,
            "review_platform_get_workspace_context",
            json!({ "request": { "repositoryPath": 3 } })
        );
        accepts!(
            ReviewPlatformIssueRequest,
            "review_platform_get_issue",
            json!({
                "request": {
                    "platform": "github",
                    "host": "github.com",
                    "projectPath": "example/repo",
                    "issueId": "42",
                    "page": 1,
                    "perPage": 20,
                    "workspaceId": "workspace-1",
                    "repositoryPath": "/repo"
                }
            })
        );
        rejects!(
            ReviewPlatformIssueRequest,
            "review_platform_get_issue",
            json!({ "request": { "platform": "github", "host": "github.com" } })
        );
        accepts!(
            ReviewPlatformPullRequestIdentityRequest,
            "review_platform_get_pull_request_review_target_by_identity",
            json!({
                "request": {
                    "platform": "gitlab",
                    "host": "gitlab.com",
                    "projectPath": "example/repo",
                    "pullRequestId": "7",
                    "workspaceId": "workspace-1",
                    "repositoryPath": "/repo"
                }
            })
        );
        rejects!(
            ReviewPlatformPullRequestIdentityRequest,
            "review_platform_get_pull_request_review_target_by_identity",
            json!({ "request": { "platform": "gitlab", "host": "gitlab.com" } })
        );
        accepts!(
            ReviewPlatformPullRequestDetailPageRequest,
            "review_platform_get_pull_request_detail_page",
            json!({
                "request": {
                    "workspaceId": "workspace-1",
                    "repositoryPath": "/repo",
                    "remoteId": "origin",
                    "pullRequestId": "7",
                    "section": "files",
                    "page": 1,
                    "perPage": 20
                }
            })
        );
        rejects!(
            ReviewPlatformPullRequestDetailPageRequest,
            "review_platform_get_pull_request_detail_page",
            json!({ "request": { "repositoryPath": "/repo", "section": "not-a-section" } })
        );
        accepts!(
            ReviewPlatformPullRequestCiLogRequest,
            "review_platform_get_pull_request_ci_log",
            json!({
                "request": {
                    "workspaceId": "workspace-1",
                    "repositoryPath": "/repo",
                    "remoteId": "origin",
                    "pullRequestId": "7",
                    "ciItemId": "ci-1",
                    "ciItemName": "build"
                }
            })
        );
        rejects!(
            ReviewPlatformPullRequestCiLogRequest,
            "review_platform_get_pull_request_ci_log",
            json!({ "request": { "repositoryPath": "/repo" } })
        );
        accepts!(
            ReviewPlatformUpdateAuthTokenRequest,
            "review_platform_update_auth_token",
            json!({ "request": { "platform": "github", "host": "github.com", "token": "token" } })
        );
        rejects!(
            ReviewPlatformUpdateAuthTokenRequest,
            "review_platform_update_auth_token",
            json!({ "request": { "platform": "unknown-provider", "host": "github.com" } })
        );
        accepts!(
            ReviewPlatformClearAuthTokenRequest,
            "review_platform_clear_auth_token",
            json!({ "request": { "platform": "github", "host": "github.com" } })
        );
        rejects!(
            ReviewPlatformClearAuthTokenRequest,
            "review_platform_clear_auth_token",
            json!({ "request": { "host": "github.com" } })
        );

        // Published pages (PageAPI.ts keeps the desktop's snake_case fields).
        for cmd in ["page_list_versions", "page_unpublish", "page_delete"] {
            accepts!(
                PageSlugRequest,
                cmd,
                json!({ "request": { "slug": "my-page", "generation": "generation-1" } })
            );
            rejects!(
                PageSlugRequest,
                cmd,
                json!({ "request": { "slug": "my-page" } })
            );
        }
        accepts!(
            PageDeployRequest,
            "page_deploy",
            json!({ "request": { "slug": "my-page", "generation": "generation-1", "version_id": "version-1" } })
        );
        rejects!(
            PageDeployRequest,
            "page_deploy",
            json!({ "request": { "slug": "my-page", "versionId": "version-1" } })
        );
        accepts!(
            PageUpdateRequest,
            "page_update",
            json!({ "request": { "slug": "my-page", "generation": "generation-1", "visibility": "public", "title": "Title" } })
        );
        rejects!(
            PageUpdateRequest,
            "page_update",
            json!({ "request": { "slug": "my-page" } })
        );
        accepts!(
            PageDeleteVersionRequest,
            "page_delete_version",
            json!({ "request": { "slug": "my-page", "generation": "generation-1", "version_id": "version-1" } })
        );
        rejects!(
            PageDeleteVersionRequest,
            "page_delete_version",
            json!({ "request": { "slug": "my-page", "generation": "generation-1" } })
        );
        accepts!(
            PageOpenRequest,
            "page_create_open_link",
            json!({ "request": { "slug": "my-page", "generation": "generation-1", "version_id": null } })
        );
        rejects!(
            PageOpenRequest,
            "page_create_open_link",
            json!({ "request": { "generation": "generation-1" } })
        );
    }

    /// A malformed request is rejected while parsing, before any body runs.
    #[test]
    fn malformed_requests_fail_before_any_work_runs() {
        for cmd in COMMANDS {
            if NO_REQUEST.contains(cmd) {
                continue;
            }
            let outcome = dispatch(cmd, &json!({ "request": 42 })).expect("owned");
            let error = outcome.expect_err("a malformed request fails");
            assert!(error.contains("invalid request"), "{cmd}: {error}");
        }
    }

    /// The request-less commands ignore whatever the page passes; they never
    /// report a parse failure.
    #[test]
    fn no_request_commands_ignore_any_payload() {
        for cmd in NO_REQUEST {
            for args in [Value::Null, json!({ "request": 42 })] {
                let outcome = dispatch(cmd, &args).expect("owned");
                if let Err(error) = outcome {
                    assert!(
                        !error.contains("invalid request"),
                        "{cmd} takes no request but reported a parse error: {error}"
                    );
                }
            }
        }
    }

    #[test]
    fn drive_flattens_both_error_layers() {
        assert_eq!(drive("x", Ok(Ok(1u32))).expect("serialized"), json!(1));
        assert_eq!(
            drive::<()>("x", Ok(Err("body".into()))).unwrap_err(),
            "body"
        );
        assert_eq!(
            drive::<()>("x", Err("context".into())).unwrap_err(),
            "context"
        );
    }

    #[test]
    fn review_platform_errors_preserve_the_repository_trust_code() {
        let error = ReviewPlatformError::RepositoryUntrusted {
            repository_path: "/srv/shared/repo".to_string(),
            detail: "fatal: detected dubious ownership".to_string(),
        };
        assert_eq!(
            review_platform_ui_error(&error),
            "git_repository_untrusted: /srv/shared/repo"
        );
    }

    #[test]
    fn review_platform_errors_use_stable_codes_for_other_failures() {
        let error = ReviewPlatformError::RemoteNotFound("origin".to_string());
        assert_eq!(
            review_platform_ui_error(&error),
            "review_platform_error:remoteNotFound: provider remote was not found"
        );
    }

    /// The spritesheet read is confined to the managed companion directory.
    #[test]
    fn spritesheet_reads_stay_inside_the_companion_directory() {
        let suffix = format!("{}-{:?}", std::process::id(), std::thread::current().id());
        let root = std::env::temp_dir().join(format!("gpui-accounts-pets-{suffix}"));
        let pet = root.join("pet-1");
        std::fs::create_dir_all(&pet).expect("pet directory");
        let inside = pet.join("spritesheet.webp");
        std::fs::write(&inside, [1u8, 2, 3]).expect("spritesheet");
        let outside = std::env::temp_dir().join(format!("gpui-accounts-outside-{suffix}.webp"));
        std::fs::write(&outside, [4u8]).expect("outside file");

        assert_eq!(
            read_agent_companion_pet_spritesheet(&root, &inside).expect("inside read"),
            vec![1, 2, 3]
        );
        let refused =
            read_agent_companion_pet_spritesheet(&root, &outside).expect_err("outside refused");
        assert!(
            refused.contains("outside the companion pet directory"),
            "{refused}"
        );

        std::fs::remove_dir_all(&root).ok();
        std::fs::remove_file(&outside).ok();
    }
}
