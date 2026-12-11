//! Blacklist compilation: danger-zone entries to hard-deny permission rules.
//!
//! The blacklist is the the_host subject's safety boundary: operations inside
//! it are hard-blocked, everything outside stays autonomous and is only
//! audited after the fact. Compilation is pure so the same entries always
//! produce the same rules; the six draft categories follow the R0 design and
//! stay open to revision after the first real loop run.

use std::sync::OnceLock;

use super::{BlacklistAccess, BlacklistEntry, BlacklistKind};
use crate::tool_permissions::{
    wildcard_matches, PermissionEffect, PermissionResourceCaseSensitivity, PermissionRule,
};

/// Tool action a shell command rule applies to.
pub const BLACKLIST_SHELL_ACTION: &str = "bash";

/// Tool action a mutate-only shell rule applies to.
///
/// The shell permission evaluator matches this action only for commands it
/// could not classify as read-only, so a mutating blacklist entry keeps
/// blocking writes while a read-only inspection of the same path stays work.
pub const BLACKLIST_MUTATE_SHELL_ACTION: &str = "process.execute.write";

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
                access: BlacklistAccess::Any,
            },
            BlacklistEntry {
                kind: BlacklistKind::Command,
                pattern: "git push -f *".to_string(),
                reason: "force push rewrites shared history".to_string(),
                access: BlacklistAccess::Any,
            },
            BlacklistEntry {
                kind: BlacklistKind::Command,
                pattern: "git branch -D *".to_string(),
                reason: "force branch deletion is irreversible".to_string(),
                access: BlacklistAccess::Any,
            },
            BlacklistEntry {
                kind: BlacklistKind::Command,
                pattern: "git tag -d *".to_string(),
                reason: "tag deletion is irreversible".to_string(),
                access: BlacklistAccess::Any,
            },
            // 2. Credentials and secret files.
            BlacklistEntry {
                kind: BlacklistKind::Path,
                pattern: "~/.ssh/*".to_string(),
                reason: "credential material under ~/.ssh".to_string(),
                access: BlacklistAccess::Any,
            },
            BlacklistEntry {
                kind: BlacklistKind::Path,
                pattern: " .env".to_string(),
                reason: "secret files (.env variants)".to_string(),
                access: BlacklistAccess::Any,
            },
            BlacklistEntry {
                kind: BlacklistKind::Path,
                pattern: "~/.config/openbitfun/*".to_string(),
                reason: "product config and token storage".to_string(),
                access: BlacklistAccess::Any,
            },
            // 3. Outside-workspace system paths.
            BlacklistEntry {
                kind: BlacklistKind::Path,
                pattern: "/etc/*".to_string(),
                reason: "system configuration outside the workspace".to_string(),
                access: BlacklistAccess::Mutate,
            },
            BlacklistEntry {
                kind: BlacklistKind::Path,
                pattern: "/boot/*".to_string(),
                reason: "boot files outside the workspace".to_string(),
                access: BlacklistAccess::Mutate,
            },
            BlacklistEntry {
                kind: BlacklistKind::Path,
                pattern: "/usr/*".to_string(),
                reason: "system files outside the workspace".to_string(),
                access: BlacklistAccess::Mutate,
            },
            // 4. Recursive deletion and disk wiping.
            BlacklistEntry {
                kind: BlacklistKind::Command,
                pattern: "rm -rf *".to_string(),
                reason: "forced recursive deletion".to_string(),
                access: BlacklistAccess::Any,
            },
            BlacklistEntry {
                kind: BlacklistKind::Command,
                pattern: "rm -fr *".to_string(),
                reason: "forced recursive deletion".to_string(),
                access: BlacklistAccess::Any,
            },
            BlacklistEntry {
                kind: BlacklistKind::Command,
                pattern: "dd if=* of=/dev/*".to_string(),
                reason: "raw disk writes wipe data irreversibly".to_string(),
                access: BlacklistAccess::Any,
            },
            BlacklistEntry {
                kind: BlacklistKind::Command,
                pattern: "mkfs*".to_string(),
                reason: "filesystem creation wipes the target".to_string(),
                access: BlacklistAccess::Any,
            },
            BlacklistEntry {
                kind: BlacklistKind::Command,
                pattern: "shred *".to_string(),
                reason: "irreversible file destruction".to_string(),
                access: BlacklistAccess::Any,
            },
            // 5. CI and release configuration.
            BlacklistEntry {
                kind: BlacklistKind::Path,
                pattern: ".github/workflows/*".to_string(),
                reason: "CI pipeline configuration stays human-owned".to_string(),
                access: BlacklistAccess::Mutate,
            },
            // 6. Outward publication.
            BlacklistEntry {
                kind: BlacklistKind::ExternalAction,
                pattern: "publish".to_string(),
                reason: "outward publication needs a human".to_string(),
                access: BlacklistAccess::Any,
            },
        ]
    })
}

/// Compiles blacklist entries into hard-deny permission rules.
///
/// All kinds compile onto the shell tool: `Command` patterns apply verbatim,
/// while `Path` and `ExternalAction` patterns become fully-wrapped substring
/// globs (`*pattern*`) because a path or an external action shows up inside a
/// larger command line, never as the whole value. A `Mutate` entry compiles to
/// the write action instead of the plain shell action, so only commands the
/// evaluator could not prove read-only are denied. Outward-facing tools beyond
/// the shell get their own compilation target when they exist; until then the
/// blacklist keeps its honest shell-only coverage.
pub fn blacklist_deny_rules(entries: &[BlacklistEntry]) -> Vec<PermissionRule> {
    entries
        .iter()
        .map(|entry| {
            PermissionRule::new(
                compiled_rule_action(entry),
                compiled_rule_resource(entry),
                PermissionEffect::Deny,
            )
        })
        .collect()
}

/// The deny-rule action one entry compiles to.
fn compiled_rule_action(entry: &BlacklistEntry) -> &'static str {
    match (entry.kind, entry.access) {
        (BlacklistKind::Path | BlacklistKind::ExternalAction, BlacklistAccess::Mutate) => {
            BLACKLIST_MUTATE_SHELL_ACTION
        }
        _ => BLACKLIST_SHELL_ACTION,
    }
}

/// The first blacklist entry whose compiled rule covers one tool intent
/// resource, or `None` when the blacklist does not cover it.
///
/// Matching mirrors the enforced evaluation exactly: the compiled action has
/// to apply to this intent (a plain shell rule always does, a mutate-only rule
/// only when the command is not proven read-only), `Command` patterns are
/// verbatim globs, `Path` and `ExternalAction` patterns are wrapped substring
/// globs, and the caller's resource case sensitivity is honored. The enforced
/// rules sit last in a resolved policy and the evaluator lets the last match
/// win, so "an entry matches" and "the blacklist caused the deny" are the same
/// fact — this one function therefore answers both the audit question and the
/// explaining entry.
pub fn matching_blacklist_entry<'a>(
    entries: &'a [BlacklistEntry],
    action: &str,
    resource: &str,
    case_sensitivity: PermissionResourceCaseSensitivity,
    read_only: bool,
) -> Option<&'a BlacklistEntry> {
    entries.iter().find(|entry| {
        compiled_rule_action_applies(entry, action, read_only)
            && wildcard_matches(resource, &compiled_rule_resource(entry), case_sensitivity)
    })
}

/// Whether an entry's compiled action applies to this intent, mirroring the
/// shell evaluator: plain shell rules cover every shell command, while
/// mutate-only rules cover only commands that are not proven read-only.
fn compiled_rule_action_applies(entry: &BlacklistEntry, action: &str, read_only: bool) -> bool {
    let rule_action = compiled_rule_action(entry);
    if wildcard_matches(
        action,
        rule_action,
        PermissionResourceCaseSensitivity::Sensitive,
    ) {
        return true;
    }
    if !is_shell_intent(action) {
        return false;
    }
    rule_action == BLACKLIST_SHELL_ACTION
        || (!read_only
            && wildcard_matches(
                "process.execute.write",
                rule_action,
                PermissionResourceCaseSensitivity::Sensitive,
            ))
}

fn is_shell_intent(action: &str) -> bool {
    action == BLACKLIST_SHELL_ACTION
        || wildcard_matches(
            action,
            "process.execute",
            PermissionResourceCaseSensitivity::Sensitive,
        )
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
                access: BlacklistAccess::Any,
            },
            BlacklistEntry {
                kind: BlacklistKind::Path,
                pattern: "~/.ssh/*".to_string(),
                reason: "r".to_string(),
                access: BlacklistAccess::Any,
            },
            BlacklistEntry {
                kind: BlacklistKind::ExternalAction,
                pattern: "publish".to_string(),
                reason: "r".to_string(),
                access: BlacklistAccess::Any,
            },
            BlacklistEntry {
                kind: BlacklistKind::Path,
                pattern: "/usr/*".to_string(),
                reason: "r".to_string(),
                access: BlacklistAccess::Mutate,
            },
        ];

        let rules = blacklist_deny_rules(&entries);
        assert_eq!(rules.len(), 4);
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
        // Mutate-only path: same glob, but only the write action guards it.
        assert_eq!(rules[3].action, BLACKLIST_MUTATE_SHELL_ACTION);
        assert_eq!(rules[3].resource, "*/usr/*");
    }

    #[test]
    fn blacklist_hard_denies_danger_commands_and_allows_normal_work() {
        let entries = default_blacklist_entries();
        let layer = PermissionConstraintLayer::new(blacklist_deny_rules(entries));
        let evaluator = PermissionEvaluator::case_sensitive();
        let sensitive = PermissionResourceCaseSensitivity::Sensitive;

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
            assert!(
                matching_blacklist_entry(entries, "process.execute", command, sensitive, false)
                    .is_some(),
                "command must be hard denied: {command}"
            );
        }

        // Any-access entries stay plain shell rules for the evaluator.
        for command in ["cat ~/.ssh/id_rsa", "rm -rf target", "npm publish"] {
            assert_eq!(
                evaluator.evaluate_constraint_resource("bash", command, &layer),
                PermissionEffect::Deny,
                "any-access entry must deny through the shell action: {command}"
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
            assert!(
                matching_blacklist_entry(entries, "process.execute", command, sensitive, false)
                    .is_none(),
                "normal work must not be denied: {command}"
            );
        }

        // Read-only inspection of system paths is normal work; credentials
        // stay unreadable even when the command is read-only.
        for command in [
            "ls -d /usr/lib/x86_64-linux-gnu/cmake/Qt6* 2>/dev/null | head",
            "ls /usr/lib/x86_64-linux-gnu/cmake | grep -i \"^Qt6\" | head -20",
            "cat /etc/os-release",
            "find /usr/share -name '*.desktop'",
        ] {
            assert!(
                matching_blacklist_entry(entries, "process.execute", command, sensitive, true)
                    .is_none(),
                "read-only inspection must not be denied: {command}"
            );
        }
        assert!(
            matching_blacklist_entry(
                entries,
                "process.execute",
                "cat ~/.ssh/id_rsa",
                sensitive,
                true,
            )
            .is_some(),
            "credential entries guard reads too"
        );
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
        assert!(rules
            .iter()
            .any(|rule| rule.action == BLACKLIST_SHELL_ACTION));
        assert!(rules
            .iter()
            .any(|rule| rule.action == BLACKLIST_MUTATE_SHELL_ACTION));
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
                false,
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
                    false,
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
            false,
        )
        .is_none());
        assert_eq!(
            matching_blacklist_entry(
                entries,
                BLACKLIST_SHELL_ACTION,
                "RM -RF TARGET",
                PermissionResourceCaseSensitivity::Insensitive,
                false,
            )
            .map(|entry| entry.pattern.as_str()),
            Some("rm -rf *")
        );
        // A mutate-only entry does not cover a proven read-only command.
        assert!(matching_blacklist_entry(
            entries,
            "process.execute",
            "sudo vim /etc/hosts",
            PermissionResourceCaseSensitivity::Sensitive,
            true,
        )
        .is_none());
    }
}
