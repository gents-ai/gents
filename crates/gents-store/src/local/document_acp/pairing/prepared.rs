use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use defra_node::Node;
use gents_protocol::enrollment::{decode_sealing_key, EnrollmentRequestRecord};
use serde::{Deserialize, Serialize};
use vera_embedded::{
    AdministrativeCommand, AdministrativeRequest, DeviceChange, SignedAdministrativeRequest,
};

use super::journal::{PairingJournal, PairingPublication};
use crate::config_client::ConfigAccess;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairingChallenge {
    request_id: String,
    request_digest: String,
    addition: AdministrativeRequest,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairingConsent {
    pub request_id: String,
    pub request_digest: String,
    pub approval: SignedAdministrativeRequest,
}

impl PairingChallenge {
    pub async fn approve(
        self,
        owner: &ConfigAccess,
        account: &identity::Did,
        audience: &gents_protocol::delegation_audience::DelegationAudience,
        expected: &EnrollmentRequestRecord,
    ) -> Result<PairingConsent> {
        if self.request_id != expected.request_id || self.request_digest != expected.request_digest
        {
            return Err(DocumentAcpError::PairingMismatch);
        }
        let AdministrativeCommand::AddDevice(key) = &self.addition.command else {
            return Err(DocumentAcpError::DeviceApprovalMismatch);
        };
        let mut genesis_id = [0_u8; 32];
        let genesis = audience
            .genesis_id
            .as_deref()
            .and_then(|id| id.strip_prefix("0x"))
            .ok_or(DocumentAcpError::DeviceApprovalMismatch)?;
        hex::decode_to_slice(genesis, &mut genesis_id)
            .map_err(|_| DocumentAcpError::DeviceApprovalMismatch)?;
        let change = DeviceChange::Add(embedded_vera::device_key(&hex::encode(key))?);
        let approval =
            device_state::sign_device_change(owner, account, genesis_id, &change, &self.addition)
                .await?;
        Ok(PairingConsent {
            request_id: self.request_id,
            request_digest: self.request_digest,
            approval,
        })
    }
}
use super::{
    active_address, admit, device_state, embedded_vera, pairing_peer_address, seal_pairing,
    DeviceList, DocumentAcpError, PairingDraft, PairingHost, PairingRegistration, Result,
};

/// A new device's host-side preparation for one verified pending request.
/// Retain it only until the invitation or decision ends. A live retry uses the
/// same transport key and returns the same ciphertext after admission.
pub struct PreparedPairing {
    data: PathBuf,
    node: Weak<Node>,
    request: EnrollmentRequestRecord,
    draft: PairingDraft,
    addition: device_state::PreparedDeviceChange,
}

impl PreparedPairing {
    pub fn belongs_to(&self, node: &Arc<Node>) -> bool {
        self.node.ptr_eq(&Arc::downgrade(node))
    }

    pub fn request(&self) -> &EnrollmentRequestRecord {
        &self.request
    }

    pub fn addition(&self) -> &AdministrativeRequest {
        self.addition.request()
    }

    pub fn challenge(&self) -> PairingChallenge {
        PairingChallenge {
            request_id: self.request.request_id.clone(),
            request_digest: self.request.request_digest.clone(),
            addition: self.addition().clone(),
        }
    }

    pub fn device_change(&self) -> DeviceChange {
        DeviceChange::Add(self.draft.device.public_key())
    }

    pub fn clear_journal(&self) -> Result<()> {
        clear_pairing_journal(&self.data, &self.request)
    }
}

/// Prepare the Account's exact admission command without modifying the home.
/// `request` comes from the runtime's authenticated pending projection.
pub async fn prepare_pairing(
    data: &Path,
    node: &Arc<Node>,
    request: EnrollmentRequestRecord,
    registration: PairingRegistration,
) -> Result<Arc<PreparedPairing>> {
    let changes = device_state::membership_changes(node);
    let _changing = changes.0.lock().await;
    let own = node
        .node_identity_did()
        .ok_or(DocumentAcpError::Unavailable)?;
    if request.admin_did != own
        || request.owner_node_did != own
        || request
            .candidate_sealing_key
            .as_deref()
            .and_then(decode_sealing_key)
            .is_none()
        || pairing_peer_address(&request, own)?.is_none()
    {
        return Err(DocumentAcpError::PairingMismatch);
    }
    active_address(data, own)?;
    let candidate = identity::Did::new(&request.candidate_did)
        .map_err(|_| DocumentAcpError::PairingMismatch)?;
    let registration =
        super::verify_pairing_registration(node, &candidate, registration.evidence).await?;
    let host = PairingHost::read(data)?;
    let device = embedded_vera::new_device()?;
    let public_key = device.public_key();
    let draft = host.draft(data, own, &request, registration, device)?;
    if !draft.listed.replaced.is_empty() {
        return Err(DocumentAcpError::PairingReplacementNeedsAccount);
    }
    let addition = device_state::prepare_device_change(data, node, DeviceChange::Add(public_key))
        .await?
        .ok_or(DocumentAcpError::DeviceApprovalMismatch)?;
    Ok(Arc::new(PreparedPairing {
        data: data.to_owned(),
        node: Arc::downgrade(node),
        request,
        draft,
        addition,
    }))
}

/// Finish on the same active host with the client's signed Add request. Keep
/// `prepared` for retries until the sealed decision has committed. The route
/// must still own and recheck the exact pending request before this call.
pub async fn finish_prepared_pairing<F, Fut>(
    prepared: Arc<PreparedPairing>,
    approval: SignedAdministrativeRequest,
    sign: F,
) -> Result<PairingPublication>
where
    F: FnOnce(String) -> Fut + Send + 'static,
    Fut: Future<Output = anyhow::Result<PairingPublication>> + Send + 'static,
{
    tokio::spawn(async move { finish(&prepared, &approval, sign).await })
        .await
        .map_err(|source| DocumentAcpError::NotPaired(Box::new(source)))?
}

async fn finish<F, Fut>(
    prepared: &PreparedPairing,
    approval: &SignedAdministrativeRequest,
    sign: F,
) -> Result<PairingPublication>
where
    F: FnOnce(String) -> Fut,
    Fut: Future<Output = anyhow::Result<PairingPublication>>,
{
    let node = prepared
        .node
        .upgrade()
        .ok_or(DocumentAcpError::HomeStopped)?;
    let changes = device_state::membership_changes(&node);
    let _changing = changes.0.lock().await;
    let data = &prepared.data;
    let draft = &prepared.draft;
    let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
    if !hosted.is_active().await {
        return Err(DocumentAcpError::NotActive);
    }
    let host = PairingHost::read(data)?;
    host.check_registration(&draft.registration)?;
    device_state::verify_change(hosted, &prepared.addition, approval)?;
    if let Some(journal) = PairingJournal::read(data, &prepared.request)? {
        return apply_journal(data, &node, journal).await;
    }

    let own = node
        .node_identity_did()
        .ok_or(DocumentAcpError::Unavailable)?;
    let candidate = identity::Did::new(&prepared.request.candidate_did)
        .map_err(|_| DocumentAcpError::PairingMismatch)?;
    super::verify_pairing_registration(&node, &candidate, draft.registration.evidence.clone())
        .await?;
    ensure_no_replacement(data, &draft.listed)?;
    let pairing = draft.export(data, &node, own).await?;
    let sealed = seal_pairing(pairing, &prepared.request)?;
    let publication = sign(sealed.clone())
        .await
        .map_err(|source| DocumentAcpError::NotPaired(source.into_boxed_dyn_error()))?;
    publication.validate(&prepared.request)?;
    let invitation_expires = chrono::DateTime::parse_from_rfc3339(&prepared.request.expires_at)
        .map_err(|_| DocumentAcpError::PairingMismatch)?;
    if publication.decision.sealed_answer.as_deref() != Some(sealed.as_str())
        || chrono::Utc::now().timestamp() > invitation_expires.timestamp()
    {
        return Err(DocumentAcpError::PairingMismatch);
    }
    let journal = PairingJournal {
        request: prepared.request.clone(),
        registration: draft.registration.evidence.clone(),
        device: draft.listed.clone(),
        approval: approval.clone(),
        publication,
    };
    journal.stage(data)?;
    apply_journal(data, &node, journal).await
}

pub async fn resume_pairing(
    data: &Path,
    node: &Arc<Node>,
    request: &EnrollmentRequestRecord,
) -> Result<Option<PairingPublication>> {
    let changes = device_state::membership_changes(node);
    let _changing = changes.0.lock().await;
    let Some(journal) = PairingJournal::read(data, request)? else {
        return Ok(None);
    };
    apply_journal(data, node, journal).await.map(Some)
}

/// Load the exact request and signed publication, including after the invitation expires.
pub fn recorded_pairing(
    data: &Path,
    request_id: &str,
) -> Result<Option<(EnrollmentRequestRecord, PairingPublication)>> {
    Ok(PairingJournal::read_id(data, request_id)?
        .map(|journal| (journal.request, journal.publication)))
}

pub fn clear_pairing_journal(data: &Path, request: &EnrollmentRequestRecord) -> Result<()> {
    PairingJournal::remove(data, request)
}

pub fn has_pairing_journal(data: &Path, request: &EnrollmentRequestRecord) -> Result<bool> {
    Ok(PairingJournal::read(data, request)?.is_some())
}

async fn apply_journal(
    data: &Path,
    node: &Arc<Node>,
    journal: PairingJournal,
) -> Result<PairingPublication> {
    let host = PairingHost::read(data)?;
    let own = node
        .node_identity_did()
        .ok_or(DocumentAcpError::Unavailable)?;
    let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
    if !hosted.is_active().await || journal.request.owner_node_did != own {
        return Err(DocumentAcpError::NotActive);
    }
    let active_peer_address = pairing_peer_address(&journal.request, own)?;
    let candidate = identity::Did::new(&journal.request.candidate_did)
        .map_err(|_| DocumentAcpError::PairingMismatch)?;
    let registration =
        super::verify_pairing_registration(node, &candidate, journal.registration).await?;
    host.check_registration(&registration)?;
    let key = device_state::key_bytes(&embedded_vera::device_key(&journal.device.key)?)?;
    if journal.device.node != journal.request.candidate_did
        || journal.device.node_document.as_deref() != Some(&registration.transport.device_node)
        || journal.approval.request.command != AdministrativeCommand::AddDevice(key)
    {
        return Err(DocumentAcpError::PairingMismatch);
    }
    let addition = device_state::PreparedDeviceChange::recorded(
        host.scope.account,
        journal.approval.request.clone(),
    );
    device_state::verify_change(hosted, &addition, &journal.approval)?;
    ensure_no_replacement(data, &journal.device)?;
    let devices = hosted
        .devices()
        .await
        .map_err(|source| DocumentAcpError::NotPaired(Box::new(source)))?;
    match device_state::record_of(Some(&devices), &key) {
        device_state::StateRecord::Removed => return Err(DocumentAcpError::PairingMismatch),
        device_state::StateRecord::Listed => {
            if !DeviceList::of(data).read()?.iter().any(|device| {
                device.node == journal.device.node && device.key == journal.device.key
            }) {
                return Err(DocumentAcpError::PairingMismatch);
            }
            return Ok(journal.publication);
        }
        device_state::StateRecord::None => {}
    }
    admit(data, node, active_peer_address, journal.device, |_| async {
        device_state::apply_change(hosted, &addition, &journal.approval).await?;
        Ok(journal.publication)
    })
    .await
}

fn ensure_no_replacement(data: &Path, device: &super::HomeDevice) -> Result<()> {
    if DeviceList::of(data)
        .read()?
        .iter()
        .any(|current| current.node == device.node && current.key != device.key)
    {
        return Err(DocumentAcpError::PairingReplacementNeedsAccount);
    }
    Ok(())
}
