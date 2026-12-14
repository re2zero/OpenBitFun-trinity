//! Deferred command replies.
//!
//! The dtk bridge answers an `invoke` on the GPUI main thread, so a command
//! body that waits on the network, a model download or a slow Git operation
//! would freeze every window until it returns. The commands listed in
//! [`is_deferred`] run on a worker thread instead: the hook acknowledges at
//! once with `{__gpuiHostDeferred__: token}` and the outcome arrives as a
//! `host:invoke-result` event (`{token, result}` or `{token, error}`). The
//! page adapter (`src/web-ui/src/platform/gpui-host/runtime.ts`) holds the
//! invoke promise until that event names the token.
//!
//! A deferred failure carries its own message: the bridge can only report a
//! synchronous failure as its fixed `unhandled by host hook` text, which hid
//! whether a command was missing or merely failed.
//!
//! A deferred command runs the cx-free half of the dispatch chain
//! ([`super::ipc::invoke_plain`]) on its thread, so its body must not touch
//! the GPUI `App`. Only commands whose whole chain is thread-safe belong on
//! the list.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value};

use super::event_pump::push_frontend_event;

/// The sole key of the acknowledgement object (the page adapter's
/// `DEFERRED_REPLY_KEY`).
pub(crate) const DEFERRED_REPLY_KEY: &str = "__gpuiHostDeferred__";

/// The control event a deferred outcome arrives under. `host:` events are
/// transport control, not product events: they reach the page without an
/// `event.listen` subscription.
pub(crate) const INVOKE_RESULT_EVENT: &str = "host:invoke-result";

/// The bridge's fixed error text for an `invoke` no host table owns
/// (dtk-gpui `webview/src/bridge/mod.rs`); a deferred unknown command answers
/// the same so the page cannot tell the two paths apart.
pub(crate) const UNHANDLED_INVOKE: &str = "unhandled by host hook: invoke";

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(0);

/// Commands the host answers off the UI thread: provider model listing and
/// connection tests, the speech model inventory, downloads and input
/// sessions, and the Git worktree operations. The two realtime-config reads
/// and writes keep their `speech_` prefix but are plain config service calls,
/// so they stay on the synchronous path.
pub(crate) fn is_deferred(cmd: &str) -> bool {
    if matches!(
        cmd,
        "speech_get_realtime_config" | "speech_save_realtime_config"
    ) {
        return false;
    }
    cmd.starts_with("speech_")
        || cmd.starts_with("worktree_")
        || matches!(
            cmd,
            "list_ai_models_by_config" | "test_ai_config_connection"
        )
        // A desktop-parity domain only calls services, so its whole table
        // runs off the UI thread.
        || super::parity::domain_of(cmd).is_some()
}

/// The acknowledgement the hook answers for a deferred command.
pub(crate) fn acknowledgement(token: u64) -> Value {
    json!({ DEFERRED_REPLY_KEY: token })
}

/// Deliver one deferred outcome to the page. `None` repeats the bridge's
/// unknown-command error; a failure keeps its message.
pub(crate) fn deliver(token: u64, cmd: &str, outcome: Option<Result<Value, String>>) {
    let summary = match &outcome {
        Some(Ok(value)) => {
            let text = value.to_string();
            let cut = text.char_indices().nth(240).map_or(text.len(), |(i, _)| i);
            text[..cut].to_string()
        }
        Some(Err(error)) => format!("<error> {error}"),
        None => "<error>".to_string(),
    };
    tracing::debug!(target: "web_host", "invoke {cmd} -> deferred {summary}");
    let payload = outcome_payload(token, &outcome);
    if !push_frontend_event(INVOKE_RESULT_EVENT, payload) {
        tracing::warn!(
            target: "web_host",
            "Deferred reply dropped before the face hop is wired: token={token} command={cmd}"
        );
    }
}

/// Take a deferred command to a worker thread and return its acknowledgement.
/// The handle yields the outcome the thread delivered, so a test can wait for
/// it; production drops it.
///
/// The acknowledgement is always returned before any outcome can be
/// delivered, so the page registers the token first. When the thread cannot
/// start nothing was acknowledged: the caller answers on its own thread.
pub(crate) fn spawn(
    cmd: &str,
    args: &Value,
    body: impl FnOnce(&str, &Value) -> Option<Result<Value, String>> + Send + 'static,
) -> std::io::Result<(
    Value,
    std::thread::JoinHandle<Option<Result<Value, String>>>,
)> {
    let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    let owned_cmd = cmd.to_string();
    let owned_args = args.clone();
    let worker = std::thread::Builder::new()
        .name("web-host-command".to_string())
        .spawn(move || {
            // A panic must not leave the page waiting on a token that never
            // answers.
            let outcome = match catch_unwind(AssertUnwindSafe(|| body(&owned_cmd, &owned_args))) {
                Ok(outcome) => outcome,
                Err(payload) => {
                    let message = payload
                        .downcast_ref::<&str>()
                        .map(|text| (*text).to_string())
                        .or_else(|| payload.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "unknown panic payload".to_string());
                    Some(Err(format!("web host command panicked: {message}")))
                }
            };
            deliver(token, &owned_cmd, outcome.clone());
            outcome
        })?;
    Ok((acknowledgement(token), worker))
}

/// The event payload for one outcome (`{token, result}` / `{token, error}`).
fn outcome_payload(token: u64, outcome: &Option<Result<Value, String>>) -> Value {
    match outcome {
        Some(Ok(result)) => json!({ "token": token, "result": result }),
        Some(Err(error)) => json!({ "token": token, "error": error }),
        None => json!({ "token": token, "error": UNHANDLED_INVOKE }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deferred_families_stay_explicit() {
        // Every command added here runs off the UI thread; its whole dispatch
        // chain must be thread-safe (see the module docs).
        assert!(is_deferred("speech_list_models"));
        assert!(is_deferred("worktree_list_projects"));
        assert!(is_deferred("list_ai_models_by_config"));
        assert!(is_deferred("test_ai_config_connection"));
        // Plain config service calls keep their synchronous answer.
        assert!(!is_deferred("speech_get_realtime_config"));
        assert!(!is_deferred("speech_save_realtime_config"));
        assert!(!is_deferred("worktree"));
        assert!(!is_deferred("get_config"));
        assert!(!is_deferred("set_config"));
        assert!(!is_deferred("start_dialog_turn"));
    }

    #[test]
    fn acknowledgement_carries_only_the_token_key() {
        let reply = acknowledgement(11);
        assert_eq!(reply, json!({ DEFERRED_REPLY_KEY: 11 }));
        // The page adapter treats a reply as deferred only when the key is
        // its sole content.
        assert_eq!(reply.as_object().map(|object| object.len()), Some(1));
    }

    #[test]
    fn outcome_payload_shapes_match_the_page_adapter() {
        let ok = Some(Ok(json!({ "models": [] })));
        assert_eq!(
            outcome_payload(4, &ok),
            json!({ "token": 4, "result": { "models": [] } })
        );
        // A null result is a resolved reply, not a missing one.
        let null = Some(Ok(Value::Null));
        assert_eq!(
            outcome_payload(5, &null),
            json!({ "token": 5, "result": null })
        );
        let failed = Some(Err("worktree is busy".to_string()));
        assert_eq!(
            outcome_payload(6, &failed),
            json!({ "token": 6, "error": "worktree is busy" })
        );
        // An unknown deferred command repeats the bridge's own error text.
        assert_eq!(
            outcome_payload(7, &None),
            json!({ "token": 7, "error": UNHANDLED_INVOKE })
        );
    }

    #[test]
    fn the_worker_runs_the_body_off_the_ui_thread_and_reports_the_outcome() {
        let (reply, worker) = spawn("worktree_list", &json!({}), |cmd, args| {
            assert_eq!(cmd, "worktree_list");
            assert!(args.is_object());
            assert_eq!(std::thread::current().name(), Some("web-host-command"));
            Some(Ok(json!([{"worktreeId": "w-1"}])))
        })
        .expect("worker thread");
        // The acknowledgement is returned before the body's outcome exists.
        assert_eq!(reply.as_object().map(|object| object.len()), Some(1));
        let token = reply[DEFERRED_REPLY_KEY].as_u64().expect("token");
        let outcome = worker.join().expect("worker finished");
        assert_eq!(
            outcome_payload(token, &outcome),
            json!({ "token": token, "result": [{"worktreeId": "w-1"}] })
        );
    }

    #[test]
    fn a_panicking_body_still_answers() {
        let (_reply, worker) = spawn("speech_list_models", &Value::Null, |_, _| panic!("boom"))
            .expect("worker thread");
        let outcome = worker.join().expect("the panic is caught");
        let message = outcome
            .expect("an outcome")
            .expect_err("a panic is a failure, not a result");
        assert!(
            message.starts_with("web host command panicked: boom"),
            "{message}"
        );
    }

    #[test]
    fn tokens_never_repeat() {
        let first = acknowledgement(NEXT_TOKEN.fetch_add(1, Ordering::Relaxed));
        let second = acknowledgement(NEXT_TOKEN.fetch_add(1, Ordering::Relaxed));
        assert_ne!(first[DEFERRED_REPLY_KEY], second[DEFERRED_REPLY_KEY]);
    }
}
