//! SSH task dispatch controller commands shared by the desktop host and the
//! GPUI web host (r7 T20).
//!
//! The remote CLI owns the authoritative job and session; these bodies are thin
//! adapters around the platform-neutral dispatch controller and its
//! observer-only outbound index. Account-device targets are optional: a host
//! without the relay account surface (`account: None`) still serves every SSH
//! target and answers device targets with a visible unsupported error instead
//! of falling back locally.

use std::sync::Arc;

use openbitfun_core::infrastructure::PathManager;
use openbitfun_core::service::dispatch::{
    answer_device_dispatch, answer_dispatch, append_device_dispatch, append_dispatch,
    cancel_device_dispatch, cancel_dispatch, continue_device_dispatch_job, continue_dispatch_job,
    get_device_dispatch_status, get_dispatch_status, list_device_dispatch_jobs, list_dispatch_jobs,
    list_dispatch_targets, probe_device_dispatch_target, probe_dispatch_target,
    query_device_dispatch_job, query_dispatch_job, submit_device_dispatch, submit_dispatch,
    sync_device_dispatch_result, sync_dispatch_model_config, sync_dispatch_result,
    DeviceDispatchRpc, DispatchAccountAccess, DispatchAnswerRequest, DispatchAppendRequest,
    DispatchConnectionRequest, DispatchContinueRequest, DispatchJobRequest,
    DispatchListJobsRequest, DispatchListTargetsRequest, DispatchProbeTargetRequest,
    DispatchQueryJobRequest, DispatchSaveTranscriptRequest, DispatchStatusRequest,
    DispatchSubmitRequest, DispatchSyncResultRequest, DispatchTarget, DispatchTargetOption,
    DispatchTargetRequest, DispatchTranscriptRequest, OutboundDispatchStore,
};
use openbitfun_core::service::remote_ssh::SSHConnectionManager;
use serde_json::Value;
use tokio::sync::RwLock;

/// The SSH manager slot a host fills once its transport is assembled.
pub type SshManagerSlot = Arc<RwLock<Option<SSHConnectionManager>>>;

/// The service bundle every dispatch command reads.
#[derive(Clone)]
pub struct DispatchCommandServices {
    pub ssh: SshManagerSlot,
    pub path_manager: Arc<PathManager>,
    /// `None` when this host has no relay account surface. SSH targets keep
    /// working; device targets answer the unsupported path.
    pub account: Option<Arc<dyn DispatchAccountAccess>>,
    /// This host's device identity, used to exclude itself from target lists.
    pub local_device_id: Option<String>,
}

impl DispatchCommandServices {
    pub fn new(ssh: SshManagerSlot, path_manager: Arc<PathManager>) -> Self {
        Self {
            ssh,
            path_manager,
            account: None,
            local_device_id: None,
        }
    }

    pub fn with_account(mut self, account: Arc<dyn DispatchAccountAccess>) -> Self {
        self.account = Some(account);
        self
    }

    pub fn with_local_device_id(mut self, device_id: Option<String>) -> Self {
        self.local_device_id = device_id;
        self
    }

    async fn ssh_manager(&self) -> Result<SSHConnectionManager, String> {
        self.ssh
            .read()
            .await
            .clone()
            .ok_or_else(|| "SSH connection manager is not initialized on this host".to_string())
    }

    fn store(&self) -> OutboundDispatchStore {
        OutboundDispatchStore::new(self.path_manager.as_ref())
    }

    fn device_rpc(&self) -> Result<Arc<dyn DeviceDispatchRpc>, String> {
        self.account
            .as_ref()
            .map(|account| account.device_rpc())
            .ok_or_else(|| {
                "Device dispatch targets need the account relay; this host is not signed in to an OpenBitFun account"
                    .to_string()
            })
    }

    async fn device_display_name(&self, device_id: &str, purpose: &str) -> Result<String, String> {
        let account = self.account.as_ref().ok_or_else(|| {
            "Device dispatch targets need the account relay; this host is not signed in to an OpenBitFun account"
                .to_string()
        })?;
        let devices = account
            .list_devices()
            .await
            .map_err(|error| format!("list account devices before {purpose}: {error}"))?;
        devices
            .into_iter()
            .find(|device| device.device_id == device_id)
            .ok_or_else(|| "Dispatch device is not registered on the current account".to_string())
            .and_then(|device| {
                device
                    .online
                    .then_some(device.device_name)
                    .ok_or_else(|| format!("Dispatch device is offline; {purpose} is unavailable"))
            })
    }
}

/// List dispatch targets: every saved SSH host, plus account devices when this
/// host has the relay surface.
pub async fn dispatch_list_targets(
    services: &DispatchCommandServices,
    request: DispatchListTargetsRequest,
) -> Result<Vec<DispatchTargetOption>, String> {
    let manager = services.ssh_manager().await?;
    let ssh_only = request.ssh_only;
    let mut targets = list_dispatch_targets(&manager, request)
        .await
        .map_err(|error| error.to_string())?;
    if ssh_only {
        return Ok(targets);
    }
    if let Some(account) = services.account.as_ref() {
        if let Ok(devices) = account.list_devices().await {
            targets.extend(devices.into_iter().filter_map(|device| {
                if services.local_device_id.as_deref() == Some(device.device_id.as_str()) {
                    return None;
                }
                Some(DispatchTargetOption {
                    kind: "device".to_string(),
                    connection_id: None,
                    device_id: Some(device.device_id),
                    display_name: device.device_name,
                    description: None,
                    online: Some(device.online),
                })
            }));
        }
    }
    Ok(targets)
}

pub async fn dispatch_probe_target(
    services: &DispatchCommandServices,
    request: DispatchProbeTargetRequest,
) -> Result<openbitfun_core::service::remote_ssh::dispatch_ssh::DispatchSshProbe, String> {
    if matches!(&request.target, DispatchTargetRequest::Device { .. }) {
        let rpc = services.device_rpc()?;
        return probe_device_dispatch_target(rpc.as_ref(), request)
            .await
            .map_err(|error| error.to_string());
    }
    let manager = services.ssh_manager().await?;
    probe_dispatch_target(&manager, request)
        .await
        .map_err(|error| error.to_string())
}

pub async fn dispatch_sync_model_config(
    services: &DispatchCommandServices,
    request: DispatchConnectionRequest,
) -> Result<(), String> {
    let manager = services.ssh_manager().await?;
    sync_dispatch_model_config(&manager, request)
        .await
        .map_err(|error| error.to_string())
}

pub async fn dispatch_submit(
    services: &DispatchCommandServices,
    request: DispatchSubmitRequest,
) -> Result<Value, String> {
    if let DispatchTargetRequest::Device { device_id, .. } = &request.target {
        let display_name = services
            .device_display_name(device_id, "dispatching")
            .await?;
        let rpc = services.device_rpc()?;
        return submit_device_dispatch(rpc.as_ref(), &services.store(), display_name, request)
            .await
            .map_err(|error| error.to_string());
    }
    let manager = services.ssh_manager().await?;
    submit_dispatch(&manager, &services.store(), request)
        .await
        .map_err(|error| error.to_string())
}

pub async fn dispatch_status(
    services: &DispatchCommandServices,
    request: DispatchStatusRequest,
) -> Result<Value, String> {
    let store = services.store();
    if matches!(
        store
            .get(&request.job_id)
            .await
            .map_err(|error| error.to_string())?
            .map(|record| record.target),
        Some(DispatchTarget::Device { .. })
    ) {
        let rpc = services.device_rpc()?;
        return get_device_dispatch_status(rpc.as_ref(), &store, request)
            .await
            .map_err(|error| error.to_string());
    }
    let manager = services.ssh_manager().await?;
    get_dispatch_status(&manager, &store, request)
        .await
        .map_err(|error| error.to_string())
}

pub async fn dispatch_sync_result(
    services: &DispatchCommandServices,
    request: DispatchSyncResultRequest,
) -> Result<Value, String> {
    let store = services.store();
    if matches!(
        store
            .get(&request.job_id)
            .await
            .map_err(|error| error.to_string())?
            .map(|record| record.target),
        Some(DispatchTarget::Device { .. })
    ) {
        let rpc = services.device_rpc()?;
        return sync_device_dispatch_result(rpc.as_ref(), &store, request)
            .await
            .map_err(|error| error.to_string());
    }
    let manager = services.ssh_manager().await?;
    sync_dispatch_result(&manager, &store, request)
        .await
        .map_err(|error| error.to_string())
}

pub async fn dispatch_continue(
    services: &DispatchCommandServices,
    request: DispatchContinueRequest,
) -> Result<Value, String> {
    let store = services.store();
    if matches!(
        store
            .get(&request.job_id)
            .await
            .map_err(|error| error.to_string())?
            .map(|record| record.target),
        Some(DispatchTarget::Device { .. })
    ) {
        let rpc = services.device_rpc()?;
        return continue_device_dispatch_job(rpc.as_ref(), &store, request)
            .await
            .map_err(|error| error.to_string());
    }
    let manager = services.ssh_manager().await?;
    continue_dispatch_job(&manager, &store, request)
        .await
        .map_err(|error| error.to_string())
}

pub async fn dispatch_query(
    services: &DispatchCommandServices,
    request: DispatchQueryJobRequest,
) -> Result<Value, String> {
    let store = services.store();
    if matches!(
        store
            .get(&request.job_id)
            .await
            .map_err(|error| error.to_string())?
            .map(|record| record.target),
        Some(DispatchTarget::Device { .. })
    ) {
        let rpc = services.device_rpc()?;
        return query_device_dispatch_job(rpc.as_ref(), &store, request)
            .await
            .map_err(|error| error.to_string());
    }
    let manager = services.ssh_manager().await?;
    query_dispatch_job(&manager, &store, request)
        .await
        .map_err(|error| error.to_string())
}

pub async fn dispatch_cancel(
    services: &DispatchCommandServices,
    request: DispatchJobRequest,
) -> Result<Value, String> {
    let store = services.store();
    if matches!(
        store
            .get(&request.job_id)
            .await
            .map_err(|error| error.to_string())?
            .map(|record| record.target),
        Some(DispatchTarget::Device { .. })
    ) {
        let rpc = services.device_rpc()?;
        return cancel_device_dispatch(rpc.as_ref(), &store, request)
            .await
            .map_err(|error| error.to_string());
    }
    let manager = services.ssh_manager().await?;
    cancel_dispatch(&manager, &store, request)
        .await
        .map_err(|error| error.to_string())
}

pub async fn dispatch_list_jobs(
    services: &DispatchCommandServices,
    request: DispatchListJobsRequest,
) -> Result<Value, String> {
    if let Some(DispatchTargetRequest::Device { device_id, .. }) = &request.target {
        let display_name = services
            .device_display_name(device_id, "observing dispatch")
            .await?;
        let rpc = services.device_rpc()?;
        return list_device_dispatch_jobs(rpc.as_ref(), &services.store(), display_name, request)
            .await
            .map_err(|error| error.to_string());
    }
    let manager = services.ssh_manager().await?;
    list_dispatch_jobs(&manager, &services.store(), request)
        .await
        .map_err(|error| error.to_string())
}

pub async fn dispatch_answer(
    services: &DispatchCommandServices,
    request: DispatchAnswerRequest,
) -> Result<Value, String> {
    let store = services.store();
    if matches!(
        store
            .get(&request.job_id)
            .await
            .map_err(|error| error.to_string())?
            .map(|record| record.target),
        Some(DispatchTarget::Device { .. })
    ) {
        let rpc = services.device_rpc()?;
        return answer_device_dispatch(rpc.as_ref(), &store, request)
            .await
            .map_err(|error| error.to_string());
    }
    let manager = services.ssh_manager().await?;
    answer_dispatch(&manager, &store, request)
        .await
        .map_err(|error| error.to_string())
}

pub async fn dispatch_append(
    services: &DispatchCommandServices,
    request: DispatchAppendRequest,
) -> Result<Value, String> {
    let store = services.store();
    if matches!(
        store
            .get(&request.job_id)
            .await
            .map_err(|error| error.to_string())?
            .map(|record| record.target),
        Some(DispatchTarget::Device { .. })
    ) {
        let rpc = services.device_rpc()?;
        return append_device_dispatch(rpc.as_ref(), &store, request)
            .await
            .map_err(|error| error.to_string());
    }
    let manager = services.ssh_manager().await?;
    append_dispatch(&manager, &store, request)
        .await
        .map_err(|error| error.to_string())
}

/// Read this controller's cached observer transcript for one dispatch job.
///
/// Purely local: it touches neither the target nor any local session runtime.
/// A missing or unreadable cache returns `null` and the observer replays the
/// job from the beginning.
pub async fn dispatch_load_transcript(
    path_manager: &PathManager,
    request: DispatchTranscriptRequest,
) -> Result<Option<Value>, String> {
    OutboundDispatchStore::new(path_manager)
        .read_transcript(&request.job_id)
        .await
        .map_err(|error| error.to_string())
}

/// Persist this controller's observer transcript for one dispatch job.
///
/// A `null` transcript erases the cache instead, which is how deleting a
/// projection drops its cached content right away.
///
/// Returns `false` when the transcript exceeds the cache ceiling, in which case
/// the previous entry is kept and the renderer keeps polling as before.
pub async fn dispatch_save_transcript(
    path_manager: &PathManager,
    request: DispatchSaveTranscriptRequest,
) -> Result<bool, String> {
    let store = OutboundDispatchStore::new(path_manager);
    let Some(transcript) = request.transcript else {
        return store
            .remove_transcript(&request.job_id)
            .await
            .map(|()| true)
            .map_err(|error| error.to_string());
    };
    store
        .write_transcript(&request.job_id, &transcript)
        .await
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::{DispatchAccountAccess, DispatchCommandServices, DispatchListTargetsRequest};
    use async_trait::async_trait;
    use openbitfun_core::infrastructure::PathManager;
    use openbitfun_core::service::dispatch::decode_device_dispatch_response;
    use openbitfun_core::service::dispatch::DeviceDispatchRpc;
    use openbitfun_core::service::remote_connect::account_runtime::AccountDevice;
    use openbitfun_core::service::remote_ssh::SSHConnectionManager;
    use serde_json::Value;
    use std::path::PathBuf;
    use std::sync::Arc;

    struct NoAccount;

    fn device(device_id: &str, online: bool) -> AccountDevice {
        AccountDevice {
            device_id: device_id.to_string(),
            device_name: format!("device {device_id}"),
            device_kind: Some("desktop".to_string()),
            device_alias: None,
            device_model: None,
            device_os: None,
            device_os_version: None,
            device_client_version: None,
            device_client_protocol: None,
            compatible: Some(true),
            online,
        }
    }

    #[test]
    fn device_dispatch_requires_a_correlated_host_invoke_acknowledgement() {
        let value = decode_device_dispatch_response(
            "dispatch_target_submit",
            r#"{"resp":"host_invoke_result","ok":true,"value":{"accepted":true,"jobId":"job-1","sessionId":"session-1"}}"#,
        )
        .expect("true acknowledgement");
        assert_eq!(value["jobId"], "job-1");
        assert_eq!(value["sessionId"], "session-1");

        let rejected = decode_device_dispatch_response(
            "dispatch_target_submit",
            r#"{"resp":"host_invoke_result","ok":false,"error":"target rejected"}"#,
        )
        .expect_err("negative acknowledgement");
        assert!(rejected.to_string().contains("target rejected"));
        assert!(
            decode_device_dispatch_response("dispatch_target_submit", r#"{"sent":true}"#).is_err()
        );
    }

    fn services(account: Option<Arc<dyn DispatchAccountAccess>>) -> DispatchCommandServices {
        let path_manager =
            PathManager::with_user_root_for_tests(PathBuf::from("/tmp/dispatch-test-root"));
        DispatchCommandServices {
            ssh: Arc::new(tokio::sync::RwLock::new(Some(SSHConnectionManager::new(
                PathBuf::from("/tmp/ssh"),
            )))),
            path_manager: Arc::new(path_manager),
            account,
            local_device_id: Some("self-device".to_string()),
        }
    }

    #[tokio::test]
    async fn ssh_targets_stay_available_without_an_account_relay() {
        let targets = super::dispatch_list_targets(
            &services(None),
            DispatchListTargetsRequest { ssh_only: false },
        )
        .await
        .expect("ssh targets");
        assert!(targets.iter().all(|target| target.kind != "device"));

        let probe = super::dispatch_probe_target(
            &services(None),
            openbitfun_core::service::dispatch::DispatchProbeTargetRequest {
                target: openbitfun_core::service::dispatch::DispatchTargetRequest::Device {
                    device_id: "peer-device".to_string(),
                    workspace_path: "/srv/work".to_string(),
                },
            },
        )
        .await
        .expect_err("device targets need the account relay");
        assert!(probe.contains("account relay"), "{probe}");
    }

    struct AccountWithDevices;

    #[async_trait]
    impl DispatchAccountAccess for AccountWithDevices {
        async fn list_devices(&self) -> anyhow::Result<Vec<AccountDevice>> {
            Ok(vec![
                device("self-device", true),
                device("peer-device", true),
                device("offline-device", false),
            ])
        }

        fn device_rpc(&self) -> Arc<dyn DeviceDispatchRpc> {
            Arc::new(NoAccountRpc)
        }
    }

    struct NoAccountRpc;

    #[async_trait]
    impl DeviceDispatchRpc for NoAccountRpc {
        async fn invoke(
            &self,
            _device_id: &str,
            _command: &str,
            _args: Value,
        ) -> anyhow::Result<Value> {
            anyhow::bail!("not used in this test")
        }
    }

    #[tokio::test]
    async fn account_devices_are_listed_except_this_host() {
        let targets = super::dispatch_list_targets(
            &services(Some(Arc::new(AccountWithDevices))),
            DispatchListTargetsRequest { ssh_only: false },
        )
        .await
        .expect("targets");
        let devices: Vec<_> = targets
            .iter()
            .filter(|target| target.kind == "device")
            .collect();
        assert_eq!(
            devices
                .iter()
                .map(|target| target.device_id.clone().unwrap())
                .collect::<Vec<_>>(),
            vec!["peer-device".to_string(), "offline-device".to_string()]
        );
    }
}
