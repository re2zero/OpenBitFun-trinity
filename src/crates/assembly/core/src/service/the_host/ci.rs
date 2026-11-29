//! Main-branch CI polling for the the_host subject (R0-08).
//!
//! One poll answers exactly one question — is the watched branch red, green, or
//! unknown — and turns transport failures into a loud, retried unknown instead
//! of a false green. The provider call sits behind the [`MainCiProbe`] port so
//! the loop stays testable without network access and so the cron/loop wiring
//! (T9/T10) can run the same poller from a scheduled turn.
//!
//! The poller is stateless on purpose: it receives the last recorded signal
//! from the caller and only uses it to decide which alerts fire. The caller
//! owns persistence, so a restarted host re-reads the ledger and does not
//! repeat alerts for a red branch it already reported.

use async_trait::async_trait;
use log::{info, warn};
use openbitfun_product_domains::the_host::{
    classify_main_ci, MainCiCheck, MainCiCheckSummary, MainCiSignal, MainCiState,
    MAIN_CI_DEFAULT_BRANCH,
};
use std::fmt;
use std::sync::Arc;

use super::service::now_ms;

/// Probe attempts inside one poll cycle before the answer becomes unknown.
pub const DEFAULT_MAIN_CI_MAX_ATTEMPTS: u32 = 3;

/// Raw CI observation of the watched branch, as produced by a probe.
///
/// Classification into the tri-state happens in
/// [`classify_main_ci`](openbitfun_product_domains::the_host::classify_main_ci),
/// so probes stay pure data sources and every surface reads one policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MainCiObservation {
    pub branch: String,
    pub revision: Option<String>,
    pub checks: MainCiCheckSummary,
    /// Failing checks only; the summary keeps the exact counts.
    pub failing_checks: Vec<MainCiCheck>,
    /// Provider note (partial read, empty branch, missing credentials).
    pub message: Option<String>,
}

/// Why one probe attempt failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MainCiProbeError {
    message: String,
}

impl MainCiProbeError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for MainCiProbeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for MainCiProbeError {}

/// Reads the current CI status of one branch.
///
/// Implementations must return an error for transport, authentication, or
/// unsupported-provider failures. Reporting an empty check list is reserved for
/// a provider that answered truthfully with no checks, which classifies as
/// unknown, never green.
#[async_trait]
pub trait MainCiProbe: Send + Sync {
    async fn fetch_main_ci(&self, branch: &str) -> Result<MainCiObservation, MainCiProbeError>;
}

/// Operator-facing alert raised by a state transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MainCiAlert {
    /// The branch turned red, or stayed red on a new revision.
    Red {
        branch: String,
        revision: Option<String>,
        failed: u32,
        total: u32,
        failing_checks: Vec<MainCiCheck>,
        message: String,
    },
    /// A previously red branch is green again.
    Recovered {
        branch: String,
        revision: Option<String>,
    },
    /// Every probe attempt failed, so the branch state is unknown.
    ProbeFailed {
        branch: String,
        attempts: u32,
        message: String,
    },
}

impl MainCiAlert {
    /// Stable kind name for logs and ledger details.
    pub fn kind(&self) -> &'static str {
        match self {
            MainCiAlert::Red { .. } => "red",
            MainCiAlert::Recovered { .. } => "recovered",
            MainCiAlert::ProbeFailed { .. } => "probe_failed",
        }
    }

    /// One English line describing the alert for logs and ledger details.
    pub fn describe(&self) -> String {
        match self {
            MainCiAlert::Red {
                branch,
                revision,
                failed,
                total,
                failing_checks,
                message,
            } => {
                let revision = revision.as_deref().unwrap_or("unknown revision");
                let failing = failing_checks
                    .iter()
                    .map(|check| check.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                let failing = if failing.is_empty() {
                    String::new()
                } else {
                    format!("; failing: {failing}")
                };
                format!(
                    "main CI red on branch {} at {}: {} of {} checks failed ({}){}",
                    branch, revision, failed, total, message, failing
                )
            }
            MainCiAlert::Recovered { branch, revision } => format!(
                "main CI recovered on branch {} at {}",
                branch,
                revision.as_deref().unwrap_or("unknown revision")
            ),
            MainCiAlert::ProbeFailed {
                branch,
                attempts,
                message,
            } => format!(
                "main CI probe failed after {} attempt(s) on branch {}: {}",
                attempts, branch, message
            ),
        }
    }
}

/// Destination for transition alerts.
///
/// The logging sink below keeps the host log truthful; the loop wiring (T10)
/// adds a ledger-backed sink so alerts also reach the work case.
#[async_trait]
pub trait MainCiAlertSink: Send + Sync {
    async fn deliver(&self, alert: &MainCiAlert);
}

/// Alert sink that writes English warning lines to the host log.
#[derive(Debug, Default, Clone, Copy)]
pub struct LoggingMainCiAlertSink;

#[async_trait]
impl MainCiAlertSink for LoggingMainCiAlertSink {
    async fn deliver(&self, alert: &MainCiAlert) {
        match alert {
            MainCiAlert::Red { .. } | MainCiAlert::ProbeFailed { .. } => {
                warn!("{}", alert.describe())
            }
            MainCiAlert::Recovered { .. } => info!("{}", alert.describe()),
        }
    }
}

/// Poll configuration for one watched branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MainCiPollerConfig {
    branch: String,
    max_attempts: u32,
}

impl Default for MainCiPollerConfig {
    fn default() -> Self {
        Self {
            branch: MAIN_CI_DEFAULT_BRANCH.to_string(),
            max_attempts: DEFAULT_MAIN_CI_MAX_ATTEMPTS,
        }
    }
}

impl MainCiPollerConfig {
    /// Configuration for one branch. An empty branch falls back to the default.
    pub fn for_branch(branch: impl Into<String>) -> Self {
        let branch = branch.into();
        let branch = if branch.trim().is_empty() {
            MAIN_CI_DEFAULT_BRANCH.to_string()
        } else {
            branch.trim().to_string()
        };
        Self {
            branch,
            max_attempts: DEFAULT_MAIN_CI_MAX_ATTEMPTS,
        }
    }

    /// Overrides the attempt budget. Zero attempts is invalid and becomes one.
    pub fn with_max_attempts(mut self, max_attempts: u32) -> Self {
        self.max_attempts = max_attempts.max(1);
        self
    }

    pub fn branch(&self) -> &str {
        &self.branch
    }

    pub fn max_attempts(&self) -> u32 {
        self.max_attempts
    }
}

/// Result of one poll cycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MainCiPollOutcome {
    pub signal: MainCiSignal,
    /// Probe attempts used by this cycle (always at least one).
    pub attempts: u32,
    /// Probe errors collected in this cycle, oldest first.
    pub errors: Vec<String>,
    /// Alerts raised by this cycle (empty when nothing changed).
    pub alerts: Vec<MainCiAlert>,
}

impl MainCiPollOutcome {
    pub fn is_red(&self) -> bool {
        self.signal.is_red()
    }
}

/// Runs one branch-CI poll at a time.
pub struct MainCiPoller {
    probe: Arc<dyn MainCiProbe>,
    config: MainCiPollerConfig,
    alert_sink: Arc<dyn MainCiAlertSink>,
}

impl MainCiPoller {
    /// Poller with the default branch and the host-log alert sink.
    pub fn new(probe: Arc<dyn MainCiProbe>) -> Self {
        Self::with_config(probe, MainCiPollerConfig::default())
    }

    pub fn with_config(probe: Arc<dyn MainCiProbe>, config: MainCiPollerConfig) -> Self {
        Self {
            probe,
            config,
            alert_sink: Arc::new(LoggingMainCiAlertSink),
        }
    }

    pub fn with_alert_sink(
        probe: Arc<dyn MainCiProbe>,
        config: MainCiPollerConfig,
        alert_sink: Arc<dyn MainCiAlertSink>,
    ) -> Self {
        Self {
            probe,
            config,
            alert_sink,
        }
    }

    pub fn config(&self) -> &MainCiPollerConfig {
        &self.config
    }

    /// Polls the configured branch once.
    ///
    /// `previous` is the signal the caller recorded last (ledger state); it
    /// decides which alerts fire, never the new state. Probe errors are retried
    /// inside the cycle; once the attempt budget is spent the answer is unknown
    /// and the failure is alerted unless the caller already recorded unknown.
    pub async fn poll_once(&self, previous: Option<&MainCiSignal>) -> MainCiPollOutcome {
        let mut errors = Vec::new();
        let mut attempts = 0_u32;
        for _ in 0..self.config.max_attempts {
            attempts += 1;
            match self.probe.fetch_main_ci(&self.config.branch).await {
                Ok(observation) => {
                    let signal = classify_observation(&self.config.branch, observation);
                    let alerts = transition_alerts(previous, &signal);
                    self.deliver(&alerts).await;
                    return MainCiPollOutcome {
                        signal,
                        attempts,
                        errors,
                        alerts,
                    };
                }
                Err(error) => errors.push(error.message().to_string()),
            }
        }

        let last_error = errors
            .last()
            .cloned()
            .unwrap_or_else(|| "probe returned no error detail".to_string());
        let signal = MainCiSignal {
            branch: self.config.branch.clone(),
            revision: None,
            state: MainCiState::Unknown,
            checks: MainCiCheckSummary::default(),
            failing_checks: Vec::new(),
            message: Some(format!(
                "main CI probe failed after {} attempt(s): {}",
                attempts, last_error
            )),
            observed_at_ms: now_ms(),
        };
        let alerts = if previous.is_some_and(|previous| previous.state == MainCiState::Unknown) {
            Vec::new()
        } else {
            vec![MainCiAlert::ProbeFailed {
                branch: signal.branch.clone(),
                attempts,
                message: signal
                    .message
                    .clone()
                    .unwrap_or_else(|| "probe failed".to_string()),
            }]
        };
        self.deliver(&alerts).await;
        MainCiPollOutcome {
            signal,
            attempts,
            errors,
            alerts,
        }
    }

    async fn deliver(&self, alerts: &[MainCiAlert]) {
        for alert in alerts {
            self.alert_sink.deliver(alert).await;
        }
    }
}

fn classify_observation(configured_branch: &str, observation: MainCiObservation) -> MainCiSignal {
    let branch = if observation.branch.trim().is_empty() {
        configured_branch.to_string()
    } else {
        observation.branch.trim().to_string()
    };
    let mut signal = classify_main_ci(
        &branch,
        observation.revision,
        observation.checks,
        observation.failing_checks,
        now_ms(),
    );
    if let Some(note) = observation.message.filter(|note| !note.trim().is_empty()) {
        signal.message = Some(match signal.message {
            Some(message) => format!("{message}; {note}"),
            None => note,
        });
    }
    signal
}

/// Alerts for a successful observation.
///
/// A red branch alerts once per revision, so a loop that polls every few
/// minutes does not spam the operator; a new head revision alerts again. Green
/// only alerts as a recovery from red.
fn transition_alerts(previous: Option<&MainCiSignal>, signal: &MainCiSignal) -> Vec<MainCiAlert> {
    match signal.state {
        MainCiState::Red => {
            let repeated = previous.is_some_and(|previous| {
                previous.state == MainCiState::Red && previous.revision == signal.revision
            });
            if repeated {
                return Vec::new();
            }
            vec![MainCiAlert::Red {
                branch: signal.branch.clone(),
                revision: signal.revision.clone(),
                failed: signal.checks.failed,
                total: signal.checks.total,
                failing_checks: signal.failing_checks.clone(),
                message: signal
                    .message
                    .clone()
                    .unwrap_or_else(|| format!("branch {} is red", signal.branch)),
            }]
        }
        MainCiState::Green => {
            if previous.is_some_and(|previous| previous.state == MainCiState::Red) {
                vec![MainCiAlert::Recovered {
                    branch: signal.branch.clone(),
                    revision: signal.revision.clone(),
                }]
            } else {
                Vec::new()
            }
        }
        MainCiState::Unknown => Vec::new(),
    }
}

#[cfg(feature = "review-platform")]
mod review_platform_probe {
    use super::*;
    use crate::service::review_platform::{
        ReviewPlatformBranchCi, ReviewPlatformCiItem, ReviewPlatformService,
        ReviewRepositoryLocator,
    };

    /// Branch-CI probe backed by the review-platform service.
    ///
    /// The repository locator decides local versus remote Git probing; the
    /// provider call itself runs over the same review-platform path the
    /// workspace already uses, so credentials and remote workspaces behave
    /// exactly as they do for pull requests.
    pub struct ReviewPlatformMainCiProbe {
        repository: ReviewRepositoryLocator,
        remote_id: Option<String>,
    }

    impl ReviewPlatformMainCiProbe {
        pub fn new(repository: ReviewRepositoryLocator, remote_id: Option<String>) -> Self {
            Self {
                repository,
                remote_id: remote_id.filter(|id| !id.trim().is_empty()),
            }
        }

        pub fn repository(&self) -> &ReviewRepositoryLocator {
            &self.repository
        }

        pub fn remote_id(&self) -> Option<&str> {
            self.remote_id.as_deref()
        }
    }

    #[async_trait]
    impl MainCiProbe for ReviewPlatformMainCiProbe {
        async fn fetch_main_ci(&self, branch: &str) -> Result<MainCiObservation, MainCiProbeError> {
            let branch_ci = ReviewPlatformService::branch_ci(
                &self.repository,
                self.remote_id.as_deref(),
                branch,
            )
            .await
            .map_err(|error| MainCiProbeError::new(format!("{error}")))?;
            Ok(observation_from_branch_ci(branch_ci))
        }
    }

    /// Maps the review-platform branch CI payload onto the raw observation.
    pub fn observation_from_branch_ci(branch_ci: ReviewPlatformBranchCi) -> MainCiObservation {
        let count = |value: i32| u32::try_from(value.max(0)).unwrap_or(u32::MAX);
        MainCiObservation {
            branch: branch_ci.branch,
            revision: branch_ci.revision,
            checks: MainCiCheckSummary {
                total: count(branch_ci.checks.total),
                passed: count(branch_ci.checks.passed),
                failed: count(branch_ci.checks.failed),
                pending: count(branch_ci.checks.pending),
            },
            failing_checks: branch_ci
                .failed_checks
                .into_iter()
                .map(main_ci_check_from_item)
                .collect(),
            message: branch_ci.message,
        }
    }

    fn main_ci_check_from_item(item: ReviewPlatformCiItem) -> MainCiCheck {
        MainCiCheck {
            name: item.name,
            status: item.status,
            conclusion: item.conclusion,
            detail: item.detail,
            web_url: item.web_url,
        }
    }
}

#[cfg(feature = "review-platform")]
pub use review_platform_probe::{observation_from_branch_ci, ReviewPlatformMainCiProbe};

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    #[derive(Default)]
    struct RecordingSink {
        alerts: Mutex<Vec<MainCiAlert>>,
    }

    impl RecordingSink {
        fn take(&self) -> Vec<MainCiAlert> {
            std::mem::take(&mut *self.alerts.lock().expect("recording sink lock"))
        }
    }

    #[async_trait]
    impl MainCiAlertSink for RecordingSink {
        async fn deliver(&self, alert: &MainCiAlert) {
            self.alerts
                .lock()
                .expect("recording sink lock")
                .push(alert.clone());
        }
    }

    struct ScriptedProbe {
        responses: Mutex<VecDeque<Result<MainCiObservation, MainCiProbeError>>>,
        branches: Mutex<Vec<String>>,
    }

    impl ScriptedProbe {
        fn new(responses: Vec<Result<MainCiObservation, MainCiProbeError>>) -> Arc<Self> {
            Arc::new(Self {
                responses: Mutex::new(responses.into()),
                branches: Mutex::new(Vec::new()),
            })
        }

        fn observed_branches(&self) -> Vec<String> {
            self.branches.lock().expect("scripted probe lock").clone()
        }
    }

    #[async_trait]
    impl MainCiProbe for ScriptedProbe {
        async fn fetch_main_ci(&self, branch: &str) -> Result<MainCiObservation, MainCiProbeError> {
            self.branches
                .lock()
                .expect("scripted probe lock")
                .push(branch.to_string());
            self.responses
                .lock()
                .expect("scripted probe lock")
                .pop_front()
                .unwrap_or_else(|| Err(MainCiProbeError::new("scripted probe has no response")))
        }
    }

    fn observation(passed: u32, failed: u32, pending: u32, revision: &str) -> MainCiObservation {
        MainCiObservation {
            branch: "main".to_string(),
            revision: Some(revision.to_string()),
            checks: MainCiCheckSummary {
                total: passed + failed + pending,
                passed,
                failed,
                pending,
            },
            failing_checks: (0..failed)
                .map(|index| MainCiCheck {
                    name: format!("job-{index}"),
                    status: "completed".to_string(),
                    conclusion: Some("failure".to_string()),
                    detail: None,
                    web_url: None,
                })
                .collect(),
            message: None,
        }
    }

    fn signal(state: MainCiState, revision: &str) -> MainCiSignal {
        classify_main_ci(
            "main",
            Some(revision.to_string()),
            MainCiCheckSummary {
                total: 1,
                passed: u32::from(state != MainCiState::Red),
                failed: u32::from(state == MainCiState::Red),
                pending: 0,
            },
            Vec::new(),
            1,
        )
    }

    fn poller(
        responses: Vec<Result<MainCiObservation, MainCiProbeError>>,
    ) -> (MainCiPoller, Arc<ScriptedProbe>, Arc<RecordingSink>) {
        let probe = ScriptedProbe::new(responses);
        let sink = Arc::new(RecordingSink::default());
        let poller = MainCiPoller::with_alert_sink(
            probe.clone(),
            MainCiPollerConfig::default(),
            sink.clone(),
        );
        (poller, probe, sink)
    }

    #[tokio::test]
    async fn the_host_ci_polls_the_configured_branch_and_reports_green() {
        let (poller, probe, sink) = poller(vec![Ok(observation(3, 0, 0, "abc"))]);
        let outcome = poller.poll_once(None).await;

        assert_eq!(outcome.signal.state, MainCiState::Green);
        assert_eq!(outcome.signal.branch, "main");
        assert_eq!(outcome.signal.revision.as_deref(), Some("abc"));
        assert_eq!(outcome.attempts, 1);
        assert!(outcome.errors.is_empty());
        assert!(outcome.alerts.is_empty());
        assert!(sink.take().is_empty());
        assert_eq!(probe.observed_branches(), vec!["main".to_string()]);
    }

    #[tokio::test]
    async fn the_host_ci_alerts_red_once_per_revision() {
        let (poller, _probe, sink) = poller(vec![
            Ok(observation(1, 1, 0, "rev-1")),
            Ok(observation(1, 1, 0, "rev-1")),
        ]);

        let first = poller
            .poll_once(Some(&signal(MainCiState::Green, "rev-0")))
            .await;
        assert_eq!(first.signal.state, MainCiState::Red);
        assert_eq!(first.alerts.len(), 1);
        assert_eq!(first.alerts[0].kind(), "red");
        let MainCiAlert::Red {
            failed,
            total,
            failing_checks,
            ..
        } = &first.alerts[0]
        else {
            panic!("expected a red alert");
        };
        assert_eq!((*failed, *total), (1, 2));
        assert_eq!(failing_checks.len(), 1);
        assert!(first.alerts[0].describe().contains("job-0"));
        assert_eq!(sink.take().len(), 1);

        let repeated = poller.poll_once(Some(&first.signal)).await;
        assert_eq!(repeated.signal.state, MainCiState::Red);
        assert!(repeated.alerts.is_empty());
        assert!(sink.take().is_empty());
    }

    #[tokio::test]
    async fn the_host_ci_alerts_again_when_a_new_revision_is_red() {
        let (poller, _probe, sink) = poller(vec![Ok(observation(0, 2, 0, "rev-2"))]);
        let outcome = poller
            .poll_once(Some(&signal(MainCiState::Red, "rev-1")))
            .await;

        assert_eq!(outcome.signal.state, MainCiState::Red);
        assert_eq!(outcome.alerts.len(), 1);
        assert_eq!(sink.take().len(), 1);
    }

    #[tokio::test]
    async fn the_host_ci_alerts_recovery_after_red() {
        let (poller, _probe, sink) = poller(vec![
            Ok(observation(4, 0, 0, "rev-3")),
            Ok(observation(4, 0, 0, "rev-3")),
        ]);
        let outcome = poller
            .poll_once(Some(&signal(MainCiState::Red, "rev-2")))
            .await;

        assert_eq!(outcome.signal.state, MainCiState::Green);
        assert_eq!(outcome.alerts.len(), 1);
        assert_eq!(outcome.alerts[0].kind(), "recovered");
        assert_eq!(sink.take().len(), 1);

        let steady = poller.poll_once(Some(&outcome.signal)).await;
        assert!(steady.alerts.is_empty());
    }

    #[tokio::test]
    async fn the_host_ci_retries_transient_probe_errors() {
        let (poller, probe, sink) = poller(vec![
            Err(MainCiProbeError::new("gh: connection reset")),
            Err(MainCiProbeError::new("gh: timeout")),
            Ok(observation(2, 0, 0, "rev-4")),
        ]);
        let outcome = poller.poll_once(None).await;

        assert_eq!(outcome.signal.state, MainCiState::Green);
        assert_eq!(outcome.attempts, 3);
        assert_eq!(outcome.errors.len(), 2);
        assert!(outcome.alerts.is_empty());
        assert!(sink.take().is_empty());
        assert_eq!(probe.observed_branches().len(), 3);
    }

    #[tokio::test]
    async fn the_host_ci_reports_unknown_and_alerts_after_retry_exhaustion() {
        let (poller, _probe, sink) = poller(vec![
            Err(MainCiProbeError::new("gh: auth expired")),
            Err(MainCiProbeError::new("gh: auth expired")),
            Err(MainCiProbeError::new("gh: auth expired")),
        ]);
        let outcome = poller.poll_once(None).await;

        assert_eq!(outcome.signal.state, MainCiState::Unknown);
        assert_eq!(outcome.attempts, 3);
        assert_eq!(outcome.errors.len(), 3);
        assert_eq!(outcome.alerts.len(), 1);
        assert_eq!(outcome.alerts[0].kind(), "probe_failed");
        let message = outcome.signal.message.clone().expect("unknown message");
        assert!(message.contains("3 attempt(s)"));
        assert!(message.contains("auth expired"));
        assert_eq!(sink.take().len(), 1);

        // A recorded unknown state means the operator was already told; the next
        // failing cycle stays quiet instead of alerting every poll.
        let repeated = poller.poll_once(Some(&outcome.signal)).await;
        assert_eq!(repeated.signal.state, MainCiState::Unknown);
        assert!(repeated.alerts.is_empty());
        assert!(sink.take().is_empty());
    }

    #[tokio::test]
    async fn the_host_ci_treats_pending_checks_as_unknown_without_alerting() {
        let (poller, _probe, sink) = poller(vec![Ok(observation(2, 0, 1, "rev-5"))]);
        let outcome = poller
            .poll_once(Some(&signal(MainCiState::Green, "rev-4")))
            .await;

        assert_eq!(outcome.signal.state, MainCiState::Unknown);
        assert!(outcome
            .signal
            .message
            .as_deref()
            .is_some_and(|message| message.contains("still running")));
        assert!(outcome.alerts.is_empty());
        assert!(sink.take().is_empty());
    }

    #[tokio::test]
    async fn the_host_ci_treats_missing_checks_as_unknown_without_alerting() {
        let (poller, _probe, sink) = poller(vec![Ok(observation(0, 0, 0, "rev-6"))]);
        let outcome = poller.poll_once(None).await;

        assert_eq!(outcome.signal.state, MainCiState::Unknown);
        assert!(outcome
            .signal
            .message
            .as_deref()
            .is_some_and(|message| message.contains("no CI checks reported")));
        assert!(outcome.alerts.is_empty());
        assert!(sink.take().is_empty());
    }

    #[tokio::test]
    async fn the_host_ci_carries_provider_notes_into_the_signal() {
        let mut partial = observation(1, 0, 0, "rev-7");
        partial.message = Some("GitHub check runs are unavailable for branch main".to_string());
        let (poller, _probe, _sink) = poller(vec![Ok(partial)]);
        let outcome = poller.poll_once(None).await;

        assert_eq!(outcome.signal.state, MainCiState::Green);
        assert!(outcome
            .signal
            .message
            .as_deref()
            .is_some_and(|message| message.contains("check runs are unavailable")));
    }

    #[cfg(feature = "review-platform")]
    #[test]
    fn the_host_ci_maps_review_platform_branch_ci_into_an_observation() {
        use crate::service::review_platform::{
            ReviewChecks, ReviewPlatformBranchCi, ReviewPlatformCiItem,
        };

        let branch_ci = ReviewPlatformBranchCi {
            branch: "main".to_string(),
            revision: Some("deadbeef".to_string()),
            checks: ReviewChecks {
                total: 3,
                passed: 1,
                failed: 2,
                pending: 0,
            },
            failed_checks: vec![ReviewPlatformCiItem {
                id: "check-run-1".to_string(),
                name: "build".to_string(),
                status: "completed".to_string(),
                conclusion: Some("failure".to_string()),
                detail: Some("exit code 1".to_string()),
                stage: None,
                web_url: Some("https://example.test/run/1".to_string()),
                log: None,
                log_truncated: false,
                started_at: None,
                finished_at: None,
            }],
            message: Some("GitHub commit statuses are unavailable for branch main".to_string()),
        };
        let observation = observation_from_branch_ci(branch_ci);

        assert_eq!(observation.branch, "main");
        assert_eq!(observation.revision.as_deref(), Some("deadbeef"));
        assert_eq!(observation.checks.total, 3);
        assert_eq!(observation.checks.failed, 2);
        assert_eq!(observation.failing_checks.len(), 1);
        assert_eq!(observation.failing_checks[0].name, "build");
        assert_eq!(
            observation.failing_checks[0].detail.as_deref(),
            Some("exit code 1")
        );
        assert!(observation
            .message
            .as_deref()
            .is_some_and(|message| message.contains("commit statuses are unavailable")));

        let signal = classify_observation("main", observation);
        assert_eq!(signal.state, MainCiState::Red);
        assert_eq!(signal.checks.failed, 2);
    }
}
