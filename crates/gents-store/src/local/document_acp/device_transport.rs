//! Key custody for pairing a device to a hybrid Vera deployment.

use std::{io::Write as _, path::Path};

use defra_node::keyring::{self, Keyring as _};
use sha2::{Digest as _, Sha256};
use vera_embedded::{
    DeviceTransportAnchor, DeviceTransportEnrollment, DeviceTransportEnrollmentContext,
    DeviceTransportEvidence, FinalityTrust, HostTransport, TransportSeed,
};
use zeroize::Zeroizing;

use super::embedded_vera::WorkerKeyring;
use crate::local::store_key::StoreKey;

#[derive(Debug, thiserror::Error)]
pub enum DeviceTransportError {
    #[error("unable to generate a device transport key")]
    Entropy,
    #[error("unable to prove possession of the device transport key")]
    Signature,
    #[error("the stored device transport seed does not match its key identifier")]
    InvalidSeed,
    #[error("invalid device transport evidence: {0}")]
    Evidence(String),
    #[error("device transport evidence does not certify the expected admission")]
    Admission,
    #[error(transparent)]
    Keyring(#[from] keyring::Error),
    #[error("persisting the device transport proof")]
    Io(#[from] std::io::Error),
    #[error("the saved transport admission is malformed")]
    Record(#[from] serde_json::Error),
}

/// Public enrollment material and a local handle for retrying the same staged key.
pub struct StagedDeviceTransport {
    pub key_id: [u8; 32],
    pub enrollment: DeviceTransportEnrollment,
}

/// The home keyring's device transport namespace.
pub struct DeviceTransportKeys(WorkerKeyring);

const CERTIFIED_KEY: &str = "vera-certified-device-transport";
const PROOF_FILE: &str = "device-transport-proof.json";

#[derive(serde::Serialize, serde::Deserialize)]
struct CertifiedTransport {
    context: DeviceTransportEnrollmentContext,
    key_id: [u8; 32],
    height: u64,
}

impl DeviceTransportKeys {
    pub fn for_home(data: &Path, store_key: &StoreKey) -> Self {
        Self::for_root(&super::vera_dir(data), store_key)
    }

    pub(super) fn for_root(root: &Path, store_key: &StoreKey) -> Self {
        Self(WorkerKeyring::for_home(root, store_key))
    }

    /// Stage a new key or sign a refreshed challenge with a previously staged key.
    /// Run this on the joining device, off its async workers.
    pub fn stage(
        &self,
        context: &DeviceTransportEnrollmentContext,
        retained: Option<[u8; 32]>,
    ) -> Result<StagedDeviceTransport, DeviceTransportError> {
        let seed = match retained {
            Some(key_id) => self.load(context, key_id)?,
            None => {
                let name = key_name(context);
                let bytes = match self.0.get(&name) {
                    Err(keyring::Error::NotFound(_)) => {
                        let seed =
                            TransportSeed::generate().map_err(|_| DeviceTransportError::Entropy)?;
                        match self.0.create(&name, seed.encode().as_ref()) {
                            Ok(()) | Err(keyring::Error::AlreadyExists(_)) => self.0.get(&name)?,
                            Err(error) => return Err(error.into()),
                        }
                    }
                    result => result?,
                };
                decode_seed(&bytes)?
            }
        };
        let enrollment = seed
            .device_enrollment(
                &context.genesis_id,
                context.sequence,
                context.device,
                context.admission,
            )
            .map_err(|_| DeviceTransportError::Signature)?;
        let key_id = Sha256::digest(enrollment.key.public_key).into();
        Ok(StagedDeviceTransport { key_id, enrollment })
    }

    /// Configure an embedded backup using a verified binding and its local seed.
    /// The runtime fetches newer evidence from the host-selected endpoint on restart.
    pub fn backup_transport(
        &self,
        context: &DeviceTransportEnrollmentContext,
        evidence: &DeviceTransportEvidence,
        minimum: u64,
        trust: &impl FinalityTrust,
        proof_rpc: String,
    ) -> Result<HostTransport, DeviceTransportError> {
        let binding = evidence
            .verify(&context.genesis_id, &context.device, minimum, trust)
            .map_err(|error| DeviceTransportError::Evidence(error.to_string()))?
            .filter(|binding| binding.admission == context.admission)
            .ok_or(DeviceTransportError::Admission)?;
        let seed = self.load(context, Sha256::digest(binding.public_key).into())?;
        Ok(HostTransport {
            device: Some(seed),
            proof_rpc: Some(proof_rpc),
            device_anchor: Some(DeviceTransportAnchor {
                genesis_id: context.genesis_id,
                device: context.device,
                admission: context.admission,
                minimum_height: minimum.max(evidence.height()),
            }),
            ..HostTransport::default()
        })
    }

    /// Keep verified public evidence for the next open and bind it to the protected seed.
    pub(super) fn install_verified(
        &self,
        node_dir: &Path,
        context: &DeviceTransportEnrollmentContext,
        evidence: &DeviceTransportEvidence,
        key_id: [u8; 32],
    ) -> Result<(), DeviceTransportError> {
        let previous = self.certified()?;
        if previous
            .as_ref()
            .is_some_and(|saved| saved.height > evidence.height())
        {
            return Err(DeviceTransportError::Admission);
        }
        self.load(context, key_id)?;
        let certified = CertifiedTransport {
            context: context.clone(),
            key_id,
            height: evidence.height(),
        };
        if let Some(previous) = previous {
            if previous.context.genesis_id != context.genesis_id
                || previous.context.device != context.device
                || previous.context.admission > context.admission
            {
                return Err(DeviceTransportError::Admission);
            }
        }
        let path = node_dir.join(PROOF_FILE);
        let encoded = serde_json::to_vec(evidence)?;
        match std::fs::read(&path) {
            Ok(bytes) => {
                let current: DeviceTransportEvidence = serde_json::from_slice(&bytes)?;
                if current.height() > evidence.height()
                    || (current.height() == evidence.height()
                        && serde_json::to_vec(&current)? != encoded)
                {
                    return Err(DeviceTransportError::Admission);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let mut staged = tempfile::NamedTempFile::new_in(node_dir)?;
        staged.write_all(&encoded)?;
        staged.as_file().sync_all()?;
        staged.persist(path).map_err(|error| error.error)?;
        #[cfg(unix)]
        std::fs::File::open(node_dir)?.sync_all()?;
        self.0
            .set(CERTIFIED_KEY, &serde_json::to_vec(&certified)?)?;
        Ok(())
    }

    pub(super) fn installed(
        &self,
        device: &[u8],
    ) -> Result<Option<HostTransport>, DeviceTransportError> {
        let Some(certified) = self.certified()? else {
            return Ok(None);
        };
        if certified.context.device.as_slice() != device {
            return Err(DeviceTransportError::Admission);
        }
        let seed = self.load(&certified.context, certified.key_id)?;
        Ok(Some(HostTransport {
            device: Some(seed),
            device_anchor: Some(DeviceTransportAnchor {
                genesis_id: certified.context.genesis_id,
                device: certified.context.device,
                admission: certified.context.admission,
                minimum_height: certified.height,
            }),
            ..HostTransport::default()
        }))
    }

    fn certified(&self) -> Result<Option<CertifiedTransport>, DeviceTransportError> {
        match self.0.get(CERTIFIED_KEY) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(keyring::Error::NotFound(_)) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn load(
        &self,
        context: &DeviceTransportEnrollmentContext,
        key_id: [u8; 32],
    ) -> Result<TransportSeed, DeviceTransportError> {
        let seed = decode_seed(&self.0.get(&key_name(context))?)?;
        let actual: [u8; 32] = Sha256::digest(seed.public_key()).into();
        if actual != key_id {
            return Err(DeviceTransportError::InvalidSeed);
        }
        Ok(seed)
    }
}

fn decode_seed(bytes: &[u8]) -> Result<TransportSeed, DeviceTransportError> {
    let seed = bytes
        .try_into()
        .map_err(|_| DeviceTransportError::InvalidSeed)?;
    Ok(TransportSeed::new(Zeroizing::new(seed)))
}

fn key_name(context: &DeviceTransportEnrollmentContext) -> String {
    let mut name = Sha256::new();
    name.update(context.genesis_id);
    name.update(context.device);
    name.update(context.admission.to_be_bytes());
    format!("vera-device-transport-{}", hex::encode(name.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transport_key_can_retry_after_reopening_but_cannot_cross_admissions() {
        let directory = tempfile::tempdir().unwrap();
        let store_key = StoreKey::from_host(&[19; 32]).unwrap();
        let mut context = DeviceTransportEnrollmentContext {
            genesis_id: [1; 32],
            device: [2; 32],
            admission: 5,
            sequence: 7,
        };
        let staged = DeviceTransportKeys::for_home(directory.path(), &store_key)
            .stage(&context, None)
            .unwrap();
        let keys = DeviceTransportKeys::for_home(directory.path(), &store_key);
        context.sequence += 1;
        let retry = keys.stage(&context, Some(staged.key_id)).unwrap();
        assert_eq!(retry.key_id, staged.key_id);
        assert_eq!(retry.enrollment.key, staged.enrollment.key);
        assert_eq!(keys.stage(&context, None).unwrap().key_id, staged.key_id);
        context.admission += 1;
        assert!(keys.stage(&context, Some(staged.key_id)).is_err());
        context.admission -= 1;
        context.genesis_id = [3; 32];
        assert!(keys.stage(&context, Some(staged.key_id)).is_err());
    }
}

/// Have the account certify the paired device's own transport key.
pub async fn enroll_validator_transport(
    node: &defra_node::Node,
    owner: &crate::config_client::ConfigAccess,
    account: &identity::Did,
    device: &dyn super::DevicePeer,
) -> super::Result<StagedDeviceTransport> {
    use super::DocumentAcpError;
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
    let evidence = certify_transport(hosted, owner, account, &context, &staged).await?;
    device
        .install_transport_binding(context, evidence)
        .await
        .map_err(|error| DocumentAcpError::DevicesNotChanged(Box::new(error)))?;
    Ok(staged)
}

/// Certify the active device's own transport key so it can reconnect as a follower.
pub async fn enroll_local_validator_transport(
    node: &defra_node::Node,
    owner: &crate::config_client::ConfigAccess,
    account: &identity::Did,
    desk: &super::HomeDesk,
) -> super::Result<StagedDeviceTransport> {
    use super::DocumentAcpError;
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
        .await
        .map_err(|error| DocumentAcpError::DevicesNotChanged(error.into()))?;
    let evidence = certify_transport(hosted, owner, account, &context, &staged).await?;
    desk.install_validator_transport(context, evidence)
        .await
        .map_err(|error| DocumentAcpError::DevicesNotChanged(error.into()))?;
    Ok(staged)
}

async fn certify_transport(
    hosted: &vera_embedded::HostedNode,
    owner: &crate::config_client::ConfigAccess,
    account: &identity::Did,
    context: &DeviceTransportEnrollmentContext,
    staged: &StagedDeviceTransport,
) -> super::Result<DeviceTransportEvidence> {
    use super::{device_state, DocumentAcpError};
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
    let expires_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
        + device_state::REQUEST_LIFETIME.as_secs();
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
