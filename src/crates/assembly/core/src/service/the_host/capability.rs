//! Skill-slot projection for the the_host capability page (R3).
//!
//! The capability page answers "what can the host subject do right now". V1
//! enumerates the real tool closures that ship and run with the host binary —
//! a product fact, not user-distilled content — so this module is a pure,
//! IO-free projection pinned by tests. Dynamic capability registration, its
//! gate pipeline, and any persistent registry stay out of scope until a real
//! registration source exists; the contract already keeps those records
//! renderable as `PendingGate` instead of silently trusted.

use openbitfun_product_domains::the_host::{
    SkillEnvelope, SkillEval, SkillKind, SkillSlot, SkillTrust,
};

/// The four real closures of the host subject, projected in page order.
///
/// The rows are pinned by tests: ids are stable read-model keys, `trust` is
/// `Verified` because each behavior exists and runs today, and `eval` stays
/// [`SkillEval::NotBuilt`] until a real evaluation mechanism exists.
pub fn builtin_skill_slots() -> Vec<SkillSlot> {
    vec![
        SkillSlot {
            id: "shell".to_string(),
            name: "shell".to_string(),
            kind: SkillKind::Builtin,
            trust: SkillTrust::Verified,
            envelope: SkillEnvelope::FreeZone,
            eval: SkillEval::NotBuilt,
            summary:
                "Runs workspace commands; the danger blacklist hard-blocks at the command layer."
                    .to_string(),
        },
        SkillSlot {
            id: "git".to_string(),
            name: "git".to_string(),
            kind: SkillKind::Builtin,
            trust: SkillTrust::Verified,
            envelope: SkillEnvelope::FreeZone,
            eval: SkillEval::NotBuilt,
            summary: "Branches, commits, and draft PRs; push-like actions pass the blacklist."
                .to_string(),
        },
        SkillSlot {
            id: "test-runner".to_string(),
            name: "test-runner".to_string(),
            kind: SkillKind::Builtin,
            trust: SkillTrust::Verified,
            envelope: SkillEnvelope::FreeZone,
            eval: SkillEval::NotBuilt,
            summary: "Runs the host verifier's acceptance commands for work items.".to_string(),
        },
        SkillSlot {
            id: "ci-read".to_string(),
            name: "ci-read".to_string(),
            kind: SkillKind::Adapter,
            trust: SkillTrust::Verified,
            envelope: SkillEnvelope::ReadOnly,
            eval: SkillEval::NotBuilt,
            summary: "Reads main-CI checks and logs via the review platform; Green/Red/Unknown."
                .to_string(),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_skill_slots_project_exactly_the_four_real_closures() {
        let slots = builtin_skill_slots();
        assert_eq!(
            slots
                .iter()
                .map(|slot| slot.id.as_str())
                .collect::<Vec<_>>(),
            vec!["shell", "git", "test-runner", "ci-read"],
            "the projection lists exactly the real R0 closures, in page order"
        );

        let by_id = |id: &str| {
            slots
                .iter()
                .find(|slot| slot.id == id)
                .unwrap_or_else(|| panic!("slot {id} must exist"))
        };

        let shell = by_id("shell");
        assert_eq!(shell.kind, SkillKind::Builtin);
        assert_eq!(shell.trust, SkillTrust::Verified);
        assert_eq!(shell.envelope, SkillEnvelope::FreeZone);

        let git = by_id("git");
        assert_eq!(git.kind, SkillKind::Builtin);
        assert_eq!(git.envelope, SkillEnvelope::FreeZone);

        let test_runner = by_id("test-runner");
        assert_eq!(test_runner.kind, SkillKind::Builtin);
        assert_eq!(test_runner.envelope, SkillEnvelope::FreeZone);

        let ci_read = by_id("ci-read");
        assert_eq!(ci_read.kind, SkillKind::Adapter);
        assert_eq!(
            ci_read.envelope,
            SkillEnvelope::ReadOnly,
            "the CI probe carries no write path"
        );

        for slot in &slots {
            assert_eq!(slot.trust, SkillTrust::Verified, "{} runs today", slot.id);
            assert_eq!(slot.eval, SkillEval::NotBuilt);
            assert!(!slot.summary.trim().is_empty(), "{} cites a fact", slot.id);
            assert_eq!(slot.name, slot.id, "contract name stays the closure id");
        }
    }

    #[test]
    fn the_host_skill_slots_projection_is_pure_and_wire_round_trips() {
        let first = builtin_skill_slots();
        let second = builtin_skill_slots();
        assert_eq!(first, second, "the projection is a pure product fact");

        let encoded = serde_json::to_string(&first).expect("serialize");
        let reparsed: Vec<SkillSlot> =
            serde_json::from_str(&encoded).expect("the snapshot wire round trips");
        assert_eq!(first, reparsed);
    }
}
