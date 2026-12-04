use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use defra_node::Node;
use gents_protocol::enrollment::{decode_sealing_key, EnrollmentRequestRecord};
use tokio::sync::OnceCell;
use vera_embedded::{AdministrativeRequest, DeviceChange, SignedAdministrativeRequest};

use super::{
    active_address, device_state, embedded_vera, pairing_peer_address, seal_pairing, DeviceList,
    DocumentAcpError, PairingDraft, PairingHost, PairingRegistration, Result,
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
    sealed: OnceCell<String>,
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

    pub fn device_change(&self) -> DeviceChange {
        DeviceChange::Add(self.draft.device.public_key())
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
        sealed: OnceCell::new(),
    }))
}

/// Finish on the same active host with the client's signed Add request. Keep
/// `prepared` for retries until the sealed decision has committed. The route
/// must still own and recheck the exact pending request before this call.
pub async fn finish_prepared_pairing(
    prepared: Arc<PreparedPairing>,
    approval: SignedAdministrativeRequest,
) -> Result<String> {
    tokio::spawn(async move { finish(&prepared, &approval).await })
        .await
        .map_err(|source| DocumentAcpError::NotPaired(Box::new(source)))?
}

async fn finish(
    prepared: &PreparedPairing,
    approval: &SignedAdministrativeRequest,
) -> Result<String> {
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
    let current = DeviceList::of(data)
        .read()?
        .into_iter()
        .find(|device| device.node == draft.listed.node);
    if current
        .as_ref()
        .is_some_and(|device| device.key != draft.listed.key)
    {
        return Err(DocumentAcpError::PairingReplacementNeedsAccount);
    }
    if prepared.sealed.get().is_some() {
        let key = device_state::key_bytes(&draft.device.public_key())?;
        let devices = hosted
            .devices()
            .await
            .map_err(|source| DocumentAcpError::NotPaired(Box::new(source)))?;
        if current.is_none()
            || device_state::record_of(Some(&devices), &key) != device_state::StateRecord::Listed
        {
            return Err(DocumentAcpError::PairingMismatch);
        }
    }
    let candidate = identity::Did::new(&prepared.request.candidate_did)
        .map_err(|_| DocumentAcpError::PairingMismatch)?;
    super::verify_pairing_registration(&node, &candidate, draft.registration.evidence.clone())
        .await?;
    let sealed = prepared
        .sealed
        .get_or_try_init(|| {
            draft.finish(data, &node, |pairing| async {
                let sealed = seal_pairing(pairing, &prepared.request).map_err(|error| {
                    device_state::Unsettled {
                        next: device_state::AdministerNext::Withdraw,
                        error,
                    }
                })?;
                device_state::apply_change(hosted, &prepared.addition, approval).await?;
                Ok(sealed)
            })
        })
        .await?;
    Ok(sealed.clone())
}
