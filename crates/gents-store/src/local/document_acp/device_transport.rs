//! Key custody for pairing a device to a hybrid Vera deployment.

use std::{net::SocketAddr, path::Path};

use defra_node::keyring::{self, Keyring as _};
use sha2::{Digest as _, Sha256};
use vera_embedded::{
    Device, DeviceKey, DeviceTransportAnchor, DeviceTransportEnrollment,
    DeviceTransportEnrollmentContext, DeviceTransportEvidence, FinalityTrust, HostDevice,
    HostTransport, SoloError, Switching, TransportSeed,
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
    #[error("the stored device transport seed must contain 32 bytes")]
    InvalidSeed,
    #[error("the enrollment challenge does not name this device's local identity")]
    WrongDevice,
    #[error(transparent)]
    DeviceKey(#[from] SoloError),
    #[error("invalid device transport evidence: {0}")]
    Evidence(String),
    #[error("device transport evidence does not certify the expected admission")]
    Admission,
    #[error(transparent)]
    Keyring(#[from] keyring::Error),
}

/// Public routing material authenticated by the account's pairing exchange.
pub struct BackupRoute {
    pub record: Vec<u8>,
    pub active: SocketAddr,
    pub peers: Vec<Device>,
    pub proof_rpc: String,
}

/// The home keyring's device transport namespace.
pub struct DeviceTransportKeys(WorkerKeyring);

impl DeviceTransportKeys {
    /// Keep staged credentials beside the home data so pairing can precede store creation.
    pub fn for_home(home: &Path, store_key: &StoreKey) -> Self {
        Self(WorkerKeyring::for_home(
            &home.join("vera-device-credentials"),
            store_key,
        ))
    }

    /// Create or recover this device's network identity before asking to join.
    pub fn stage_identity(&self, genesis: &[u8; 32]) -> Result<[u8; 32], DeviceTransportError> {
        let name = identity_name(genesis);
        let bytes = self.load_or_create(&name, || Ok(DeviceKey::generate()?.encode()))?;
        Ok(device_id(&DeviceKey::decode(&bytes)?))
    }

    /// Sign the current challenge with the key staged for this admission.
    /// Retrying after restart or an operator sequence change uses the same key.
    pub fn stage(
        &self,
        context: &DeviceTransportEnrollmentContext,
    ) -> Result<DeviceTransportEnrollment, DeviceTransportError> {
        self.identity(context)?;
        let bytes = self.load_or_create(&key_name(context), || {
            let seed = TransportSeed::generate().map_err(|_| DeviceTransportError::Entropy)?;
            Ok(Zeroizing::new(seed.encode().as_ref().to_vec()))
        })?;
        let seed = decode_seed(&bytes)?;
        seed.device_enrollment(
            &context.genesis_id,
            context.sequence,
            context.device,
            context.admission,
        )
        .map_err(|_| DeviceTransportError::Signature)
    }

    /// Configure a backup from an independently verified device binding.
    pub fn certified_backup(
        &self,
        context: &DeviceTransportEnrollmentContext,
        evidence: &DeviceTransportEvidence,
        minimum: u64,
        trust: &impl FinalityTrust,
        route: BackupRoute,
    ) -> Result<(HostDevice, HostTransport), DeviceTransportError> {
        let device = self.identity(context)?;
        let binding = evidence
            .verify(&context.genesis_id, &context.device, minimum, trust)
            .map_err(|error| DeviceTransportError::Evidence(error.to_string()))?
            .filter(|binding| binding.admission == context.admission)
            .ok_or(DeviceTransportError::Admission)?;
        let seed = decode_seed(&self.0.get(&key_name(context))?)?;
        if binding.public_key != seed.public_key() {
            return Err(DeviceTransportError::Admission);
        }
        Ok((
            HostDevice::Backup {
                record: route.record,
                active: route.active,
                switching: Some(Switching::new(device, route.peers)),
            },
            HostTransport {
                device: Some(seed),
                proof_rpc: Some(route.proof_rpc),
                device_anchor: Some(DeviceTransportAnchor {
                    genesis_id: context.genesis_id,
                    device: context.device,
                    admission: context.admission,
                    minimum_height: evidence.height(),
                }),
                ..HostTransport::default()
            },
        ))
    }

    fn identity(
        &self,
        context: &DeviceTransportEnrollmentContext,
    ) -> Result<DeviceKey, DeviceTransportError> {
        let bytes = self.0.get(&identity_name(&context.genesis_id))?;
        let key = DeviceKey::decode(&bytes)?;
        if device_id(&key) != context.device {
            return Err(DeviceTransportError::WrongDevice);
        }
        Ok(key)
    }

    fn load_or_create(
        &self,
        name: &str,
        generate: impl FnOnce() -> Result<Zeroizing<Vec<u8>>, DeviceTransportError>,
    ) -> Result<Zeroizing<Vec<u8>>, DeviceTransportError> {
        match self.0.get(name) {
            Ok(bytes) => Ok(bytes),
            Err(keyring::Error::NotFound(_)) => {
                let bytes = generate()?;
                match self.0.create(name, &bytes) {
                    Ok(()) => Ok(bytes),
                    Err(keyring::Error::AlreadyExists(_)) => Ok(self.0.get(name)?),
                    Err(error) => Err(error.into()),
                }
            }
            Err(error) => Err(error.into()),
        }
    }
}

fn decode_seed(bytes: &[u8]) -> Result<TransportSeed, DeviceTransportError> {
    let seed = bytes
        .try_into()
        .map_err(|_| DeviceTransportError::InvalidSeed)?;
    Ok(TransportSeed::new(Zeroizing::new(seed)))
}

fn device_id(device: &DeviceKey) -> [u8; 32] {
    device
        .public_key()
        .as_ref()
        .try_into()
        .expect("an Ed25519 public key has 32 bytes")
}

fn identity_name(genesis: &[u8; 32]) -> String {
    format!("vera-device-identity-{}", hex::encode(genesis))
}

fn key_name(context: &DeviceTransportEnrollmentContext) -> String {
    let mut name = Sha256::new();
    name.update(context.genesis_id);
    name.update(context.device);
    name.update(context.admission.to_be_bytes());
    format!("vera-device-transport-{}", hex::encode(name.finalize()))
}

#[cfg(test)]
mod tests;
