//! Skill-slot contracts for the the_host capability page (R3).
//!
//! The capability page projects what the host subject can do: the real tool
//! closures that exist today, each with its trust state, permission envelope,
//! and evaluation status. This module owns only the wire shapes. The slot list
//! itself is a product fact enumerated by the owning host service (it is not
//! user-distilled content, so V1 keeps no registry file); dynamic capability
//! registration and its gate pipeline stay out of scope until a real
//! registration source exists.

use serde::{Deserialize, Serialize};

/// Category of a the_host skill slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillKind {
    /// Ships with the host binary: the repair-loop command closure, git
    /// operations, the verifier runner, and similar built-in behavior.
    #[default]
    Builtin,
    /// Provided by a host adapter (for example the review-platform CI source).
    Adapter,
}

impl SkillKind {
    /// Stable wire name used by read models and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            SkillKind::Builtin => "builtin",
            SkillKind::Adapter => "adapter",
        }
    }
}

/// Trust state of a skill slot.
///
/// The tolerance default is deliberately [`SkillTrust::PendingGate`]: a record
/// that does not claim verification is never silently rendered as verified
/// (dynamic capabilities must not activate silently). The host service marks
/// its built-in closures `Verified` explicitly, because their behavior exists
/// and runs as part of the binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillTrust {
    /// The capability's behavior exists and runs today (built-in closure or
    /// an adapter the host already drives).
    #[default]
    PendingGate,
    Verified,
}

impl SkillTrust {
    /// Stable wire name used by read models and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            SkillTrust::PendingGate => "pending_gate",
            SkillTrust::Verified => "verified",
        }
    }
}

/// Permission envelope of a skill slot, aligned with the boundary page's zone
/// model: everything outside the danger blacklist stays autonomous and is only
/// audited after the fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillEnvelope {
    /// Autonomous inside the boundary rules (the host's default zone).
    #[default]
    FreeZone,
    /// Read-only: the capability carries no write path at all.
    ReadOnly,
}

impl SkillEnvelope {
    /// Stable wire name used by read models and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            SkillEnvelope::FreeZone => "free_zone",
            SkillEnvelope::ReadOnly => "read_only",
        }
    }
}

/// Evaluation status of a skill slot.
///
/// Scoring skill quality is a later-roadmap mechanism; until it exists the
/// contract carries the single honest value instead of letting read models
/// invent scores.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillEval {
    /// No evaluation mechanism exists yet; read models must render this as
    /// "eval not built", never as a zero or a fabricated score.
    #[default]
    NotBuilt,
}

impl SkillEval {
    /// Stable wire name used by read models and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            SkillEval::NotBuilt => "not_built",
        }
    }
}

/// One skill slot (技能槽) projected on the capability page.
///
/// `id` is the stable closure name (for example `shell`, `git`,
/// `test-runner`, `ci-read`) used as the read-model row key. `summary` is
/// contract data — a fixed English fact sentence — while display names and
/// badge labels are surface i18n, mirroring how the knowledge claim carries a
/// statement but leaves labels to the page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillSlot {
    /// Stable closure id, also the read-model row key.
    pub id: String,
    /// Contract name of the closure (not localized; surfaces localize).
    pub name: String,
    #[serde(default)]
    pub kind: SkillKind,
    /// Absent reads as [`SkillTrust::PendingGate`]: an unverified record is
    /// never silently trusted.
    #[serde(default)]
    pub trust: SkillTrust,
    #[serde(default)]
    pub envelope: SkillEnvelope,
    #[serde(default)]
    pub eval: SkillEval,
    /// Fixed English fact sentence describing what the closure does.
    pub summary: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    const CURRENT_SLOT_JSON: &str = r#"{
        "id": "shell",
        "name": "shell",
        "kind": "builtin",
        "trust": "verified",
        "envelope": "free_zone",
        "eval": "not_built",
        "summary": "Runs commands; the danger blacklist hard-blocks at this layer."
    }"#;

    #[test]
    fn the_host_capability_current_slot_round_trips() {
        let slot: SkillSlot =
            serde_json::from_str(CURRENT_SLOT_JSON).expect("current slot JSON must parse");

        assert_eq!(slot.id, "shell");
        assert_eq!(slot.name, "shell");
        assert_eq!(slot.kind, SkillKind::Builtin);
        assert_eq!(slot.trust, SkillTrust::Verified);
        assert_eq!(slot.envelope, SkillEnvelope::FreeZone);
        assert_eq!(slot.eval, SkillEval::NotBuilt);

        let encoded = serde_json::to_string(&slot).expect("serialize");
        let reparsed: SkillSlot = serde_json::from_str(&encoded).expect("round trip must parse");
        assert_eq!(slot, reparsed);
    }

    #[test]
    fn the_host_capability_minimal_slot_defaults_stay_honest() {
        // A partial record never silently claims verification: the trust
        // default is PendingGate, mirroring the knowledge review default.
        let slot: SkillSlot = serde_json::from_str(
            r#"{"id": "git", "name": "git", "summary": "Branches, commits, draft PRs."}"#,
        )
        .expect("minimal slot must parse with defaults");

        assert_eq!(slot.kind, SkillKind::Builtin);
        assert_eq!(
            slot.trust,
            SkillTrust::PendingGate,
            "an unverified record must not be treated as verified"
        );
        assert_eq!(slot.envelope, SkillEnvelope::FreeZone);
        assert_eq!(slot.eval, SkillEval::NotBuilt);

        let encoded = serde_json::to_string(&slot).expect("serialize");
        assert!(encoded.contains("\"trust\":\"pending_gate\""));
    }

    #[test]
    fn the_host_capability_unknown_fields_are_ignored() {
        let slot: SkillSlot = serde_json::from_str(
            r#"{"id": "ci-read", "name": "ci-read", "kind": "adapter", "trust": "verified",
                "envelope": "read_only", "eval": "not_built", "summary": "Reads CI state.",
                "futureField": {"gateStep": 5}}"#,
        )
        .expect("unknown fields must be ignored so newer writers never break this reader");

        assert_eq!(slot.id, "ci-read");
        assert_eq!(slot.kind, SkillKind::Adapter);
        assert_eq!(slot.envelope, SkillEnvelope::ReadOnly);
    }

    #[test]
    fn the_host_capability_wire_names_are_stable() {
        assert_eq!(SkillKind::Builtin.as_str(), "builtin");
        assert_eq!(SkillKind::Adapter.as_str(), "adapter");
        assert_eq!(SkillTrust::PendingGate.as_str(), "pending_gate");
        assert_eq!(SkillTrust::Verified.as_str(), "verified");
        assert_eq!(SkillEnvelope::FreeZone.as_str(), "free_zone");
        assert_eq!(SkillEnvelope::ReadOnly.as_str(), "read_only");
        assert_eq!(SkillEval::NotBuilt.as_str(), "not_built");

        assert_eq!(
            serde_json::to_value(SkillTrust::Verified).expect("serialize"),
            serde_json::json!("verified")
        );
        assert_eq!(
            serde_json::to_value(SkillKind::Adapter).expect("serialize"),
            serde_json::json!("adapter")
        );
        assert_eq!(
            serde_json::to_value(SkillEnvelope::ReadOnly).expect("serialize"),
            serde_json::json!("read_only")
        );
        assert_eq!(
            serde_json::to_value(SkillEval::NotBuilt).expect("serialize"),
            serde_json::json!("not_built")
        );
        assert_eq!(
            SkillTrust::default(),
            SkillTrust::PendingGate,
            "the tolerance default stays PendingGate"
        );
    }

    #[test]
    fn the_host_capability_slot_list_round_trips_like_the_projection() {
        // The service projects the four real closures; the same shape is what
        // the UI fixture embeds, so a list round trip is the wire contract.
        let slots = vec![
            SkillSlot {
                id: "shell".to_string(),
                name: "shell".to_string(),
                kind: SkillKind::Builtin,
                trust: SkillTrust::Verified,
                envelope: SkillEnvelope::FreeZone,
                eval: SkillEval::NotBuilt,
                summary: "Runs commands; the danger blacklist hard-blocks here.".to_string(),
            },
            SkillSlot {
                id: "ci-read".to_string(),
                name: "ci-read".to_string(),
                kind: SkillKind::Adapter,
                trust: SkillTrust::Verified,
                envelope: SkillEnvelope::ReadOnly,
                eval: SkillEval::NotBuilt,
                summary: "Reads CI state and logs through the review platform.".to_string(),
            },
        ];

        let encoded = serde_json::to_string(&slots).expect("serialize");
        let reparsed: Vec<SkillSlot> =
            serde_json::from_str(&encoded).expect("slot list must round trip");
        assert_eq!(slots, reparsed);
    }
}
