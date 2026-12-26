//! A start of a shared home's node, settled with the term its node holds as
//! `DeviceRole.settle` decides.

use std::path::Path;
use std::sync::Arc;

use gents_store::identity::NodeIdentity;
use gents_store::local::document_acp::{
    recorded_deployment, vera_config_for_serve, DocumentAcpError, HostAnswer, DEPLOYMENT_RECORD,
};
use gents_store::local::store_key::StoreKey;
use vera_embedded::{HostConfig, HostedNode, TermRefusal};

use super::{
    abandon, finish_with_holder, parts, settle, starting, PendingSwitch, Settle, SharedDevice,
    Start, VeraConnection,
};
use crate::Result;

async fn run_blocking<T>(
    data: &Path,
    op: impl FnOnce(&Path) -> Result<T> + Send + 'static,
) -> Result<T>
where
    T: Send + 'static,
{
    let data = data.to_path_buf();
    let path = data.join(DEPLOYMENT_RECORD);
    nuclei::task::spawn_blocking(move || op(&data))
        .join()
        .await
        .map_err(|source| DocumentAcpError::Inspect {
            path,
            source: std::io::Error::other(source.to_string()),
        })?
}

/// How `error` ended a start, and the transport key of the device Vera's
/// certificate names when it names another.
///
fn outcome(error: &defra_node::Error) -> (Start, Option<String>) {
    let defra_node::Error::EmbeddedVera(hosted) = error else {
        return (Start::Other, None);
    };
    match hosted.term_refusal() {
        Some(TermRefusal::NotCertified) => (Start::NotCertified, None),
        Some(TermRefusal::HandedOver(_)) => (Start::HandedOver, None),
        refusal => match refusal.and_then(TermRefusal::superseding_change) {
            Some(change) => (
                Start::Superseded,
                Some(hex::encode(change.holder.as_slice())),
            ),
            None => (Start::Other, None),
        },
    }
}

/// After `error` refused the start of the node of the shared home at `data`
/// for its term: settle the home's record, and say whether to start again
/// in the part it now names. `key` and `node` open the home's signing
/// material, which undoing a handover reads.
pub(crate) async fn settle_refused(
    data: &Path,
    key: &StoreKey,
    node: &Arc<dyn NodeIdentity>,
    error: &defra_node::Error,
) -> Result<bool> {
    let Some(deployment) = run_blocking(data, recorded_deployment).await? else {
        return Ok(false);
    };
    let Some((recorded, pending)) = parts(&deployment) else {
        return Ok(false);
    };
    let (mut start, mut holder) = outcome(error);
    if start == Start::Other && recorded == super::Part::Active && pending == super::Pending::None {
        if let Some(later) = learned_holder(data, key, node).await {
            (start, holder) = (Start::Superseded, Some(later));
        }
    }
    let next = settle(recorded, pending, start);
    tracing::info!(
        ?recorded,
        ?pending,
        ?start,
        ?next,
        "settling this device's part in the home with its node's term"
    );
    match next {
        Settle::Keep | Settle::Fail => Ok(false),
        Settle::BackToRecorded => {
            run_blocking(data, abandon).await?;
            Ok(true)
        }
        Settle::FollowHolder => {
            let holder = holder.ok_or(DocumentAcpError::DevicesDamaged)?;
            let active = deployment
                .devices
                .iter()
                .find(|device| device.key == holder)
                .map(|device| device.address)
                .ok_or_else(|| DocumentAcpError::HolderAddressUnknown {
                    holder: holder.clone(),
                })?;
            run_blocking(data, move |data| {
                finish_with_holder(data, SharedDevice::Backup { active }, Some(&holder))
            })
            .await?;
            Ok(true)
        }
        Settle::Resume => {
            // Older records may have lost the pending switch while retaining
            // a certificate that the successor can still accept.
            if deployment.pending_handover.is_some() {
                return Ok(false);
            }
            resume_stopped(data, key, node).await?;
            Ok(true)
        }
    }
}

/// Undo the handover the stopped node of the home at `data` announced.
async fn resume_stopped(data: &Path, key: &StoreKey, node: &Arc<dyn NodeIdentity>) -> Result<()> {
    resumed(data, key, node)
        .await?
        .map_err(|source| DocumentAcpError::NotMoved(Box::new(source)))
}

/// `HostedNode::resume_stopped` on the stopped node of the home at `data`.
async fn resumed(
    data: &Path,
    key: &StoreKey,
    node: &Arc<dyn NodeIdentity>,
) -> Result<std::result::Result<(), vera_embedded::Error>> {
    let data = data.to_path_buf();
    let key = key.duplicate();
    let node = node.clone();
    nuclei::task::spawn_blocking(move || {
        let config = vera_config_for_serve(&data, &key, &node, crate::lifecycle().as_ref())?;
        let config = HostConfig {
            data_dir: config.data_dir,
            deployment: config.deployment,
            device: config.device,
            listen: config.listen,
            dialable: config.dialable,
            start_deadline: config.start_deadline,
            stop_deadline: config.stop_deadline,
            transport: Default::default(),
        };
        Ok(HostedNode::resume_stopped(&config))
    })
    .join()
    .await
    .map_err(|source| {
        DocumentAcpError::NotMoved(Box::new(std::io::Error::other(source.to_string())))
    })?
}

/// The transport key of the device that holds a later term, when the node
/// of the home at `data` learned of it during a start that then failed for
/// another reason: a device that starts active after another took the home
/// asks the others, stores their certificate and proposes nothing, so its
/// first verified block never comes.
///
/// External premise: vera.rs stores a later term's certificate as soon as it
/// learns it, and `resume_stopped` refuses with `TermRefusal::Superseded`
/// when the stored certificate names another device. On a device recorded
/// active with no switch pending it announced no handover and did not last
/// run as a backup, or its start would have been refused for that, so the
/// call changes nothing else.
async fn learned_holder(
    data: &Path,
    key: &StoreKey,
    node: &Arc<dyn NodeIdentity>,
) -> Option<String> {
    let Ok(Err(error)) = resumed(data, key, node).await else {
        return None;
    };
    error
        .term_refusal()
        .and_then(TermRefusal::superseding_change)
        .map(|change| hex::encode(change.holder.as_slice()))
}

/// Once the node of the shared home at `data` started: record the part of
/// a pending switch it started in (`Settle::Keep`).
pub(crate) fn settle_started(data: &Path) -> Result<()> {
    let Some(deployment) = recorded_deployment(data)? else {
        return Ok(());
    };
    let Some(pending) = deployment.pending.as_ref() else {
        return Ok(());
    };
    let VeraConnection::Shared { device, .. } = starting(&deployment) else {
        return Ok(());
    };
    let holder = match pending {
        PendingSwitch::Backup { holder, .. } => Some(holder.as_str()),
        PendingSwitch::Active => None,
    };
    finish_with_holder(data, device, holder)
}

/// After a preflight start closed cleanly on a device recorded active with
/// no switch pending: if its node learned a later term's certificate before
/// closing, settle the home's record to follow that holder so the served
/// start opens as its backup instead of being refused for the earlier term.
pub(crate) async fn settle_learned_holder(
    data: &Path,
    key: &StoreKey,
    node: &Arc<dyn NodeIdentity>,
) -> Result<bool> {
    let Some(deployment) = run_blocking(data, recorded_deployment).await? else {
        return Ok(false);
    };
    let Some((recorded, pending)) = parts(&deployment) else {
        return Ok(false);
    };
    if recorded != super::Part::Active || pending != super::Pending::None {
        return Ok(false);
    }
    let Some(holder) = learned_holder(data, key, node).await else {
        return Ok(false);
    };
    if settle(recorded, pending, Start::Superseded) != Settle::FollowHolder {
        return Ok(false);
    }
    let active = deployment
        .devices
        .iter()
        .find(|device| device.key == holder)
        .map(|device| device.address)
        .ok_or_else(|| DocumentAcpError::HolderAddressUnknown {
            holder: holder.clone(),
        })?;
    run_blocking(data, move |data| {
        finish_with_holder(data, SharedDevice::Backup { active }, Some(&holder))
    })
    .await?;
    Ok(true)
}
