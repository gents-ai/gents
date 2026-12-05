//! Device-local key custody for Vera's encrypted bulletin posts.

use std::{num::NonZeroU64, path::Path};

use acp::RemotePolicies as _;
use defra_node::keyring::{self, Keyring};
use rand::{rngs::OsRng, TryRngCore as _};
use sha2::{Digest as _, Sha256};
use vera::vera_rs::{DeviceEncryptionKey, SealedBulletinError};
use vera_modules::bulletin::{keys, MAX_NAMESPACE_ID_BYTES};
use zeroize::Zeroizing;

use super::embedded_vera::WorkerKeyring;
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
    Bulletin(#[from] SealedBulletinError),
}

/// Device-local bulletin keys for a running Vera home.
pub struct SealedBulletinKeys<'a> {
    acp: &'a vera::VeraDocumentACP,
    genesis: [u8; 32],
    keyring: WorkerKeyring,
}

impl<'a> SealedBulletinKeys<'a> {
    /// Open the home's existing keyring scope using its authenticated Vera genesis.
    pub fn for_home(
        node: &'a defra_node::Node,
        data: &Path,
        store_key: &StoreKey,
    ) -> Result<Self, BulletinKeyError> {
        let acp = node.vera_acp().ok_or(BulletinKeyError::UnverifiedHome)?;
        let genesis = acp
            .light_client_status()
            .ok()
            .and_then(|status| status.delegation?.genesis_id)
            .filter(|genesis| *genesis != [0; 32])
            .ok_or(BulletinKeyError::UnverifiedHome)?;
        Ok(Self {
            acp,
            genesis,
            keyring: WorkerKeyring::for_home(&super::vera_dir(data), store_key),
        })
    }

    /// Stage a key for the namespace owner to register for this device.
    /// Repeating a staging request for the same local version retrieves its
    /// existing public key.
    pub fn stage_reader(
        &self,
        namespace: &str,
        device: &[u8; 32],
        version: NonZeroU64,
    ) -> Result<[u8; 1216], BulletinKeyError> {
        let name = key_name(self.genesis, namespace, device, version)?;
        Ok(load_or_stage(&self.keyring, &name)?.public_key())
    }

    /// Open a certified publication using an existing local key version.
    pub async fn open_post(
        &self,
        namespace: &str,
        post_id: &str,
        device: &[u8; 32],
        version: NonZeroU64,
    ) -> Result<Option<Vec<u8>>, BulletinKeyError> {
        let name = key_name(self.genesis, namespace, device, version)?;
        let key = encryption_key(&self.keyring.get(&name)?)?;
        Ok(self
            .acp
            .open_sealed_bulletin_post(namespace, post_id, device, &key)
            .await?)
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
    OsRng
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
