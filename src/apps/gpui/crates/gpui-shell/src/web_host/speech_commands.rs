//! Local speech commands (desktop `speech_api.rs` parity) over the shared
//! `SpeechService`: the model inventory (list / download / cancel / delete /
//! verify) and the microphone input session (start / append / finish /
//! cancel). Download progress and model status changes reach the page through
//! the same two events the desktop emits.
//!
//! The realtime voice-call half of the desktop surface (`speech-realtime`) is
//! not wired on this host yet and answers an explicit unsupported error
//! instead of a missing-command failure.
//!
//! Every command here is deferred ([`super::deferred`]): a model download or
//! a file verification must not hold the UI thread.

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use std::future::Future;
use std::sync::Arc;

use openbitfun_core_types::speech::{
    SpeechAppendAudioChunkRequest, SpeechCancelInputSessionRequest,
    SpeechCancelModelDownloadRequest, SpeechDeleteModelRequest, SpeechDownloadModelRequest,
    SpeechFinishInputSessionRequest, SpeechModelProgressEvent, SpeechModelStatus,
    SpeechStartInputSessionRequest, SpeechVerifyModelRequest,
};
use openbitfun_events::{SPEECH_MODEL_PROGRESS_EVENT, SPEECH_MODEL_STATUS_CHANGED_EVENT};
use openbitfun_services_integrations::speech::{SpeechResult, SpeechService};

use super::commands::{block_on, parse, request, require_context, to_json};
use super::event_pump::push_frontend_event;

/// The realtime voice-call commands the desktop serves through
/// `speech-realtime`. Listed so the refusal stays in step with the page's
/// `SpeechAPI` realtime half.
const REALTIME_COMMANDS: [&str; 7] = [
    "speech_start_realtime_session",
    "speech_append_realtime_audio",
    "speech_commit_realtime_audio",
    "speech_send_realtime_tool_result",
    "speech_speak_realtime_text",
    "speech_cancel_realtime_response",
    "speech_close_realtime_session",
];

/// The desktop `emit_status`: one model status change on the page's wire name.
fn emit_status(status: &SpeechModelStatus) {
    match serde_json::to_value(status) {
        Ok(payload) => {
            push_frontend_event(SPEECH_MODEL_STATUS_CHANGED_EVENT, payload);
        }
        Err(error) => {
            tracing::warn!(
                target: "web_host",
                "Failed to serialize a speech model status event: {error}"
            );
        }
    }
}

/// One request/response command over the host's speech service. `failure`
/// names the operation in the error text the way the desktop command does.
/// The call owns its service handle inside the future it returns.
fn speech_call<T, R, F>(
    cmd: &str,
    payload: &Value,
    failure: &str,
    call: impl FnOnce(Arc<SpeechService>, T) -> F,
) -> Result<Value, String>
where
    T: DeserializeOwned,
    R: Serialize,
    F: Future<Output = SpeechResult<R>>,
{
    let service = require_context()?.speech.clone();
    let parsed: T = parse(cmd, payload)?;
    let value = block_on(call(service, parsed))?.map_err(|error| format!("{failure}: {error}"))?;
    to_json(cmd, value)
}

/// A command that answers a model status and tells the page it changed.
fn status_call<T, F>(
    cmd: &str,
    payload: &Value,
    failure: &str,
    call: impl FnOnce(Arc<SpeechService>, T) -> F,
) -> Result<Value, String>
where
    T: DeserializeOwned,
    F: Future<Output = SpeechResult<SpeechModelStatus>>,
{
    let service = require_context()?.speech.clone();
    let parsed: T = parse(cmd, payload)?;
    let status = block_on(call(service, parsed))?.map_err(|error| format!("{failure}: {error}"))?;
    emit_status(&status);
    to_json(cmd, status)
}

fn list_models() -> Result<Value, String> {
    let service = require_context()?.speech.clone();
    let response = block_on(service.list_models())?
        .map_err(|error| format!("Failed to list speech models: {error}"))?;
    to_json("speech_list_models", response)
}

fn download_model(payload: &Value) -> Result<Value, String> {
    let service = require_context()?.speech.clone();
    let parsed: SpeechDownloadModelRequest = parse("speech_download_model", payload)?;
    let status = block_on(
        service.download_model(
            parsed,
            |event: SpeechModelProgressEvent| match serde_json::to_value(&event) {
                Ok(payload) => {
                    push_frontend_event(SPEECH_MODEL_PROGRESS_EVENT, payload);
                }
                Err(error) => {
                    tracing::warn!(
                        target: "web_host",
                        "Failed to serialize a speech model progress event: {error}"
                    );
                }
            },
        ),
    )?
    .map_err(|error| format!("Failed to download speech model: {error}"))?;
    emit_status(&status);
    to_json("speech_download_model", status)
}

pub(crate) fn dispatch(cmd: &str, args: &Value) -> Option<Result<Value, String>> {
    let payload = request(args);
    if REALTIME_COMMANDS.contains(&cmd) {
        return Some(Err(format!(
            "{cmd} is not available on the gpui webview host yet"
        )));
    }
    let outcome = match cmd {
        "speech_list_models" => list_models(),
        "speech_download_model" => download_model(payload),
        "speech_cancel_model_download" => status_call(
            cmd,
            payload,
            "Failed to cancel speech model download",
            |service, parsed: SpeechCancelModelDownloadRequest| async move {
                service.cancel_model_download(parsed).await
            },
        ),
        "speech_delete_model" => status_call(
            cmd,
            payload,
            "Failed to delete speech model",
            |service, parsed: SpeechDeleteModelRequest| async move {
                service.delete_model(parsed).await
            },
        ),
        "speech_verify_model" => status_call(
            cmd,
            payload,
            "Failed to verify speech model",
            |service, parsed: SpeechVerifyModelRequest| async move {
                service.verify_model(parsed).await
            },
        ),
        "speech_start_input_session" => speech_call(
            cmd,
            payload,
            "Failed to start speech input session",
            |service, parsed: SpeechStartInputSessionRequest| async move {
                service.start_input_session(parsed).await
            },
        ),
        "speech_append_audio_chunk" => speech_call(
            cmd,
            payload,
            "Failed to append speech audio chunk",
            |service, parsed: SpeechAppendAudioChunkRequest| async move {
                service.append_audio_chunk(parsed).await
            },
        ),
        "speech_finish_input_session" => speech_call(
            cmd,
            payload,
            "Failed to transcribe speech input",
            |service, parsed: SpeechFinishInputSessionRequest| async move {
                service.finish_input_session(parsed).await
            },
        ),
        "speech_cancel_input_session" => speech_call(
            cmd,
            payload,
            "Failed to cancel speech input session",
            |service, parsed: SpeechCancelInputSessionRequest| async move {
                service.cancel_input_session(parsed).await
            },
        ),
        _ => return None,
    };
    Some(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_speech_commands_are_owned_by_this_table() {
        for cmd in [
            "speech_list_models",
            "speech_download_model",
            "speech_cancel_model_download",
            "speech_delete_model",
            "speech_verify_model",
            "speech_start_input_session",
            "speech_append_audio_chunk",
            "speech_finish_input_session",
            "speech_cancel_input_session",
        ] {
            assert!(
                dispatch(cmd, &serde_json::json!({ "request": {} })).is_some(),
                "{cmd} must be owned by the speech table"
            );
        }
        assert!(dispatch("speech_telemetry", &serde_json::json!({})).is_none());
    }

    #[test]
    fn realtime_commands_refuse_explicitly() {
        for cmd in REALTIME_COMMANDS {
            let outcome = dispatch(cmd, &serde_json::json!({ "request": {} }))
                .expect("a refusal is an answer, not a missing command");
            assert_eq!(
                outcome,
                Err(format!(
                    "{cmd} is not available on the gpui webview host yet"
                ))
            );
        }
    }

    #[test]
    fn an_unassembled_context_reports_the_missing_service() {
        let outcome = dispatch("speech_list_models", &Value::Null).expect("owned by this table");
        assert_eq!(
            outcome,
            Err("the product command context is not assembled yet".to_string())
        );
    }
}
