//! Enrolling the voter key of another device of a shared home.
//!
//! A device votes for the home under a key its own node creates and keeps:
//! no validator key or share travels between devices. The device names the
//! enrolment with a proof that it holds the key, the account key approves it
//! and the active device's node sends it. The key counts from the epoch
//! after the one that executes the enrolment; a term naming the device is
//! refused before then.

use std::time::{SystemTime, UNIX_EPOCH};

use vera_embedded::{AdministrativeCommand, AdministrativeRequest, DeviceVoterEnrollment};

use super::device_state::{self, AdministerNext, REQUEST_LIFETIME};
use super::{DevicePeer, DocumentAcpError, Result};
use gents_store::config_client::ConfigAccess;

/// How often the device is asked again after the deployment refused its
/// enrolment: the device names the administrative sequence from its own
/// state, which may be behind the active device's.
const ATTEMPTS: usize = 3;

/// Why the active device does not put an enrolment before the account key.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum Unfit {
    #[error("the enrolment is of another home")]
    OtherHome,
    #[error("the request is not a voter key enrolment")]
    OtherCommand,
    #[error("the enrolment is of another device's voter key")]
    OtherDevice,
    #[error("the enrolment outlives the time it was asked for")]
    Outlives,
}

/// Whether `request` is the voter key enrolment of the device with transport
/// key `device` in the home with genesis `genesis`, valid no longer than
/// `expires_at`.
pub(crate) fn fits(
    request: &AdministrativeRequest,
    genesis: [u8; 32],
    device: [u8; 32],
    expires_at: u64,
) -> std::result::Result<(), Unfit> {
    if request.genesis_id != genesis {
        return Err(Unfit::OtherHome);
    }
    if request.expires_at > expires_at {
        return Err(Unfit::Outlives);
    }
    let AdministrativeCommand::EnrollDeviceVoterKey(enrollment) = &request.command else {
        return Err(Unfit::OtherCommand);
    };
    match DeviceVoterEnrollment::decode(enrollment) {
        Ok(enrollment) if enrollment.device == device => Ok(()),
        Ok(_) => Err(Unfit::OtherDevice),
        Err(_) => Err(Unfit::OtherCommand),
    }
}

/// On the active device of a shared home, whose running node is `node`:
/// have the listed device `device` name its voter key, the account approve
/// it through its own client `owner`, and the deployment enrol it.
pub async fn enroll_voter(
    node: &defra_node::Node,
    owner: &ConfigAccess,
    account: &identity::Did,
    device: &dyn DevicePeer,
) -> Result<()> {
    if !owner.signs_as_account(account) {
        return Err(DocumentAcpError::AccountKeyElsewhere);
    }
    let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
    let mut key = [0; 32];
    hex::decode_to_slice(device.key(), &mut key).map_err(|_| DocumentAcpError::DevicesDamaged)?;
    let mut refused = None;
    for _ in 0..ATTEMPTS {
        let expires_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs())
            + REQUEST_LIFETIME.as_secs();
        let request = device
            .voter_enrollment(expires_at)
            .await
            .map_err(|source| DocumentAcpError::DevicesNotChanged(Box::new(source)))?;
        fits(&request, hosted.genesis_id(), key, expires_at)
            .map_err(|source| DocumentAcpError::DevicesNotChanged(Box::new(source)))?;
        let signed = device_state::approved(owner, account, request).await?;
        match device_state::administer(hosted, &signed).await {
            Ok(()) => return Ok(()),
            Err(unsettled) if unsettled.next == AdministerNext::Withdraw => {
                refused = Some(unsettled.error);
            }
            Err(unsettled) => return Err(unsettled.error),
        }
    }
    Err(refused.unwrap_or(DocumentAcpError::DevicesChangeUnconfirmed))
}

#[cfg(test)]
mod tests;
