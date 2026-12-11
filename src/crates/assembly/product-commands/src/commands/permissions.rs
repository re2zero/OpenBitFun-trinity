//! Permission-mailbox commands (r7 T9).
//!
//! The desktop Tauri handlers and the GPUI web host share these request/reply
//! projections; the pending snapshot, live subscription, and reply routing all
//! stay on the Agent Runtime SDK facade (the process-wide permission manager
//! is shared, so any host facade answers into the same mailbox).

use openbitfun_agent_runtime::sdk::{
    AgentRuntime, PermissionReply, PermissionRequest, RuntimeError,
};
use serde::Deserialize;

/// Reply vocabulary of the frontend permission card (`once|always|reject`).
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionReplyKind {
    Once,
    Always,
    Reject,
}

/// One permission answer: the request, the reply, and the optional feedback
/// (reject) or edited tool input (one-time approval).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionResponseRequest {
    pub request_id: String,
    pub reply: PermissionReplyKind,
    pub feedback: Option<String>,
    #[serde(default)]
    pub updated_input: Option<serde_json::Value>,
}

fn runtime_runtime_error(error: RuntimeError) -> String {
    error.into_message()
}

/// Map the transport request onto the SDK reply shape. Edited input requires a
/// one-time approval and an object payload, exactly as the desktop contract.
pub fn permission_reply(request: PermissionResponseRequest) -> Result<PermissionReply, String> {
    if let Some(updated_input) = request.updated_input {
        if !matches!(request.reply, PermissionReplyKind::Once) || !updated_input.is_object() {
            return Err("Edited input requires a one-time approval and an object".to_string());
        }
        return Ok(PermissionReply::OnceWithInput { updated_input });
    }
    Ok(match request.reply {
        PermissionReplyKind::Once => PermissionReply::Once,
        PermissionReplyKind::Always => PermissionReply::Always,
        PermissionReplyKind::Reject => PermissionReply::Reject {
            feedback: request.feedback,
        },
    })
}

/// The pending permission snapshot (`list_pending_permission_requests`).
pub fn list_pending_permission_requests(
    runtime: &AgentRuntime,
) -> Result<Vec<PermissionRequest>, String> {
    runtime
        .pending_permission_requests()
        .map_err(runtime_runtime_error)
}

/// Answer one pending request (`respond_permission`).
pub async fn respond_permission(
    runtime: &AgentRuntime,
    request: PermissionResponseRequest,
) -> Result<(), String> {
    let request_id = request.request_id.clone();
    let reply = permission_reply(request)?;
    runtime
        .respond_permission(&request_id, reply)
        .await
        .map_err(runtime_runtime_error)
}

/// Answer one request and every pending sibling it resolves
/// (`respond_permission_batch`); returns the resolved request ids.
pub async fn respond_permission_batch(
    runtime: &AgentRuntime,
    request: PermissionResponseRequest,
) -> Result<Vec<String>, String> {
    let request_id = request.request_id.clone();
    let reply = permission_reply(request)?;
    runtime
        .respond_permission_batch(&request_id, reply)
        .await
        .map_err(runtime_runtime_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn request(reply: PermissionReplyKind) -> PermissionResponseRequest {
        PermissionResponseRequest {
            request_id: "req-1".to_string(),
            reply,
            feedback: None,
            updated_input: None,
        }
    }

    #[test]
    fn plain_replies_map_to_the_sdk_vocabulary() {
        assert!(matches!(
            permission_reply(request(PermissionReplyKind::Once)).unwrap(),
            PermissionReply::Once
        ));
        assert!(matches!(
            permission_reply(request(PermissionReplyKind::Always)).unwrap(),
            PermissionReply::Always
        ));
        let reject = PermissionResponseRequest {
            feedback: Some("not this time".to_string()),
            ..request(PermissionReplyKind::Reject)
        };
        match permission_reply(reject).unwrap() {
            PermissionReply::Reject { feedback } => {
                assert_eq!(feedback.as_deref(), Some("not this time"));
            }
            other => panic!("expected reject, got {other:?}"),
        }
    }

    #[test]
    fn edited_input_requires_once_and_an_object() {
        let edited = PermissionResponseRequest {
            updated_input: Some(json!({ "command": "ls" })),
            ..request(PermissionReplyKind::Once)
        };
        assert!(matches!(
            permission_reply(edited).unwrap(),
            PermissionReply::OnceWithInput { .. }
        ));

        let wrong_kind = PermissionResponseRequest {
            updated_input: Some(json!({})),
            ..request(PermissionReplyKind::Always)
        };
        assert!(permission_reply(wrong_kind).is_err());

        let wrong_shape = PermissionResponseRequest {
            updated_input: Some(json!("not an object")),
            ..request(PermissionReplyKind::Once)
        };
        assert!(permission_reply(wrong_shape).is_err());
    }

    #[test]
    fn wire_shape_is_camel_case_with_snake_reply() {
        let value = serde_json::to_value(json!({
            "requestId": "req-9",
            "reply": "once",
            "updatedInput": { "a": 1 }
        }))
        .unwrap();
        let parsed: PermissionResponseRequest = serde_json::from_value(value).unwrap();
        assert_eq!(parsed.request_id, "req-9");
        assert!(matches!(parsed.reply, PermissionReplyKind::Once));
        assert!(parsed.updated_input.is_some());
    }
}
