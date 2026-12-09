//! Key custody for pairing a device to a hybrid Vera deployment.

use std::path::Path;

use defra_node::keyring::{self, Keyring as _};
use sha2::{Digest as _, Sha256};
use vera_embedded::{
    DeviceTransportEnrollment, DeviceTransportEnrollmentContext, DeviceTransportEvidence,
    FinalityTrust, HostTransport, TransportSeed,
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
}

/// Public enrollment material and a local handle for retrying the same staged key.
pub struct StagedDeviceTransport {
    pub key_id: [u8; 32],
    pub enrollment: DeviceTransportEnrollment,
}

/// The home keyring's device transport namespace.
pub struct DeviceTransportKeys(WorkerKeyring);

impl DeviceTransportKeys {
    pub fn for_home(data: &Path, store_key: &StoreKey) -> Self {
        Self(WorkerKeyring::for_home(&super::vera_dir(data), store_key))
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
            None => TransportSeed::generate().map_err(|_| DeviceTransportError::Entropy)?,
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
        if retained.is_none() {
            self.0
                .create(&key_name(context, key_id), seed.encode().as_ref())?;
        }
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
            ..HostTransport::default()
        })
    }

    fn load(
        &self,
        context: &DeviceTransportEnrollmentContext,
        key_id: [u8; 32],
    ) -> Result<TransportSeed, DeviceTransportError> {
        let bytes = self.0.get(&key_name(context, key_id))?;
        let seed = bytes
            .as_slice()
            .try_into()
            .map_err(|_| DeviceTransportError::InvalidSeed)?;
        let seed = TransportSeed::new(Zeroizing::new(seed));
        let actual: [u8; 32] = Sha256::digest(seed.public_key()).into();
        if actual != key_id {
            return Err(DeviceTransportError::InvalidSeed);
        }
        Ok(seed)
    }
}

fn key_name(context: &DeviceTransportEnrollmentContext, key_id: [u8; 32]) -> String {
    let mut name = Sha256::new();
    name.update(context.genesis_id);
    name.update(context.device);
    name.update(context.admission.to_be_bytes());
    name.update(key_id);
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
        context.admission += 1;
        assert!(keys.stage(&context, Some(staged.key_id)).is_err());
        context.admission -= 1;
        context.genesis_id = [3; 32];
        assert!(keys.stage(&context, Some(staged.key_id)).is_err());
    }
}
