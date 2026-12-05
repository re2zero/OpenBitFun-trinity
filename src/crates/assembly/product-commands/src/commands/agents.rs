//! Agent command projections (r7 T15): custom agents, sub-agents, agent
//! profiles, the model list, the mode catalog and the default review team.
//!
//! The behavior runs on the neutral `AgentRegistry` + `ConfigService` from
//! `openbitfun-core`. Hosts hand in the same services the desktop `AppState`
//! owns. `get_available_modes` additionally takes the host's product runtime:
//! its session application runs the configured-plugin activation the desktop
//! does, and a caller without it still serves the catalog (the activation is
//! an enrichment, not the source of truth). Command payloads stay identical to
//! the Tauri desktop (r7 D9).

use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::Arc;

use log::{debug, warn};
use openbitfun_core::agentic::agents::{
    custom_agent_model_or_default, custom_agent_review_writable_tools, default_custom_agent_tools,
    default_custom_agent_user_context_policy, AgentInfo, AgentRegistry, AgentSource,
    CustomAgentDetail, CustomAgentKind, CustomAgentLevel, CustomMode, CustomSubagent,
    CustomSubagentDetail, CustomSubagentKind, SubAgentSource, SubagentListScope,
    SubagentQueryContext, UserContextPolicy, UserContextSection,
};
use openbitfun_core::agentic::deep_review_policy::{
    default_review_team_definition, ReviewTeamDefinition,
};
use openbitfun_core::agentic::tools::framework::Tool;
use openbitfun_core::service::config::model_pool::AgentModelSelection;
use openbitfun_core::service::config::ConfigService;
use openbitfun_core::service::workspace::{WorkspaceInfo, WorkspaceKind, WorkspaceService};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::runtime::DesktopRuntimeContext;
use crate::runtime::DesktopSessionScopeRequest;

/// Async host hook for the mode catalog's external-source snapshot refresh.
///
/// Core owns the external-source coordination in a feature-gated module, so
/// hosts that compile it pass the refresh in; without it the catalog still
/// lists the modes, just without that pre-activation.
pub type ExternalSourcesEnsureFn =
    fn(
        Option<String>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send>>;

/// The services the agent commands need from their host.
#[derive(Clone)]
pub struct AgentsCommandServices {
    pub agent_registry: Arc<AgentRegistry>,
    pub workspace_service: Arc<WorkspaceService>,
    pub tool_registry: Arc<Vec<Arc<dyn Tool>>>,
    pub config_service: Arc<ConfigService>,
    /// The host's external-source snapshot refresh for the mode catalog.
    pub ensure_external_sources: Option<ExternalSourcesEnsureFn>,
}

impl AgentsCommandServices {
    pub fn new(
        agent_registry: Arc<AgentRegistry>,
        workspace_service: Arc<WorkspaceService>,
        tool_registry: Arc<Vec<Arc<dyn Tool>>>,
        config_service: Arc<ConfigService>,
    ) -> Self {
        Self {
            agent_registry,
            workspace_service,
            tool_registry,
            config_service,
            ensure_external_sources: None,
        }
    }

    pub fn with_external_sources(mut self, ensure: ExternalSourcesEnsureFn) -> Self {
        self.ensure_external_sources = Some(ensure);
        self
    }
}

const AGENT_ID_REGEX: &str = "^[a-zA-Z][a-zA-Z0-9_-]*$";

fn reject_external_agent_mutation(
    services: &AgentsCommandServices,
    agent_id: &str,
    workspace: Option<&str>,
) -> Result<(), String> {
    if services
        .agent_registry
        .is_external_subagent_route(agent_id, workspace)
    {
        return Err(
            "external_subagent_readonly: manage external agents in External AI Apps".to_string(),
        );
    }
    Ok(())
}

fn validate_agent_id(id: &str) -> Result<(), String> {
    let id = id.trim();
    if id.is_empty() {
        return Err("Id cannot be empty".to_string());
    }
    let regex = regex::Regex::new(AGENT_ID_REGEX).map_err(|error| error.to_string())?;
    if !regex.is_match(id) {
        return Err(
            "Id must start with a letter and contain only letters, numbers, -, _".to_string(),
        );
    }
    Ok(())
}

fn validate_agent_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err("Name cannot be empty".to_string());
    }
    Ok(())
}

fn policy_from_sections(
    sections: Option<Vec<UserContextSection>>,
    kind: CustomAgentKind,
) -> UserContextPolicy {
    sections
        .map(|sections| {
            let mut policy = UserContextPolicy::empty();
            for section in sections {
                policy = policy.with_section(section);
            }
            policy
        })
        .unwrap_or_else(|| default_custom_agent_user_context_policy(kind))
}

fn readonly_tool_names(services: &AgentsCommandServices) -> Vec<String> {
    services
        .tool_registry
        .iter()
        .filter(|tool| tool.is_readonly())
        .map(|tool| tool.name().to_string())
        .collect()
}

fn ensure_review_tools_are_readonly(
    services: &AgentsCommandServices,
    agent_id: &str,
    tools: &[String],
) -> Result<(), String> {
    let readonly_tools = readonly_tool_names(services);
    let writable_tools = custom_agent_review_writable_tools(tools, &readonly_tools);

    if writable_tools.is_empty() {
        return Ok(());
    }

    Err(format!(
        "Review Sub-Agent '{}' can only use read-only tools; remove writable tools: {}",
        agent_id,
        writable_tools.join(", ")
    ))
}

async fn existing_agent_ids(
    services: &AgentsCommandServices,
    workspace: Option<&str>,
) -> HashSet<String> {
    let modes = services.agent_registry.get_modes_info().await;
    let subagents = services.agent_registry.get_subagents_info(workspace).await;
    modes
        .iter()
        .map(|mode| mode.id.to_lowercase())
        .chain(subagents.iter().map(|agent| agent.id.to_lowercase()))
        .collect()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetCustomAgentDetailRequest {
    pub agent_id: String,
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Upgrade-only input for pre-ID clients.
    pub workspace_path: Option<String>,
}

pub async fn get_custom_agent_detail(
    services: &AgentsCommandServices,
    request: GetCustomAgentDetailRequest,
) -> Result<CustomAgentDetail, String> {
    let workspace = local_workspace_from_request(
        services,
        request.workspace_id.as_deref(),
        request.workspace_path.as_deref(),
    )
    .await?;
    reject_external_agent_mutation(services, &request.agent_id, workspace.as_deref())?;
    services
        .agent_registry
        .get_custom_agent_detail(&request.agent_id, workspace.as_deref())
        .await
        .map_err(|error| error.to_string())
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateCustomAgentRequest {
    pub kind: CustomAgentKind,
    pub level: Option<CustomAgentLevel>,
    pub id: String,
    pub name: String,
    pub description: String,
    pub prompt: String,
    pub tools: Option<Vec<String>>,
    pub readonly: Option<bool>,
    pub review: Option<bool>,
    pub model: Option<String>,
    pub user_context_policy: Option<Vec<UserContextSection>>,
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Upgrade-only input for pre-ID clients.
    pub workspace_path: Option<String>,
}

pub async fn create_custom_agent(
    services: &AgentsCommandServices,
    request: CreateCustomAgentRequest,
) -> Result<(), String> {
    let id = request.id.trim().to_string();
    validate_agent_id(&id)?;
    validate_agent_name(&request.name)?;
    if request.description.trim().is_empty() {
        return Err("Description cannot be empty".to_string());
    }
    if request.prompt.trim().is_empty() {
        return Err("Prompt cannot be empty".to_string());
    }

    let workspace = local_workspace_from_request(
        services,
        request.workspace_id.as_deref(),
        request.workspace_path.as_deref(),
    )
    .await?;
    let level = request.level.unwrap_or(CustomAgentLevel::User);

    if request.kind == CustomAgentKind::Mode && level == CustomAgentLevel::Project {
        return Err("Custom modes do not support project level".to_string());
    }
    if level == CustomAgentLevel::Project && workspace.is_none() {
        return Err("Project-level Agent requires opening a workspace first".to_string());
    }

    services
        .agent_registry
        .load_custom_agents(workspace.as_deref())
        .await;

    let existing_ids = existing_agent_ids(services, workspace.as_deref()).await;
    if existing_ids.contains(&id.to_lowercase()) {
        return Err(format!("Id '{}' conflicts with an existing agent", id));
    }

    let path_manager = services.workspace_service.path_manager();
    let agents_dir = match level {
        CustomAgentLevel::User => path_manager.user_agents_dir(),
        CustomAgentLevel::Project => {
            let id = workspace.as_deref().ok_or("Workspace ID not available")?;
            let record = services
                .workspace_service
                .require_workspace(id)
                .await
                .map_err(|error| error.to_string())?;
            path_manager.project_agents_dir(&record.root_path)
        }
    };
    std::fs::create_dir_all(&agents_dir)
        .map_err(|error| format!("Failed to create directory: {}", error))?;

    let file_path = agents_dir.join(format!("{}.md", id.to_lowercase()));
    let path_str = file_path.to_string_lossy().to_string();
    if file_path.exists() {
        return Err(format!("File '{}' already exists", path_str));
    }

    let mut tools = request
        .tools
        .filter(|items| !items.is_empty())
        .unwrap_or_else(|| {
            if request.kind == CustomAgentKind::Mode {
                warn!(
                    "Custom mode {} created without explicit tools; defaulting to minimal tool set",
                    id
                );
            }
            default_custom_agent_tools(request.kind)
        });
    if tools.is_empty() {
        tools = default_custom_agent_tools(request.kind);
    }

    let review = request.review.unwrap_or(false);
    if request.kind == CustomAgentKind::Mode && review {
        return Err("Custom modes cannot enable review".to_string());
    }
    if review {
        ensure_review_tools_are_readonly(services, &id, &tools)?;
    }

    let readonly = if review {
        true
    } else {
        request
            .readonly
            .unwrap_or(request.kind == CustomAgentKind::Subagent)
    };
    let model_is_explicit = request
        .model
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty());
    let model = request
        .model
        .clone()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| custom_agent_model_or_default(request.kind, None).to_string());
    let user_context_policy =
        policy_from_sections(request.user_context_policy.clone(), request.kind);

    match request.kind {
        CustomAgentKind::Mode => {
            let mode = CustomMode::new(
                id.clone(),
                request.name.trim().to_string(),
                request.description.trim().to_string(),
                tools,
                request.prompt.trim().to_string(),
                readonly,
                path_str.clone(),
                model.clone(),
                user_context_policy,
            );
            mode.save_to_file(None).map_err(|error| error.to_string())?;
        }
        CustomAgentKind::Subagent => {
            let mut subagent = CustomSubagent::new_with_id_and_model_explicit(
                id.clone(),
                request.name.trim().to_string(),
                request.description.trim().to_string(),
                tools,
                request.prompt.trim().to_string(),
                readonly,
                path_str.clone(),
                level,
                model.clone(),
                model_is_explicit,
                user_context_policy,
            );
            subagent.set_review(review);
            subagent
                .save_to_file(None)
                .map_err(|error| error.to_string())?;
        }
    }
    services
        .agent_registry
        .load_custom_agents(workspace.as_deref())
        .await;
    debug!("Created custom agent {} ({:?})", id, request.kind);

    Ok(())
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCustomAgentRequest {
    pub agent_id: String,
    pub name: String,
    pub description: String,
    pub prompt: String,
    pub tools: Option<Vec<String>>,
    pub readonly: Option<bool>,
    pub review: Option<bool>,
    pub model: Option<String>,
    pub user_context_policy: Option<Vec<UserContextSection>>,
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Upgrade-only input for pre-ID clients.
    pub workspace_path: Option<String>,
}

pub async fn update_custom_agent(
    services: &AgentsCommandServices,
    request: UpdateCustomAgentRequest,
) -> Result<(), String> {
    validate_agent_name(&request.name)?;
    if request.description.trim().is_empty() {
        return Err("Description cannot be empty".to_string());
    }
    if request.prompt.trim().is_empty() {
        return Err("Prompt cannot be empty".to_string());
    }

    let workspace = local_workspace_from_request(
        services,
        request.workspace_id.as_deref(),
        request.workspace_path.as_deref(),
    )
    .await?;
    reject_external_agent_mutation(services, &request.agent_id, workspace.as_deref())?;
    let current = services
        .agent_registry
        .get_custom_agent_detail(&request.agent_id, workspace.as_deref())
        .await
        .map_err(|error| error.to_string())?;

    let kind = match current.kind.as_str() {
        "mode" => CustomAgentKind::Mode,
        _ => CustomAgentKind::Subagent,
    };
    let user_context_policy = request
        .user_context_policy
        .clone()
        .map(|sections| policy_from_sections(Some(sections), kind));

    if kind == CustomAgentKind::Mode && request.review.unwrap_or(false) {
        return Err("Custom modes cannot enable review".to_string());
    }
    if kind == CustomAgentKind::Subagent && request.review.unwrap_or(current.review) {
        let tools = request
            .tools
            .clone()
            .filter(|items| !items.is_empty())
            .unwrap_or_else(|| current.tools.clone());
        ensure_review_tools_are_readonly(services, &request.agent_id, &tools)?;
    }

    services
        .agent_registry
        .update_custom_agent_definition(
            &request.agent_id,
            workspace.as_deref(),
            request.name.trim().to_string(),
            request.description.trim().to_string(),
            request.prompt.trim().to_string(),
            request.tools.clone(),
            request.readonly,
            request.review,
            user_context_policy,
            request.model.clone(),
        )
        .await
        .map_err(|error| error.to_string())
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteCustomAgentRequest {
    pub agent_id: String,
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Upgrade-only input for pre-ID clients.
    pub workspace_path: Option<String>,
}

pub async fn delete_custom_agent(
    services: &AgentsCommandServices,
    request: DeleteCustomAgentRequest,
) -> Result<(), String> {
    let agent_id = request.agent_id;
    let workspace = local_workspace_from_request(
        services,
        request.workspace_id.as_deref(),
        request.workspace_path.as_deref(),
    )
    .await?;
    reject_external_agent_mutation(services, &agent_id, workspace.as_deref())?;

    if let Some(path) = services
        .agent_registry
        .remove_custom_agent(&agent_id)
        .map_err(|error| error.to_string())?
    {
        if let Err(error) = std::fs::remove_file(&path) {
            warn!(
                "Failed to delete custom agent file: path={}, error={}",
                path, error
            );
        }
    }

    let config_service = &services.config_service;

    if let Err(error) = config_service
        .update_config(
            "",
            |config: &mut openbitfun_core::service::config::GlobalConfig| {
                config.ai.agent_profiles.remove(&agent_id);
                config.app.flow_chat.remove_mode_reference(&agent_id);
                Ok(())
            },
        )
        .await
    {
        warn!(
            "Failed to clean up config after custom agent deletion: agent_id={}, error={}",
            agent_id, error
        );
    }

    if let Err(error) = openbitfun_core::service::config::reload_global_config().await {
        warn!(
            "Failed to reload global config after custom agent deletion: agent_id={}, error={}",
            agent_id, error
        );
    }

    Ok(())
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReloadCustomAgentsRequest {
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Upgrade-only input for pre-ID clients.
    pub workspace_path: Option<String>,
}

pub async fn reload_custom_agents(
    services: &AgentsCommandServices,
    request: ReloadCustomAgentsRequest,
) -> Result<(), String> {
    let workspace = local_workspace_from_request(
        services,
        request.workspace_id.as_deref(),
        request.workspace_path.as_deref(),
    )
    .await?;
    services
        .agent_registry
        .load_custom_agents(workspace.as_deref())
        .await;
    Ok(())
}

// ---------------------------------------------------------------------------
// Sub-agents
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListSubagentsRequest {
    pub source: Option<SubAgentSource>,
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Upgrade-only input for pre-ID clients.
    pub workspace_path: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListVisibleSubagentsRequest {
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Upgrade-only input for pre-ID clients.
    pub workspace_path: Option<String>,
    pub parent_agent_type: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListManageableSubagentsRequest {
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Upgrade-only input for pre-ID clients.
    pub workspace_path: Option<String>,
    pub parent_agent_type: String,
}

async fn query_workspace_from_request(
    services: &AgentsCommandServices,
    workspace_id: Option<&str>,
    legacy_path: Option<&str>,
) -> Result<(Option<String>, bool), String> {
    if workspace_id.is_none() && legacy_path.is_none() {
        return Ok((None, true));
    }
    let record = services
        .workspace_service
        .resolve_legacy_workspace_reference(
            workspace_id,
            legacy_path.unwrap_or_default(),
            None,
            None,
        )
        .await
        .map_err(|error| error.to_string())?
        .ok_or("Unknown workspace reference")?;
    let local = record.workspace_kind != WorkspaceKind::Remote;
    Ok((Some(record.id), local))
}

pub(crate) async fn local_workspace_from_request(
    services: &AgentsCommandServices,
    workspace_id: Option<&str>,
    legacy_path: Option<&str>,
) -> Result<Option<String>, String> {
    let (id, local) = query_workspace_from_request(services, workspace_id, legacy_path).await?;
    if !local {
        return Err("Custom Agent management is unsupported for remote workspaces".into());
    }
    Ok(id)
}

fn reject_external_subagent_mutation(
    services: &AgentsCommandServices,
    subagent_id: &str,
    workspace: Option<&str>,
) -> Result<(), String> {
    if services
        .agent_registry
        .is_external_subagent_route(subagent_id, workspace)
    {
        return Err(
            "external_subagent_readonly: manage external agents in External AI Apps".to_string(),
        );
    }
    Ok(())
}

pub async fn list_subagents(
    services: &AgentsCommandServices,
    request: ListSubagentsRequest,
) -> Result<Vec<AgentInfo>, String> {
    let (workspace, external_sources_supported) = query_workspace_from_request(
        services,
        request.workspace_id.as_deref(),
        request.workspace_path.as_deref(),
    )
    .await?;
    let query_workspace = external_sources_supported
        .then_some(workspace.as_deref())
        .flatten();
    let list = services
        .agent_registry
        .get_subagents_for_query(&SubagentQueryContext {
            parent_agent_type: None,
            workspace_id: query_workspace,
            list_scope: SubagentListScope::RegistryManagement,
            include_disabled: true,
            external_sources_supported,
        })
        .await;

    let result = match request.source {
        Some(source) => list
            .into_iter()
            .filter(|a| a.subagent_source == Some(source))
            .collect(),
        None => list,
    };

    Ok(result)
}

pub async fn list_visible_subagents(
    services: &AgentsCommandServices,
    request: ListVisibleSubagentsRequest,
) -> Result<Vec<AgentInfo>, String> {
    let (workspace, external_sources_supported) = query_workspace_from_request(
        services,
        request.workspace_id.as_deref(),
        request.workspace_path.as_deref(),
    )
    .await?;
    let query_workspace = external_sources_supported
        .then_some(workspace.as_deref())
        .flatten();
    Ok(services
        .agent_registry
        .get_subagents_for_query(&SubagentQueryContext {
            parent_agent_type: Some(request.parent_agent_type.as_str()),
            workspace_id: query_workspace,
            list_scope: SubagentListScope::TaskVisible,
            include_disabled: false,
            external_sources_supported,
        })
        .await)
}

pub async fn list_manageable_subagents(
    services: &AgentsCommandServices,
    request: ListManageableSubagentsRequest,
) -> Result<Vec<AgentInfo>, String> {
    let (workspace, external_sources_supported) = query_workspace_from_request(
        services,
        request.workspace_id.as_deref(),
        request.workspace_path.as_deref(),
    )
    .await?;
    let query_workspace = external_sources_supported
        .then_some(workspace.as_deref())
        .flatten();
    Ok(services
        .agent_registry
        .get_subagents_for_query(&SubagentQueryContext {
            parent_agent_type: Some(request.parent_agent_type.as_str()),
            workspace_id: query_workspace,
            list_scope: SubagentListScope::RegistryManagement,
            include_disabled: true,
            external_sources_supported,
        })
        .await)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetSubagentDetailRequest {
    pub subagent_id: String,
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Upgrade-only input for pre-ID clients.
    pub workspace_path: Option<String>,
}

pub async fn get_subagent_detail(
    services: &AgentsCommandServices,
    request: GetSubagentDetailRequest,
) -> Result<CustomSubagentDetail, String> {
    let workspace = local_workspace_from_request(
        services,
        request.workspace_id.as_deref(),
        request.workspace_path.as_deref(),
    )
    .await?;
    reject_external_subagent_mutation(services, &request.subagent_id, workspace.as_deref())?;
    services
        .agent_registry
        .get_custom_subagent_detail(&request.subagent_id, workspace.as_deref())
        .await
        .map_err(|e| e.to_string())
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteSubagentRequest {
    pub subagent_id: String,
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Upgrade-only input for pre-ID clients.
    pub workspace_path: Option<String>,
}

pub async fn delete_subagent(
    services: &AgentsCommandServices,
    request: DeleteSubagentRequest,
) -> Result<(), String> {
    let subagent_id = request.subagent_id;
    let workspace = local_workspace_from_request(
        services,
        request.workspace_id.as_deref(),
        request.workspace_path.as_deref(),
    )
    .await?;
    reject_external_subagent_mutation(services, &subagent_id, workspace.as_deref())?;

    let file_path = services
        .agent_registry
        .remove_subagent(&subagent_id)
        .map_err(|e| e.to_string())?;

    if let Some(ref path) = file_path {
        if let Err(e) = std::fs::remove_file(path) {
            warn!("Failed to delete subagent file: path={}, error={}", path, e);
        }
    }

    if let Err(e) = openbitfun_core::service::config::reload_global_config().await {
        warn!(
            "Failed to reload global config after subagent deletion: subagent_id={}, error={}",
            subagent_id, e
        );
    }

    Ok(())
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSubagentRequest {
    pub subagent_id: String,
    pub description: String,
    pub prompt: String,
    pub tools: Option<Vec<String>>,
    pub readonly: Option<bool>,
    pub review: Option<bool>,
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Upgrade-only input for pre-ID clients.
    pub workspace_path: Option<String>,
}

pub async fn update_subagent(
    services: &AgentsCommandServices,
    request: UpdateSubagentRequest,
) -> Result<(), String> {
    if request.description.trim().is_empty() {
        return Err("Description cannot be empty".to_string());
    }
    if request.prompt.trim().is_empty() {
        return Err("Prompt cannot be empty".to_string());
    }
    let workspace = local_workspace_from_request(
        services,
        request.workspace_id.as_deref(),
        request.workspace_path.as_deref(),
    )
    .await?;
    reject_external_subagent_mutation(services, &request.subagent_id, workspace.as_deref())?;
    services
        .agent_registry
        .update_custom_subagent_definition(
            &request.subagent_id,
            workspace.as_deref(),
            request.description.trim().to_string(),
            request.prompt.trim().to_string(),
            request.tools,
            request.readonly,
            request.review,
        )
        .await
        .map_err(|e| e.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubagentLevel {
    User,
    Project,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSubagentRequest {
    pub level: SubagentLevel,
    pub name: String,
    pub description: String,
    pub prompt: String,
    pub tools: Option<Vec<String>>,
    pub readonly: Option<bool>,
    pub review: Option<bool>,
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Upgrade-only input for pre-ID clients.
    pub workspace_path: Option<String>,
}

fn readonly_tool_name_set(services: &AgentsCommandServices) -> HashSet<String> {
    services
        .tool_registry
        .iter()
        .filter(|tool| tool.is_readonly())
        .map(|tool| tool.name().to_string())
        .collect()
}

fn ensure_subagent_review_tools_are_readonly(
    services: &AgentsCommandServices,
    agent_name: &str,
    tools: &[String],
) -> Result<(), String> {
    let readonly_tools = readonly_tool_name_set(services);
    let writable_tools: Vec<&str> = tools
        .iter()
        .map(String::as_str)
        .filter(|tool| !readonly_tools.contains(*tool))
        .collect();

    if writable_tools.is_empty() {
        return Ok(());
    }

    Err(format!(
        "Review Sub-Agent '{}' can only use read-only tools; remove writable tools: {}",
        agent_name,
        writable_tools.join(", ")
    ))
}

fn validate_subagent_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("Name cannot be empty".to_string());
    }
    let mut chars = name.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_alphabetic()) {
        return Err("Name must start with a letter".to_string());
    }
    for c in chars {
        if !c.is_ascii_alphanumeric() && c != '-' && c != '_' {
            return Err("Name can only contain letters, numbers, -, _".to_string());
        }
    }
    Ok(())
}

pub async fn create_subagent(
    services: &AgentsCommandServices,
    request: CreateSubagentRequest,
) -> Result<(), String> {
    let name = request.name.trim();
    validate_subagent_name(name)?;
    let workspace = local_workspace_from_request(
        services,
        request.workspace_id.as_deref(),
        request.workspace_path.as_deref(),
    )
    .await?;

    if request.level == SubagentLevel::Project && workspace.is_none() {
        return Err("Project-level Agent requires opening a workspace first".to_string());
    }

    let modes = services.agent_registry.get_modes_info().await;
    let subagents = services
        .agent_registry
        .get_subagents_info(workspace.as_deref())
        .await;
    let existing: std::collections::HashSet<_> = modes
        .iter()
        .map(|m| m.id.as_str().to_lowercase())
        .chain(subagents.iter().map(|s| s.id.as_str().to_lowercase()))
        .collect();
    if existing.contains(name.to_lowercase().as_str()) {
        return Err(format!(
            "Name '{}' conflicts with existing mode or Sub Agent",
            name
        ));
    }

    let pm = services.workspace_service.path_manager();
    let agents_dir = match request.level {
        SubagentLevel::User => pm.user_agents_dir(),
        SubagentLevel::Project => {
            let id = workspace.as_deref().ok_or("Workspace ID not available")?;
            let record = services
                .workspace_service
                .require_workspace(id)
                .await
                .map_err(|error| error.to_string())?;
            pm.project_agents_dir(&record.root_path)
        }
    };

    std::fs::create_dir_all(&agents_dir)
        .map_err(|e| format!("Failed to create directory: {}", e))?;

    let tools = request.tools.filter(|t| !t.is_empty()).unwrap_or_else(|| {
        vec![
            "LS".to_string(),
            "Read".to_string(),
            "Glob".to_string(),
            "Grep".to_string(),
        ]
    });
    let kind = match request.level {
        SubagentLevel::User => CustomSubagentKind::User,
        SubagentLevel::Project => CustomSubagentKind::Project,
    };
    let file_path = agents_dir.join(format!("{}.md", name.to_lowercase()));
    let path_str = file_path.to_string_lossy().to_string();
    if file_path.exists() {
        return Err(format!("File '{}' already exists", path_str));
    }

    let review = request.review.unwrap_or(false);
    if review {
        ensure_subagent_review_tools_are_readonly(services, name, &tools)?;
    }

    let readonly = if review {
        true
    } else {
        request.readonly.unwrap_or(true)
    };
    let mut subagent = CustomSubagent::new(
        name.to_string(),
        request.description.trim().to_string(),
        tools,
        request.prompt.trim().to_string(),
        readonly,
        path_str.clone(),
        kind,
    );
    subagent.set_review(review);
    subagent.save_to_file(None).map_err(|e| e.to_string())?;
    services
        .agent_registry
        .load_custom_agents(workspace.as_deref())
        .await;

    Ok(())
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReloadSubagentsRequest {
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Upgrade-only input for pre-ID clients.
    pub workspace_path: Option<String>,
}

pub async fn reload_subagents(
    services: &AgentsCommandServices,
    request: ReloadSubagentsRequest,
) -> Result<(), String> {
    let workspace_root = local_workspace_from_request(
        services,
        request.workspace_id.as_deref(),
        request.workspace_path.as_deref(),
    )
    .await?
    .ok_or_else(|| "workspaceId is required to reload project subagents".to_string())?;
    services
        .agent_registry
        .load_custom_subagents(workspace_root.as_str())
        .await;
    Ok(())
}

pub async fn list_agent_tool_names(
    services: &AgentsCommandServices,
) -> Result<Vec<String>, String> {
    let names: Vec<String> = services
        .tool_registry
        .iter()
        .map(|t| t.name().to_string())
        .collect();
    Ok(names)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSubagentConfigRequest {
    pub subagent_id: String,
    pub parent_agent_type: Option<String>,
    pub enabled: Option<bool>,
    pub model: Option<String>,
    #[serde(default)]
    pub clear_model_override: bool,
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Upgrade-only input for pre-ID clients.
    pub workspace_path: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSubagentConfigResponse {
    pub availability_updated: bool,
    pub model_updated: bool,
}

pub async fn update_subagent_config(
    services: &AgentsCommandServices,
    request: UpdateSubagentConfigRequest,
) -> Result<UpdateSubagentConfigResponse, String> {
    let subagent_id = &request.subagent_id;
    let workspace = local_workspace_from_request(
        services,
        request.workspace_id.as_deref(),
        request.workspace_path.as_deref(),
    )
    .await?;
    reject_external_subagent_mutation(services, subagent_id, workspace.as_deref())?;
    if let Some(workspace) = workspace.as_deref() {
        services
            .agent_registry
            .load_custom_subagents(workspace)
            .await;
    }

    let mut availability_updated = false;
    let mut model_updated = false;

    if request.model.is_some() && request.clear_model_override {
        return Err("model and clearModelOverride cannot be provided together".to_string());
    }

    if let Some(enabled) = request.enabled {
        let parent_agent_type = request.parent_agent_type.as_deref().ok_or_else(|| {
            "parentAgentType is required when updating subagent availability".to_string()
        })?;
        services
            .agent_registry
            .update_subagent_override(
                parent_agent_type,
                subagent_id,
                enabled,
                workspace.as_deref(),
            )
            .await
            .map_err(|e| format!("Failed to update subagent availability: {}", e))?;
        availability_updated = true;
    }

    if services
        .agent_registry
        .get_custom_subagent_config(subagent_id, workspace.as_deref())
        .is_some()
    {
        if request.model.is_some() || request.clear_model_override {
            services
                .agent_registry
                .update_and_save_custom_subagent_config(
                    subagent_id,
                    request.model,
                    request.clear_model_override,
                    workspace.as_deref(),
                )
                .map_err(|e| format!("Failed to update configuration: {}", e))?;
            model_updated = true;
        }
        Ok(UpdateSubagentConfigResponse {
            availability_updated,
            model_updated,
        })
    } else {
        if services
            .agent_registry
            .has_project_custom_subagent(subagent_id)
        {
            if let Some(workspace) = workspace.as_deref() {
                return Err(format!(
                    "Project Sub-Agent '{}' was not found in workspace '{}'",
                    subagent_id, workspace
                ));
            }

            return Err(format!(
                "workspaceId is required to update project Sub-Agent '{}'",
                subagent_id
            ));
        }

        let config_service = &services.config_service;

        if request.clear_model_override || request.model.is_some() {
            let mut builtin_models: HashMap<String, AgentModelSelection> = config_service
                .get_config(Some("ai.agent_model_selections.subagents.builtin"))
                .await
                .map_err(|e| format!("Failed to read model selections: {e}"))?;
            if request.clear_model_override {
                builtin_models.remove(subagent_id);
            } else {
                let model = request
                    .model
                    .as_deref()
                    .expect("model checked above")
                    .trim();
                let selection = if model == "inherit" {
                    AgentModelSelection::Inherit
                } else {
                    AgentModelSelection::Model {
                        model_ref: model.to_string(),
                    }
                };
                builtin_models.insert(subagent_id.clone(), selection);
            }
            config_service
                .set_config(
                    "ai.agent_model_selections.subagents.builtin",
                    &builtin_models,
                )
                .await
                .map_err(|e| format!("Failed to update model configuration: {}", e))?;
            model_updated = true;
        }

        if model_updated || availability_updated {
            if let Err(e) = openbitfun_core::service::config::reload_global_config().await {
                warn!(
                    "Failed to reload global config after subagent config update: subagent_id={}, error={}",
                    subagent_id, e
                );
            }
        }

        Ok(UpdateSubagentConfigResponse {
            availability_updated,
            model_updated,
        })
    }
}

// ---------------------------------------------------------------------------
// Agent profiles, model list, mode catalog, review team
// ---------------------------------------------------------------------------

pub async fn get_agent_profile_configs(_services: &AgentsCommandServices) -> Result<Value, String> {
    let agent_profiles =
        openbitfun_core::service::config::mode_config_canonicalizer::get_agent_profile_views()
            .await
            .map_err(|e| format!("Failed to get agent profile configs: {}", e))?;
    serde_json::to_value(agent_profiles)
        .map_err(|e| format!("Failed to serialize agent profile configs: {}", e))
}

pub async fn get_agent_profile_config(
    _services: &AgentsCommandServices,
    agent_id: &str,
) -> Result<Value, String> {
    let config =
        openbitfun_core::service::config::mode_config_canonicalizer::get_agent_profile_view(
            agent_id,
        )
        .await
        .map_err(|e| format!("Failed to get agent profile config: {}", e))?;
    serde_json::to_value(config)
        .map_err(|e| format!("Failed to serialize agent profile config: {}", e))
}

pub async fn set_agent_profile_config(
    _services: &AgentsCommandServices,
    agent_id: &str,
    config: Value,
) -> Result<String, String> {
    match openbitfun_core::service::config::mode_config_canonicalizer::persist_agent_profile_from_value(
        agent_id, config,
    )
    .await
    {
        Ok(_) => Ok(format!("Agent profile for '{}' set successfully", agent_id)),
        Err(e) => {
            log::error!(
                "Failed to set agent profile config: agent_id={}, error={}",
                agent_id,
                e
            );
            Err(format!("Failed to set agent profile config: {}", e))
        }
    }
}

pub async fn reset_agent_profile_config(
    _services: &AgentsCommandServices,
    agent_id: &str,
) -> Result<String, String> {
    match openbitfun_core::service::config::mode_config_canonicalizer::reset_agent_profile_to_default(
        agent_id,
    )
    .await
    {
        Ok(_) => Ok(format!(
            "Agent profile for '{}' reset successfully",
            agent_id
        )),
        Err(e) => {
            log::error!(
                "Failed to reset agent profile config: agent_id={}, error={}",
                agent_id,
                e
            );
            Err(format!("Failed to reset agent profile config: {}", e))
        }
    }
}

pub async fn canonicalize_agent_profile_configs(
    _services: &AgentsCommandServices,
) -> Result<Value, String> {
    match openbitfun_core::service::config::mode_config_canonicalizer::canonicalize_agent_profile_configs(
    )
    .await
    {
        Ok(report) => {
            log::info!(
                "Agent profile configs canonicalized: removed_profiles={}, updated_profiles={}",
                report.removed_profile_configs.len(),
                report.updated_profiles.len()
            );
            serde_json::to_value(report)
                .map_err(|e| format!("Failed to serialize canonicalization report: {}", e))
        }
        Err(e) => {
            log::error!("Failed to canonicalize agent profile configs: {}", e);
            Err(format!("Failed to canonicalize agent profile configs: {}", e))
        }
    }
}

pub async fn get_model_configs(
    services: &AgentsCommandServices,
) -> Result<Vec<serde_json::Value>, String> {
    let config_service = &services.config_service;
    match config_service.get_ai_models().await {
        Ok(models) => Ok(models
            .into_iter()
            .map(|model| serde_json::to_value(model).unwrap_or_default())
            .collect()),
        Err(e) => {
            log::error!("Failed to get AI model configs: {}", e);
            Err(format!("Failed to get model configurations: {}", e))
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetAvailableModesRequest {
    pub include_subagent_counts: Option<bool>,
    pub workspace_id: Option<String>,
    pub workspace_path: Option<String>,
    pub remote_connection_id: Option<String>,
    pub remote_ssh_host: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeInfoDTO {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manageable_subagent_count: Option<usize>,
    pub id: String,
    pub name: String,
    pub description: String,
    pub is_readonly: bool,
    pub tool_count: usize,
    pub default_tools: Vec<String>,
    pub prompt_cache_scope_key: String,
    pub config_profile_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_profile_label: Option<String>,
    #[serde(default)]
    pub config_profile_member_mode_ids: Vec<String>,
    pub source: AgentSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

fn local_mode_catalog_scope(record: &WorkspaceInfo) -> Option<DesktopSessionScopeRequest> {
    if record.workspace_kind == WorkspaceKind::Remote {
        return None;
    }
    Some(DesktopSessionScopeRequest {
        workspace_id: Some(record.id.clone()),
        workspace_path: record.root_path.to_string_lossy().into_owned(),
        remote_connection_id: None,
        remote_ssh_host: None,
    })
}

/// The mode catalog. `runtime` is the product runtime whose session
/// application activates configured plugins; a host without it still serves
/// the catalog (activation is an enrichment, not the source of truth).
pub async fn get_available_modes(
    services: &AgentsCommandServices,
    runtime: Option<&DesktopRuntimeContext>,
    request: Option<GetAvailableModesRequest>,
) -> Result<Vec<ModeInfoDTO>, String> {
    let request = request.unwrap_or_default();
    let workspace = if request.workspace_id.is_some() || request.workspace_path.is_some() {
        services
            .workspace_service
            .resolve_legacy_workspace_reference(
                request.workspace_id.as_deref(),
                request.workspace_path.as_deref().unwrap_or_default(),
                request.remote_connection_id.as_deref(),
                request.remote_ssh_host.as_deref(),
            )
            .await
            .map_err(|error| error.to_string())?
            .ok_or("Unknown workspace reference")
            .map(Some)?
    } else {
        None
    };
    let external_sources_supported = workspace.as_ref().is_some_and(|record| {
        record.workspace_kind != openbitfun_core::service::workspace::WorkspaceKind::Remote
    });
    let local_scope = workspace.as_ref().and_then(local_mode_catalog_scope);
    if let Some(scope) = local_scope {
        match runtime {
            Some(runtime) => {
                if let Err(error) = runtime
                    .session_application()
                    .ensure_configured_plugin_instance(scope)
                    .await
                {
                    openbitfun_core::plugin_host::report_configured_plugin_activation_failure(
                        "Desktop mode catalog",
                        workspace.as_ref().map(|record| record.id.as_str()),
                        error,
                    )
                    .await;
                }
            }
            None => {
                debug!(
                    "Mode catalog served without the product runtime; configured plugins are not activated"
                );
            }
        }
        match services.ensure_external_sources {
            Some(ensure) => {
                if let Err(error) = ensure(workspace.as_ref().map(|record| record.id.clone())).await
                {
                    warn!("Failed to initialize external agent sources for mode selector: {error}");
                }
            }
            None => {
                debug!(
                    "Mode catalog served without external-source coordination; the snapshot is not refreshed"
                );
            }
        }
    }
    let mode_infos = services
        .agent_registry
        .get_modes_info_for_workspace(
            workspace.as_ref().map(|record| record.id.as_str()),
            external_sources_supported,
        )
        .await;

    let counts = if request.include_subagent_counts == Some(true) {
        Some(
            services
                .agent_registry
                .mode_manageable_subagent_counts(
                    &mode_infos,
                    workspace.as_ref().map(|record| record.id.as_str()),
                    external_sources_supported,
                )
                .await,
        )
    } else {
        None
    };
    let dtos: Vec<ModeInfoDTO> = mode_infos
        .into_iter()
        .map(|info| {
            let config_profile_id = info
                .config_profile_id
                .clone()
                .unwrap_or_else(|| info.id.clone());
            ModeInfoDTO {
                manageable_subagent_count: counts
                    .as_ref()
                    .and_then(|counts| counts.get(&config_profile_id))
                    .copied(),
                id: info.id,
                name: info.name,
                description: info.description,
                is_readonly: info.is_readonly,
                tool_count: info.tool_count,
                default_tools: info.default_tools,
                prompt_cache_scope_key: info.prompt_cache_scope_key,
                config_profile_id,
                config_profile_label: info.config_profile_label,
                config_profile_member_mode_ids: info.config_profile_member_mode_ids,
                source: info.source,
                path: info.path,
                model: info.model,
            }
        })
        .collect();

    Ok(dtos)
}

pub fn get_default_review_team_definition() -> ReviewTeamDefinition {
    default_review_team_definition()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_agent_id_validation_matches_the_desktop_rules() {
        assert!(validate_agent_id("review-agent").is_ok());
        assert!(validate_agent_id("Agent_1").is_ok());
        assert!(validate_agent_id("1agent").is_err());
        assert!(validate_agent_id("bad id").is_err());
        assert!(validate_agent_id(" ").is_err());
    }

    #[test]
    fn the_subagent_name_validation_matches_the_desktop_rules() {
        assert!(validate_subagent_name("review").is_ok());
        assert!(validate_subagent_name("a-b_c").is_ok());
        assert!(validate_subagent_name("").is_err());
        assert!(validate_subagent_name("1a").is_err());
        assert!(validate_subagent_name("a.b").is_err());
    }

    #[test]
    fn the_desktop_wire_shapes_parse() {
        let request: ListSubagentsRequest = serde_json::from_value(serde_json::json!({
            "workspaceId": "ws", "workspacePath": "/root"
        }))
        .unwrap();
        assert_eq!(request.workspace_id.as_deref(), Some("ws"));
        assert!(request.source.is_none());

        let request: UpdateSubagentConfigRequest = serde_json::from_value(serde_json::json!({
            "subagentId": "s1", "model": "openbitfun/default", "clearModelOverride": false
        }))
        .unwrap();
        assert_eq!(request.subagent_id, "s1");
        assert!(!request.clear_model_override);

        let request: GetAvailableModesRequest =
            serde_json::from_value(serde_json::json!({ "includeSubagentCounts": true })).unwrap();
        assert_eq!(request.include_subagent_counts, Some(true));
        assert!(request.workspace_id.is_none());
    }

    #[test]
    fn the_mode_dto_keeps_the_desktop_field_names() {
        let dto = ModeInfoDTO {
            manageable_subagent_count: Some(2),
            id: "Agent".into(),
            name: "Agent".into(),
            description: "desc".into(),
            is_readonly: false,
            tool_count: 3,
            default_tools: vec!["Read".into()],
            prompt_cache_scope_key: "agent".into(),
            config_profile_id: "Agent".into(),
            config_profile_label: None,
            config_profile_member_mode_ids: Vec::new(),
            source: AgentSource::Builtin,
            path: None,
            model: None,
        };
        let value = serde_json::to_value(dto).unwrap();
        assert_eq!(value["manageableSubagentCount"], 2);
        assert_eq!(value["configProfileId"], "Agent");
        assert!(value.get("configProfileLabel").is_none());
        assert!(value.get("path").is_none());
    }

    #[tokio::test]
    async fn the_mode_catalog_scope_follows_the_record_kind() {
        use openbitfun_core::service::workspace::{
            WorkspaceInfo, WorkspaceInfoRuntimeExt, WorkspaceKind, WorkspaceOpenOptions,
        };
        let folder = tempfile::tempdir().unwrap();
        let local = WorkspaceInfo::new_without_worktree(
            folder.path().to_owned(),
            WorkspaceOpenOptions::default(),
        )
        .await
        .unwrap();
        let scope = local_mode_catalog_scope(&local).unwrap();
        assert_eq!(scope.workspace_id.as_deref(), Some(local.id.as_str()));
        let mut remote = local.clone();
        remote.workspace_kind = WorkspaceKind::Remote;
        remote.id = "remote-record".into();
        assert!(local_mode_catalog_scope(&remote).is_none());
    }

    #[test]
    fn the_mode_catalog_activates_plugins_before_reading_the_registry() {
        let source = include_str!("agents.rs").replace("\r\n", "\n");
        let command = source
            .split_once("pub async fn get_available_modes(")
            .expect("mode catalog command")
            .1;
        let activation = command
            .find(".ensure_configured_plugin_instance(")
            .expect("configured plugin activation");
        let catalog_read = command
            .find(".get_modes_info_for_workspace(")
            .expect("registry mode catalog read");
        assert!(activation < catalog_read);
    }
}
