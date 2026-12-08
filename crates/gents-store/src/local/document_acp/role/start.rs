//! A start of a shared home's node, settled with the term its node holds as
//! `DeviceRole.settle` decides.

use std::path::Path;
use std::sync::Arc;

use vera_embedded::{HostConfig, HostedNode, TermRefusal};

use super::super::host_answer::HostAnswer;
use super::super::{recorded_deployment, vera_config, DocumentAcpError, Open, Result};
use super::{
    abandon, finish_with_holder, parts, settle, starting, PendingSwitch, Settle, SharedDevice,
    Start, VeraConnection,
};
use crate::identity::NodeIdentity;
use crate::local::store_key::StoreKey;

async fn run_blocking<T>(
    data: &Path,
    op: impl FnOnce(&Path) -> Result<T> + Send + 'static,
) -> Result<T>
where
    T: Send + 'static,
{
    let data = data.to_path_buf();
    let path = data.join(super::super::DEPLOYMENT_RECORD);
    tokio::task::spawn_blocking(move || op(&data))
        .await
        .map_err(|source| DocumentAcpError::Inspect {
            path,
            source: std::io::Error::other(source),
        })?
}

/// How `error` ended a start, and the transport key of the device Vera's
/// certificate names when it names another.
///
/// External premise: a start vera.rs refuses for its term fails with
/// `HostError::Start` carrying the `TermRefusal`, which `term_refusal`
/// returns; `Superseded` carries the certificate of the later term.
fn outcome(error: &defra_node::Error) -> (Start, Option<String>) {
    let defra_node::Error::EmbeddedVera(hosted) = error else {
        return (Start::Other, None);
    };
    match hosted.term_refusal() {
        Some(TermRefusal::NotCertified) => (Start::NotCertified, None),
        Some(TermRefusal::Superseded(certificate)) => (
            Start::Superseded,
            Some(hex::encode(certificate.change.holder.as_slice())),
        ),
        Some(TermRefusal::HandedOver(_)) => (Start::HandedOver, None),
        _ => (Start::Other, None),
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
    let (start, holder) = outcome(error);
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
            resume_stopped(data, key, node).await?;
            Ok(true)
        }
    }
}

/// Undo the handover the stopped node of the home at `data` announced.
async fn resume_stopped(data: &Path, key: &StoreKey, node: &Arc<dyn NodeIdentity>) -> Result<()> {
    let data = data.to_path_buf();
    let key = key.duplicate();
    let node = node.clone();
    tokio::task::spawn_blocking(move || {
        let (config, _) = vera_config(&data, &key, Open::Serve, false, &node)?;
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
        HostedNode::resume_stopped(&config)
            .map_err(|source| DocumentAcpError::NotMoved(Box::new(source)))
    })
    .await
    .map_err(|source| DocumentAcpError::NotMoved(Box::new(source)))?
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
