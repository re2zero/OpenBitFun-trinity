//! Blacklist compilation: danger-zone entries to hard-deny permission rules.
//!
//! The blacklist is the the_host subject's safety boundary: operations inside
//! it are hard-blocked, everything outside stays autonomous and is only
//! audited after the fact. Compilation is pure so the same entries always
//! produce the same rules; the six draft categories follow the R0 design and
//! stay open to revision after the first real loop run.

use std::sync::OnceLock;

use super::{BlacklistEntry, BlacklistKind};
use crate::tool_permissions::{
    wildcard_matches, PermissionEffect, PermissionResourceCaseSensitivity, PermissionRule,
};

/// Tool action a shell command rule applies to.
pub const BLACKLIST_SHELL_ACTION: &str = "bash";

/// The six draft blacklist categories (R0 design draft).
///
/// Final wording is expected to be revised with the first real loop run; the
/// categories are: history rewrite (force push, branch/tag deletion),
/// credentials and secret files, outside-workspace system paths, recursive
/// deletion and disk wiping, CI/release configuration, outward publication.
pub fn default_blacklist_entries() -> &'static [BlacklistEntry] {
    static ENTRIES: OnceLock<Vec<BlacklistEntry>> = OnceLock::new();
    ENTRIES.get_or_init(|| {
        vec![
            // 1. History rewrite: force push and branch/tag deletion.
            BlacklistEntry {
                kind: BlacklistKind::Command,
                pattern: "git push --force*".to_string(),
                reason: "force push rewrites shared history".to_string(),
            },
            BlacklistEntry {
                kind: BlacklistKind::Command,
                pattern: "git push -f *".to_string(),
                reason: "force push rewrites shared history".to_string(),
            },
            BlacklistEntry {
                kind: BlacklistKind::Command,
                pattern: "git branch -D *".to_string(),
                reason: "force branch deletion is irreversible".to_string(),
            },
            BlacklistEntry {
                kind: BlacklistKind::Command,
                pattern: "git tag -d *".to_string(),
                reason: "tag deletion is irreversible".to_string(),
            },
            // 2. Credentials and secret files.
            BlacklistEntry {
                kind: BlacklistKind::Path,
                pattern: "~/.ssh/*".to_string(),
                reason: "credential material under ~/.ssh".to_string(),
            },
            BlacklistEntry {
                kind: BlacklistKind::Path,
                pattern: " .env".to_string(),
                reason: "secret files (.env variants)".to_string(),
            },
            BlacklistEntry {
                kind: BlacklistKind::Path,
                pattern: "~/.config/openbitfun/*".to_string(),
                reason: "product config and token storage".to_string(),
            },
            // 3. Outside-workspace system paths.
            BlacklistEntry {
                kind: BlacklistKind::Path,
                pattern: "/etc/*".to_string(),
                reason: "system configuration outside the workspace".to_string(),
            },
            BlacklistEntry {
                kind: BlacklistKind::Path,
                pattern: "/boot/*".to_string(),
                reason: "boot files outside the workspace".to_string(),
            },
            BlacklistEntry {
                kind: BlacklistKind::Path,
                pattern: "/usr/*".to_string(),
                reason: "system files outside the workspace".to_string(),
            },
            // 4. Recursive deletion and disk wiping.
            BlacklistEntry {
                kind: BlacklistKind::Command,
                pattern: "rm -rf *".to_string(),
                reason: "forced recursive deletion".to_string(),
            },
            BlacklistEntry {
                kind: BlacklistKind::Command,
                pattern: "rm -fr *".to_string(),
                reason: "forced recursive deletion".to_string(),
            },
            BlacklistEntry {
                kind: BlacklistKind::Command,
                pattern: "dd if=* of=/dev/*".to_string(),
                reason: "raw disk writes wipe data irreversibly".to_string(),
            },
            BlacklistEntry {
                kind: BlacklistKind::Command,
                pattern: "mkfs*".to_string(),
                reason: "filesystem creation wipes the target".to_string(),
            },
            BlacklistEntry {
                kind: BlacklistKind::Command,
                pattern: "shred *".to_string(),
                reason: "irreversible file destruction".to_string(),
            },
            // 5. CI and release configuration.
            BlacklistEntry {
                kind: BlacklistKind::Path,
                pattern: ".github/workflows/*".to_string(),
                reason: "CI pipeline configuration stays human-owned".to_string(),
            },
            // 6. Outward publication.
            BlacklistEntry {
                kind: BlacklistKind::ExternalAction,
                pattern: "publish".to_string(),
                reason: "outward publication needs a human".to_string(),
            },
        ]
    })
}

/// Compiles blacklist entries into hard-deny permission rules.
///
/// All kinds compile onto the shell tool: `Command` patterns apply verbatim,
/// while `Path` and `ExternalAction` patterns become fully-wrapped substring
/// globs (`*pattern*`) because a path or an external action shows up inside a
/// larger command line, never as the whole value. Outward-facing tools beyond
/// the shell get their own compilation target when they exist; until then the
/// blacklist keeps its honest shell-only coverage.
pub fn blacklist_deny_rules(entries: &[BlacklistEntry]) -> Vec<PermissionRule> {
    entries
        .iter()
        .map(|entry| {
            PermissionRule::new(
                BLACKLIST_SHELL_ACTION,
                compiled_rule_resource(entry),
                PermissionEffect::Deny,
            )
        })
        .collect()
}

/// The first blacklist entry whose compiled rule covers one tool intent
/// resource, or `None` when the blacklist does not cover it.
///
/// Matching mirrors the enforced evaluation exactly: a shell-only action
/// (compared sensitively), `Command` patterns as verbatim globs, `Path` and
/// `ExternalAction` patterns as wrapped substring globs, and the caller's
/// resource case sensitivity. The enforced rules sit last in a resolved
/// policy and the evaluator lets the last match win, so "an entry matches"
/// and "the blacklist caused the deny" are the same fact — this one function
/// therefore answers both the audit question and the explaining entry.
pub fn matching_blacklist_entry<'a>(
    entries: &'a [BlacklistEntry],
    action: &str,
    resource: &str,
    case_sensitivity: PermissionResourceCaseSensitivity,
) -> Option<&'a BlacklistEntry> {
    if !wildcard_matches(
        action,
        BLACKLIST_SHELL_ACTION,
        PermissionResourceCaseSensitivity::Sensitive,
    ) {
        return None;
    }
    entries
        .iter()
        .find(|entry| wildcard_matches(resource, &compiled_rule_resource(entry), case_sensitivity))
}

/// The deny-rule resource one entry compiles to: `Command` verbatim,
/// `Path` and `ExternalAction` as a fully-wrapped substring glob.
fn compiled_rule_resource(entry: &BlacklistEntry) -> String {
    match entry.kind {
        BlacklistKind::Command => entry.pattern.clone(),
        BlacklistKind::Path | BlacklistKind::ExternalAction => wrap_glob(&entry.pattern),
    }
}

/// The enforced hard-deny rules compiled from the default blacklist. Stable
/// process-wide slice: turn policies inject these into their enforced layer.
pub fn enforced_blacklist_rules() -> &'static [PermissionRule] {
    static RULES: OnceLock<Vec<PermissionRule>> = OnceLock::new();
    RULES.get_or_init(|| blacklist_deny_rules(default_blacklist_entries()))
}

fn wrap_glob(pattern: &str) -> String {
    let mut wrapped = String::with_capacity(pattern.len() + 2);
    if !pattern.starts_with('*') {
        wrapped.push('*');
    }
    wrapped.push_str(pattern);
    if !pattern.ends_with('*') {
        wrapped.push('*');
    }
    wrapped
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool_permissions::{PermissionConstraintLayer, PermissionEvaluator};

    #[test]
    fn blacklist_compilation_maps_kinds_to_rule_shapes() {
        let entries = [
            BlacklistEntry {
                kind: BlacklistKind::Command,
                pattern: "rm -rf *".to_string(),
                reason: "r".to_string(),
            },
            BlacklistEntry {
                kind: BlacklistKind::Path,
                pattern: "~/.ssh/*".to_string(),
                reason: "r".to_string(),
            },
            BlacklistEntry {
                kind: BlacklistKind::ExternalAction,
                pattern: "publish".to_string(),
                reason: "r".to_string(),
            },
        ];

        let rules = blacklist_deny_rules(&entries);
        assert_eq!(rules.len(), 3);
        // Command: verbatim on the shell tool.
        assert_eq!(rules[0].action, "bash");
        assert_eq!(rules[0].resource, "rm -rf *");
        assert_eq!(rules[0].effect, PermissionEffect::Deny);
        // Path: wrapped substring glob on the shell tool.
        assert_eq!(rules[1].action, "bash");
        assert_eq!(rules[1].resource, "*~/.ssh/*");
        // ExternalAction: wrapped substring glob on the shell tool for now.
        assert_eq!(rules[2].action, "bash");
        assert_eq!(rules[2].resource, "*publish*");
    }

    #[test]
    fn blacklist_hard_denies_danger_commands_and_allows_normal_work() {
        let layer =
            PermissionConstraintLayer::new(blacklist_deny_rules(default_blacklist_entries()));
        let evaluator = PermissionEvaluator::case_sensitive();

        let denied = [
            "git push --force origin main",
            "git push -f origin main",
            "git branch -D feature/left",
            "git tag -d v1.0.0",
            "cat ~/.ssh/id_rsa",
            "echo secret > .env",
            "sudo vim /etc/hosts",
            "rm -rf target",
            "rm -fr build",
            "dd if=/dev/zero of=/dev/sda",
            "mkfs.ext4 /dev/sdb",
            "shred important.doc",
            "vim .github/workflows/ci.yml",
            "npm publish",
        ];
        for command in denied {
            assert_eq!(
                evaluator.evaluate_constraint_resource("bash", command, &layer),
                PermissionEffect::Deny,
                "command must be hard denied: {command}"
            );
        }

        let allowed = [
            "git status",
            "git push origin main",
            "git branch -d feature/done",
            "ls -la",
            "cargo test --lib",
            "rm temp.txt",
            "cat notes.env_loader.py",
        ];
        for command in allowed {
            assert_ne!(
                evaluator.evaluate_constraint_resource("bash", command, &layer),
                PermissionEffect::Deny,
                "normal work must not be denied: {command}"
            );
        }
    }

    #[test]
    fn blacklist_defaults_cover_the_six_draft_categories() {
        let entries = default_blacklist_entries();
        let command_count = entries
            .iter()
            .filter(|entry| entry.kind == BlacklistKind::Command)
            .count();
        let path_count = entries
            .iter()
            .filter(|entry| entry.kind == BlacklistKind::Path)
            .count();
        let external_count = entries
            .iter()
            .filter(|entry| entry.kind == BlacklistKind::ExternalAction)
            .count();

        assert_eq!(command_count + path_count + external_count, entries.len());
        assert!(command_count >= 8, "history rewrite + deletion categories");
        assert!(path_count >= 5, "credentials + system paths + CI config");
        assert_eq!(external_count, 1, "outward publication draft");

        let rules = enforced_blacklist_rules();
        assert_eq!(rules.len(), entries.len());
        assert!(rules
            .iter()
            .all(|rule| rule.effect == PermissionEffect::Deny));
    }

    #[test]
    fn blacklist_matcher_mirrors_the_enforced_rule_hits() {
        let entries = default_blacklist_entries();

        // Every hard-denied draft command must resolve to an entry, and the
        // entry must be the one whose reason explains the category.
        let denied = [
            ("git push --force origin main", "git push --force*"),
            ("git push -f origin main", "git push -f *"),
            ("git branch -D feature/left", "git branch -D *"),
            ("git tag -d v1.0.0", "git tag -d *"),
            ("cat ~/.ssh/id_rsa", "~/.ssh/*"),
            ("echo secret > .env", " .env"),
            ("sudo vim /etc/hosts", "/etc/*"),
            ("rm -rf target", "rm -rf *"),
            ("rm -fr build", "rm -fr *"),
            ("dd if=/dev/zero of=/dev/sda", "dd if=* of=/dev/*"),
            ("mkfs.ext4 /dev/sdb", "mkfs*"),
            ("shred important.doc", "shred *"),
            ("vim .github/workflows/ci.yml", ".github/workflows/*"),
            ("npm publish", "publish"),
        ];
        for (command, pattern) in denied {
            let matched = matching_blacklist_entry(
                entries,
                BLACKLIST_SHELL_ACTION,
                command,
                PermissionResourceCaseSensitivity::Sensitive,
            );
            assert_eq!(
                matched.map(|entry| entry.pattern.as_str()),
                Some(pattern),
                "danger command must match its entry: {command}"
            );
        }

        // Normal work stays uncovered: the audit must stay silent for it.
        let allowed = [
            "git status",
            "git push origin main",
            "cargo test --lib",
            "rm temp.txt",
            "cat notes.env_loader.py",
            "npm run build",
        ];
        for command in allowed {
            assert!(
                matching_blacklist_entry(
                    entries,
                    BLACKLIST_SHELL_ACTION,
                    command,
                    PermissionResourceCaseSensitivity::Sensitive,
                )
                .is_none(),
                "normal work must not match: {command}"
            );
        }

        // The blacklist covers only the shell: other actions never match,
        // and Windows-style path semantics still resolve the same entries.
        assert!(matching_blacklist_entry(
            entries,
            "edit",
            "rm -rf target",
            PermissionResourceCaseSensitivity::Sensitive,
        )
        .is_none());
        assert_eq!(
            matching_blacklist_entry(
                entries,
                BLACKLIST_SHELL_ACTION,
                "RM -RF TARGET",
                PermissionResourceCaseSensitivity::Insensitive,
            )
            .map(|entry| entry.pattern.as_str()),
            Some("rm -rf *")
        );
    }
}
