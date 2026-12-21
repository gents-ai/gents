use gents_store::config_client::ConfigAccess;
use gents_store::local::document_acp::device_transport::StagedDeviceTransport;
use sha2::{Digest as _, Sha256};
use vera_embedded::{DeviceTransportEnrollmentContext, DeviceTransportEvidence};

use super::{device_state, DevicePeer, DocumentAcpError, HomeDesk, Result};

/// Have the account certify the paired device's own transport key.
pub async fn enroll_validator_transport(
    node: &defra_node::Node,
    owner: &ConfigAccess,
    account: &identity::Did,
    device: &dyn DevicePeer,
) -> Result<StagedDeviceTransport> {
    enroll_validator_transport_until(
        node,
        owner,
        account,
        device,
        device_state::now() + device_state::REQUEST_LIFETIME.as_secs(),
    )
    .await
}

pub(super) async fn enroll_validator_transport_until(
    node: &defra_node::Node,
    owner: &ConfigAccess,
    account: &identity::Did,
    device: &dyn DevicePeer,
    expires_at: u64,
) -> Result<StagedDeviceTransport> {
    if !owner.signs_as_account(account) {
        return Err(DocumentAcpError::AccountKeyElsewhere);
    }
    let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
    let mut key = [0; 32];
    hex::decode_to_slice(device.key(), &mut key).map_err(|_| DocumentAcpError::DevicesDamaged)?;
    let context = hosted
        .device_transport_context(key)
        .await
        .map_err(|error| DocumentAcpError::DevicesNotChanged(Box::new(error)))?;
    let staged = device
        .transport_enrollment(context.clone(), None)
        .await
        .map_err(|error| DocumentAcpError::DevicesNotChanged(Box::new(error)))?;
    let evidence = certify_transport(hosted, owner, account, &context, &staged, expires_at).await?;
    device
        .install_transport_binding(context, evidence)
        .await
        .map_err(|error| DocumentAcpError::DevicesNotChanged(Box::new(error)))?;
    Ok(staged)
}

/// Certify the active device's own transport key so it can reconnect as a follower.
pub async fn enroll_local_validator_transport(
    node: &defra_node::Node,
    owner: &ConfigAccess,
    account: &identity::Did,
    desk: &HomeDesk,
) -> Result<StagedDeviceTransport> {
    enroll_local_validator_transport_until(
        node,
        owner,
        account,
        desk,
        device_state::now() + device_state::REQUEST_LIFETIME.as_secs(),
    )
    .await
}

pub(super) async fn enroll_local_validator_transport_until(
    node: &defra_node::Node,
    owner: &ConfigAccess,
    account: &identity::Did,
    desk: &HomeDesk,
    expires_at: u64,
) -> Result<StagedDeviceTransport> {
    if !owner.signs_as_account(account) {
        return Err(DocumentAcpError::AccountKeyElsewhere);
    }
    let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
    let mut key = [0; 32];
    hex::decode_to_slice(desk.own_key(), &mut key).map_err(|_| DocumentAcpError::DevicesDamaged)?;
    let context = hosted
        .device_transport_context(key)
        .await
        .map_err(|error| DocumentAcpError::DevicesNotChanged(Box::new(error)))?;
    let staged = desk
        .stage_validator_transport(context.clone(), None)
        .await?;
    let evidence = certify_transport(hosted, owner, account, &context, &staged, expires_at).await?;
    desk.install_validator_transport(context, evidence).await?;
    Ok(staged)
}

async fn certify_transport(
    hosted: &vera_embedded::HostedNode,
    owner: &ConfigAccess,
    account: &identity::Did,
    context: &DeviceTransportEnrollmentContext,
    staged: &StagedDeviceTransport,
    expires_at: u64,
) -> Result<DeviceTransportEvidence> {
    let key_id: [u8; 32] = Sha256::digest(staged.enrollment.key.public_key).into();
    if staged.enrollment.device != context.device
        || staged.enrollment.key.genesis_id != context.genesis_id
        || staged.enrollment.key.admission != context.admission
        || staged.key_id != key_id
    {
        return Err(DocumentAcpError::DevicesDamaged);
    }
    if let Some((evidence, binding)) = hosted
        .current_device_transport_evidence(context)
        .await
        .map_err(|error| DocumentAcpError::DevicesNotChanged(Box::new(error)))?
    {
        if binding == staged.enrollment.key {
            return Ok(evidence);
        }
    }
    if device_state::now() >= expires_at {
        return Err(DocumentAcpError::DevicesChangeUnconfirmed);
    }
    let request = hosted
        .device_transport_request(&staged.enrollment, expires_at)
        .await
        .map_err(|error| DocumentAcpError::DevicesNotChanged(Box::new(error)))?;
    let signed = device_state::approved(owner, account, request).await?;
    device_state::administer(hosted, &signed)
        .await
        .map_err(|error| error.error)?;
    hosted
        .certified_device_transport_evidence(context, 0)
        .await
        .map_err(|error| DocumentAcpError::DevicesNotChanged(Box::new(error)))
}
