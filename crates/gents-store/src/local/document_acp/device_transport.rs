//! Key custody for pairing a device to a hybrid Vera deployment.

use std::{net::SocketAddr, path::Path};

const CREDENTIALS_DIRECTORY: &str = "vera-device-credentials";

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
    #[error("the backup credential worker exited")]
    Runtime(#[source] tokio::task::JoinError),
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

pub use vera_embedded::{
    DiscardedSubmission, HybridFollowRoute, HybridRpcRequest, HybridRpcRoute,
    HybridTermAuthorization, HybridTermQuery,
};

/// Durable identity and admission used to discover a replacement holder.
pub struct PairedDevice {
    keys: DeviceTransportKeys,
    genesis: [u8; 32],
    device: [u8; 32],
    admission: u64,
}

impl PairedDevice {
    /// Load the paired device's admission from the same home the node opened.
    pub fn recorded(data: &Path, store_key: &StoreKey) -> super::Result<Option<Self>> {
        let (genesis, device, admission) = match super::recorded_connection(data)? {
            Some(super::VeraConnection::EmbeddedBackup { anchor, backup, .. }) => {
                (anchor.genesis_id, backup.device, backup.admission)
            }
            Some(super::VeraConnection::Host {
                hybrid_transport: true,
                ..
            }) if super::host_switching::has_host_mode(data)
                .map_err(|error| super::DocumentAcpError::HostSwitching(Box::new(error)))? =>
            {
                let host = super::live_pairing::recorded_host_admission(data)
                    .and_then(|record| {
                        record.ok_or_else(|| {
                            anyhow::anyhow!("the original Vera host admission is missing")
                        })
                    })
                    .map_err(|error| super::DocumentAcpError::HostSwitching(error.into()))?;
                (host.anchor.genesis_id, host.request.device, host.admission)
            }
            _ => return Ok(None),
        };
        let home = data.parent().ok_or(super::DocumentAcpError::BackupRecord)?;
        Ok(Some(Self {
            keys: DeviceTransportKeys::for_home(home, store_key),
            genesis,
            device,
            admission,
        }))
    }

    /// Sign a discovery request with the keys for the recorded admission.
    pub fn sign_query(
        &self,
        after_term: u64,
        challenge: [u8; 32],
    ) -> Result<HybridTermQuery, DeviceTransportError> {
        self.keys.sign_term_query(
            self.genesis,
            self.device,
            self.admission,
            after_term,
            challenge,
        )
    }
}

impl DeviceTransportKeys {
    /// Keep staged credentials beside the home data so pairing can precede store creation.
    pub fn for_home(home: &Path, store_key: &StoreKey) -> Self {
        Self(WorkerKeyring::for_home(
            &home.join(CREDENTIALS_DIRECTORY),
            store_key,
        ))
    }

    /// Whether the protected device credential namespace has been opened.
    pub fn has_custody(home: &Path) -> std::io::Result<bool> {
        home.join(CREDENTIALS_DIRECTORY).try_exists()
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
        self.identity(&context.genesis_id, &context.device)?;
        let bytes = self.load_or_create(
            &key_name(&context.genesis_id, &context.device, context.admission),
            || {
                let seed = TransportSeed::generate().map_err(|_| DeviceTransportError::Entropy)?;
                Ok(Zeroizing::new(seed.encode().as_ref().to_vec()))
            },
        )?;
        let seed = decode_seed(&bytes)?;
        seed.device_enrollment(
            &context.genesis_id,
            context.sequence,
            context.device,
            context.admission,
        )
        .map_err(|_| DeviceTransportError::Signature)
    }

    /// Sign a holder route challenge with the already staged device credentials.
    pub fn sign_rpc_request(
        &self,
        device: [u8; 32],
        admission: u64,
        term: vera_embedded::TermChange,
        challenge: [u8; 32],
    ) -> Result<vera_embedded::HybridRpcRequest, DeviceTransportError> {
        let genesis = term.genesis_id.0;
        let identity = self.identity(&genesis, &device)?;
        let seed = decode_seed(&self.0.get(&key_name(&genesis, &device, admission))?)?;
        seed.sign_rpc_request(term, challenge.into(), admission, &identity)
            .map_err(|_| DeviceTransportError::Signature)
    }

    /// Request a newer certified holder using the staged device credentials.
    pub fn sign_term_query(
        &self,
        genesis: [u8; 32],
        device: [u8; 32],
        admission: u64,
        after_term: u64,
        challenge: [u8; 32],
    ) -> Result<HybridTermQuery, DeviceTransportError> {
        let identity = self.identity(&genesis, &device)?;
        let seed = decode_seed(&self.0.get(&key_name(&genesis, &device, admission))?)?;
        seed.sign_term_query(
            genesis.into(),
            after_term,
            challenge.into(),
            admission,
            &identity,
        )
        .map_err(|_| DeviceTransportError::Signature)
    }

    /// Configure a backup from an independently verified device binding.
    pub fn certified_backup(
        &self,
        anchor: DeviceTransportAnchor,
        evidence: &DeviceTransportEvidence,
        trust: &impl FinalityTrust,
        route: BackupRoute,
    ) -> Result<(HostDevice, HostTransport), DeviceTransportError> {
        let (device, seed) = self.certified_credentials(anchor, evidence, trust, &self.0)?;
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
                    minimum_height: evidence.height(),
                    ..anchor
                }),
                ..HostTransport::default()
            },
        ))
    }

    pub(super) fn certified_existing_credentials(
        &self,
        anchor: DeviceTransportAnchor,
        evidence: &DeviceTransportEvidence,
        trust: &impl FinalityTrust,
    ) -> Result<(DeviceKey, TransportSeed), DeviceTransportError> {
        self.certified_credentials(anchor, evidence, trust, &self.0.open_existing()?)
    }

    /// Load the paired key candidates for Vera's independent durable-term verification.
    pub(super) fn promoted_role_credentials(
        &self,
        anchor: DeviceTransportAnchor,
    ) -> Result<(DeviceKey, TransportSeed), DeviceTransportError> {
        let keys = self.0.open_existing()?;
        let identity = Self::read_identity(&keys, &anchor.genesis_id, &anchor.device)?;
        let seed = decode_seed(&keys.get(&key_name(
            &anchor.genesis_id,
            &anchor.device,
            anchor.admission,
        ))?)?;
        Ok((identity, seed))
    }

    fn certified_credentials(
        &self,
        anchor: DeviceTransportAnchor,
        evidence: &DeviceTransportEvidence,
        trust: &impl FinalityTrust,
        keys: &impl keyring::Keyring,
    ) -> Result<(DeviceKey, TransportSeed), DeviceTransportError> {
        let device = Self::read_identity(keys, &anchor.genesis_id, &anchor.device)?;
        let binding = evidence
            .verify(
                &anchor.genesis_id,
                &anchor.device,
                anchor.minimum_height,
                trust,
            )
            .map_err(|error| DeviceTransportError::Evidence(error.to_string()))?
            .filter(|binding| binding.admission == anchor.admission)
            .ok_or(DeviceTransportError::Admission)?;
        let seed = decode_seed(&keys.get(&key_name(
            &anchor.genesis_id,
            &anchor.device,
            anchor.admission,
        ))?)?;
        if binding.public_key != seed.public_key() {
            return Err(DeviceTransportError::Admission);
        }
        Ok((device, seed))
    }

    fn identity(
        &self,
        genesis: &[u8; 32],
        device: &[u8; 32],
    ) -> Result<DeviceKey, DeviceTransportError> {
        Self::read_identity(&self.0, genesis, device)
    }

    fn read_identity(
        keys: &impl keyring::Keyring,
        genesis: &[u8; 32],
        device: &[u8; 32],
    ) -> Result<DeviceKey, DeviceTransportError> {
        let bytes = keys.get(&identity_name(genesis))?;
        let key = DeviceKey::decode(&bytes)?;
        if &device_id(&key) != device {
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

fn key_name(genesis: &[u8; 32], device: &[u8; 32], admission: u64) -> String {
    let mut name = Sha256::new();
    name.update(genesis);
    name.update(device);
    name.update(admission.to_be_bytes());
    format!("vera-device-transport-{}", hex::encode(name.finalize()))
}

#[cfg(test)]
mod tests;
