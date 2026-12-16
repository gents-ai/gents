use super::connect::pairing_status_from_denied;
use super::port::{
    matching_external_server, observe_port_readiness, status_unreadable_error, user_status_signer,
    PortReadiness,
};
use crate::client_runtime::ClientRuntime;
use crate::local_pairing::{ensure_managed_runtime_pairing, ManagedPairingTarget, PairingFailure};
use crate::state::{current_core, DesktopAppState};
use crate::types::ManagedServerStatus;
use std::sync::Arc;

pub(super) async fn pairing_is_ready(state: &DesktopAppState, node_did: Option<&str>) -> bool {
    let (Some(core), Some(node_did)) = (current_core(state), node_did) else {
        return false;
    };
    crate::local_pairing::managed_pairing_ready(&core, node_did, None)
        .await
        .unwrap_or(false)
}

pub(in crate::tauri_commands) async fn start_running_managed_pairing(
    state: &DesktopAppState,
    core: Arc<ClientRuntime>,
) {
    let Some(node_home) = state.policy.node_home.clone() else {
        tracing::warn!("managed pairing requires a local node home");
        return;
    };
    let target = match matching_external_server(
        &node_home,
        user_status_signer(state).await.as_ref(),
    )
    .await
    {
        Ok(status) => status.as_ref().and_then(pairing_target),
        Err(error) => {
            tracing::warn!(
                target: "gents_desktop::managed_server",
                error = %error,
                "failed to inspect native managed runtime for background pairing"
            );
            None
        }
    };
    let Some(target) = target else { return };
    if let Err(error) = core
        .refresh_local_runtime(&node_home, &target.node_name)
        .await
    {
        tracing::warn!(
            target: "gents_desktop::managed_server",
            node_did = %target.node_did,
            error = %error,
            "failed to refresh native managed runtime route before pairing"
        );
    }
}

pub(super) async fn enroll_managed_runtime(
    state: &DesktopAppState,
    core: Arc<ClientRuntime>,
) -> Result<(), PairingFailure> {
    let node_home = state.policy.node_home.clone().ok_or_else(|| {
        PairingFailure::Permanent("managed enrollment requires a local node home".into())
    })?;
    let status = match observe_port_readiness(&node_home, user_status_signer(state).await.as_ref())
        .await
        .map_err(|error| PairingFailure::Transient(error.to_string()))?
    {
        PortReadiness::Ready(status) => status,
        PortReadiness::StatusUnreadable {
            public,
            cause: gents_observe::client_runtime::HostedRuntimeStatusError::Denied { .. },
        } => pairing_status_from_denied(&node_home, public)
            .await
            .map_err(|error| PairingFailure::Transient(error.to_string()))?,
        PortReadiness::StatusUnreadable { cause, .. } => {
            return Err(PairingFailure::Transient(
                status_unreadable_error(&cause).to_string(),
            ));
        }
        _ => {
            return Err(PairingFailure::Permanent(
                "managed runtime is not running".into(),
            ));
        }
    };
    let target = pairing_target(&status).ok_or_else(|| {
        PairingFailure::Permanent("managed runtime has no enrollment endpoint".into())
    })?;
    core.refresh_local_runtime(&node_home, &target.node_name)
        .await
        .map_err(|error| PairingFailure::Transient(error.to_string()))?;
    let cancel = Arc::new(nuclei::sync::CancellationToken::new());
    let task_cancel = Arc::clone(&cancel);
    let (result_tx, result_rx) = tokio::sync::oneshot::channel();
    let mut managed = state.managed_server.lock().await;
    if managed
        .pairing_task
        .as_ref()
        .is_some_and(|task| !task.inner().is_finished())
    {
        return Err(PairingFailure::Transient(
            "managed enrollment is already in progress".into(),
        ));
    }
    let task = tauri::async_runtime::spawn(async move {
        let result =
            ensure_managed_runtime_pairing(Arc::clone(&core), &node_home, &target, &task_cancel)
                .await;
        let _ = result_tx.send(result);
    });
    managed.pairing_cancel = Some(Arc::clone(&cancel));
    managed.pairing_task = Some(task);
    drop(managed);
    let result = result_rx.await.unwrap_or_else(|_| {
        Err(PairingFailure::Transient(
            "managed enrollment task ended unexpectedly".into(),
        ))
    });
    let mut managed = state.managed_server.lock().await;
    clear_finished_enrollment(&mut managed, &cancel);
    result
}

pub(super) fn clear_finished_enrollment(
    managed: &mut crate::state::ManagedServerState,
    cancel: &Arc<nuclei::sync::CancellationToken>,
) {
    if managed
        .pairing_cancel
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, cancel))
    {
        managed.pairing_cancel = None;
        managed.pairing_task = None;
    }
}

pub(super) fn pairing_target(status: &ManagedServerStatus) -> Option<ManagedPairingTarget> {
    Some(ManagedPairingTarget {
        node_name: status.node_name.as_deref()?.trim().to_string(),
        node_did: status.node_did.as_deref()?.trim().to_string(),
        graphql: status.graphql.as_deref()?.trim().to_string(),
    })
    .filter(|target| {
        !target.node_name.is_empty() && !target.node_did.is_empty() && !target.graphql.is_empty()
    })
}

pub(in crate::tauri_commands) async fn drain_managed_runtime_pairing(state: &DesktopAppState) {
    let task = {
        let mut managed = state.managed_server.lock().await;
        if let Some(cancel) = managed.pairing_cancel.take() {
            cancel.cancel();
        }
        managed.pairing_task.take()
    };
    if let Some(task) = task {
        if let Err(error) = task.await {
            tracing::warn!(error = %error, "managed enrollment task failed while draining");
        }
    }
}
