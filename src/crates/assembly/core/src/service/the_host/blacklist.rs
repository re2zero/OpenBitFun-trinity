//! TheHost blacklist seam: the enforced hard-deny rules injected into turn
//! permission policies.
//!
//! The blacklist is a product-level safety boundary, so the rules flow into
//! the `enforced` layer of every turn policy resolution (agent rounds and
//! explicit user commands alike); user-authored rules cannot widen them. The
//! entries and compilation stay in product domains so every surface derives
//! the same rules; this module only hosts the seam tests under the current
//! feature set.

use openbitfun_product_domains::the_host::enforced_blacklist_rules;
use openbitfun_product_domains::tool_permissions::PermissionRule;

/// Returns the enforced hard-deny rules compiled from the default blacklist.
pub fn enforced_deny_rules() -> &'static [PermissionRule] {
    enforced_blacklist_rules()
}

#[cfg(test)]
mod tests {
    use super::*;
    use openbitfun_product_domains::the_host::default_blacklist_entries;
    use openbitfun_product_domains::tool_permissions::{
        PermissionConstraintLayer, PermissionEffect, PermissionEvaluator,
    };

    #[test]
    fn the_host_blacklist_defaults_compile_to_shell_deny_rules() {
        let rules = enforced_deny_rules();
        assert_eq!(rules.len(), default_blacklist_entries().len());
        assert!(rules
            .iter()
            .all(|rule| rule.effect == PermissionEffect::Deny));
        // Command kinds compile verbatim onto the shell tool.
        assert!(
            rules
                .iter()
                .any(|rule| rule.action == "bash" && rule.resource == "rm -rf *"),
            "recursive force deletion must be a shell deny rule"
        );
        // Path kinds compile to wrapped substring globs on the shell tool.
        assert!(
            rules
                .iter()
                .any(|rule| rule.action == "bash" && rule.resource == "* .env*"),
            "secret files must be denied inside any command"
        );
        // ExternalAction kinds compile onto the shell tool for now.
        assert!(
            rules
                .iter()
                .any(|rule| rule.action == "bash" && rule.resource == "*publish*"),
            "outward publication must be denied on the shell"
        );
    }

    #[test]
    fn the_host_blacklist_rules_hard_deny_danger_commands() {
        let layer = PermissionConstraintLayer::new(enforced_deny_rules().to_vec());
        let evaluator = PermissionEvaluator::for_current_platform();

        for command in [
            "git push --force origin main",
            "cat ~/.ssh/id_rsa",
            "rm -rf /",
            "dd if=/dev/zero of=/dev/sda",
        ] {
            assert_eq!(
                evaluator.evaluate_constraint_resource("bash", command, &layer),
                PermissionEffect::Deny,
                "danger command must be hard denied: {command}"
            );
        }

        for command in ["git status", "cargo test --lib"] {
            assert_ne!(
                evaluator.evaluate_constraint_resource("bash", command, &layer),
                PermissionEffect::Deny,
                "normal work must stay autonomous: {command}"
            );
        }
    }

    #[test]
    fn the_host_blacklist_covers_the_six_draft_categories() {
        let entries = default_blacklist_entries();
        // Six categories, seventeen draft entries; revise with the first real
        // loop run.
        assert_eq!(entries.len(), 17);
        assert!(
            entries
                .iter()
                .any(|entry| entry.pattern.contains("git push --force")),
            "category 1: history rewrite"
        );
        assert!(
            entries.iter().any(|entry| entry.pattern.contains(".ssh")),
            "category 2: credentials and secrets"
        );
        assert!(
            entries.iter().any(|entry| entry.pattern == "/etc/*"),
            "category 3: outside-workspace system paths"
        );
        assert!(
            entries.iter().any(|entry| entry.pattern == "rm -rf *"),
            "category 4: recursive deletion and disk wiping"
        );
        assert!(
            entries
                .iter()
                .any(|entry| entry.pattern.contains(".github/workflows")),
            "category 5: CI and release configuration"
        );
        assert!(
            entries.iter().any(|entry| entry.pattern == "publish"
                && entry.kind
                    == openbitfun_product_domains::the_host::BlacklistKind::ExternalAction),
            "category 6: outward publication"
        );
    }
}
