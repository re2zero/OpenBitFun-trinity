//! Knowledge-claim contracts for the the_host subject knowledge base (R2).
//!
//! The knowledge base is a separate `knowledge.json` file distilled from
//! multiple sources: work-case ledger events, run (= session) attribution, and
//! retrospective notes. This module owns only the wire shapes and the tolerant
//! file parser. Distillation policy, deduplication, source merging, and IO
//! belong to the owning host service; keeping the store separate from the
//! work-case ledger means a claim can cite ledger facts without rewriting them.

use serde::{Deserialize, Serialize};

/// Storage format version of the the_host knowledge file.
pub const THE_HOST_KNOWLEDGE_VERSION: u32 = 1;

/// Kind of source a knowledge claim was distilled from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeSourceKind {
    /// An append-only work-case ledger event (`events.json`).
    LedgerEvent,
    /// A run (= session) attributed to a work case.
    Session,
    /// A retrospective note written after a run or case.
    Retro,
}

impl KnowledgeSourceKind {
    /// Stable wire name used by files, logs, and read models.
    pub fn as_str(self) -> &'static str {
        match self {
            KnowledgeSourceKind::LedgerEvent => "ledger_event",
            KnowledgeSourceKind::Session => "session",
            KnowledgeSourceKind::Retro => "retro",
        }
    }
}

/// One provenance pointer of a knowledge claim.
///
/// The pointer stays opaque to the contract: a ledger event id for
/// `LedgerEvent`, a session id for `Session`, and a note id for `Retro`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeSource {
    pub kind: KnowledgeSourceKind,
    /// Stable source pointer. Serialized as `ref` (the task contract name).
    #[serde(rename = "ref")]
    pub reference: String,
}

/// Review state of a knowledge claim.
///
/// A distilled claim starts as `Proposed`; only an explicit review moves it to
/// `Approved` or `Rejected`. Rejected claims stay stored so the evidence chain
/// is preserved, while read models may hide them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeReviewState {
    /// Distilled but not reviewed yet. This is the default for old or partial
    /// records: an unreviewed claim is never silently treated as approved.
    #[default]
    Proposed,
    Approved,
    Rejected,
}

impl KnowledgeReviewState {
    /// Stable wire name used by files, logs, and read models.
    pub fn as_str(self) -> &'static str {
        match self {
            KnowledgeReviewState::Proposed => "proposed",
            KnowledgeReviewState::Approved => "approved",
            KnowledgeReviewState::Rejected => "rejected",
        }
    }
}

/// Highest confidence value on the wire, as a whole percent.
pub const KNOWLEDGE_CONFIDENCE_MAX: u8 = 100;

/// One knowledge claim distilled from one or more sources.
///
/// The shape is deliberately small: a claim is a statement plus where it came
/// from, how sure the distiller is, and whether the owner reviewed it. The
/// service layer never creates a claim without a source ("no source, no
/// claim"); the tolerant parser still accepts a missing `sources` array so an
/// older or partial file stays readable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeClaim {
    pub id: String,
    pub statement: String,
    /// Provenance pointers. Empty only on read; writers must cite a source.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<KnowledgeSource>,
    /// Confidence as a whole percent (0..=100). Absent means the claim is not
    /// scored yet; readers must render that as unknown instead of inventing a
    /// value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<u8>,
    /// Review state. Old records without the field read as `Proposed`.
    #[serde(default)]
    pub review_state: KnowledgeReviewState,
}

impl KnowledgeClaim {
    /// Whether the claim cites at least one source.
    pub fn has_sources(&self) -> bool {
        !self.sources.is_empty()
    }

    /// Confidence capped to the documented percentage range for display.
    ///
    /// Values above [`KNOWLEDGE_CONFIDENCE_MAX`] are clamped instead of being
    /// rejected, so a sloppy writer cannot break a read model.
    pub fn confidence_pct(&self) -> Option<u8> {
        self.confidence
            .map(|value| value.min(KNOWLEDGE_CONFIDENCE_MAX))
    }
}

fn default_knowledge_version() -> u32 {
    THE_HOST_KNOWLEDGE_VERSION
}

/// Knowledge file shape: `~/.config/openbitfun/data/the_host/knowledge.json`.
///
/// Stored separately from the work-case ledger: claims are distilled views, so
/// re-running distillation may replace or retire them without touching the
/// append-only evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TheHostKnowledgeFile {
    #[serde(default = "default_knowledge_version")]
    pub version: u32,
    #[serde(default)]
    pub claims: Vec<KnowledgeClaim>,
}

impl Default for TheHostKnowledgeFile {
    fn default() -> Self {
        Self {
            version: THE_HOST_KNOWLEDGE_VERSION,
            claims: Vec::new(),
        }
    }
}

/// Tolerant knowledge parser, same contract as [`super::parse_cases_file_content`].
///
/// - Absent optional fields fall back to defaults, so older writers stay
///   readable.
/// - Unknown fields are ignored, so newer writers never break this reader.
/// - A missing numeric `version` is treated as the current version; a file
///   written by a newer format is rejected with the file left unchanged
///   (explicit migration required).
pub fn parse_knowledge_file_content(content: &str) -> Result<TheHostKnowledgeFile, String> {
    let value: serde_json::Value = serde_json::from_str(content)
        .map_err(|error| format!("invalid the-host knowledge JSON: {error}"))?;

    let version = match value.get("version") {
        None => u64::from(THE_HOST_KNOWLEDGE_VERSION),
        Some(value) => value
            .as_u64()
            .ok_or_else(|| "missing numeric version field".to_string())?,
    };
    if version > u64::from(THE_HOST_KNOWLEDGE_VERSION) {
        return Err(format!(
            "unsupported the-host knowledge version {version}; expected {THE_HOST_KNOWLEDGE_VERSION}. The file was left unchanged; explicit data migration is required"
        ));
    }

    serde_json::from_value(value).map_err(|error| {
        format!(
            "failed to deserialize the-host knowledge version {THE_HOST_KNOWLEDGE_VERSION}: {error}"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CURRENT_CLAIM_JSON: &str = r#"{
        "id": "claim_ab12cd34",
        "statement": "the search suite flakes when the retry window is under 200ms",
        "sources": [
            {"kind": "ledger_event", "ref": "evt_11223344"},
            {"kind": "session", "ref": "session_55667788"},
            {"kind": "retro", "ref": "retro_99aabbcc"}
        ],
        "confidence": 70,
        "reviewState": "approved"
    }"#;

    #[test]
    fn the_host_knowledge_current_format_round_trips() {
        let file = parse_knowledge_file_content(&format!(
            r#"{{"version": {THE_HOST_KNOWLEDGE_VERSION}, "claims": [{CURRENT_CLAIM_JSON}]}}"#
        ))
        .expect("current knowledge format must parse");

        assert_eq!(file.version, THE_HOST_KNOWLEDGE_VERSION);
        assert_eq!(file.claims.len(), 1);
        let claim = &file.claims[0];
        assert_eq!(claim.id, "claim_ab12cd34");
        assert_eq!(
            claim.statement,
            "the search suite flakes when the retry window is under 200ms"
        );
        assert_eq!(claim.confidence, Some(70));
        assert_eq!(claim.review_state, KnowledgeReviewState::Approved);
        assert_eq!(claim.sources.len(), 3);
        assert_eq!(claim.sources[0].kind, KnowledgeSourceKind::LedgerEvent);
        assert_eq!(claim.sources[0].reference, "evt_11223344");
        assert_eq!(claim.sources[1].kind, KnowledgeSourceKind::Session);
        assert_eq!(claim.sources[2].kind, KnowledgeSourceKind::Retro);

        let encoded = serde_json::to_string(&file).expect("serialize");
        let reparsed = parse_knowledge_file_content(&encoded).expect("reparse");
        assert_eq!(file, reparsed);
    }

    #[test]
    fn the_host_knowledge_wire_shape_is_camel_case_with_ref_pointer() {
        let claim: KnowledgeClaim = serde_json::from_str(CURRENT_CLAIM_JSON).expect("claim JSON");
        let json = serde_json::to_value(&claim).expect("serialize");

        assert_eq!(json["reviewState"], "approved");
        assert_eq!(json["sources"][0]["kind"], "ledger_event");
        assert_eq!(json["sources"][0]["ref"], "evt_11223344");
        assert_eq!(json["sources"][2]["kind"], "retro");
        assert!(
            json["sources"][0].get("reference").is_none(),
            "the provenance pointer stays on the `ref` wire name"
        );
        assert_eq!(json["confidence"], 70);
    }

    #[test]
    fn the_host_knowledge_legacy_claim_without_optional_fields_round_trips() {
        // Oldest legal shape: only the identity and statement, no provenance,
        // confidence, or review state.
        let legacy = r#"{"version": 1, "claims": [{"id": "claim_1", "statement": "main was red on Monday"}]}"#;
        let file = parse_knowledge_file_content(legacy).expect("legacy claim must stay readable");

        let claim = &file.claims[0];
        assert!(claim.sources.is_empty());
        assert!(!claim.has_sources());
        assert_eq!(claim.confidence, None);
        assert_eq!(
            claim.review_state,
            KnowledgeReviewState::Proposed,
            "an unreviewed legacy claim must not be treated as approved"
        );

        // The legacy record survives a serialize -> parse round trip; the
        // writer starts emitting the review state explicitly and keeps the
        // unscored confidence and empty provenance out of the file.
        let encoded = serde_json::to_string(&file).expect("serialize");
        assert!(!encoded.contains("\"confidence\""));
        assert!(!encoded.contains("\"sources\""));
        assert!(encoded.contains("\"reviewState\":\"proposed\""));
        let reparsed = parse_knowledge_file_content(&encoded).expect("reparse");
        assert_eq!(file, reparsed);
    }

    #[test]
    fn the_host_knowledge_file_defaults_and_unknown_fields_are_tolerated() {
        let file = parse_knowledge_file_content(
            r#"{"claims": [{"id": "claim_1", "statement": "s", "futureField": {"a": 1}}], "futureTopField": true}"#,
        )
        .expect("missing version defaults to current and unknown fields are ignored");

        assert_eq!(file.version, THE_HOST_KNOWLEDGE_VERSION);
        assert_eq!(file.claims.len(), 1);
        assert_eq!(file.claims[0].review_state, KnowledgeReviewState::Proposed);
    }

    #[test]
    fn the_host_knowledge_file_rejects_newer_version_and_non_numeric_version() {
        let error = parse_knowledge_file_content(r#"{"version": 99, "claims": []}"#)
            .expect_err("newer versions must be rejected");
        assert!(error.contains("unsupported the-host knowledge version 99"));
        assert!(error.contains("left unchanged"));

        let error = parse_knowledge_file_content(r#"{"version": "1", "claims": []}"#)
            .expect_err("non-numeric version must be rejected");
        assert!(error.contains("missing numeric version field"));
    }

    #[test]
    fn the_host_knowledge_wire_names_and_defaults_are_stable() {
        assert_eq!(KnowledgeSourceKind::LedgerEvent.as_str(), "ledger_event");
        assert_eq!(KnowledgeSourceKind::Session.as_str(), "session");
        assert_eq!(KnowledgeSourceKind::Retro.as_str(), "retro");
        assert_eq!(KnowledgeReviewState::Proposed.as_str(), "proposed");
        assert_eq!(KnowledgeReviewState::Approved.as_str(), "approved");
        assert_eq!(KnowledgeReviewState::Rejected.as_str(), "rejected");
        assert_eq!(
            KnowledgeReviewState::default(),
            KnowledgeReviewState::Proposed
        );

        assert_eq!(
            serde_json::to_value(KnowledgeReviewState::Rejected).expect("serialize"),
            serde_json::json!("rejected")
        );
        assert_eq!(
            serde_json::to_value(KnowledgeSourceKind::LedgerEvent).expect("serialize"),
            serde_json::json!("ledger_event")
        );
    }

    #[test]
    fn the_host_knowledge_confidence_is_unscored_when_absent_and_capped_for_display() {
        let unscored = KnowledgeClaim {
            id: "claim_1".to_string(),
            statement: "s".to_string(),
            sources: Vec::new(),
            confidence: None,
            review_state: KnowledgeReviewState::Proposed,
        };
        assert_eq!(unscored.confidence_pct(), None);

        let mut scored = unscored.clone();
        scored.confidence = Some(140);
        assert_eq!(
            scored.confidence_pct(),
            Some(KNOWLEDGE_CONFIDENCE_MAX),
            "display reads clamp out-of-range confidence instead of failing"
        );

        scored.confidence = Some(0);
        assert_eq!(scored.confidence_pct(), Some(0));
    }

    #[test]
    fn the_host_knowledge_empty_file_round_trips() {
        let file = TheHostKnowledgeFile::default();
        assert_eq!(file.version, THE_HOST_KNOWLEDGE_VERSION);
        assert!(file.claims.is_empty());

        let encoded = serde_json::to_string(&file).expect("serialize");
        let reparsed = parse_knowledge_file_content(&encoded).expect("reparse");
        assert_eq!(file, reparsed);
    }
}
