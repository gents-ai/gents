//! Device-local key custody for Vera's encrypted bulletin posts.

use std::{
    num::NonZeroU64,
    path::Path,
    sync::Arc,
    time::{SystemTime, SystemTimeError, UNIX_EPOCH},
};

use acp::RemotePolicies as _;
use commonware_codec::{Copying, DecodeExt as _};
use defra_node::keyring::{self, Keyring};
use rand::{rngs::SysRng, TryRng as _};
use sha2::{Digest as _, Sha256};
use vera::vera_rs::{DeviceEncryptionKey, SealedBulletinCommand, SealedBulletinError};
pub use vera::vera_rs::{
    ReaderPossession, SealedBulletinFence, SealedBulletinPublication, SealedPost,
};
use vera_embedded::{DeviceChange, OperatorApproval, PublicKey, SignedAdministrativeRequest};
use vera_modules::bulletin::{keys, MAX_NAMESPACE_ID_BYTES};
pub use vera_modules::bulletin::{sealed::MAX_RECIPIENTS, MAX_POST_PAYLOAD_BYTES};
use zeroize::Zeroizing;

use super::{
    administration::{self, AdministerError},
    embedded_vera::WorkerKeyring,
    prepare_node_hybrid_enrollment, recorded_connection, DocumentAcpError, VeraConnection,
};
use crate::config_client::{ConfigAccess, ConfigClientError};
use crate::identity::{IdentityError, NodeIdentity};
use crate::local::store_key::StoreKey;

#[derive(Debug, thiserror::Error)]
pub enum BulletinKeyError {
    #[error("this home has no verified Vera genesis")]
    UnverifiedHome,
    #[error("invalid sealed bulletin namespace or device")]
    InvalidReader,
    #[error("operating system randomness unavailable")]
    Entropy,
    #[error("stored sealed bulletin key has the wrong length")]
    InvalidSeed,
    #[error(transparent)]
    Keyring(#[from] keyring::Error),
    #[error(transparent)]
    Deployment(#[from] DocumentAcpError),
    #[error(transparent)]
    Bulletin(#[from] SealedBulletinError),
    #[error("Vera refused the bulletin operation {submission}: {reason}")]
    Refused { submission: String, reason: String },
}

#[derive(Debug, thiserror::Error)]
pub enum BulletinSetupError {
    #[error("this home does not host Vera")]
    NoHost,
    #[error("this home has no Vera deployment")]
    NoDeployment,
    #[error("this home has no Vera document ACP provider")]
    NoProvider,
    #[error("this Vera deployment has encrypted bulletin disabled")]
    Disabled,
    #[error("encrypted bulletin setup requires the active device")]
    RequiresActive,
    #[error("admit shared-home devices through pairing")]
    SharedAdmission,
    #[error("the account signer is unavailable")]
    MissingSigner,
    #[error("the signer does not own this home")]
    WrongSigner,
    #[error("invalid device transport key")]
    InvalidDevice,
    #[error(transparent)]
    Clock(#[from] SystemTimeError),
    #[error(transparent)]
    Deployment(#[from] DocumentAcpError),
    #[error(transparent)]
    Host(#[from] vera_embedded::Error),
    #[error(transparent)]
    Provider(#[from] vera::ProviderError),
    #[error(transparent)]
    Approval(#[from] vera_modules::vera::error::VeraError),
    #[error(transparent)]
    Client(#[from] ConfigClientError),
    #[error(transparent)]
    Identity(#[from] IdentityError),
    #[error(transparent)]
    Administer(#[from] AdministerError),
}

/// Operator setup for encrypted bulletin posts on an opted-in embedded home.
pub enum BulletinSetup {
    AdmitDevice([u8; 32]),
    EnrollSigningKey,
}

impl BulletinSetup {
    /// Apply this change through the embedded home's operator policy.
    pub async fn apply(
        self,
        node: &defra_node::Node,
        data: &Path,
        operator: &dyn NodeIdentity,
        owner: Option<&ConfigAccess>,
    ) -> Result<(), BulletinSetupError> {
        let hosted = node.embedded_vera().ok_or(BulletinSetupError::NoHost)?;
        let data = data.to_owned();
        let connection = nuclei::task::spawn_blocking(move || recorded_connection(&data))
            .await?
            .ok_or(BulletinSetupError::NoDeployment)?;
        if !super::embedded_vera::sealed_bulletin(hosted.record())? {
            return Err(BulletinSetupError::Disabled);
        }
        let account = match connection {
            VeraConnection::Solo { .. } => None,
            VeraConnection::Shared {
                account,
                device: super::SharedDevice::Active,
            } => Some(account),
            VeraConnection::Shared { .. } => return Err(BulletinSetupError::RequiresActive),
        };
        if !hosted.is_active().await {
            return Err(BulletinSetupError::RequiresActive);
        }
        if account.is_some() && matches!(&self, Self::AdmitDevice(_)) {
            return Err(BulletinSetupError::SharedAdmission);
        }
        let account_signer = match &account {
            Some(account) => {
                let owner = owner.ok_or(BulletinSetupError::MissingSigner)?;
                if !owner.signs_as_account(account) {
                    return Err(BulletinSetupError::WrongSigner);
                }
                Some((owner, account))
            }
            None => None,
        };
        let expires_at = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() + 300;
        let request = match &self {
            Self::AdmitDevice(bytes) => {
                let key = PublicKey::decode(Copying(bytes))
                    .map_err(|_| BulletinSetupError::InvalidDevice)?;
                if hosted
                    .devices()
                    .await?
                    .listed()
                    .any(|listed| listed == *bytes)
                {
                    return Ok(());
                }
                hosted
                    .device_request(DeviceChange::Add(key), expires_at)
                    .await?
            }
            Self::EnrollSigningKey => {
                if hybrid_worker_enrolled(node).await? {
                    return Ok(());
                }
                prepare_node_hybrid_enrollment(node, expires_at).await?
            }
        };
        let digest = request.signing_digest()?;
        let signature = match account_signer {
            Some((owner, account)) => owner.sign_as_account(account, &digest).await?,
            None => operator.sign(&digest).await?,
        };
        let signed = SignedAdministrativeRequest {
            request,
            approvals: vec![OperatorApproval {
                signer: 0,
                signature: hex::encode(signature),
                webauthn: None,
            }],
        };
        let result = administration::administer(hosted, &signed).await;
        match (result, self) {
            (Err(_), Self::AdmitDevice(device))
                if hosted
                    .devices()
                    .await
                    .is_ok_and(|devices| devices.listed().any(|listed| listed == device)) =>
            {
                Ok(())
            }
            (Err(_), Self::EnrollSigningKey)
                if hybrid_worker_enrolled(node)
                    .await
                    .is_ok_and(|enrolled| enrolled) =>
            {
                Ok(())
            }
            (result, _) => result.map_err(BulletinSetupError::from),
        }
    }
}

async fn hybrid_worker_enrolled(node: &defra_node::Node) -> Result<bool, BulletinSetupError> {
    let acp = node.vera_acp().ok_or(BulletinSetupError::NoProvider)?;
    Ok(acp.hybrid_worker_enrolled().await?)
}

/// Device-local bulletin keys for a running Vera home.
pub struct SealedBulletinKeys<'a> {
    acp: &'a vera::VeraDocumentACP,
    genesis: [u8; 32],
    publisher: String,
    keyring: Arc<WorkerKeyring>,
}

impl<'a> SealedBulletinKeys<'a> {
    /// Open the home's existing keyring scope using its authenticated Vera genesis.
    pub fn for_home(
        node: &'a defra_node::Node,
        data: &Path,
        store_key: &StoreKey,
    ) -> Result<Self, BulletinKeyError> {
        let acp = node.vera_acp().ok_or(BulletinKeyError::UnverifiedHome)?;
        let audience = acp
            .light_client_status()
            .ok()
            .and_then(|status| status.delegation)
            .ok_or(BulletinKeyError::UnverifiedHome)?;
        let genesis = audience
            .genesis_id
            .filter(|genesis| *genesis != [0; 32])
            .ok_or(BulletinKeyError::UnverifiedHome)?;
        Ok(Self {
            acp,
            genesis,
            publisher: audience.worker,
            keyring: Arc::new(WorkerKeyring::for_home(&super::vera_dir(data), store_key)),
        })
    }

    /// Stage a reader using the paired device's protected transport identity.
    pub async fn stage_home_reader(
        &self,
        data: &Path,
        store_key: &StoreKey,
        namespace: &str,
        version: NonZeroU64,
    ) -> Result<ReaderPossession, BulletinKeyError> {
        let data = data.to_owned();
        let store_key = store_key.duplicate();
        let seed = nuclei::task::spawn_blocking(move || {
            super::embedded_vera::held(&data, &store_key).map(|device| device.encode())
        })
        .await?;
        let seed: &[u8; 32] = seed
            .as_slice()
            .try_into()
            .map_err(|_| BulletinKeyError::InvalidSeed)?;
        self.stage_reader(namespace, seed, version).await
    }

    /// Stage a key for the namespace owner to register for the device whose
    /// Ed25519 key has the seed `device`, and sign the device's acceptance
    /// of it under its current admission. Repeating a staging request for
    /// the same local version proves the existing key.
    pub async fn stage_reader(
        &self,
        namespace: &str,
        device: &[u8; 32],
        version: NonZeroU64,
    ) -> Result<ReaderPossession, BulletinKeyError> {
        let device = ed25519_dalek::SigningKey::from_bytes(device);
        let name = key_name(
            self.genesis,
            namespace,
            &device.verifying_key().to_bytes(),
            version,
        )?;
        let keyring = Arc::clone(&self.keyring);
        let key =
            nuclei::task::spawn_blocking(move || load_or_stage(keyring.as_ref(), &name)).await?;
        Ok(self
            .acp
            .prove_sealed_bulletin_reader(namespace, &device, &key)
            .await?)
    }

    /// Register a namespace owned by this home's native worker.
    pub async fn register_namespace(&self, namespace: &str) -> Result<(), BulletinKeyError> {
        self.submit(SealedBulletinCommand::RegisterNamespace(namespace))
            .await
    }

    /// Enable encrypted publication in a namespace this worker owns.
    pub async fn enable_namespace(&self, namespace: &str) -> Result<(), BulletinKeyError> {
        self.submit(SealedBulletinCommand::EnableNamespace(namespace))
            .await
    }

    /// Register or withdraw a reader in a namespace this worker owns. The
    /// reader keeps the seed locally and sends only the staged public key
    /// with its proof that it accepted the key.
    pub async fn set_reader(
        &self,
        namespace: &str,
        device: [u8; 32],
        reader: Option<&ReaderPossession>,
    ) -> Result<(), BulletinKeyError> {
        self.set_reader_with_revision(namespace, device, reader)
            .await
            .map(drop)
    }

    /// Register or withdraw the reader and return the certified revision for publishers.
    pub async fn set_reader_with_revision(
        &self,
        namespace: &str,
        device: [u8; 32],
        reader: Option<&ReaderPossession>,
    ) -> Result<u64, BulletinKeyError> {
        self.set_reader_with_fence(namespace, device, reader)
            .await
            .map(|fence| fence.revision)
    }

    /// Register or withdraw a reader and return the exact certified revision.
    pub async fn set_reader_with_fence(
        &self,
        namespace: &str,
        device: [u8; 32],
        reader: Option<&ReaderPossession>,
    ) -> Result<SealedBulletinFence, BulletinKeyError> {
        self.submit_with_fence(SealedBulletinCommand::SetReader {
            namespace,
            device,
            reader,
        })
        .await
    }

    /// Seal with this home's publisher identity. Retain the encoded envelope
    /// until its receipt is confirmed so a retry can use the same ciphertext.
    pub async fn prepare_post(
        &self,
        namespace: &str,
        devices: &[[u8; 32]],
        plaintext: &[u8],
    ) -> Result<SealedPost, BulletinKeyError> {
        self.prepare_post_at_least(namespace, devices, plaintext, 0)
            .await
    }

    /// Seal the body only after verifying the supplied reader-policy revision.
    pub async fn prepare_post_at_least(
        &self,
        namespace: &str,
        devices: &[[u8; 32]],
        plaintext: &[u8],
        minimum_revision: u64,
    ) -> Result<SealedPost, BulletinKeyError> {
        Ok(self
            .acp
            .prepare_sealed_bulletin_at_least(
                namespace,
                &self.publisher,
                devices,
                plaintext,
                minimum_revision,
            )
            .await?)
    }

    /// Seal only if the reader-policy revision survived on the active branch.
    pub async fn prepare_post_after(
        &self,
        namespace: &str,
        devices: &[[u8; 32]],
        plaintext: &[u8],
        fence: &SealedBulletinFence,
    ) -> Result<SealedPost, BulletinKeyError> {
        Ok(self
            .acp
            .prepare_sealed_bulletin_after(namespace, &self.publisher, devices, plaintext, fence)
            .await?)
    }

    /// Publish the exact prepared envelope or recover its current certified ID.
    pub async fn publish_post(&self, post: &SealedPost) -> Result<String, BulletinKeyError> {
        Ok(self.acp.publish_sealed_bulletin_post(post).await?)
    }

    /// Publish and return the verified revision for another reader to wait for.
    pub async fn publish_with_revision(
        &self,
        post: &SealedPost,
    ) -> Result<SealedBulletinPublication, BulletinKeyError> {
        Ok(self.acp.publish_sealed_bulletin_with_revision(post).await?)
    }

    async fn submit(&self, command: SealedBulletinCommand<'_>) -> Result<(), BulletinKeyError> {
        self.submit_with_fence(command).await.map(drop)
    }

    async fn submit_with_fence(
        &self,
        command: SealedBulletinCommand<'_>,
    ) -> Result<SealedBulletinFence, BulletinKeyError> {
        let confirmed = self
            .acp
            .submit_sealed_bulletin_with_revision(command)
            .await?;
        let receipt = confirmed.receipt;
        if receipt.success() {
            return Ok(confirmed.fence);
        }
        Err(BulletinKeyError::Refused {
            submission: receipt.tx_hash.to_string(),
            reason: receipt
                .refusal
                .map_or_else(|| "no reason recorded".into(), |reason| reason.to_string()),
        })
    }

    /// Open a certified publication using an existing local key version.
    pub async fn open_post(
        &self,
        namespace: &str,
        post_id: &str,
        device: &[u8; 32],
        version: NonZeroU64,
    ) -> Result<Option<Vec<u8>>, BulletinKeyError> {
        self.open_post_at_least(namespace, post_id, device, version, 0)
            .await
    }

    /// Open only if the exact publication revision survived on the active branch.
    pub async fn open_post_after(
        &self,
        namespace: &str,
        post_id: &str,
        device: &[u8; 32],
        version: NonZeroU64,
        fence: &SealedBulletinFence,
    ) -> Result<Option<Vec<u8>>, BulletinKeyError> {
        let name = key_name(self.genesis, namespace, device, version)?;
        let key = self.reader_key(name).await?;
        Ok(self
            .acp
            .open_sealed_bulletin_after(namespace, post_id, device, &key, fence)
            .await?)
    }

    /// Open at or above a publication height supplied by the publisher.
    pub async fn open_post_at_least(
        &self,
        namespace: &str,
        post_id: &str,
        device: &[u8; 32],
        version: NonZeroU64,
        minimum_revision: u64,
    ) -> Result<Option<Vec<u8>>, BulletinKeyError> {
        let name = key_name(self.genesis, namespace, device, version)?;
        let key = self.reader_key(name).await?;
        Ok(self
            .acp
            .open_sealed_bulletin_at_least(namespace, post_id, device, &key, minimum_revision)
            .await?)
    }

    async fn reader_key(&self, name: String) -> Result<DeviceEncryptionKey, BulletinKeyError> {
        let keyring = Arc::clone(&self.keyring);
        nuclei::task::spawn_blocking(move || encryption_key(&keyring.get(&name)?)).await
    }
}

fn load_or_stage(
    keyring: &dyn Keyring,
    name: &str,
) -> Result<DeviceEncryptionKey, BulletinKeyError> {
    match keyring.get(name) {
        Ok(seed) => return encryption_key(&seed),
        Err(keyring::Error::NotFound(_)) => {}
        Err(error) => return Err(error.into()),
    }
    let mut seed = Zeroizing::new([0; 32]);
    SysRng
        .try_fill_bytes(seed.as_mut())
        .map_err(|_| BulletinKeyError::Entropy)?;
    match keyring.create(name, seed.as_ref()) {
        Ok(()) => Ok(DeviceEncryptionKey::from_seed(&seed)),
        Err(keyring::Error::AlreadyExists(_)) => encryption_key(&keyring.get(name)?),
        Err(error) => Err(error.into()),
    }
}

fn encryption_key(seed: &[u8]) -> Result<DeviceEncryptionKey, BulletinKeyError> {
    let seed = seed.try_into().map_err(|_| BulletinKeyError::InvalidSeed)?;
    Ok(DeviceEncryptionKey::from_seed(seed))
}

fn key_name(
    genesis: [u8; 32],
    namespace: &str,
    device: &[u8; 32],
    version: NonZeroU64,
) -> Result<String, BulletinKeyError> {
    if namespace.is_empty()
        || namespace == "bulletin/"
        || keys::namespace_id_len(namespace) > MAX_NAMESPACE_ID_BYTES
        || !vera_modules::vera::devices::valid_device_key(device)
    {
        return Err(BulletinKeyError::InvalidReader);
    }
    let digest = Sha256::new()
        .chain_update(genesis)
        .chain_update(device)
        .chain_update(version.get().to_le_bytes())
        .chain_update(keys::namespace_id(namespace))
        .finalize();
    Ok(format!("sealed-reader-{}", hex::encode(digest)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staged_reader_keys_survive_reopen_without_overwriting_other_versions() {
        let home = tempfile::tempdir().unwrap();
        let store_key = StoreKey::from_host(&[11; 32]).unwrap();
        let device = vera_embedded::DeviceKey::generate().unwrap().public_key();
        let device = device.as_ref().try_into().unwrap();
        let first = key_name([1; 32], "inbox", device, NonZeroU64::MIN).unwrap();
        let same = key_name([1; 32], "bulletin/inbox", device, NonZeroU64::MIN).unwrap();
        assert_eq!(first, same);
        let rotated = key_name([1; 32], "inbox", device, NonZeroU64::new(2).unwrap()).unwrap();

        let keyring = WorkerKeyring::for_home(home.path(), &store_key);
        let public = load_or_stage(&keyring, &first).unwrap().public_key();
        assert_ne!(
            public,
            load_or_stage(&keyring, &rotated).unwrap().public_key()
        );
        drop(keyring);

        let reopened = WorkerKeyring::for_home(home.path(), &store_key);
        let persisted = encryption_key(&reopened.get(&same).unwrap()).unwrap();
        assert_eq!(public, persisted.public_key());
    }
}
