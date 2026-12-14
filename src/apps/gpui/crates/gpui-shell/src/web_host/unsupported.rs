//! The explicit unsupported surface of this host.
//!
//! A desktop command this host cannot serve answers a named reason instead of
//! the bridge's missing-command text, so the page (and its log) can tell a
//! capability that is absent here from a command nobody wired. The registry is
//! `src/apps/gpui/command-coverage-unsupported.json`; `scripts/command-coverage.mjs`
//! reads the same file, which keeps "served, dynamically routed, or listed
//! here" a closed set over every command the web UI names.

use std::collections::HashMap;
use std::sync::OnceLock;

use serde_json::Value;

const REGISTRY_JSON: &str = include_str!("../../../../command-coverage-unsupported.json");

type Registry = HashMap<String, String>;

fn registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(|| match parse_registry(REGISTRY_JSON) {
        Ok(registry) => registry,
        Err(error) => {
            tracing::error!(
                target: "web_host",
                "The unsupported-command registry is unreadable; every listed command falls back to the missing-command error: {error}"
            );
        Registry::new()
        }
    })
}

/// Command → its full refusal text.
fn parse_registry(text: &str) -> Result<Registry, String> {
    let root: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let groups = root
        .get("groups")
        .and_then(Value::as_object)
        .ok_or("missing `groups` object")?;
    let commands = root
        .get("commands")
        .and_then(Value::as_object)
        .ok_or("missing `commands` object")?;
    let mut registry = Registry::new();
    for (command, group) in commands {
        let group = group
            .as_str()
            .ok_or_else(|| format!("command `{command}` does not name a group"))?;
        let reason = groups
            .get(group)
            .and_then(Value::as_str)
            .filter(|reason| !reason.trim().is_empty())
            .ok_or_else(|| format!("command `{command}` names unknown group `{group}`"))?;
        registry.insert(command.clone(), reason.to_string());
    }
    Ok(registry)
}

/// The refusal text for a command this host does not serve.
pub(crate) fn refusal(cmd: &str) -> Option<String> {
    registry()
        .get(cmd)
        .map(|reason| format!("{cmd} is not available on the gpui webview host: {reason}"))
}

/// Whether the command is registered as unsupported (it is answered from the
/// deferred path so the reason reaches the page).
pub(crate) fn is_registered(cmd: &str) -> bool {
    registry().contains_key(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_registry_parses_and_every_command_has_a_reason() {
        let registry = parse_registry(REGISTRY_JSON).expect("valid registry");
        assert!(!registry.is_empty());
        for (command, reason) in &registry {
            assert!(
                command
                    .chars()
                    .all(|character| character.is_ascii_lowercase()
                        || character.is_ascii_digit()
                        || character == '_'),
                "{command} is not a command name"
            );
            assert!(reason.ends_with('.'), "{command}: {reason}");
        }
    }

    #[test]
    fn the_refusal_names_the_command_and_the_reason() {
        assert_eq!(
            refusal("peer_mode_ping").as_deref(),
            Some(
                "peer_mode_ping is not available on the gpui webview host: Peer Device Mode runs a host bridge this host does not implement; the device cannot be driven as a peer by another controller, and controller-side file streaming to the local disk is not available."
            )
        );
        assert!(is_registered("peer_mode_ping"));
        assert_eq!(refusal("get_config"), None);
        assert!(!is_registered("get_config"));
    }

    #[test]
    fn a_broken_registry_is_reported_not_silently_accepted() {
        assert!(parse_registry("{}").is_err());
        assert!(parse_registry("{\"groups\": {}, \"commands\": {}}").is_ok());
        assert!(parse_registry(
            r#"{"groups": {"a": "Reason."}, "commands": {"cmd_a": "missing"}}"#
        )
        .is_err());
        assert!(parse_registry(
            r#"{"groups": {"a": "Reason."}, "commands": {"cmd_a": "a", "cmd_b": 7}}"#
        )
        .is_err());
    }

    #[test]
    fn a_served_command_is_never_registered() {
        // The registry is for absent capabilities: a command a host table
        // answers must be removed from it.
        let registry = parse_registry(REGISTRY_JSON).expect("valid registry");
        for cmd in [
            "get_config",
            "set_config",
            "start_dialog_turn",
            "submit_user_answers",
            "worktree_list_projects",
            "speech_list_models",
            "list_ai_models_by_config",
        ] {
            assert!(!registry.contains_key(cmd), "{cmd} is served by this host");
        }
    }
}
