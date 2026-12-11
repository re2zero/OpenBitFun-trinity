//! r7-webview T20: the SSH / remote-workspace command domain on the GPUI web
//! host.
//!
//! Command bodies live in
//! `openbitfun_product_commands::commands::remote_workspace` (shared with the
//! desktop); this module parses the Tauri-shaped flat arguments, calls the
//! shared body, and projects transfer progress onto the face hop with the
//! desktop's `download_progress` / `upload_progress` wire names.

use std::sync::OnceLock;

use serde::Deserialize;
use serde_json::Value;

use openbitfun_core::service::remote_ssh::{PortForwardRequest, SSHConnectionConfig};
use openbitfun_product_commands::commands::remote_workspace::{
    self as shared, RemoteTransferEventSink, RemoteWorkspaceCommandServices,
};

use super::commands::{block_on, parse, to_json};

static SERVICES: OnceLock<RemoteWorkspaceCommandServices> = OnceLock::new();

/// Transfer progress through the same face hop every other host event uses.
pub(crate) struct WebTransferEventSink;

impl RemoteTransferEventSink for WebTransferEventSink {
    fn emit(&self, event: &str, payload: Value) {
        if !super::event_pump::push_frontend_event(event, payload) {
            tracing::debug!(
                target: "web_host",
                "Dropping a remote transfer event before the face hop is wired: {event}"
            );
        }
    }
}

/// Install the command services (bootstrap runs once).
pub(crate) fn install(services: RemoteWorkspaceCommandServices) -> bool {
    SERVICES.set(services).is_ok()
}

pub(crate) fn services() -> Option<&'static RemoteWorkspaceCommandServices> {
    SERVICES.get()
}

fn require_services() -> Result<&'static RemoteWorkspaceCommandServices, String> {
    SERVICES
        .get()
        .ok_or_else(|| "SSH remote services are not initialized on this host".to_string())
}

/// Whether this module owns the command. The whole `ssh_*` and `remote_*`
/// families plus the transfer cancel entry; nothing else in the bridge uses
/// those prefixes.
pub(crate) fn is_remote_workspace_command(cmd: &str) -> bool {
    cmd.starts_with("ssh_")
        || (cmd.starts_with("remote_") && !cmd.starts_with("remote_connect_"))
        || cmd == "cancel_transfer"
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConnectionIdArg {
    connection_id: String,
}

#[derive(Deserialize)]
struct ConfigArg {
    config: SSHConnectionConfig,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PathArg {
    connection_id: String,
    path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetTreeArg {
    connection_id: String,
    path: String,
    #[serde(default)]
    depth: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateDirArg {
    connection_id: String,
    path: String,
    #[serde(default)]
    recursive: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RenameArg {
    connection_id: String,
    old_path: String,
    new_path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WriteFileArg {
    connection_id: String,
    path: String,
    content: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TransferArg {
    connection_id: String,
    remote_path: String,
    local_path: String,
    transfer_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TransferCancelArg {
    transfer_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExecuteArg {
    connection_id: String,
    command: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenWorkspaceArg {
    connection_id: String,
    remote_path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HostArg {
    host: String,
}

#[derive(Deserialize)]
struct PortForwardStartArg {
    request: PortForwardRequest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PortForwardStopArg {
    forward_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PortForwardListArg {
    #[serde(default)]
    connection_id: Option<String>,
}

/// Dispatch one remote-workspace command. `None` means the command belongs to
/// another domain.
pub(crate) fn dispatch(cmd: &str, args: &Value) -> Option<Result<Value, String>> {
    if !is_remote_workspace_command(cmd) {
        return None;
    }
    Some(dispatch_owned(cmd, args))
}

fn dispatch_owned(cmd: &str, args: &Value) -> Result<Value, String> {
    let services = require_services()?;
    match cmd {
        "ssh_list_wsl_distributions" => {
            let distributions = block_on(shared::ssh_list_wsl_distributions())??;
            to_json(cmd, distributions)
        }
        "ssh_list_saved_connections" => {
            let connections = block_on(shared::ssh_list_saved_connections(services))??;
            to_json(cmd, connections)
        }
        "ssh_save_connection" => {
            let arg: ConfigArg = parse(cmd, args)?;
            block_on(shared::ssh_save_connection(services, arg.config))??;
            Ok(Value::Null)
        }
        "ssh_delete_connection" => {
            let arg: ConnectionIdArg = parse(cmd, args)?;
            block_on(shared::ssh_delete_connection(services, arg.connection_id))??;
            Ok(Value::Null)
        }
        "ssh_has_stored_password" => {
            let arg: ConnectionIdArg = parse(cmd, args)?;
            let stored = block_on(shared::ssh_has_stored_password(services, arg.connection_id))??;
            to_json(cmd, stored)
        }
        "ssh_connect" => {
            let arg: ConfigArg = parse(cmd, args)?;
            let result = block_on(shared::ssh_connect(services, arg.config))??;
            to_json(cmd, result)
        }
        "ssh_test_connection" => {
            let arg: ConfigArg = parse(cmd, args)?;
            let report = block_on(shared::ssh_test_connection(services, arg.config))??;
            to_json(cmd, report)
        }
        "ssh_list_docker_containers" => {
            let arg: ConfigArg = parse(cmd, args)?;
            let containers = block_on(shared::ssh_list_docker_containers(services, arg.config))??;
            to_json(cmd, containers)
        }
        "ssh_disconnect" => {
            let arg: ConnectionIdArg = parse(cmd, args)?;
            block_on(shared::ssh_disconnect(services, arg.connection_id))??;
            Ok(Value::Null)
        }
        "ssh_disconnect_all" => {
            block_on(shared::ssh_disconnect_all(services))??;
            Ok(Value::Null)
        }
        "ssh_is_connected" => {
            let arg: ConnectionIdArg = parse(cmd, args)?;
            let connected = block_on(shared::ssh_is_connected(services, arg.connection_id))??;
            to_json(cmd, connected)
        }
        "ssh_get_server_info" => {
            let arg: ConnectionIdArg = parse(cmd, args)?;
            let info = block_on(shared::ssh_get_server_info(services, arg.connection_id))??;
            to_json(cmd, info)
        }
        "ssh_get_config" => {
            let arg: HostArg = parse(cmd, args)?;
            let config = block_on(shared::ssh_get_config(services, arg.host))??;
            to_json(cmd, config)
        }
        "ssh_list_config_hosts" => {
            let hosts = block_on(shared::ssh_list_config_hosts(services))??;
            to_json(cmd, hosts)
        }
        "remote_read_file" => {
            let arg: PathArg = parse(cmd, args)?;
            let content = block_on(shared::remote_read_file(
                services,
                arg.connection_id,
                arg.path,
            ))??;
            to_json(cmd, content)
        }
        "remote_write_file" => {
            let arg: WriteFileArg = parse(cmd, args)?;
            block_on(shared::remote_write_file(
                services,
                arg.connection_id,
                arg.path,
                arg.content,
            ))??;
            Ok(Value::Null)
        }
        "remote_exists" => {
            let arg: PathArg = parse(cmd, args)?;
            let exists = block_on(shared::remote_exists(services, arg.connection_id, arg.path))??;
            to_json(cmd, exists)
        }
        "remote_read_dir" => {
            let arg: PathArg = parse(cmd, args)?;
            let entries = block_on(shared::remote_read_dir(
                services,
                arg.connection_id,
                arg.path,
            ))??;
            to_json(cmd, entries)
        }
        "remote_get_tree" => {
            let arg: GetTreeArg = parse(cmd, args)?;
            let tree = block_on(shared::remote_get_tree(
                services,
                arg.connection_id,
                arg.path,
                arg.depth,
            ))??;
            to_json(cmd, tree)
        }
        "remote_create_dir" => {
            let arg: CreateDirArg = parse(cmd, args)?;
            block_on(shared::remote_create_dir(
                services,
                arg.connection_id,
                arg.path,
                arg.recursive,
            ))??;
            Ok(Value::Null)
        }
        "remote_remove" => {
            let arg: CreateDirArg = parse(cmd, args)?;
            block_on(shared::remote_remove(
                services,
                arg.connection_id,
                arg.path,
                arg.recursive,
            ))??;
            Ok(Value::Null)
        }
        "remote_rename" => {
            let arg: RenameArg = parse(cmd, args)?;
            block_on(shared::remote_rename(
                services,
                arg.connection_id,
                arg.old_path,
                arg.new_path,
            ))??;
            Ok(Value::Null)
        }
        "remote_download_to_local_path" => {
            let arg: TransferArg = parse(cmd, args)?;
            block_on(shared::remote_download_to_local_path(
                services,
                arg.connection_id,
                arg.remote_path,
                arg.local_path,
                arg.transfer_id,
            ))??;
            Ok(Value::Null)
        }
        "remote_upload_from_local_path" => {
            let arg: TransferArg = parse(cmd, args)?;
            let result = block_on(shared::remote_upload_from_local_path(
                services,
                arg.connection_id,
                arg.local_path,
                arg.remote_path,
                arg.transfer_id,
            ))??;
            to_json(cmd, result)
        }
        "cancel_transfer" => {
            let arg: TransferCancelArg = parse(cmd, args)?;
            block_on(shared::cancel_transfer(services, arg.transfer_id))??;
            Ok(Value::Null)
        }
        "remote_execute" => {
            let arg: ExecuteArg = parse(cmd, args)?;
            let output = block_on(shared::remote_execute(
                services,
                arg.connection_id,
                arg.command,
            ))??;
            to_json(cmd, output)
        }
        "remote_open_workspace" => {
            let arg: OpenWorkspaceArg = parse(cmd, args)?;
            block_on(shared::remote_open_workspace(
                services,
                arg.connection_id,
                arg.remote_path,
            ))??;
            Ok(Value::Null)
        }
        "remote_close_workspace" => {
            block_on(shared::remote_close_workspace(services))??;
            Ok(Value::Null)
        }
        "remote_remove_workspace" => {
            let arg: OpenWorkspaceArg = parse(cmd, args)?;
            block_on(shared::remote_remove_workspace(
                services,
                arg.connection_id,
                arg.remote_path,
            ))??;
            Ok(Value::Null)
        }
        "remote_get_workspace_info" => {
            let workspace = block_on(shared::remote_get_workspace_info(services))??;
            to_json(cmd, workspace)
        }
        "ssh_start_port_forward" => {
            let arg: PortForwardStartArg = parse(cmd, args)?;
            let forward = block_on(shared::ssh_start_port_forward(services, arg.request))??;
            to_json(cmd, forward)
        }
        "ssh_stop_port_forward" => {
            let arg: PortForwardStopArg = parse(cmd, args)?;
            block_on(shared::ssh_stop_port_forward(services, arg.forward_id))??;
            Ok(Value::Null)
        }
        "ssh_list_port_forwards" => {
            let arg: PortForwardListArg = parse(cmd, args)?;
            let forwards = block_on(shared::ssh_list_port_forwards(services, arg.connection_id))??;
            to_json(cmd, forwards)
        }
        "ssh_list_remote_listening_ports" => {
            let arg: ConnectionIdArg = parse(cmd, args)?;
            let ports = block_on(shared::ssh_list_remote_listening_ports(
                services,
                arg.connection_id,
            ))??;
            to_json(cmd, ports)
        }
        other => Err(format!(
            "{other} is not available on the gpui webview host yet"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_covers_ssh_and_remote_but_not_remote_connect() {
        for cmd in [
            "ssh_connect",
            "ssh_list_saved_connections",
            "remote_read_file",
            "remote_get_workspace_info",
            "cancel_transfer",
        ] {
            assert!(is_remote_workspace_command(cmd), "{cmd}");
            assert!(dispatch(cmd, &Value::Null).is_some(), "{cmd}");
        }
        // The relay command family stays with the T16 unsupported guard.
        assert!(!is_remote_workspace_command("remote_connect_status"));
        assert!(dispatch("remote_connect_status", &Value::Null).is_none());
        // Other domains are not claimed.
        assert!(dispatch("dispatch_list_targets", &Value::Null).is_none());
        assert!(dispatch("read_file", &Value::Null).is_none());
    }

    #[test]
    fn uninstalled_services_answer_loudly() {
        // Unit tests do not install the bootstrap services; every owned
        // command answers the missing-service error instead of an empty value.
        match dispatch("ssh_list_saved_connections", &Value::Null) {
            Some(Err(message)) => assert!(message.contains("not initialized"), "{message}"),
            other => panic!("expected a loud missing-service error, got {other:?}"),
        }
    }

    #[test]
    fn flat_camel_case_arguments_parse_like_the_desktop() {
        let arg: PathArg = serde_json::from_value(serde_json::json!({
            "connectionId": "conn-1",
            "path": "/srv/app"
        }))
        .expect("camelCase path arg");
        assert_eq!(arg.connection_id, "conn-1");
        assert_eq!(arg.path, "/srv/app");

        let cancel: TransferCancelArg =
            serde_json::from_value(serde_json::json!({ "transferId": "t-1" }))
                .expect("camelCase transfer arg");
        assert_eq!(cancel.transfer_id, "t-1");

        // `depth` is optional; the desktop command accepts a missing value.
        let tree: GetTreeArg = serde_json::from_value(serde_json::json!({
            "connectionId": "conn-1",
            "path": "/srv/app"
        }))
        .expect("optional depth");
        assert_eq!(tree.depth, None);
    }
}
