//! r7-webview T20: the detached-dispatch command domain on the GPUI web host.
//!
//! Command bodies live in `openbitfun_product_commands::commands::dispatch`
//! (shared with the desktop). This host has no relay account surface, so
//! `dispatch_list_targets` answers SSH targets only and every device-target
//! command returns the explicit unsupported path instead of a local fallback.

use std::sync::OnceLock;

use serde::Deserialize;
use serde_json::Value;

use openbitfun_core::service::dispatch::{
    DispatchAnswerRequest, DispatchAppendRequest, DispatchConnectionRequest,
    DispatchContinueRequest, DispatchJobRequest, DispatchListJobsRequest,
    DispatchListTargetsRequest, DispatchProbeTargetRequest, DispatchQueryJobRequest,
    DispatchSaveTranscriptRequest, DispatchStatusRequest, DispatchSubmitRequest,
    DispatchSyncResultRequest, DispatchTranscriptRequest,
};
use openbitfun_product_commands::commands::dispatch::{self as shared, DispatchCommandServices};

use super::commands::{block_on, parse, request, to_json};

static SERVICES: OnceLock<DispatchCommandServices> = OnceLock::new();

pub(crate) fn install(services: DispatchCommandServices) -> bool {
    SERVICES.set(services).is_ok()
}

fn require_services() -> Result<&'static DispatchCommandServices, String> {
    SERVICES
        .get()
        .ok_or_else(|| "Detached dispatch services are not initialized on this host".to_string())
}

/// Whether this module owns the command: the controller family plus the
/// target-side host-control-plane family (which this host does not serve).
pub(crate) fn is_dispatch_command(cmd: &str) -> bool {
    cmd.starts_with("dispatch_")
}

#[derive(Deserialize)]
struct RequestArg<T> {
    request: T,
}

pub(crate) fn dispatch(cmd: &str, args: &Value) -> Option<Result<Value, String>> {
    if !is_dispatch_command(cmd) {
        return None;
    }
    Some(dispatch_owned(cmd, args))
}

fn request_of<T: serde::de::DeserializeOwned>(cmd: &str, args: &Value) -> Result<T, String> {
    let envelope: RequestArg<T> = parse(cmd, args)?;
    Ok(envelope.request)
}

fn dispatch_owned(cmd: &str, args: &Value) -> Result<Value, String> {
    // The target-side family is invoked by a remote controller through the peer
    // host bridge, not by this page. This host owns no durable job runner, so
    // it degrades loudly instead of pretending the target executed anything.
    if cmd.starts_with("dispatch_target_") {
        return Err(format!(
            "{cmd} is a target-side host control-plane command; this host does not run the dispatch runner"
        ));
    }
    let services = require_services()?;
    match cmd {
        "dispatch_list_targets" => {
            let request: DispatchListTargetsRequest = request_of(cmd, args)?;
            let targets = block_on(shared::dispatch_list_targets(services, request))??;
            to_json(cmd, targets)
        }
        "dispatch_probe_target" => {
            let request: DispatchProbeTargetRequest = request_of(cmd, args)?;
            let probe = block_on(shared::dispatch_probe_target(services, request))??;
            to_json(cmd, probe)
        }
        "dispatch_sync_model_config" => {
            let request: DispatchConnectionRequest = request_of(cmd, args)?;
            block_on(shared::dispatch_sync_model_config(services, request))??;
            Ok(Value::Null)
        }
        "dispatch_submit" => {
            let request: DispatchSubmitRequest = request_of(cmd, args)?;
            let result = block_on(shared::dispatch_submit(services, request))??;
            to_json(cmd, result)
        }
        "dispatch_status" => {
            let request: DispatchStatusRequest = request_of(cmd, args)?;
            let status = block_on(shared::dispatch_status(services, request))??;
            to_json(cmd, status)
        }
        "dispatch_sync_result" => {
            let request: DispatchSyncResultRequest = request_of(cmd, args)?;
            let result = block_on(shared::dispatch_sync_result(services, request))??;
            to_json(cmd, result)
        }
        "dispatch_continue" => {
            let request: DispatchContinueRequest = request_of(cmd, args)?;
            let result = block_on(shared::dispatch_continue(services, request))??;
            to_json(cmd, result)
        }
        "dispatch_query" => {
            let request: DispatchQueryJobRequest = request_of(cmd, args)?;
            let result = block_on(shared::dispatch_query(services, request))??;
            to_json(cmd, result)
        }
        "dispatch_cancel" => {
            let request: DispatchJobRequest = request_of(cmd, args)?;
            let result = block_on(shared::dispatch_cancel(services, request))??;
            to_json(cmd, result)
        }
        "dispatch_list_jobs" => {
            let request: DispatchListJobsRequest = request_of(cmd, args)?;
            let result = block_on(shared::dispatch_list_jobs(services, request))??;
            to_json(cmd, result)
        }
        "dispatch_answer" => {
            let request: DispatchAnswerRequest = request_of(cmd, args)?;
            let result = block_on(shared::dispatch_answer(services, request))??;
            to_json(cmd, result)
        }
        "dispatch_append" => {
            let request: DispatchAppendRequest = request_of(cmd, args)?;
            let result = block_on(shared::dispatch_append(services, request))??;
            to_json(cmd, result)
        }
        "dispatch_load_transcript" => {
            let request: DispatchTranscriptRequest = request_of(cmd, args)?;
            let transcript = block_on(shared::dispatch_load_transcript(
                services.path_manager.as_ref(),
                request,
            ))??;
            to_json(cmd, transcript)
        }
        "dispatch_save_transcript" => {
            let request: DispatchSaveTranscriptRequest = request_of(cmd, args)?;
            let saved = block_on(shared::dispatch_save_transcript(
                services.path_manager.as_ref(),
                request,
            ))??;
            to_json(cmd, saved)
        }
        other => Err(format!(
            "{other} is not available on the gpui webview host yet"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_covers_the_controller_family_only() {
        for cmd in [
            "dispatch_list_targets",
            "dispatch_submit",
            "dispatch_list_jobs",
            "dispatch_save_transcript",
        ] {
            assert!(is_dispatch_command(cmd), "{cmd}");
            assert!(dispatch(cmd, &Value::Null).is_some(), "{cmd}");
        }
        assert!(dispatch("ssh_connect", &Value::Null).is_none());
        assert!(dispatch("account_status", &Value::Null).is_none());
    }

    #[test]
    fn target_side_commands_degrade_loudly() {
        match dispatch("dispatch_target_submit", &Value::Null) {
            Some(Err(message)) => {
                assert!(message.contains("target-side"), "{message}");
            }
            other => panic!("expected the target-side unsupported path, got {other:?}"),
        }
    }

    #[test]
    fn uninstalled_services_answer_loudly() {
        match dispatch("dispatch_list_jobs", &Value::Null) {
            Some(Err(message)) => assert!(message.contains("not initialized"), "{message}"),
            other => panic!("expected a loud missing-service error, got {other:?}"),
        }
    }

    #[test]
    fn request_envelope_matches_the_frontend_shape() {
        let request: DispatchListTargetsRequest = request_of(
            "dispatch_list_targets",
            &serde_json::json!({
                "request": { "sshOnly": true }
            }),
        )
        .expect("envelope");
        assert!(request.ssh_only);
    }
}
