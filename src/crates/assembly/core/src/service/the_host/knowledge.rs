//! Knowledge distillation for the the_host subject knowledge base (R2).
//!
//! The wire shapes and the tolerant `knowledge.json` parser live in
//! `openbitfun_product_domains::the_host`; this module owns the mutable claim
//! registry and the fixed distillation rules. The rules are deliberately
//! small and pinned by tests:
//!
//! - Only fact-bearing ledger events produce a statement: verified/failed
//!   work items, blacklist hits, linked pull requests, and free-form notes
//!   that are not audit/advisory facts. Structural bookkeeping (case
//!   created, state changes, run links) is not knowledge.
//! - No source, no claim: a candidate without at least one non-blank source
//!   pointer is rejected and nothing is written.
//! - Claims are deduplicated by normalized statement (trim plus collapsed
//!   whitespace). A duplicate merges provenance into the existing claim,
//!   keeps its id and review state, and never stores the same `(kind, ref)`
//!   pointer twice.
//! - Confidence follows [`confidence_for_sources`]: one source starts at 50,
//!   each additional distinct source adds 10, capped at 90. Merging never
//!   lowers an existing confidence.

use super::service::is_audit_note_detail;
use super::store::{generate_claim_id, TheHostCaseStore};
use crate::util::errors::{OpenBitFunError, OpenBitFunResult};
use openbitfun_product_domains::the_host::{
    KnowledgeClaim, KnowledgeReviewState, KnowledgeSource, KnowledgeSourceKind, WorkCaseEvent,
    WorkCaseEventKind,
};
use tokio::sync::{Mutex, RwLock};

/// Confidence of a claim distilled from exactly one source.
const KNOWLEDGE_CONFIDENCE_BASE: u8 = 50;
/// Confidence added by each additional distinct source.
const KNOWLEDGE_CONFIDENCE_PER_SOURCE: u8 = 10;
/// Highest confidence the fixed rule assigns. Above this a claim needs an
/// explicit human review instead of more automatic corroboration.
const KNOWLEDGE_CONFIDENCE_CAP: u8 = 90;

/// A candidate claim produced by a distiller before dedupe and merge.
///
/// Construction is intentionally unvalidated: [`super::service::TheHostService::distill_knowledge_claim`]
/// normalizes the statement and rejects a candidate without a source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewKnowledgeClaim {
    pub statement: String,
    pub sources: Vec<KnowledgeSource>,
}

impl NewKnowledgeClaim {
    pub fn new(statement: impl Into<String>, sources: Vec<KnowledgeSource>) -> Self {
        Self {
            statement: statement.into(),
            sources,
        }
    }

    /// Candidate distilled from one ledger event.
    ///
    /// Returns `None` when the event has no stable id, carries no detail, is
    /// structural bookkeeping, or is an advisory budget restatement; those
    /// facts are replayed from the ledger itself and are not knowledge.
    pub fn from_ledger_event(event: &WorkCaseEvent) -> Option<Self> {
        let reference = event.id.trim();
        if reference.is_empty() {
            return None;
        }
        let statement = ledger_fact_statement(event)?;
        Some(Self::new(
            statement,
            vec![KnowledgeSource {
                kind: KnowledgeSourceKind::LedgerEvent,
                reference: reference.to_string(),
            }],
        ))
    }

    /// Candidate distilled from a run (= session) attributed to a case.
    ///
    /// The statement is supplied by the caller (for example a turn outcome
    /// summary); the session id is the provenance pointer.
    pub fn from_session(
        session_id: impl Into<String>,
        statement: impl Into<String>,
    ) -> Option<Self> {
        Self::from_single_source(
            KnowledgeSourceKind::Session,
            session_id.into(),
            statement.into(),
        )
    }

    /// Candidate distilled from a retrospective note.
    ///
    /// The statement is supplied by the caller; the note id is the provenance
    /// pointer.
    pub fn from_retro(note_id: impl Into<String>, statement: impl Into<String>) -> Option<Self> {
        Self::from_single_source(KnowledgeSourceKind::Retro, note_id.into(), statement.into())
    }

    fn from_single_source(
        kind: KnowledgeSourceKind,
        reference: String,
        statement: String,
    ) -> Option<Self> {
        let reference = reference.trim().to_string();
        if reference.is_empty() {
            return None;
        }
        let statement = statement.trim().to_string();
        if statement.is_empty() {
            return None;
        }
        Some(Self::new(
            statement,
            vec![KnowledgeSource { kind, reference }],
        ))
    }
}

/// What happened to one distilled candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KnowledgeDistillOutcome {
    /// The normalized statement was new and a claim was created.
    Created(KnowledgeClaim),
    /// The normalized statement already existed; new provenance was merged.
    Merged(KnowledgeClaim),
    /// The existing claim already cited every submitted source.
    Unchanged(KnowledgeClaim),
}

impl KnowledgeDistillOutcome {
    /// The claim after this distillation step.
    pub fn claim(&self) -> &KnowledgeClaim {
        match self {
            KnowledgeDistillOutcome::Created(claim)
            | KnowledgeDistillOutcome::Merged(claim)
            | KnowledgeDistillOutcome::Unchanged(claim) => claim,
        }
    }

    /// Whether the registry changed (a create or a provenance merge).
    pub fn changed(&self) -> bool {
        !matches!(self, KnowledgeDistillOutcome::Unchanged(_))
    }
}

/// Statement of a ledger event that is worth keeping as knowledge.
fn ledger_fact_statement(event: &WorkCaseEvent) -> Option<String> {
    let detail = event.detail.as_deref()?.trim();
    if detail.is_empty() {
        return None;
    }
    let keep = match event.kind {
        WorkCaseEventKind::ItemVerified
        | WorkCaseEventKind::ItemFailed
        | WorkCaseEventKind::BlacklistHit
        | WorkCaseEventKind::PullRequestLinked => true,
        // Audit and advisory notes restate facts derived from other ledger
        // records (budget usage, standing-order links, next-action edits,
        // work-item additions); they are traceability, not knowledge.
        WorkCaseEventKind::Note => !is_audit_note_detail(detail),
        WorkCaseEventKind::Created
        | WorkCaseEventKind::StateChanged
        | WorkCaseEventKind::RunLinked => false,
    };
    keep.then(|| detail.to_string())
}

/// Deduplication key of a statement: trimmed with internal whitespace
/// collapsed to single spaces.
fn normalize_statement(statement: &str) -> String {
    statement.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Trims source pointers, drops blank ones, and keeps the first occurrence of
/// each `(kind, ref)` pair.
fn clean_sources(sources: Vec<KnowledgeSource>) -> Vec<KnowledgeSource> {
    let mut cleaned: Vec<KnowledgeSource> = Vec::new();
    for source in sources {
        let reference = source.reference.trim();
        if reference.is_empty() {
            continue;
        }
        let duplicate = cleaned
            .iter()
            .any(|existing| existing.kind == source.kind && existing.reference == reference);
        if duplicate {
            continue;
        }
        cleaned.push(KnowledgeSource {
            kind: source.kind,
            reference: reference.to_string(),
        });
    }
    cleaned
}

/// Fixed confidence rule of automatic distillation.
///
/// Exactly one distinct source scores 50; each additional distinct source
/// adds 10, capped at 90. Duplicate `(kind, ref)` pointers and blank
/// references do not count. `None` means the claim has no usable source.
fn confidence_for_sources(sources: &[KnowledgeSource]) -> Option<u8> {
    let mut unique: Vec<(KnowledgeSourceKind, &str)> = Vec::new();
    for source in sources {
        let reference = source.reference.trim();
        if reference.is_empty() {
            continue;
        }
        let pair = (source.kind, reference);
        if !unique.contains(&pair) {
            unique.push(pair);
        }
    }
    if unique.is_empty() {
        return None;
    }
    let extra = (unique.len() - 1) as u8;
    Some(
        KNOWLEDGE_CONFIDENCE_BASE
            .saturating_add(extra.saturating_mul(KNOWLEDGE_CONFIDENCE_PER_SOURCE))
            .min(KNOWLEDGE_CONFIDENCE_CAP),
    )
}

#[derive(Debug, Clone)]
struct PreparedClaim {
    statement: String,
    sources: Vec<KnowledgeSource>,
}

fn prepare_claim(candidate: NewKnowledgeClaim) -> OpenBitFunResult<PreparedClaim> {
    let statement = normalize_statement(&candidate.statement);
    if statement.is_empty() {
        return Err(OpenBitFunError::validation(
            "TheHost knowledge claim statement must not be empty".to_string(),
        ));
    }
    let sources = clean_sources(candidate.sources);
    if sources.is_empty() {
        return Err(OpenBitFunError::validation(
            "TheHost knowledge claim requires at least one source pointer; no source, no claim"
                .to_string(),
        ));
    }
    Ok(PreparedClaim { statement, sources })
}

/// Applies one prepared candidate to the claim registry.
///
/// Returns the outcome and whether the registry changed (and therefore needs
/// a disk write). A duplicate statement keeps its id and review state; only
/// provenance is merged and confidence is never lowered.
fn apply_prepared_claim(
    claims: &mut Vec<KnowledgeClaim>,
    prepared: PreparedClaim,
) -> (KnowledgeDistillOutcome, bool) {
    let position = claims
        .iter()
        .position(|claim| normalize_statement(&claim.statement) == prepared.statement);
    match position {
        None => {
            let claim = KnowledgeClaim {
                id: generate_claim_id(claims),
                statement: prepared.statement,
                confidence: confidence_for_sources(&prepared.sources),
                sources: prepared.sources,
                review_state: KnowledgeReviewState::Proposed,
            };
            claims.push(claim.clone());
            (KnowledgeDistillOutcome::Created(claim), true)
        }
        Some(position) => {
            let claim = &mut claims[position];
            let mut merged = false;
            for source in prepared.sources {
                let duplicate = claim.sources.iter().any(|existing| {
                    existing.kind == source.kind && existing.reference == source.reference
                });
                if !duplicate {
                    claim.sources.push(source);
                    merged = true;
                }
            }
            if !merged {
                return (KnowledgeDistillOutcome::Unchanged(claim.clone()), false);
            }
            let rule = confidence_for_sources(&claim.sources);
            claim.confidence = match (claim.confidence, rule) {
                (Some(current), Some(rule)) => Some(current.max(rule)),
                (current, rule) => current.or(rule),
            };
            (KnowledgeDistillOutcome::Merged(claim.clone()), true)
        }
    }
}

/// In-memory claim registry behind `knowledge.json`.
pub(super) struct TheHostKnowledge {
    claims: RwLock<Vec<KnowledgeClaim>>,
    mutation_lock: Mutex<()>,
}

impl TheHostKnowledge {
    /// Loads the registry; a missing `knowledge.json` reads as empty.
    pub(super) async fn load(store: &TheHostCaseStore) -> OpenBitFunResult<Self> {
        let claims = store.load_knowledge().await?;
        Ok(Self {
            claims: RwLock::new(claims),
            mutation_lock: Mutex::new(()),
        })
    }

    /// Snapshot of all claims in registry order.
    pub(super) async fn list_claims(&self) -> Vec<KnowledgeClaim> {
        self.claims.read().await.clone()
    }

    /// Distills one candidate claim.
    pub(super) async fn distill(
        &self,
        store: &TheHostCaseStore,
        candidate: NewKnowledgeClaim,
    ) -> OpenBitFunResult<KnowledgeDistillOutcome> {
        let mut outcomes = self.distill_all(store, vec![candidate]).await?;
        Ok(outcomes.remove(0))
    }

    /// Distills a batch of candidates under one lock and one disk write.
    ///
    /// Every candidate is validated before the registry is touched, so a
    /// rejected candidate leaves the knowledge file unchanged.
    pub(super) async fn distill_all(
        &self,
        store: &TheHostCaseStore,
        candidates: Vec<NewKnowledgeClaim>,
    ) -> OpenBitFunResult<Vec<KnowledgeDistillOutcome>> {
        let mut prepared = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            prepared.push(prepare_claim(candidate)?);
        }

        let _guard = self.mutation_lock.lock().await;
        let mut claims = self.claims.write().await;
        let mut outcomes = Vec::with_capacity(prepared.len());
        let mut changed = false;
        for candidate in prepared {
            let (outcome, outcome_changed) = apply_prepared_claim(&mut claims, candidate);
            changed |= outcome_changed;
            outcomes.push(outcome);
        }
        if changed {
            store.save_knowledge(&claims).await?;
        }
        Ok(outcomes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::PathManager;
    use crate::service::the_host::TheHostService;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    fn temp_user_root() -> PathBuf {
        std::env::temp_dir().join(format!(
            "openbitfun_the_host_knowledge_test_{}",
            uuid::Uuid::new_v4().simple()
        ))
    }

    async fn new_service(user_root: &Path) -> (Arc<PathManager>, TheHostService) {
        let path_manager = Arc::new(PathManager::with_user_root_for_tests(
            user_root.to_path_buf(),
        ));
        let service = TheHostService::new(path_manager.clone())
            .await
            .expect("the_host service creation");
        (path_manager, service)
    }

    fn ledger_event(id: &str, kind: WorkCaseEventKind, detail: Option<&str>) -> WorkCaseEvent {
        WorkCaseEvent {
            id: id.to_string(),
            case_id: "case_1".to_string(),
            kind,
            at_ms: 1_700_000_000_000,
            run_id: None,
            detail: detail.map(str::to_string),
            identity: None,
        }
    }

    fn ledger_source(reference: &str) -> KnowledgeSource {
        KnowledgeSource {
            kind: KnowledgeSourceKind::LedgerEvent,
            reference: reference.to_string(),
        }
    }

    #[tokio::test]
    async fn the_host_knowledge_ledger_fact_is_traceable_to_its_event() {
        let user_root = temp_user_root();
        let (_path_manager, service) = new_service(&user_root).await;
        let case = service
            .create_case("keep main green".to_string(), None)
            .await
            .expect("case");
        let event = service
            .append_case_event(
                &case.id,
                WorkCaseEventKind::ItemVerified,
                None,
                Some("  cargo test -p foo passed (exit 0) ".to_string()),
            )
            .await
            .expect("event");

        let outcomes = service
            .distill_ledger_knowledge()
            .await
            .expect("distill ledger");
        assert_eq!(outcomes.len(), 1, "only the verified item is knowledge");
        let KnowledgeDistillOutcome::Created(claim) = &outcomes[0] else {
            panic!("a new ledger fact must create a claim: {outcomes:?}");
        };
        assert!(claim.id.starts_with("claim_"));
        assert_eq!(claim.statement, "cargo test -p foo passed (exit 0)");
        assert_eq!(claim.sources, vec![ledger_source(&event.id)]);
        assert_eq!(claim.confidence, Some(KNOWLEDGE_CONFIDENCE_BASE));
        assert_eq!(claim.review_state, KnowledgeReviewState::Proposed);

        let loaded = service.list_knowledge_claims().await;
        assert_eq!(loaded, vec![claim.clone()]);

        let _ = std::fs::remove_dir_all(&user_root);
    }

    #[tokio::test]
    async fn the_host_knowledge_distill_rejects_a_claim_without_sources() {
        let user_root = temp_user_root();
        let (path_manager, service) = new_service(&user_root).await;

        let error = service
            .distill_knowledge_claim("main flakes without a source".to_string(), Vec::new())
            .await
            .expect_err("no source, no claim");
        assert!(error.to_string().contains("no source, no claim"));

        let error = service
            .distill_knowledge_claim(
                "blank provenance pointers do not count".to_string(),
                vec![KnowledgeSource {
                    kind: KnowledgeSourceKind::Session,
                    reference: "   ".to_string(),
                }],
            )
            .await
            .expect_err("blank pointers are not sources");
        assert!(error.to_string().contains("no source, no claim"));

        assert!(service.list_knowledge_claims().await.is_empty());
        assert!(
            !path_manager.the_host_knowledge_file().exists(),
            "a rejected claim must not create the knowledge file"
        );

        let _ = std::fs::remove_dir_all(&user_root);
    }

    #[tokio::test]
    async fn the_host_knowledge_distill_rejects_a_blank_statement() {
        let user_root = temp_user_root();
        let (_path_manager, service) = new_service(&user_root).await;

        let error = service
            .distill_knowledge_claim(" \n\t ".to_string(), vec![ledger_source("evt_aaaa1111")])
            .await
            .expect_err("blank statements are rejected");
        assert!(error.to_string().contains("statement must not be empty"));

        assert!(service.list_knowledge_claims().await.is_empty());
        let _ = std::fs::remove_dir_all(&user_root);
    }

    #[tokio::test]
    async fn the_host_knowledge_duplicate_statements_merge_sources() {
        let user_root = temp_user_root();
        let (_path_manager, service) = new_service(&user_root).await;

        let created = service
            .distill_knowledge_claim(
                "the search suite flakes under 200ms".to_string(),
                vec![ledger_source("evt_aaaa1111")],
            )
            .await
            .expect("create");
        let KnowledgeDistillOutcome::Created(claim) = created else {
            panic!("first statement must create: {created:?}");
        };
        assert_eq!(claim.confidence, Some(50));

        // Same statement with different whitespace merges provenance instead
        // of creating a second claim; the duplicate pointer is not stored.
        let merged = service
            .distill_knowledge_claim(
                "  the   search suite   flakes under 200ms ".to_string(),
                vec![
                    ledger_source("evt_aaaa1111"),
                    KnowledgeSource {
                        kind: KnowledgeSourceKind::Session,
                        reference: " session_55667788 ".to_string(),
                    },
                ],
            )
            .await
            .expect("merge");
        let KnowledgeDistillOutcome::Merged(merged_claim) = merged else {
            panic!("matching statement must merge: {merged:?}");
        };
        assert_eq!(merged_claim.id, claim.id);
        assert_eq!(merged_claim.sources.len(), 2);
        assert_eq!(merged_claim.sources[1].kind, KnowledgeSourceKind::Session);
        assert_eq!(merged_claim.sources[1].reference, "session_55667788");
        assert_eq!(
            merged_claim.confidence,
            Some(60),
            "a second distinct source raises confidence by the fixed step"
        );

        let unchanged = service
            .distill_knowledge_claim(
                "the search suite flakes under 200ms".to_string(),
                vec![ledger_source("evt_aaaa1111")],
            )
            .await
            .expect("unchanged");
        let KnowledgeDistillOutcome::Unchanged(unchanged_claim) = unchanged else {
            panic!("known pointer must be unchanged: {unchanged:?}");
        };
        assert!(!KnowledgeDistillOutcome::Unchanged(unchanged_claim.clone()).changed());
        assert_eq!(unchanged_claim.sources.len(), 2);
        assert_eq!(service.list_knowledge_claims().await.len(), 1);

        let _ = std::fs::remove_dir_all(&user_root);
    }

    #[tokio::test]
    async fn the_host_knowledge_merge_keeps_review_state_and_never_lowers_confidence() {
        let user_root = temp_user_root();
        let path_manager = Arc::new(PathManager::with_user_root_for_tests(user_root.clone()));
        let knowledge_file = path_manager.the_host_knowledge_file();
        std::fs::create_dir_all(knowledge_file.parent().unwrap()).expect("dir");
        std::fs::write(
            &knowledge_file,
            r#"{"version": 1, "claims": [{
                "id": "claim_aaaa1111",
                "statement": "main was red on Monday",
                "sources": [{"kind": "ledger_event", "ref": "evt_old"}],
                "confidence": 90,
                "reviewState": "approved"
            }]}"#,
        )
        .expect("seed knowledge file");

        let service = TheHostService::new(path_manager)
            .await
            .expect("service loads seeded knowledge");

        let outcome = service
            .distill_knowledge_claim(
                "main was red on Monday".to_string(),
                vec![KnowledgeSource {
                    kind: KnowledgeSourceKind::Retro,
                    reference: "retro_99aabbcc".to_string(),
                }],
            )
            .await
            .expect("merge");
        let KnowledgeDistillOutcome::Merged(claim) = outcome else {
            panic!("seeded statement must merge: {outcome:?}");
        };
        assert_eq!(claim.id, "claim_aaaa1111");
        assert_eq!(
            claim.review_state,
            KnowledgeReviewState::Approved,
            "merging sources never resets a review decision"
        );
        assert_eq!(
            claim.confidence,
            Some(90),
            "the fixed rule never lowers a stored confidence"
        );
        assert_eq!(claim.sources.len(), 2);

        let _ = std::fs::remove_dir_all(&user_root);
    }

    #[test]
    fn the_host_knowledge_confidence_rule_counts_distinct_sources_and_caps() {
        let source = |kind, reference: &str| KnowledgeSource {
            kind,
            reference: reference.to_string(),
        };

        assert_eq!(confidence_for_sources(&[]), None);
        assert_eq!(confidence_for_sources(&[ledger_source("evt_1")]), Some(50));
        assert_eq!(
            confidence_for_sources(&[
                ledger_source("evt_1"),
                source(KnowledgeSourceKind::Session, "session_1"),
            ]),
            Some(60)
        );
        assert_eq!(
            confidence_for_sources(&[
                ledger_source("evt_1"),
                source(KnowledgeSourceKind::Session, "session_1"),
                source(KnowledgeSourceKind::Retro, "retro_1"),
            ]),
            Some(70)
        );
        // Duplicates and blank pointers do not raise confidence.
        assert_eq!(
            confidence_for_sources(&[
                ledger_source("evt_1"),
                ledger_source(" evt_1 "),
                source(KnowledgeSourceKind::Session, "  "),
            ]),
            Some(50)
        );
        // Many corroborating pointers clamp at the documented cap.
        assert_eq!(
            confidence_for_sources(&[
                ledger_source("evt_1"),
                ledger_source("evt_2"),
                ledger_source("evt_3"),
                ledger_source("evt_4"),
                ledger_source("evt_5"),
                ledger_source("evt_6"),
            ]),
            Some(90)
        );
    }

    #[test]
    fn the_host_knowledge_normalizes_statements_and_cleans_sources() {
        assert_eq!(
            normalize_statement("  a \t  b\n c  "),
            "a b c",
            "dedupe key trims and collapses whitespace"
        );
        assert_eq!(normalize_statement("  "), "");

        let cleaned = clean_sources(vec![
            ledger_source(" evt_1 "),
            ledger_source("evt_1"),
            KnowledgeSource {
                kind: KnowledgeSourceKind::Session,
                reference: " ".to_string(),
            },
        ]);
        assert_eq!(cleaned, vec![ledger_source("evt_1")]);
    }

    #[test]
    fn the_host_knowledge_session_and_retro_candidates_need_stable_ids() {
        let session = NewKnowledgeClaim::from_session(" session_1 ", " cache misses broke login ")
            .expect("stable session id");
        assert_eq!(session.statement, "cache misses broke login");
        assert_eq!(session.sources[0].kind, KnowledgeSourceKind::Session);
        assert_eq!(session.sources[0].reference, "session_1");

        let retro =
            NewKnowledgeClaim::from_retro("retro_1", "retry the flaky suite twice").expect("retro");
        assert_eq!(retro.sources[0].kind, KnowledgeSourceKind::Retro);

        assert!(NewKnowledgeClaim::from_session("  ", "statement").is_none());
        assert!(NewKnowledgeClaim::from_retro("retro_1", "  ").is_none());
    }

    #[test]
    fn the_host_knowledge_ledger_candidates_skip_bookkeeping_and_audit_notes() {
        assert!(NewKnowledgeClaim::from_ledger_event(&ledger_event(
            "evt_1",
            WorkCaseEventKind::Created,
            None
        ))
        .is_none());
        assert!(NewKnowledgeClaim::from_ledger_event(&ledger_event(
            "evt_1",
            WorkCaseEventKind::StateChanged,
            Some("proposed -> active")
        ))
        .is_none());
        assert!(NewKnowledgeClaim::from_ledger_event(&ledger_event(
            "evt_1",
            WorkCaseEventKind::RunLinked,
            Some("session_1")
        ))
        .is_none());
        for audit_detail in [
            "budget warning: 5/10 turns (50%, threshold 50%)",
            "budget set: 2/4 turns, warn at 50%",
            "standing order created: job cron_1",
            "standing order removed: job cron_1",
            "next action set: await draft PR (by host)",
            "work item added: repair the build",
        ] {
            assert!(
                NewKnowledgeClaim::from_ledger_event(&ledger_event(
                    "evt_1",
                    WorkCaseEventKind::Note,
                    Some(audit_detail)
                ))
                .is_none(),
                "audit notes are traceability, not knowledge: {audit_detail}"
            );
        }
        assert!(NewKnowledgeClaim::from_ledger_event(&ledger_event(
            "  ",
            WorkCaseEventKind::ItemVerified,
            Some("passed")
        ))
        .is_none());

        let verified = NewKnowledgeClaim::from_ledger_event(&ledger_event(
            "evt_1",
            WorkCaseEventKind::ItemVerified,
            Some(" cargo test passed "),
        ))
        .expect("verified fact");
        assert_eq!(verified.sources, vec![ledger_source("evt_1")]);

        let note = NewKnowledgeClaim::from_ledger_event(&ledger_event(
            "evt_2",
            WorkCaseEventKind::Note,
            Some("repair requested: attempt=1"),
        ))
        .expect("operator notes stay knowledge");
        assert_eq!(note.sources, vec![ledger_source("evt_2")]);
    }

    #[tokio::test]
    async fn the_host_knowledge_ledger_sweep_skips_structure_and_is_idempotent() {
        let user_root = temp_user_root();
        let (_path_manager, service) = new_service(&user_root).await;
        let case = service
            .create_case("keep main green".to_string(), None)
            .await
            .expect("case");
        service
            .link_run(&case.id, "session_1")
            .await
            .expect("run link");
        service
            .append_case_event(
                &case.id,
                WorkCaseEventKind::ItemVerified,
                None,
                Some("cargo test passed".to_string()),
            )
            .await
            .expect("verified");
        service
            .append_case_event(
                &case.id,
                WorkCaseEventKind::ItemFailed,
                None,
                Some("clippy failed on unused import".to_string()),
            )
            .await
            .expect("failed");
        service
            .append_case_event(
                &case.id,
                WorkCaseEventKind::BlacklistHit,
                None,
                Some("matched rm -rf /".to_string()),
            )
            .await
            .expect("blacklist");
        service
            .append_case_event(
                &case.id,
                WorkCaseEventKind::Note,
                None,
                Some("budget exceeded: 10/10 turns (100%)".to_string()),
            )
            .await
            .expect("budget note");
        service
            .append_case_event(
                &case.id,
                WorkCaseEventKind::PullRequestLinked,
                None,
                Some("https://example.test/pr/7".to_string()),
            )
            .await
            .expect("pr");

        let first = service
            .distill_ledger_knowledge()
            .await
            .expect("first sweep");
        assert_eq!(
            first.len(),
            4,
            "created/state_changed/run_linked/budget note are not knowledge"
        );
        let claims = service.list_knowledge_claims().await;
        assert_eq!(claims.len(), 4);
        assert!(claims
            .iter()
            .all(|claim| claim.sources[0].kind == KnowledgeSourceKind::LedgerEvent));

        let second = service
            .distill_ledger_knowledge()
            .await
            .expect("second sweep");
        assert!(
            second.iter().all(|outcome| !outcome.changed()),
            "re-distilling the same ledger only reports unchanged claims"
        );
        assert_eq!(service.list_knowledge_claims().await.len(), 4);

        let _ = std::fs::remove_dir_all(&user_root);
    }

    #[tokio::test]
    async fn the_host_knowledge_registry_round_trips_through_disk() {
        let user_root = temp_user_root();
        let path_manager;
        let claims;
        {
            let (manager, service) = new_service(&user_root).await;
            path_manager = manager;
            service
                .distill_knowledge_claim(
                    "the search suite flakes under 200ms".to_string(),
                    vec![ledger_source("evt_aaaa1111")],
                )
                .await
                .expect("first claim");
            service
                .distill_knowledge_claim(
                    "cache misses broke login".to_string(),
                    vec![KnowledgeSource {
                        kind: KnowledgeSourceKind::Session,
                        reference: "session_55667788".to_string(),
                    }],
                )
                .await
                .expect("second claim");
            claims = service.list_knowledge_claims().await;
        }

        let knowledge_file = path_manager.the_host_knowledge_file();
        assert!(
            knowledge_file.exists(),
            "distillation persists knowledge.json"
        );

        let reloaded = TheHostService::new(path_manager)
            .await
            .expect("reload from disk");
        assert_eq!(reloaded.list_knowledge_claims().await, claims);
        assert_eq!(claims.len(), 2);

        let _ = std::fs::remove_dir_all(&user_root);
    }

    #[tokio::test]
    async fn the_host_knowledge_service_rejects_a_newer_file_without_touching_it() {
        let user_root = temp_user_root();
        let path_manager = Arc::new(PathManager::with_user_root_for_tests(user_root.clone()));
        let knowledge_file = path_manager.the_host_knowledge_file();
        std::fs::create_dir_all(knowledge_file.parent().unwrap()).expect("dir");
        let newer = r#"{"version": 99, "claims": []}"#;
        std::fs::write(&knowledge_file, newer).expect("write newer file");

        let error = TheHostService::new(path_manager)
            .await
            .err()
            .expect("a newer knowledge format must be rejected loudly");
        assert!(error.to_string().contains("left unchanged"));
        assert!(error.to_string().contains("knowledge.json"));
        assert_eq!(
            std::fs::read_to_string(&knowledge_file).expect("file untouched"),
            newer
        );

        let _ = std::fs::remove_dir_all(&user_root);
    }
}
