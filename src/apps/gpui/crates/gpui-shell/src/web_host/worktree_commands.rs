//! Managed worktree commands (desktop `worktree_api.rs` parity) over the
//! neutral product projection.
//!
//! The page refreshes its lists through the `worktree://changed` event the
//! worktree service emits on the global backend bus, which the runtime's
//! emitter already forwards to the face.
//!
//! Every command here is deferred ([`super::deferred`]): the operations run
//! Git and touch the filesystem. A failure keeps the desktop's structured
//! `WorktreeError` wire shape as JSON text — the form the page's
//! `toWorktreeCommandError` reads — so `code` and `recoveryPath` survive.

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

use openbitfun_core::service::worktree::{
    WorktreeCreateBranchRequest, WorktreeCreateRequest, WorktreeListRequest,
    WorktreeProjectListRequest, WorktreePromoteRequest, WorktreeRecreateRequest,
    WorktreeRemoveRequest, WorktreeSessionBindingRequest,
};
use openbitfun_core_types::WorktreeError;
use openbitfun_product_commands::commands::worktree;
use std::future::Future;

use super::commands::{block_on, parse, request, to_json};

/// The structured error as the desktop serializes it for the page.
fn worktree_error(error: WorktreeError) -> String {
    serde_json::to_string(&error).unwrap_or_else(|_| error.to_string())
}

/// Parse the request, run the neutral body on the process runtime and
/// serialize its answer.
fn run<T, R, F>(cmd: &str, payload: &Value, body: impl FnOnce(T) -> F) -> Result<Value, String>
where
    T: DeserializeOwned,
    R: Serialize,
    F: Future<Output = Result<R, WorktreeError>>,
{
    let request: T = parse(cmd, payload)?;
    let value = block_on(body(request))?.map_err(worktree_error)?;
    to_json(cmd, value)
}

pub(crate) fn dispatch(cmd: &str, args: &Value) -> Option<Result<Value, String>> {
    let payload = request(args);
    let outcome = match cmd {
        "worktree_list" => run(cmd, payload, worktree::worktree_list),
        "worktree_list_projects" => run(cmd, payload, worktree::worktree_list_projects),
        "worktree_create" => run(cmd, payload, worktree::worktree_create),
        "worktree_create_branch" => run(cmd, payload, worktree::worktree_create_branch),
        "worktree_promote" => run(cmd, payload, worktree::worktree_promote),
        "worktree_remove" => run(cmd, payload, worktree::worktree_remove),
        "worktree_bind_session" => run(cmd, payload, worktree::worktree_bind_session),
        "worktree_recreate" => run(cmd, payload, worktree::worktree_recreate),
        _ => return None,
    };
    Some(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_worktree_command_the_page_sends_belongs_to_this_table() {
        // The coverage ratchet cannot see these names (the page routes them
        // through `invokeWorktree(command)`), so the family is pinned here.
        for cmd in [
            "worktree_list",
            "worktree_list_projects",
            "worktree_create",
            "worktree_create_branch",
            "worktree_promote",
            "worktree_remove",
            "worktree_bind_session",
            "worktree_recreate",
        ] {
            assert!(
                dispatch(cmd, &serde_json::json!({ "request": {} })).is_some(),
                "{cmd} must be owned by the worktree table"
            );
        }
        assert!(dispatch("worktree_purge", &serde_json::json!({})).is_none());
    }

    #[test]
    fn an_unassembled_context_answers_the_documented_failure_not_a_panic() {
        // Without the product context the neutral bodies cannot run; the
        // command stays owned and reports why.
        let outcome = dispatch(
            "worktree_list_projects",
            &serde_json::json!({ "request": {} }),
        )
        .expect("owned by this table");
        assert_eq!(
            outcome,
            Err("the product command context is not assembled yet".to_string())
        );
    }

    #[test]
    fn worktree_errors_keep_the_structured_wire_shape() {
        let error = WorktreeError {
            code: openbitfun_core_types::WorktreeErrorCode::RemoteUnsupported,
            message: "Managed worktrees are not supported for remote SSH workspaces yet"
                .to_string(),
            recovery_path: None,
        };
        let text = worktree_error(error);
        let value: Value = serde_json::from_str(&text).expect("JSON text");
        // The page's `toWorktreeCommandError` keys on `code` + `message`.
        assert_eq!(value["code"], "remote_unsupported");
        assert!(value["message"].is_string());
    }
}
