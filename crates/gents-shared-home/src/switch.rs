//! Moving this device of a shared home into its new part under a term
//! certificate, with the home's record kept around Vera's switch (`role`,
//! `DeviceRole` in the Lean model): the switch is recorded pending before
//! Vera is asked, and the part once Vera switched.

use std::net::SocketAddr;
use std::path::Path;

use gents_store::local::document_acp::{
    DocumentAcpError, HostAnswer, PendingHandover, PendingSwitch, SharedDevice, DEPLOYMENT_RECORD,
};
use vera_embedded::{
    DiscardedSubmission, HybridTermCertificate, TermAuthorization, TermCertificate,
};

use super::devices::DeviceList;
use super::role;
use super::Result;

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
        .ok_or_else(|| DocumentAcpError::HolderAddressUnknown {
            holder: key.to_owned(),
        })
}

/// Settle the record of the home at `data` after a Vera takeover failed with
/// `error`: a refusal leaves the node in the part it had and drops the
/// pending switch; a switch that failed after Vera accepted the certificate
/// leaves the pending switch for the next start to settle.
pub(super) fn failed_takeover(data: &Path, error: vera_embedded::Error) -> DocumentAcpError {
    if !error.node_runs() {
        return DocumentAcpError::NotMoved(Box::new(error));
    }
    if let Err(abandoned) = role::abandon(data) {
        tracing::warn!(error = %abandoned, "the pending switch of this device's part was not dropped");
    }
    DocumentAcpError::MoveRefused(Box::new(error))
}

pub(super) async fn run_blocking_record<T>(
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

/// On the backup of the shared home at `data`, whose running node is `node`:
/// take the home over under `certificate`, which names this device, and
/// record this device as the active one. The node validates under its own
/// voter key, which the home's committee lists from the epoch after the one
/// that enrolled it; before then Vera refuses the take-over.
pub async fn take_over(
    data: &Path,
    node: &defra_node::Node,
    certificate: TermCertificate,
) -> Result<()> {
    take_over_authorized(data, node, certificate.into()).await
}

pub(crate) async fn take_over_hybrid(
    data: &Path,
    node: &defra_node::Node,
    certificate: HybridTermCertificate,
) -> Result<()> {
    let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
    let verified = hosted
        .certify_hybrid_term(certificate)
        .await
        .map_err(|error| DocumentAcpError::MoveRefused(Box::new(error)))?;
    take_over_authorized(data, node, verified.into()).await
}

pub(super) async fn take_over_authorized(
    data: &Path,
    node: &defra_node::Node,
    certificate: TermAuthorization,
) -> Result<()> {
    let holder = hex::encode(certificate.change().holder.as_slice());
    run_blocking_record(data, |data| role::begin(data, PendingSwitch::Active))
        .await
        .map_err(|error| DocumentAcpError::MoveRefused(Box::new(error)))?;
    match node.take_over_embedded_vera(certificate).await {
        Ok(()) => {
            // Vera already switched this node to active; any local record
            // persistence failure must be surfaced as NotMoved (Unconfirmed),
            // never as MoveRefused, so the outgoing device never resumes.
            run_blocking_record(data, move |data| {
                role::finish_with_holder(data, SharedDevice::Active, Some(&holder))
            })
            .await
            .map_err(|error| DocumentAcpError::NotMoved(Box::new(error)))
        }
        Err(defra_node::Error::EmbeddedVera(error)) => {
            if !error.node_runs() {
                if let Some(hosted) = node.embedded_vera() {
                    if hosted.complete_switch().await.is_ok() && hosted.is_active().await {
                        let installed_holder = hosted
                            .accepted_term_change()
                            .await
                            .ok()
                            .flatten()
                            .map(|change| hex::encode(change.holder.as_slice()))
                            .unwrap_or(holder);
                        return run_blocking_record(data, move |data| {
                            role::finish_with_holder(
                                data,
                                SharedDevice::Active,
                                Some(&installed_holder),
                            )
                        })
                        .await
                        .map_err(|record_error| {
                            DocumentAcpError::NotMoved(Box::new(record_error))
                        });
                    }
                }
            }
            let data = data.to_path_buf();
            nuclei::task::spawn_blocking(move || failed_takeover(&data, error))
                .join()
                .await
                .map_err(|source| {
                    DocumentAcpError::NotMoved(Box::new(std::io::Error::other(source.to_string())))
                })
                .and_then(Err)
        }
        Err(error) => Err(DocumentAcpError::NotMoved(Box::new(error))),
    }
}

/// On a device of the shared home at `data` that is to follow the holder of
/// `certificate`: record the switch pending.
pub(crate) async fn begin_follow(
    data: &Path,
    certificate: &TermAuthorization,
) -> Result<SocketAddr> {
    let holder = hex::encode(certificate.change().holder.as_slice());
    run_blocking_record(data, move |data| {
        let active = address_of(data, &holder)?;
        role::begin(data, PendingSwitch::Backup { holder, active })?;
        Ok(active)
    })
    .await
}

/// On the active device handing over to the holder of `certificate`:
/// atomically record both `PendingSwitch::Backup` and the journaled handover
/// certificate before the certificate leaves this device.
pub(crate) async fn begin_handover_follow(
    data: &Path,
    certificate: &TermAuthorization,
) -> Result<SocketAddr> {
    let holder = hex::encode(certificate.change().holder.as_slice());
    let term = certificate.change().term;
    let encoded = serde_json::to_value(certificate)
        .map_err(|source| DocumentAcpError::NotMoved(Box::new(source)))?;
    run_blocking_record(data, move |data| {
        let active = address_of(data, &holder)?;
        role::begin_handover(
            data,
            PendingSwitch::Backup {
                holder: holder.clone(),
                active,
            },
            PendingHandover {
                holder,
                term,
                certificate: encoded,
            },
        )?;
        Ok(active)
    })
    .await
}

/// Log and acknowledge submissions voided by a term switch so they are never
/// dropped silently. Logs only identifiers and heights (never signed request
/// payloads).
pub(crate) async fn report_discarded(
    hosted: &defra_node::EmbeddedVeraNode,
    discarded: &[DiscardedSubmission],
) {
    if discarded.is_empty() {
        return;
    }
    let summary: Vec<String> = discarded
        .iter()
        .map(|entry| {
            format!(
                "submission=0x{} height={} success={}",
                hex::encode(entry.submission.as_slice()),
                entry.height,
                entry.success
            )
        })
        .collect();
    tracing::warn!(
        count = discarded.len(),
        ?summary,
        "a term switch voided finalized document-access submissions on this device"
    );
    if let Err(error) = hosted.acknowledge_discarded().await {
        tracing::warn!(
            %error,
            "failed to acknowledge voided document-access submissions; they will be reported again"
        );
    }
}

/// On the device of the shared home at `data` whose running node is `node`:
/// follow the holder of `certificate` and record this device as its backup.
/// Returns the submissions this device finalized that the term voided.
pub async fn follow(
    data: &Path,
    node: &defra_node::Node,
    certificate: impl Into<TermAuthorization>,
) -> Result<Vec<DiscardedSubmission>> {
    let certificate = certificate.into();
    let active = begin_follow(data, &certificate).await?;
    follow_begun(data, node, certificate, active, true).await
}

async fn finish_installed_backup(
    data: &Path,
    hosted: &defra_node::EmbeddedVeraNode,
    fallback_holder: String,
    fallback_active: SocketAddr,
) -> Result<()> {
    let installed_holder = hosted
        .accepted_term_change()
        .await
        .ok()
        .flatten()
        .map(|change| hex::encode(change.holder.as_slice()))
        .unwrap_or(fallback_holder);
    run_blocking_record(data, move |data| {
        let active = address_of(data, &installed_holder).unwrap_or(fallback_active);
        role::finish_with_holder(
            data,
            SharedDevice::Backup { active },
            Some(&installed_holder),
        )
    })
    .await
}

pub(super) fn try_follow(
    unique_active: bool,
    names_peer: bool,
    newer: bool,
    supersedes_handover: bool,
    settled: bool,
) -> bool {
    unique_active && names_peer && newer && supersedes_handover && settled
}

/// Check the certificate against this home before journaling its address.
/// A crash after Vera accepts it, before the final record write, must
/// restart the backup at the new holder. Only a later term can supersede
/// a handover still awaiting delivery.
pub(super) async fn catch_up(
    data: &Path,
    node: &defra_node::Node,
    unique: bool,
    peer: &str,
    certificate: TermCertificate,
) -> Result<()> {
    let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
    let current = hosted
        .term()
        .await
        .map_err(|source| DocumentAcpError::NotMoved(Box::new(source)))?;
    let holder = holder_of(&certificate);
    let (account, settled, handover) = run_blocking_record(data, move |data| {
        use gents_store::local::document_acp::{recorded_deployment, VeraConnection};
        let deployment = recorded_deployment(data)?.ok_or(DocumentAcpError::NotShared)?;
        let VeraConnection::Shared {
            account,
            device: SharedDevice::Backup { .. },
        } = deployment.connection
        else {
            return Err(DocumentAcpError::NotShared);
        };
        let handover = deployment.pending_handover.map(|p| p.term);
        Ok((account, deployment.pending.is_none(), handover))
    })
    .await?;
    let change = certificate.change;
    if !try_follow(
        unique,
        holder == peer,
        change.term > current,
        handover.is_none_or(|term| change.term > term),
        settled,
    ) || hosted.is_active().await
    {
        return Ok(());
    }
    let devices = hosted
        .devices()
        .await
        .map_err(|source| DocumentAcpError::NotMoved(Box::new(source)))?;
    certificate
        .verify(
            &hosted.genesis_id().into(),
            1,
            1,
            |approval, digest| {
                approval.webauthn.is_none()
                    && vera_crypto::actor::verify_digest(
                        account.as_str(),
                        digest,
                        approval.signature.as_slice(),
                    )
                    .is_ok()
            },
            devices.counting(change.cut.height, change.term, current),
            |device| devices.counts(&device.0, change.cut.height, change.term, current),
        )
        .map_err(|source| DocumentAcpError::NotMoved(Box::new(source)))?;
    follow(data, node, certificate).await?;
    tracing::info!(
        term = change.term,
        "shared home backup followed a later holder"
    );
    Ok(())
}

/// [`follow`] once the switch is recorded pending. When `may_abandon` is false
/// (outgoing handover whose certificate may already have left this device),
/// the `PendingSwitch::Backup` fence and `PendingHandover` journal are NEVER
/// cleared on error so a restart can never resume the old active validator.
pub(crate) async fn follow_begun(
    data: &Path,
    node: &defra_node::Node,
    certificate: TermAuthorization,
    active: SocketAddr,
    may_abandon: bool,
) -> Result<Vec<DiscardedSubmission>> {
    let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
    let holder = hex::encode(certificate.change().holder.as_slice());
    let target_term = certificate.change().term;
    match hosted.follow(certificate).await {
        Ok(discarded) => {
            report_discarded(hosted, &discarded).await;
            finish_installed_backup(data, hosted, holder, active).await?;
            Ok(discarded)
        }
        Err(error) => {
            // DefraDB's `HostedNode::follow` can fail after the replacement
            // backup already started (for example if reading its discarded
            // report failed, with `node_runs() == true`), or leave the
            // replacement stopped (`node_runs() == false`) where
            // `complete_switch()` brings it up as the holder's backup.
            // Never assume the old active role survived without checking the
            // node's actual role and installed certificate.
            if !error.node_runs() {
                if hosted.complete_switch().await.is_ok() && !hosted.is_active().await {
                    let discarded = match hosted.discarded().await {
                        Ok(discarded) => {
                            report_discarded(hosted, &discarded).await;
                            discarded
                        }
                        Err(read_error) => {
                            tracing::warn!(
                                %read_error,
                                "completed demotion switch, but could not yet read voided submissions"
                            );
                            Vec::new()
                        }
                    };
                    finish_installed_backup(data, hosted, holder, active).await?;
                    return Ok(discarded);
                }
                return Err(DocumentAcpError::NotMoved(Box::new(error)));
            }
            let installed = hosted.accepted_term_change().await.ok().flatten();
            if !hosted.is_active().await
                && installed
                    .as_ref()
                    .is_some_and(|cert| cert.term >= target_term)
            {
                tracing::warn!(
                    %error,
                    term = target_term,
                    "demotion to backup succeeded, but reading the voided-submissions report failed; retaining report for retry"
                );
                finish_installed_backup(data, hosted, holder, active).await?;
                return Ok(Vec::new());
            }
            if !may_abandon {
                return Err(DocumentAcpError::NotMoved(Box::new(error)));
            }
            if let Err(abandoned) = run_blocking_record(data, role::abandon_follow).await {
                tracing::warn!(error = %abandoned, "the pending switch of this device's part was not dropped");
            }
            Err(DocumentAcpError::MoveRefused(Box::new(error)))
        }
    }
}
