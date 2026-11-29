//! Draft pull request publication for the repair loop (R0-11).
//!
//! The repair loop hands a verified case to its [`RepairPrPublisher`] port and
//! records the returned reference on the ledger. This module owns the
//! production implementation: it talks to the review-platform service, which
//! already owns provider detection, credentials, and local/remote workspace
//! routing, so the loop does not grow a provider branch of its own.
//!
//! Publication is a two-step idempotent write:
//!
//! 1. read the repository's create-capability and its open (including draft)
//!    pull requests in one scoped snapshot;
//! 2. return an existing pull request whose head/base pair matches the request,
//!    otherwise create a new draft pull request.
//!
//! The lookup runs before the capability check on purpose: a retry after a
//! crash between the provider call and the ledger write must return the pull
//! request it created, even if the credentials have since been downgraded to
//! read-only.
//!
//! Ledger writes stay in the loop: this publisher never appends
//! `pull_request_linked`; it only returns the reference the loop records.

use std::sync::Arc;

use async_trait::async_trait;
use log::info;

use crate::service::review_platform::{
    ReviewItemState, ReviewPlatformCreatePullRequestRequest, ReviewPlatformListState,
    ReviewPlatformPullRequest, ReviewPlatformService, ReviewPlatformWorkspaceSnapshot,
    ReviewRepositoryLocator,
};
use crate::util::errors::{OpenBitFunError, OpenBitFunResult};

use super::repair_loop::{RepairPrPublisher, RepairPrRef, RepairPrRequest};

/// Open pull requests read per snapshot page by the retry lookup.
pub const DEFAULT_REPAIR_PR_PAGE_SIZE: u32 = 100;

/// Upper bound of pages the retry lookup scans. A just-created pull request is
/// among the newest updates, so the first page covers the crash-retry case; the
/// extra pages only protect against provider-specific ordering.
pub const DEFAULT_REPAIR_PR_MAX_PAGES: u32 = 3;

/// Capability answer plus the repository's open pull requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairPrPlatformSnapshot {
    /// Whether the resolved provider supports pull request creation. This is a
    /// provider-shape fact; credentials are proven by the create call itself.
    pub can_create_pull_request: bool,
    /// Provider diagnostic when creation is not possible.
    pub message: Option<String>,
    /// Open and draft pull requests of the scoped repository.
    pub open_pull_requests: Vec<RepairPrExisting>,
}

/// One open pull request, reduced to what the idempotent lookup needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairPrExisting {
    pub number: Option<u64>,
    pub url: String,
    pub head_branch: String,
    pub base_branch: String,
}

/// The draft pull request to create.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairPrDraft {
    pub title: String,
    pub body: String,
    pub head_branch: String,
    pub base_branch: String,
}

/// Review-platform operations behind the publisher.
///
/// The port keeps provider access out of the idempotency rules so tests can
/// exercise the publisher without a network, credentials, or a git repository.
#[async_trait]
pub trait RepairPrPlatform: Send + Sync {
    async fn snapshot(&self) -> OpenBitFunResult<RepairPrPlatformSnapshot>;

    async fn create_draft_pull_request(
        &self,
        draft: RepairPrDraft,
    ) -> OpenBitFunResult<RepairPrRef>;
}

/// Production [`RepairPrPublisher`] backed by the review-platform service.
pub struct ReviewPlatformRepairPrPublisher {
    platform: Arc<dyn RepairPrPlatform>,
}

impl ReviewPlatformRepairPrPublisher {
    pub fn new(platform: Arc<dyn RepairPrPlatform>) -> Self {
        Self { platform }
    }

    /// Publisher for one workspace repository. An explicit `remote_id` pins the
    /// review remote; `None` lets the service resolve the repository's remote.
    pub fn for_repository(repository: ReviewRepositoryLocator, remote_id: Option<String>) -> Self {
        Self::new(Arc::new(ReviewPlatformRepairPrBackend::new(
            repository, remote_id,
        )))
    }
}

fn validate_request(request: &RepairPrRequest) -> OpenBitFunResult<()> {
    let require = |value: &str, field: &str| -> OpenBitFunResult<()> {
        if value.trim().is_empty() {
            Err(OpenBitFunError::validation(format!(
                "TheHost repair draft PR {field} must not be empty"
            )))
        } else {
            Ok(())
        }
    };
    require(&request.case_id, "case id")?;
    require(&request.title, "title")?;
    require(&request.head_branch, "head branch")?;
    require(&request.base_branch, "base branch")
}

#[async_trait]
impl RepairPrPublisher for ReviewPlatformRepairPrPublisher {
    async fn publish_draft_pr(&self, request: RepairPrRequest) -> OpenBitFunResult<RepairPrRef> {
        validate_request(&request)?;
        let snapshot = self.platform.snapshot().await?;
        if let Some(existing) = snapshot.open_pull_requests.iter().find(|candidate| {
            candidate.head_branch == request.head_branch
                && candidate.base_branch == request.base_branch
        }) {
            info!(
                "TheHost repair draft PR already exists: case={} number={:?} url={}",
                request.case_id, existing.number, existing.url
            );
            return Ok(RepairPrRef {
                number: existing.number,
                url: existing.url.clone(),
            });
        }
        if !snapshot.can_create_pull_request {
            return Err(OpenBitFunError::service(match snapshot.message {
                Some(message) if !message.trim().is_empty() => format!(
                    "review platform cannot create a draft pull request for case {}: {message}",
                    request.case_id
                ),
                _ => format!(
                    "review platform cannot create a draft pull request for case {}: the provider or credentials do not allow pull request creation",
                    request.case_id
                ),
            }));
        }
        let created = self
            .platform
            .create_draft_pull_request(RepairPrDraft {
                title: request.title,
                body: request.body,
                head_branch: request.head_branch,
                base_branch: request.base_branch,
            })
            .await?;
        if created.url.trim().is_empty() {
            return Err(OpenBitFunError::service(format!(
                "review platform created a draft pull request for case {} without a URL",
                request.case_id
            )));
        }
        info!(
            "TheHost repair draft PR created: case={} number={:?} url={}",
            request.case_id, created.number, created.url
        );
        Ok(created)
    }
}

/// Review-platform adapter: one workspace repository plus its resolved remote.
struct ReviewPlatformRepairPrBackend {
    repository: ReviewRepositoryLocator,
    remote_id: Option<String>,
}

impl ReviewPlatformRepairPrBackend {
    fn new(repository: ReviewRepositoryLocator, remote_id: Option<String>) -> Self {
        Self {
            repository,
            remote_id: remote_id.filter(|id| !id.trim().is_empty()),
        }
    }

    /// Request mapping stays a pure function so the draft flag, branch pair,
    /// and repository scoping are testable without a provider.
    fn create_request(&self, draft: RepairPrDraft) -> ReviewPlatformCreatePullRequestRequest {
        ReviewPlatformCreatePullRequestRequest {
            workspace_id: self.repository.workspace_id.clone(),
            repository_path: self.repository.repository_path.clone(),
            remote_id: self.remote_id.clone(),
            title: draft.title,
            source_branch: draft.head_branch,
            target_branch: draft.base_branch,
            body: Some(draft.body),
            draft: Some(true),
        }
    }

    /// Resolves the remote explicitly before listing: with `remote_id = None`
    /// the GitHub snapshot path aggregates the current user's open pull
    /// requests across every repository, so a branch-name match could point at
    /// another repository's pull request.
    async fn scoped_remote_id(&self) -> OpenBitFunResult<String> {
        if let Some(remote_id) = &self.remote_id {
            return Ok(remote_id.clone());
        }
        let context = ReviewPlatformService::workspace_context(&self.repository, None)
            .await
            .map_err(|error| {
                platform_error("resolve the review-platform remote", &error.to_string())
            })?;
        context.selected_remote_id.ok_or_else(|| {
            OpenBitFunError::service(format!(
                "review platform found no remote for repository {}; configure a git remote before the repair loop opens a draft pull request",
                self.repository.repository_path
            ))
        })
    }
}

#[async_trait]
impl RepairPrPlatform for ReviewPlatformRepairPrBackend {
    async fn snapshot(&self) -> OpenBitFunResult<RepairPrPlatformSnapshot> {
        let remote_id = self.scoped_remote_id().await?;
        let first = self.snapshot_page(&remote_id, 1).await?;
        if !first.can_create_pull_request {
            return Ok(RepairPrPlatformSnapshot {
                can_create_pull_request: false,
                message: first.message,
                open_pull_requests: Vec::new(),
            });
        }
        let message = first.message;
        let mut open_pull_requests = first.existing;
        let mut has_next = first.has_next;
        // The first page already answered capabilities; only continue listing
        // when the retry lookup may live on a later page.
        let mut page = 2;
        while has_next && page <= DEFAULT_REPAIR_PR_MAX_PAGES {
            let next = self.snapshot_page(&remote_id, page).await?;
            open_pull_requests.extend(next.existing);
            has_next = next.has_next;
            page += 1;
        }
        Ok(RepairPrPlatformSnapshot {
            can_create_pull_request: true,
            message,
            open_pull_requests,
        })
    }

    async fn create_draft_pull_request(
        &self,
        draft: RepairPrDraft,
    ) -> OpenBitFunResult<RepairPrRef> {
        let request = self.create_request(draft);
        let action = ReviewPlatformService::create_pull_request(request)
            .await
            .map_err(|error| {
                platform_error("create the repair draft pull request", &error.to_string())
            })?;
        if !action.success {
            return Err(OpenBitFunError::service(format!(
                "review platform refused to create the repair draft pull request: {}",
                action.message
            )));
        }
        let pull_request = action.pull_request;
        let number = pull_request
            .as_ref()
            .and_then(|pull_request| u64::try_from(pull_request.number).ok())
            .filter(|number| *number > 0);
        let url = pull_request
            .as_ref()
            .map(|pull_request| pull_request.web_url.clone())
            .filter(|url| !url.trim().is_empty())
            .or_else(|| action.web_url.filter(|url| !url.trim().is_empty()));
        let Some(url) = url else {
            return Err(OpenBitFunError::service(
                "review platform reported a created repair draft pull request without a URL",
            ));
        };
        Ok(RepairPrRef { number, url })
    }
}

impl ReviewPlatformRepairPrBackend {
    async fn snapshot_page(&self, remote_id: &str, page: u32) -> OpenBitFunResult<RepairPrPage> {
        let snapshot = ReviewPlatformService::workspace_snapshot_with_state(
            &self.repository,
            Some(remote_id),
            Some(page),
            Some(DEFAULT_REPAIR_PR_PAGE_SIZE),
            ReviewPlatformListState::All,
        )
        .await
        .map_err(|error| {
            platform_error(
                "read the review-platform repository snapshot",
                &error.to_string(),
            )
        })?;
        let page = RepairPrPage {
            can_create_pull_request: snapshot.capabilities.can_create_pull_request,
            message: snapshot_message(&snapshot),
            has_next: snapshot.pagination.has_next,
            existing: snapshot
                .pull_requests
                .into_iter()
                .filter_map(existing_open_pull_request)
                .collect(),
        };
        Ok(page)
    }
}

/// One mapped snapshot page: capability and diagnostics travel with the pull
/// requests so the caller reads a provider answer exactly once.
struct RepairPrPage {
    can_create_pull_request: bool,
    message: Option<String>,
    has_next: bool,
    existing: Vec<RepairPrExisting>,
}

/// The retry lookup only trusts pull requests that are still open. A merged or
/// closed pull request on the same branch is history, not an idempotent
/// retry target: linking it would close the case on a pull request that no
/// longer carries the repair.
fn existing_open_pull_request(pull_request: ReviewPlatformPullRequest) -> Option<RepairPrExisting> {
    if !matches!(
        pull_request.state,
        ReviewItemState::Open | ReviewItemState::Draft
    ) {
        return None;
    }
    let url = pull_request.web_url.trim();
    if url.is_empty() {
        return None;
    }
    Some(RepairPrExisting {
        number: u64::try_from(pull_request.number)
            .ok()
            .filter(|number| *number > 0),
        url: url.to_string(),
        head_branch: pull_request.source_branch,
        base_branch: pull_request.target_branch,
    })
}

/// Provider or auth diagnostics from a snapshot, preferring the auth challenge
/// when the provider stated one.
fn snapshot_message(snapshot: &ReviewPlatformWorkspaceSnapshot) -> Option<String> {
    combine_snapshot_message(
        snapshot.message.as_deref(),
        snapshot
            .auth_challenge
            .as_ref()
            .map(|challenge| challenge.message.as_str()),
    )
}

/// Joins the snapshot note with the auth challenge without repeating a message
/// the provider already reused verbatim.
fn combine_snapshot_message(message: Option<&str>, challenge: Option<&str>) -> Option<String> {
    let message = message.map(str::trim).filter(|message| !message.is_empty());
    let challenge = challenge
        .map(str::trim)
        .filter(|message| !message.is_empty());
    match (message, challenge) {
        (Some(message), Some(challenge)) if message != challenge => {
            Some(format!("{message}; {challenge}"))
        }
        (Some(message), _) => Some(message.to_string()),
        (None, challenge) => challenge.map(str::to_string),
    }
}

fn platform_error(action: &str, error: &str) -> OpenBitFunError {
    OpenBitFunError::service(format!("review platform could not {action}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::review_platform::{ReviewChecks, ReviewDecision};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex as StdMutex;

    fn repair_request() -> RepairPrRequest {
        RepairPrRequest {
            case_id: "case-1".to_string(),
            title: "Keep main CI green".to_string(),
            body: "repair body".to_string(),
            head_branch: "the-host/case-1".to_string(),
            base_branch: "main".to_string(),
        }
    }

    fn existing_pull_request(number: u64, head: &str, base: &str) -> RepairPrExisting {
        RepairPrExisting {
            number: Some(number),
            url: format!("https://example.invalid/org/repo/pull/{number}"),
            head_branch: head.to_string(),
            base_branch: base.to_string(),
        }
    }

    struct FakePlatform {
        can_create_pull_request: bool,
        capability_message: Option<String>,
        existing: Vec<RepairPrExisting>,
        snapshot_error: Option<String>,
        create_error: Option<String>,
        created: StdMutex<Vec<RepairPrDraft>>,
        snapshot_calls: AtomicUsize,
        create_calls: AtomicUsize,
    }

    impl FakePlatform {
        fn capable() -> Self {
            Self {
                can_create_pull_request: true,
                capability_message: None,
                existing: Vec::new(),
                snapshot_error: None,
                create_error: None,
                created: StdMutex::new(Vec::new()),
                snapshot_calls: AtomicUsize::new(0),
                create_calls: AtomicUsize::new(0),
            }
        }

        fn created(&self) -> Vec<RepairPrDraft> {
            self.created.lock().expect("created drafts").clone()
        }
    }

    #[async_trait]
    impl RepairPrPlatform for FakePlatform {
        async fn snapshot(&self) -> OpenBitFunResult<RepairPrPlatformSnapshot> {
            self.snapshot_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(error) = &self.snapshot_error {
                return Err(OpenBitFunError::service(error.clone()));
            }
            Ok(RepairPrPlatformSnapshot {
                can_create_pull_request: self.can_create_pull_request,
                message: self.capability_message.clone(),
                open_pull_requests: self.existing.clone(),
            })
        }

        async fn create_draft_pull_request(
            &self,
            draft: RepairPrDraft,
        ) -> OpenBitFunResult<RepairPrRef> {
            self.create_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(error) = &self.create_error {
                return Err(OpenBitFunError::service(error.clone()));
            }
            self.created.lock().expect("created drafts").push(draft);
            Ok(RepairPrRef {
                number: Some(41),
                url: "https://example.invalid/org/repo/pull/41".to_string(),
            })
        }
    }

    fn pull_request(state: ReviewItemState, number: i64) -> ReviewPlatformPullRequest {
        ReviewPlatformPullRequest {
            id: format!("pr-{number}"),
            provider_id: Some("remote-1".to_string()),
            number,
            title: "fix build".to_string(),
            state,
            author: "the-host".to_string(),
            source_branch: "the-host/case-1".to_string(),
            target_branch: "main".to_string(),
            base_revision: None,
            head_revision: None,
            updated_at: "2026-11-29T00:00:00Z".to_string(),
            web_url: format!("https://example.invalid/org/repo/pull/{number}"),
            additions: 0,
            deletions: 0,
            line_stats_known: None,
            changed_files: 0,
            changed_file_count_known: true,
            comments: 0,
            review_decision: ReviewDecision::Pending,
            checks: ReviewChecks {
                total: 0,
                passed: 0,
                failed: 0,
                pending: 0,
            },
        }
    }

    #[tokio::test]
    async fn the_host_pr_creates_a_draft_when_no_pull_request_exists() {
        let platform = Arc::new(FakePlatform::capable());
        let publisher = ReviewPlatformRepairPrPublisher::new(platform.clone());

        let created = publisher
            .publish_draft_pr(repair_request())
            .await
            .expect("publisher creates the draft");

        assert_eq!(created.number, Some(41));
        assert_eq!(created.url, "https://example.invalid/org/repo/pull/41");
        assert_eq!(platform.snapshot_calls.load(Ordering::SeqCst), 1);
        assert_eq!(platform.create_calls.load(Ordering::SeqCst), 1);
        let drafts = platform.created();
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].title, "Keep main CI green");
        assert_eq!(drafts[0].body, "repair body");
        assert_eq!(drafts[0].head_branch, "the-host/case-1");
        assert_eq!(drafts[0].base_branch, "main");
    }

    #[tokio::test]
    async fn the_host_pr_reuses_the_pull_request_for_the_same_branches() {
        let mut platform = FakePlatform::capable();
        platform.existing = vec![existing_pull_request(7, "the-host/case-1", "main")];
        let platform = Arc::new(platform);
        let publisher = ReviewPlatformRepairPrPublisher::new(platform.clone());

        let created = publisher
            .publish_draft_pr(repair_request())
            .await
            .expect("publisher reuses the existing draft");

        assert_eq!(created.number, Some(7));
        assert_eq!(created.url, "https://example.invalid/org/repo/pull/7");
        assert_eq!(platform.create_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn the_host_pr_ignores_pull_requests_for_another_base_branch() {
        let mut platform = FakePlatform::capable();
        platform.existing = vec![existing_pull_request(7, "the-host/case-1", "release")];
        let platform = Arc::new(platform);
        let publisher = ReviewPlatformRepairPrPublisher::new(platform.clone());

        let created = publisher
            .publish_draft_pr(repair_request())
            .await
            .expect("publisher creates the draft");

        assert_eq!(created.number, Some(41));
        assert_eq!(platform.create_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn the_host_pr_reuses_the_pull_request_when_creation_is_unsupported() {
        let mut platform = FakePlatform::capable();
        platform.can_create_pull_request = false;
        platform.capability_message = Some("read-only mirror".to_string());
        platform.existing = vec![existing_pull_request(9, "the-host/case-1", "main")];
        let platform = Arc::new(platform);
        let publisher = ReviewPlatformRepairPrPublisher::new(platform.clone());

        let created = publisher
            .publish_draft_pr(repair_request())
            .await
            .expect("an existing draft wins over a downgraded capability");

        assert_eq!(created.number, Some(9));
        assert_eq!(platform.create_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn the_host_pr_fails_loudly_when_creation_is_unsupported() {
        let mut platform = FakePlatform::capable();
        platform.can_create_pull_request = false;
        platform.capability_message = Some("read-only mirror".to_string());
        let platform = Arc::new(platform);
        let publisher = ReviewPlatformRepairPrPublisher::new(platform.clone());

        let error = publisher
            .publish_draft_pr(repair_request())
            .await
            .expect_err("an unsupported provider must fail loudly");

        let message = error.to_string();
        assert!(
            message.contains("cannot create a draft pull request"),
            "{message}"
        );
        assert!(message.contains("read-only mirror"), "{message}");
        assert_eq!(platform.create_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn the_host_pr_fails_loudly_when_the_snapshot_fails() {
        let mut platform = FakePlatform::capable();
        platform.snapshot_error = Some("gh auth status failed".to_string());
        let platform = Arc::new(platform);
        let publisher = ReviewPlatformRepairPrPublisher::new(platform.clone());

        let error = publisher
            .publish_draft_pr(repair_request())
            .await
            .expect_err("a snapshot failure must fail loudly");

        assert!(
            error.to_string().contains("gh auth status failed"),
            "{error}"
        );
        assert_eq!(platform.create_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn the_host_pr_fails_loudly_when_creation_fails() {
        let mut platform = FakePlatform::capable();
        platform.create_error = Some("pull request creation denied".to_string());
        let platform = Arc::new(platform);
        let publisher = ReviewPlatformRepairPrPublisher::new(platform.clone());

        let error = publisher
            .publish_draft_pr(repair_request())
            .await
            .expect_err("a creation failure must fail loudly");

        assert!(
            error.to_string().contains("pull request creation denied"),
            "{error}"
        );
        assert_eq!(platform.create_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn the_host_pr_rejects_incomplete_requests() {
        let platform = Arc::new(FakePlatform::capable());
        let publisher = ReviewPlatformRepairPrPublisher::new(platform.clone());

        for mutate in [
            |request: &mut RepairPrRequest| request.case_id.clear(),
            |request: &mut RepairPrRequest| request.title.clear(),
            |request: &mut RepairPrRequest| request.head_branch.clear(),
            |request: &mut RepairPrRequest| request.base_branch.clear(),
        ] {
            let mut request = repair_request();
            mutate(&mut request);
            let error = publisher
                .publish_draft_pr(request)
                .await
                .expect_err("an incomplete request must be rejected");
            assert!(
                matches!(error, OpenBitFunError::Validation(_)),
                "expected a validation error, got {error}"
            );
        }
        assert_eq!(platform.snapshot_calls.load(Ordering::SeqCst), 0);
        assert_eq!(platform.create_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn the_host_pr_create_request_is_a_draft_on_the_requested_branches() {
        let backend = ReviewPlatformRepairPrBackend::new(
            ReviewRepositoryLocator::new(Some("ws-1".to_string()), "/repo/root"),
            Some("remote-1".to_string()),
        );

        let request = backend.create_request(RepairPrDraft {
            title: "Keep main CI green".to_string(),
            body: "repair body".to_string(),
            head_branch: "the-host/case-1".to_string(),
            base_branch: "main".to_string(),
        });

        assert_eq!(request.workspace_id.as_deref(), Some("ws-1"));
        assert_eq!(request.repository_path, "/repo/root");
        assert_eq!(request.remote_id.as_deref(), Some("remote-1"));
        assert_eq!(request.title, "Keep main CI green");
        assert_eq!(request.source_branch, "the-host/case-1");
        assert_eq!(request.target_branch, "main");
        assert_eq!(request.body.as_deref(), Some("repair body"));
        assert_eq!(request.draft, Some(true));
    }

    #[test]
    fn the_host_pr_retry_lookup_keeps_only_open_and_draft_pull_requests() {
        let open = existing_open_pull_request(pull_request(ReviewItemState::Open, 7))
            .expect("open pull requests are retry targets");
        assert_eq!(open.number, Some(7));
        assert_eq!(open.head_branch, "the-host/case-1");
        assert_eq!(open.base_branch, "main");

        let draft = existing_open_pull_request(pull_request(ReviewItemState::Draft, 8))
            .expect("draft pull requests are retry targets");
        assert_eq!(draft.number, Some(8));

        assert_eq!(
            existing_open_pull_request(pull_request(ReviewItemState::Merged, 9)),
            None
        );
        assert_eq!(
            existing_open_pull_request(pull_request(ReviewItemState::Closed, 10)),
            None
        );
    }

    #[test]
    fn the_host_pr_snapshot_message_prefers_the_auth_challenge() {
        assert_eq!(
            combine_snapshot_message(Some("provider unavailable"), None),
            Some("provider unavailable".to_string())
        );
        assert_eq!(
            combine_snapshot_message(None, Some("GitHub token is invalid")),
            Some("GitHub token is invalid".to_string())
        );
        assert_eq!(
            combine_snapshot_message(
                Some("provider unavailable"),
                Some("GitHub token is invalid")
            ),
            Some("provider unavailable; GitHub token is invalid".to_string())
        );
        assert_eq!(
            combine_snapshot_message(Some("same note"), Some("same note")),
            Some("same note".to_string())
        );
        assert_eq!(combine_snapshot_message(Some("  "), None), None);
    }
}
