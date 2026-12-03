//! Host verifier: runs a work item's acceptance command inside the session
//! workspace and turns its exit code into ledger state.
//!
//! The ledger stays the source of truth: the verifier reads the acceptance
//! command from the work item, executes it in the given workspace, and applies
//! the result through the service — exit 0 promotes the item to `Verified`
//! (which records `item_verified`), any non-zero exit or a timeout reports
//! `Failed` (which records `item_failed`). The full result summary is appended
//! as a `Note` event for after-the-fact review; verifier runs never block on
//! a human.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use openbitfun_product_domains::the_host::{SubjectIdentity, WorkCaseEventKind, WorkItemState};
use openbitfun_services_core::process_manager::create_tokio_command;
use serde::{Deserialize, Serialize};

use crate::util::errors::{OpenBitFunError, OpenBitFunResult};

use super::service::TheHostService;

/// Default acceptance timeout: long enough for real build/test commands.
pub const DEFAULT_VERIFIER_TIMEOUT_MS: u64 = 600_000;

/// Default output tail kept per verifier run.
pub const DEFAULT_VERIFIER_OUTPUT_TAIL_BYTES: usize = 8 * 1024;

/// Limits of one verifier run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TheHostVerifierConfig {
    pub timeout: Duration,
    pub output_tail_bytes: usize,
}

impl Default for TheHostVerifierConfig {
    fn default() -> Self {
        Self {
            timeout: Duration::from_millis(DEFAULT_VERIFIER_TIMEOUT_MS),
            output_tail_bytes: DEFAULT_VERIFIER_OUTPUT_TAIL_BYTES,
        }
    }
}

/// Result of one verifier run. `passed` mirrors the ledger outcome; the
/// output tail is what the audit trail keeps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TheHostVerificationOutcome {
    pub passed: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub output_tail: String,
}

/// Executes acceptance commands for work items and stamps the ledger.
pub struct TheHostVerifier {
    service: Arc<TheHostService>,
    config: TheHostVerifierConfig,
    /// Subject identity stamped on the events this verifier writes. R1 has no
    /// focus-pack pipeline, so it defaults to the explicit unhashed runtime
    /// identity.
    subject_identity: SubjectIdentity,
}

impl TheHostVerifier {
    pub fn new(service: Arc<TheHostService>, config: TheHostVerifierConfig) -> Self {
        Self {
            service,
            config,
            subject_identity: SubjectIdentity::current_unhashed(),
        }
    }

    /// Stamps the verifier's events with `identity` instead of the explicit
    /// unhashed runtime identity.
    pub fn with_subject_identity(mut self, identity: SubjectIdentity) -> Self {
        self.subject_identity = identity;
        self
    }

    /// Runs the acceptance command of `item_id` inside `workspace_root` and
    /// applies the exit code to the ledger.
    pub async fn verify_item(
        &self,
        case_id: &str,
        item_id: &str,
        workspace_root: &Path,
    ) -> OpenBitFunResult<TheHostVerificationOutcome> {
        if !workspace_root.is_dir() {
            return Err(OpenBitFunError::validation(format!(
                "TheHost verifier requires an existing workspace directory: {}",
                workspace_root.display()
            )));
        }

        let acceptance = self
            .service
            .get_case(case_id)
            .await
            .ok_or_else(|| unknown_case_error(case_id))?
            .work_items
            .iter()
            .find(|item| item.id == item_id)
            .ok_or_else(|| {
                OpenBitFunError::validation(format!(
                    "Unknown the_host work item {item_id} in case {case_id}"
                ))
            })?
            .acceptance
            .clone()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| {
                OpenBitFunError::validation(format!(
                    "TheHost work item {item_id} in case {case_id} has no acceptance command to run"
                ))
            })?;

        let outcome = self.run_acceptance(&acceptance, workspace_root).await;

        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(error) => {
                self.record_summary(case_id, &format!("acceptance could not run: {error}"), None)
                    .await;
                return Err(error);
            }
        };

        if outcome.passed {
            self.service
                .verify_work_item_with_identity(
                    case_id,
                    item_id,
                    Some(self.subject_identity.clone()),
                )
                .await?;
        } else {
            self.service
                .report_work_item_state_with_identity(
                    case_id,
                    item_id,
                    WorkItemState::Failed,
                    Some(self.subject_identity.clone()),
                )
                .await?;
        }
        self.record_summary(case_id, &self.summarize(&outcome), Some(item_id))
            .await;
        Ok(outcome)
    }

    async fn run_acceptance(
        &self,
        acceptance: &str,
        workspace_root: &Path,
    ) -> OpenBitFunResult<TheHostVerificationOutcome> {
        let (program, args) = shell_invocation(acceptance);
        let mut command = create_tokio_command(&program);
        command
            .args(&args)
            .current_dir(workspace_root)
            .kill_on_drop(true)
            .stdin(std::process::Stdio::null());

        let output = match tokio::time::timeout(self.config.timeout, command.output()).await {
            // A timeout is a verification outcome, not an execution error:
            // the acceptance did not pass within its budget, so the item
            // reports `Failed` like any non-zero exit would.
            Err(_) => Ok(None),
            Ok(inner) => inner.map(Some).map_err(|error| {
                OpenBitFunError::service(format!("Failed to run acceptance command: {error}"))
            }),
        }?;
        let Some(output) = output else {
            return Ok(TheHostVerificationOutcome {
                passed: false,
                exit_code: None,
                timed_out: true,
                output_tail: String::new(),
            });
        };

        let exit_code = output.status.code();
        let mut combined = Vec::with_capacity(output.stdout.len() + output.stderr.len());
        combined.extend_from_slice(&output.stdout);
        combined.extend_from_slice(&output.stderr);
        let output_tail = tail_text(&combined, self.config.output_tail_bytes);

        Ok(TheHostVerificationOutcome {
            passed: output.status.success(),
            exit_code,
            timed_out: false,
            output_tail,
        })
    }

    fn summarize(&self, outcome: &TheHostVerificationOutcome) -> String {
        let verdict = if outcome.timed_out {
            format!("timed out after {} ms", self.config.timeout.as_millis())
        } else {
            match outcome.exit_code {
                Some(0) => "passed (exit 0)".to_string(),
                Some(code) => format!("failed (exit {code})"),
                None => "failed (no exit code)".to_string(),
            }
        };
        let tail = if outcome.output_tail.is_empty() {
            String::new()
        } else {
            format!(" output tail: {}", outcome.output_tail)
        };
        format!("acceptance {verdict}.{tail}")
    }

    /// Best-effort audit trail: a failed event write is logged, never fatal.
    async fn record_summary(&self, case_id: &str, summary: &str, run_item_id: Option<&str>) {
        if let Err(error) = self
            .service
            .append_case_event_with_identity(
                case_id,
                WorkCaseEventKind::Note,
                run_item_id.map(str::to_string),
                Some(summary.to_string()),
                Some(self.subject_identity.clone()),
            )
            .await
        {
            log::warn!(
                "TheHost verifier event append failed: case={} error={}",
                case_id,
                error
            );
        }
    }
}

fn unknown_case_error(case_id: &str) -> OpenBitFunError {
    OpenBitFunError::validation(format!("Unknown the_host work case: {case_id}"))
}

/// Host-local shell invocation for an acceptance command line.
#[cfg(unix)]
fn shell_invocation(command: &str) -> (String, Vec<String>) {
    (
        "bash".to_string(),
        vec!["-c".to_string(), command.to_string()],
    )
}

#[cfg(windows)]
fn shell_invocation(command: &str) -> (String, Vec<String>) {
    (
        "cmd".to_string(),
        vec!["/C".to_string(), command.to_string()],
    )
}

/// Lossy UTF-8 tail of raw command output, cut on a char boundary.
fn tail_text(raw: &[u8], max_bytes: usize) -> String {
    let text = String::from_utf8_lossy(raw);
    if text.len() <= max_bytes {
        return text.into_owned();
    }
    let start = text.len() - max_bytes;
    let start = (start..text.len())
        .find(|index| text.is_char_boundary(*index))
        .unwrap_or(text.len());
    text[start..].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use openbitfun_product_domains::the_host::WorkCaseState;
    use std::path::PathBuf;

    async fn new_verifier(
        user_root: PathBuf,
        config: TheHostVerifierConfig,
    ) -> (TheHostVerifier, Arc<TheHostService>, String) {
        let service = Arc::new(
            TheHostService::new(Arc::new(
                crate::infrastructure::PathManager::with_user_root_for_tests(user_root),
            ))
            .await
            .expect("the_host service"),
        );
        let case = service
            .create_case("verifier target".to_string(), None)
            .await
            .expect("create case");
        service
            .transition_case(&case.id, WorkCaseState::Active)
            .await
            .expect("activate");
        let verifier = TheHostVerifier::new(service.clone(), config);
        (verifier, service, case.id)
    }

    fn temp_user_root(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "openbitfun_the_host_verifier_{name}_{}",
            uuid::Uuid::new_v4().simple()
        ))
    }

    fn temp_workspace(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "openbitfun_the_host_verifier_ws_{name}_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).expect("create workspace dir");
        dir
    }

    async fn add_item_with_acceptance(
        service: &TheHostService,
        case_id: &str,
        acceptance: &str,
    ) -> String {
        // add_work_item stores the acceptance verbatim, so tests can seed any
        // command through the public API.
        service
            .add_work_item(
                case_id,
                "acceptance step".to_string(),
                Some(acceptance.into()),
                None,
            )
            .await
            .expect("add item with acceptance")
            .id
    }

    async fn item_state(service: &TheHostService, case_id: &str, item_id: &str) -> WorkItemState {
        service
            .get_case(case_id)
            .await
            .expect("case present")
            .work_items
            .iter()
            .find(|item| item.id == item_id)
            .expect("item present")
            .state
    }

    #[tokio::test]
    async fn the_host_verifier_promotes_zero_exit_and_records_events() {
        let user_root = temp_user_root("pass");
        let workspace = temp_workspace("pass");
        let (verifier, service, case_id) =
            new_verifier(user_root.clone(), TheHostVerifierConfig::default()).await;
        let item_id = add_item_with_acceptance(&service, &case_id, "echo verifier-ok").await;

        let outcome = verifier
            .verify_item(&case_id, &item_id, &workspace)
            .await
            .expect("verification runs");
        assert!(outcome.passed);
        assert_eq!(outcome.exit_code, Some(0));
        assert!(!outcome.timed_out);
        assert_eq!(
            item_state(&service, &case_id, &item_id).await,
            WorkItemState::Verified
        );

        let snapshot = service.workboard_snapshot().await;
        let mut kinds: Vec<&str> = snapshot
            .recent_events
            .iter()
            .map(|event| event.kind.as_str())
            .collect();
        kinds.sort_unstable();
        assert!(kinds.contains(&"item_verified"));
        assert!(kinds.contains(&"note"));

        let _ = std::fs::remove_dir_all(&user_root);
        let _ = std::fs::remove_dir_all(&workspace);
    }

    #[tokio::test]
    async fn the_host_verifier_reports_nonzero_exit_as_failed() {
        let user_root = temp_user_root("fail");
        let workspace = temp_workspace("fail");
        let (verifier, service, case_id) =
            new_verifier(user_root.clone(), TheHostVerifierConfig::default()).await;
        let item_id = add_item_with_acceptance(&service, &case_id, "echo broken >&2; exit 3").await;

        let outcome = verifier
            .verify_item(&case_id, &item_id, &workspace)
            .await
            .expect("verification runs");
        assert!(!outcome.passed);
        assert_eq!(outcome.exit_code, Some(3));
        assert_eq!(
            item_state(&service, &case_id, &item_id).await,
            WorkItemState::Failed
        );

        let snapshot = service.workboard_snapshot().await;
        assert!(
            snapshot
                .recent_events
                .iter()
                .any(|event| event.kind == WorkCaseEventKind::ItemFailed),
            "failed verification must land an item_failed event"
        );
        assert!(
            snapshot
                .recent_events
                .iter()
                .any(|event| event.kind == WorkCaseEventKind::Note
                    && event
                        .detail
                        .as_deref()
                        .unwrap_or_default()
                        .contains("exit 3")),
            "verifier summary note must keep the exit code"
        );

        let _ = std::fs::remove_dir_all(&user_root);
        let _ = std::fs::remove_dir_all(&workspace);
    }

    #[tokio::test]
    async fn the_host_verifier_times_out_and_marks_failed() {
        let user_root = temp_user_root("timeout");
        let workspace = temp_workspace("timeout");
        let config = TheHostVerifierConfig {
            timeout: Duration::from_millis(200),
            output_tail_bytes: DEFAULT_VERIFIER_OUTPUT_TAIL_BYTES,
        };
        let (verifier, service, case_id) = new_verifier(user_root.clone(), config).await;
        let item_id = add_item_with_acceptance(&service, &case_id, "sleep 5").await;

        let outcome = verifier
            .verify_item(&case_id, &item_id, &workspace)
            .await
            .expect("timeout is an outcome, not an error");
        assert!(!outcome.passed);
        assert_eq!(
            item_state(&service, &case_id, &item_id).await,
            WorkItemState::Failed
        );

        let _ = std::fs::remove_dir_all(&user_root);
        let _ = std::fs::remove_dir_all(&workspace);
    }

    #[tokio::test]
    async fn the_host_verifier_truncates_output_to_the_configured_tail() {
        let user_root = temp_user_root("tail");
        let workspace = temp_workspace("tail");
        let config = TheHostVerifierConfig {
            timeout: Duration::from_millis(DEFAULT_VERIFIER_TIMEOUT_MS),
            output_tail_bytes: 16,
        };
        let (verifier, service, case_id) = new_verifier(user_root.clone(), config).await;
        let item_id =
            add_item_with_acceptance(&service, &case_id, "printf 'abcdefghijklmnopqrstuvwxyz'")
                .await;

        let outcome = verifier
            .verify_item(&case_id, &item_id, &workspace)
            .await
            .expect("verification runs");
        assert!(outcome.passed);
        // 26 bytes of output, tail keeps the last 16 bytes.
        assert_eq!(outcome.output_tail, "klmnopqrstuvwxyz");

        let _ = std::fs::remove_dir_all(&user_root);
        let _ = std::fs::remove_dir_all(&workspace);
    }

    #[tokio::test]
    async fn the_host_verifier_rejects_missing_workspace_and_unknown_item() {
        let user_root = temp_user_root("reject");
        let (verifier, service, case_id) =
            new_verifier(user_root.clone(), TheHostVerifierConfig::default()).await;

        let missing = std::env::temp_dir().join("openbitfun_the_host_verifier_missing_ws");
        let error = verifier
            .verify_item(&case_id, "item_x", &missing)
            .await
            .expect_err("missing workspace must be rejected");
        assert!(error.to_string().contains("existing workspace directory"));

        let error = verifier
            .verify_item(&case_id, "item_missing", &std::env::temp_dir())
            .await
            .expect_err("unknown item must be rejected");
        assert!(error.to_string().contains("Unknown the_host work item"));

        let _ = std::fs::remove_dir_all(&user_root);
    }
}
