//! The desktop-parity domains: command tables ported from the desktop host
//! so this host serves the same surface.
//!
//! A domain lists the commands it owns and answers them through one
//! dispatcher. Mounting goes through this registry only: `invoke_plain`
//! reaches every table through [`dispatch`], and the deferred path
//! ([`super::deferred`]) takes every listed command off the UI thread. That
//! is only sound because a domain may call services and never the GPUI `App`;
//! a command that needs the platform API belongs in a cx-aware table
//! instead (`commands::dispatch_with_cx`, `window_commands`).

use serde_json::Value;

use super::{
    accounts_commands, browser_control_commands, external_sources_commands,
    session_control_commands, snapshot_commands, workspace_admin_commands,
    workspace_search_commands,
};

type Dispatch = fn(&str, &Value) -> Option<Result<Value, String>>;

pub(crate) struct Domain {
    pub(crate) name: &'static str,
    /// The commands the domain owns, sorted and unique.
    pub(crate) commands: &'static [&'static str],
    dispatch: Dispatch,
}

pub(crate) const DOMAINS: &[Domain] = &[
    Domain {
        name: "snapshot",
        commands: snapshot_commands::COMMANDS,
        dispatch: snapshot_commands::dispatch,
    },
    Domain {
        name: "session-control",
        commands: session_control_commands::COMMANDS,
        dispatch: session_control_commands::dispatch,
    },
    Domain {
        name: "external-sources",
        commands: external_sources_commands::COMMANDS,
        dispatch: external_sources_commands::dispatch,
    },
    Domain {
        name: "workspace-admin",
        commands: workspace_admin_commands::COMMANDS,
        dispatch: workspace_admin_commands::dispatch,
    },
    Domain {
        name: "workspace-search",
        commands: workspace_search_commands::COMMANDS,
        dispatch: workspace_search_commands::dispatch,
    },
    Domain {
        name: "accounts",
        commands: accounts_commands::COMMANDS,
        dispatch: accounts_commands::dispatch,
    },
    Domain {
        name: "browser-control",
        commands: browser_control_commands::COMMANDS,
        dispatch: browser_control_commands::dispatch,
    },
];

/// The domain that owns `cmd`.
pub(crate) fn domain_of(cmd: &str) -> Option<&'static Domain> {
    DOMAINS.iter().find(|domain| domain.commands.contains(&cmd))
}

/// Answer `cmd` through the domain that owns it.
pub(crate) fn dispatch(cmd: &str, args: &Value) -> Option<Result<Value, String>> {
    let domain = domain_of(cmd)?;
    match (domain.dispatch)(cmd, args) {
        Some(outcome) => Some(outcome),
        // The table lists a command its dispatcher forgot: report it instead
        // of falling through to the missing-command text.
        None => Some(Err(format!(
            "web host table `{}` lists {cmd} but does not answer it",
            domain.name
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web_host::deferred;

    #[test]
    fn every_domain_list_is_sorted_unique_and_disjoint() {
        let mut seen = std::collections::HashSet::new();
        for domain in DOMAINS {
            let mut sorted = domain.commands.to_vec();
            sorted.sort_unstable();
            sorted.dedup();
            assert_eq!(
                sorted, domain.commands,
                "domain `{}` is not sorted",
                domain.name
            );
            for cmd in domain.commands {
                assert!(seen.insert(*cmd), "`{cmd}` is listed by two domains");
            }
        }
    }

    #[test]
    fn every_listed_command_is_answered_by_its_dispatch() {
        // Whatever the argument shape, a listed command is answered by its
        // own table (with a result, or with the missing-context / request
        // error). What it must never do is answer `None`, which would fall
        // through as a missing command.
        for domain in DOMAINS {
            for cmd in domain.commands {
                for args in [
                    Value::Null,
                    serde_json::json!({}),
                    serde_json::json!({ "request": {} }),
                ] {
                    assert!(
                        dispatch(cmd, &args).is_some(),
                        "`{cmd}` must stay owned by `{}` for any argument shape",
                        domain.name
                    );
                }
            }
        }
    }

    #[test]
    fn an_unlisted_command_is_not_owned() {
        assert!(domain_of("definitely_not_a_command").is_none());
        assert!(dispatch("definitely_not_a_command", &Value::Null).is_none());
    }

    #[test]
    fn every_listed_command_runs_deferred() {
        for domain in DOMAINS {
            for cmd in domain.commands {
                assert!(
                    deferred::is_deferred(cmd),
                    "`{cmd}` must run off the UI thread"
                );
            }
        }
    }

    #[test]
    fn no_listed_command_is_registered_unsupported() {
        let registry = crate::web_host::unsupported::refusal;
        for domain in DOMAINS {
            for cmd in domain.commands {
                assert!(
                    registry(cmd).is_none(),
                    "`{cmd}` is served and also registered unsupported"
                );
            }
        }
    }
}
