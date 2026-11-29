//! Main-branch CI signal contracts (R0-08).
//!
//! The first standing order watches one branch of one repository and reacts to
//! a single question per poll: is the branch red, green, or unknown? Provider
//! payload shapes stay in the adapter and service crates; this module owns the
//! classification policy so the host loop, the ledger, and the workboard all
//! read the same meaning.

use serde::{Deserialize, Serialize};

/// Branch watched when no explicit branch is configured.
pub const MAIN_CI_DEFAULT_BRANCH: &str = "main";

/// Maximum failing checks carried inside one signal.
///
/// A breakage with hundreds of failing jobs must not bloat the ledger event or
/// the workboard payload; counts stay exact, the list is capped.
pub const MAIN_CI_MAX_FAILING_CHECKS: usize = 10;

/// Tri-state of the watched branch.
///
/// `Unknown` is a first-class answer, not an error: no checks reported yet,
/// checks still running, or the probe itself failed. Callers must not treat it
/// as green.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MainCiState {
    Green,
    Red,
    Unknown,
}

impl MainCiState {
    /// Stable wire name used by logs, events, and read models.
    pub fn as_str(self) -> &'static str {
        match self {
            MainCiState::Green => "green",
            MainCiState::Red => "red",
            MainCiState::Unknown => "unknown",
        }
    }

    /// True only for a confirmed red branch.
    pub fn is_red(self) -> bool {
        matches!(self, MainCiState::Red)
    }
}

/// One CI check of the watched branch tip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MainCiCheck {
    pub name: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conclusion: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_url: Option<String>,
}

/// Check counts of one observation. `total = passed + failed + pending`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MainCiCheckSummary {
    pub total: u32,
    pub passed: u32,
    pub failed: u32,
    pub pending: u32,
}

/// One classified observation of the watched branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MainCiSignal {
    pub branch: String,
    /// Head revision the observation belongs to, when the provider reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    pub state: MainCiState,
    pub checks: MainCiCheckSummary,
    /// Failing checks, capped at [`MAIN_CI_MAX_FAILING_CHECKS`].
    #[serde(default)]
    pub failing_checks: Vec<MainCiCheck>,
    /// Why the branch is `Unknown`, or the provider note for a partial read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Observation timestamp in Unix milliseconds.
    pub observed_at_ms: i64,
}

impl MainCiSignal {
    /// True only for a confirmed red branch.
    pub fn is_red(&self) -> bool {
        self.state.is_red()
    }
}

/// Classifies one raw observation into the tri-state.
///
/// Rules, in order:
/// 1. Any failing check makes the branch red even while other checks run: a
///    known breakage must not wait for the rest of the pipeline.
/// 2. Any pending check keeps the answer unknown: a green must be complete.
/// 3. Checks that all passed are green only when at least one check exists; an
///    empty check list means CI never reported, which is unknown, not green.
pub fn classify_main_ci(
    branch: &str,
    revision: Option<String>,
    checks: MainCiCheckSummary,
    failing_checks: Vec<MainCiCheck>,
    observed_at_ms: i64,
) -> MainCiSignal {
    let mut failing_checks = failing_checks;
    if failing_checks.len() > MAIN_CI_MAX_FAILING_CHECKS {
        failing_checks.truncate(MAIN_CI_MAX_FAILING_CHECKS);
    }

    let (state, message) = if checks.failed > 0 {
        (
            MainCiState::Red,
            Some(format!(
                "{} of {} checks failed on branch {}",
                checks.failed, checks.total, branch
            )),
        )
    } else if checks.pending > 0 {
        (
            MainCiState::Unknown,
            Some(format!(
                "{} of {} checks are still running on branch {}",
                checks.pending, checks.total, branch
            )),
        )
    } else if checks.total > 0 {
        (MainCiState::Green, None)
    } else {
        (
            MainCiState::Unknown,
            Some(format!("no CI checks reported for branch {branch}")),
        )
    };

    MainCiSignal {
        branch: branch.trim().to_string(),
        revision: revision.filter(|value| !value.trim().is_empty()),
        state,
        checks,
        failing_checks,
        message,
        observed_at_ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(passed: u32, failed: u32, pending: u32) -> MainCiCheckSummary {
        MainCiCheckSummary {
            total: passed + failed + pending,
            passed,
            failed,
            pending,
        }
    }

    fn failing(name: &str) -> MainCiCheck {
        MainCiCheck {
            name: name.to_string(),
            status: "completed".to_string(),
            conclusion: Some("failure".to_string()),
            detail: None,
            web_url: None,
        }
    }

    #[test]
    fn the_host_ci_classify_reports_green_only_when_all_checks_passed() {
        let signal = classify_main_ci("main", Some("abc".into()), summary(3, 0, 0), Vec::new(), 1);
        assert_eq!(signal.state, MainCiState::Green);
        assert_eq!(signal.message, None);
        assert_eq!(signal.revision.as_deref(), Some("abc"));
    }

    #[test]
    fn the_host_ci_classify_reports_red_even_while_checks_are_pending() {
        let signal = classify_main_ci("main", None, summary(1, 1, 4), vec![failing("build")], 2);
        assert_eq!(signal.state, MainCiState::Red);
        assert_eq!(signal.checks.failed, 1);
        assert!(signal
            .message
            .as_deref()
            .is_some_and(|message| message.contains("1 of 6 checks failed")));
    }

    #[test]
    fn the_host_ci_classify_reports_unknown_for_pending_or_missing_checks() {
        let pending = classify_main_ci("main", None, summary(2, 0, 1), Vec::new(), 3);
        assert_eq!(pending.state, MainCiState::Unknown);
        assert!(pending
            .message
            .as_deref()
            .is_some_and(|message| message.contains("still running")));

        let missing = classify_main_ci("release", None, summary(0, 0, 0), Vec::new(), 4);
        assert_eq!(missing.state, MainCiState::Unknown);
        assert!(missing
            .message
            .as_deref()
            .is_some_and(|message| message.contains("no CI checks reported")));
    }

    #[test]
    fn the_host_ci_classify_caps_failing_checks_but_keeps_counts() {
        let checks = (0..MAIN_CI_MAX_FAILING_CHECKS + 5)
            .map(|index| failing(&format!("job-{index}")))
            .collect::<Vec<_>>();
        let signal = classify_main_ci("main", None, summary(0, checks.len() as u32, 0), checks, 5);
        assert_eq!(signal.state, MainCiState::Red);
        assert_eq!(signal.failing_checks.len(), MAIN_CI_MAX_FAILING_CHECKS);
        assert_eq!(
            signal.checks.failed as usize,
            MAIN_CI_MAX_FAILING_CHECKS + 5
        );
    }
}
