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
    #[error("device transport worker failed: {0}")]
    Worker(String),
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending: Option<String>,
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

    /// Verify against the running home's trust root before persisting anything.
    pub async fn install(
        self,
        hosted: &defra_node::EmbeddedVeraNode,
        node_dir: std::path::PathBuf,
        context: DeviceTransportEnrollmentContext,
        evidence: DeviceTransportEvidence,
    ) -> Result<(), DeviceTransportError> {
        if context.genesis_id != hosted.genesis_id() {
            return Err(DeviceTransportError::Admission);
        }
        let binding = hosted
            .verify_device_transport(&context, &evidence, 0)
            .await
            .map_err(|error| DeviceTransportError::Evidence(error.to_string()))?;
        let key_id = Sha256::digest(binding.public_key).into();
        nuclei::task::spawn_blocking(move || {
            self.install_verified(&node_dir, &context, &evidence, key_id)
        })
        .join()
        .await
        .map_err(|error| DeviceTransportError::Worker(error.to_string()))?
    }

    fn install_verified(
        &self,
        node_dir: &Path,
        context: &DeviceTransportEnrollmentContext,
        evidence: &DeviceTransportEvidence,
        key_id: [u8; 32],
    ) -> Result<(), DeviceTransportError> {
        let previous = self.certified(node_dir)?;
        if previous
            .as_ref()
            .is_some_and(|saved| saved.height > evidence.height())
        {
            return Err(DeviceTransportError::Admission);
        }
        self.load(context, key_id)?;
        if let Some(previous) = previous {
            if previous.context.genesis_id != context.genesis_id
                || previous.context.device != context.device
                || previous.context.admission > context.admission
            {
                return Err(DeviceTransportError::Admission);
            }
        }
        let path = node_dir.join(PROOF_FILE);
        let encoded = serde_json::to_string(evidence)?;
        match std::fs::read(&path) {
            Ok(bytes) => {
                let current: DeviceTransportEvidence = serde_json::from_slice(&bytes)?;
                if current.height() > evidence.height()
                    || (current.height() == evidence.height()
                        && serde_json::to_string(&current)? != encoded)
                {
                    return Err(DeviceTransportError::Admission);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let mut certified = CertifiedTransport {
            context: context.clone(),
            key_id,
            height: evidence.height(),
            pending: Some(encoded),
        };
        // Journal the verified pair first. A restart can replay the public file
        // write without accepting a proof supplied by the filesystem.
        self.0
            .set(CERTIFIED_KEY, &serde_json::to_vec(&certified)?)?;
        self.finish_install(node_dir, &mut certified)
    }

    fn finish_install(
        &self,
        node_dir: &Path,
        certified: &mut CertifiedTransport,
    ) -> Result<(), DeviceTransportError> {
        let Some(evidence) = certified.pending.take() else {
            return Ok(());
        };
        let path = node_dir.join(PROOF_FILE);
        let mut staged = tempfile::NamedTempFile::new_in(node_dir)?;
        staged.write_all(evidence.as_bytes())?;
        staged.as_file().sync_all()?;
        staged.persist(path).map_err(|error| error.error)?;
        #[cfg(unix)]
        std::fs::File::open(node_dir)?.sync_all()?;
        self.0
            .set(CERTIFIED_KEY, &serde_json::to_vec(&certified)?)?;
        Ok(())
    }

    pub fn installed(
        &self,
        node_dir: &Path,
        device: &[u8],
    ) -> Result<Option<HostTransport>, DeviceTransportError> {
        let Some(certified) = self.certified(node_dir)? else {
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

    fn certified(
        &self,
        node_dir: &Path,
    ) -> Result<Option<CertifiedTransport>, DeviceTransportError> {
        match self.0.get(CERTIFIED_KEY) {
            Ok(bytes) => {
                let mut certified = serde_json::from_slice(&bytes)?;
                self.finish_install(node_dir, &mut certified)?;
                Ok(Some(certified))
            }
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
    fn reopening_completes_an_interrupted_verified_install_once() {
        let home = tempfile::tempdir().unwrap();
        let key = StoreKey::from_host(&[19; 32]).unwrap();
        let context = DeviceTransportEnrollmentContext {
            genesis_id: [1; 32],
            device: [2; 32],
            admission: 5,
            sequence: 7,
        };
        let keys = DeviceTransportKeys::for_home(home.path(), &key);
        let staged = keys.stage(&context, None).unwrap();
        let record = CertifiedTransport {
            context: context.clone(),
            key_id: staged.key_id,
            height: 23,
            pending: Some("verified proof bytes".into()),
        };
        keys.0
            .set(CERTIFIED_KEY, &serde_json::to_vec(&record).unwrap())
            .unwrap();
        drop(keys);
        let reopened = DeviceTransportKeys::for_home(home.path(), &key);
        let path = home.path().join(PROOF_FILE);
        let installed = reopened
            .installed(home.path(), &context.device)
            .unwrap()
            .unwrap();
        assert_eq!(installed.device_anchor.unwrap().minimum_height, 23);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "verified proof bytes"
        );
        std::fs::write(&path, "newer proof").unwrap();
        reopened
            .installed(home.path(), &context.device)
            .unwrap()
            .unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap(), "newer proof");
    }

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
