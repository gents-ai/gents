//! Moving this device of a shared home into its new part under a term
//! certificate, with the home's record kept around Vera's switch (`role`,
//! `DeviceRole` in the Lean model): the switch is recorded pending before
//! Vera is asked, and the part once Vera switched.

use std::net::SocketAddr;
use std::path::Path;

use vera_embedded::{DiscardedSubmission, HostError, TermCertificate};

use super::devices::DeviceList;
use super::role::{self, PendingSwitch};
use super::{embedded_vera, DocumentAcpError, Result, SharedDevice};
use crate::local::store_key::StoreKey;

/// The transport key a certificate names its holder by, as the home's
/// device list names it.
pub(crate) fn holder_of(certificate: &TermCertificate) -> String {
    hex::encode(certificate.change.holder.as_slice())
}

/// Where the home at `data` lists the device with transport key `key`.
pub(crate) fn address_of(data: &Path, key: &str) -> Result<SocketAddr> {
    DeviceList::of(data)
        .read()?
        .into_iter()
        .find(|device| device.key == key)
        .map(|device| device.address)
        .ok_or(DocumentAcpError::DevicesDamaged)
}

/// Settle the record of the home at `data` after a Vera switch failed with
/// `error`: a refusal leaves the node in the part it had and drops the
/// pending switch; a switch that failed after Vera accepted the certificate
/// leaves the pending switch for the next start to settle.
fn failed(data: &Path, error: HostError) -> DocumentAcpError {
    if !error.node_runs() {
        return DocumentAcpError::NotMoved(Box::new(error));
    }
    if let Err(abandoned) = role::abandon(data) {
        tracing::warn!(error = %abandoned, "the pending switch of this device's part was not dropped");
    }
    DocumentAcpError::MoveRefused(Box::new(error))
}

/// On the backup of the shared home at `data`, whose running node is `node`
/// and whose store key is `key`: take the home over under `certificate`,
/// which names this device, with the signing material the home keeps, and
/// record this device as the active one.
pub async fn take_over(
    data: &Path,
    node: &defra_node::Node,
    key: &StoreKey,
    certificate: TermCertificate,
) -> Result<()> {
    let keys = embedded_vera::held(data, key)?
        .1
        .ok_or(DocumentAcpError::KeysMissing)?
        .keys()
        .clone();
    role::begin(data, PendingSwitch::Active)?;
    match node.take_over_embedded_vera(keys, certificate).await {
        Ok(()) => role::finish(data, SharedDevice::Active),
        Err(defra_node::Error::EmbeddedVera(error)) => Err(failed(data, error)),
        Err(error) => Err(DocumentAcpError::NotMoved(Box::new(error))),
    }
}

/// On a device of the shared home at `data` that is to follow the holder of
/// `certificate`: record the switch pending. A device that hands the home
/// over records it before the certificate leaves it.
pub(crate) fn begin_follow(data: &Path, certificate: &TermCertificate) -> Result<SocketAddr> {
    let holder = holder_of(certificate);
    let active = address_of(data, &holder)?;
    role::begin(data, PendingSwitch::Backup { holder, active })?;
    Ok(active)
}

/// On the device of the shared home at `data` whose running node is `node`:
/// follow the holder of `certificate` and record this device as its backup.
/// Returns the submissions this device finalized that the term voided.
pub async fn follow(
    data: &Path,
    node: &defra_node::Node,
    certificate: TermCertificate,
) -> Result<Vec<DiscardedSubmission>> {
    let active = begin_follow(data, &certificate)?;
    follow_begun(data, node, certificate, active).await
}

/// [`follow`] once the switch is recorded pending.
pub(crate) async fn follow_begun(
    data: &Path,
    node: &defra_node::Node,
    certificate: TermCertificate,
    active: SocketAddr,
) -> Result<Vec<DiscardedSubmission>> {
    let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
    match hosted.follow(certificate).await {
        Ok(discarded) => {
            role::finish(data, SharedDevice::Backup { active })?;
            Ok(discarded)
        }
        Err(error) => Err(failed(data, error)),
    }
}
