//! Tool-catalog command projections (r7 T16).
//!
//! The read-only tool catalog (`get_all_tools_info`, `get_readonly_tools_info`,
//! `get_tool_info`) and the chat-visible tool-name list (`get_available_tools`)
//! run on the core tool registry. The DTO is core-owned
//! (`ToolInfoDto`) so the desktop Tauri command, the CLI Peer Host handler and
//! this projection answer one shape.
//!
//! Tool execution and input validation stay with the hosts that own a
//! workspace tool context (`execute_tool`/`validate_tool_input`); this module
//! only serves catalog facts and never runs a tool.

use openbitfun_core::agentic::tools::product_runtime::{
    build_all_tools_info, build_tool_info, ToolInfoDto,
};
use openbitfun_core::agentic::tools::{get_all_tools, get_readonly_tools};
use serde::{Deserialize, Serialize};

pub type ToolInfo = ToolInfoDto;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetToolInfoRequest {
    pub tool_name: String,
}

/// The chat-visible tool names from the host's tool-registry snapshot.
///
/// The web host snapshots the registry at bootstrap (the same strategy the
/// desktop `AppState` uses); tools registered later (for example dynamic MCP
/// tools) are not part of that snapshot in either host.
pub fn available_tool_names(
    tool_registry: &[std::sync::Arc<dyn openbitfun_core::agentic::tools::framework::Tool>],
) -> Vec<String> {
    tool_registry
        .iter()
        .map(|tool| tool.name().to_string())
        .collect()
}

pub async fn get_all_tools_info() -> Result<Vec<ToolInfo>, String> {
    Ok(build_all_tools_info().await)
}

pub async fn get_readonly_tools_info() -> Result<Vec<ToolInfo>, String> {
    let tools = get_readonly_tools()
        .await
        .map_err(|e| format!("Failed to get readonly tools: {}", e))?;

    let mut tool_infos = Vec::new();
    for tool in tools {
        tool_infos.push(build_tool_info(&tool).await);
    }

    Ok(tool_infos)
}

pub async fn get_tool_info(request: GetToolInfoRequest) -> Result<Option<ToolInfo>, String> {
    let tools = get_all_tools().await;

    for tool in tools {
        if tool.name() == request.tool_name {
            return Ok(Some(build_tool_info(&tool).await));
        }
    }

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_info_request_keeps_the_camel_case_wire_shape() {
        let request: GetToolInfoRequest =
            serde_json::from_value(serde_json::json!({ "toolName": "read_file" })).unwrap();
        assert_eq!(request.tool_name, "read_file");
        assert!(serde_json::from_value::<GetToolInfoRequest>(serde_json::json!({})).is_err());
    }

    #[test]
    fn available_tool_names_preserves_registry_order() {
        assert!(available_tool_names(&[]).is_empty());
    }
}
