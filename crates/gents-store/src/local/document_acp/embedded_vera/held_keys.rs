//! What a device of a home holds of its embedded node: its device key, the
//! transport identity the account's other devices know it by, and on a device
//! that can validate the home the validator key, consensus share and genesis
//! record. The home keeps them where it keeps its store key: in the Keychain
//! beside a Keychain store key, and otherwise sealed under the store key in
//! the home's encrypted keyring. The node's directory never holds them.

use std::path::Path;

use defra_node::keyring::{self, FileKeyring, Keyring as _};
use sha2::Sha256;
use vera_embedded::{DeviceKey, SoloDeployment, SoloKeys};
use zeroize::Zeroizing;

use super::super::{DocumentAcpError, HeldKeys};
use crate::local::store_key::StoreKey;

const SEALED_DIR_NAME: &str = "signing";
const SEALED_ENTRY: &str = "deployment";
const SEALED_DOMAIN: &[u8] = b"gents embedded vera signing keyring v1";

type Result<T> = std::result::Result<T, DocumentAcpError>;

/// The key material one device of a home holds.
pub(in super::super) struct Held {
    /// This device's transport key: its name in the home's device list and
    /// in term certificates.
    pub(in super::super) device: DeviceKey,
    /// The deployment's genesis record and signing material, on a device that
    /// validates the home or a paired backup that may take it over later.
    pub(in super::super) deployment: Option<SoloDeployment>,
}

/// Where a home whose store key is `key` keeps its signing material; `root`
/// is the home's Vera directory.
pub(super) enum Place {
    Keychain(String),
    Sealed(FileKeyring),
}

impl Place {
    pub(super) fn of(key: &StoreKey, root: &Path) -> Result<Self> {
        Ok(match key.keychain_label() {
            Some(label) => Self::Keychain(label.to_owned()),
            None => Self::Sealed(sealed(key, root)?),
        })
    }

    /// Blocking: run off the async workers.
    pub(super) fn keep(&self, held: &Held) -> Result<HeldKeys> {
        let encoded = encode(held);
        match self {
            Self::Keychain(label) => {
                keychain_set(label, &encoded)?;
                Ok(HeldKeys::Keychain)
            }
            Self::Sealed(keyring) => {
                keyring
                    .set(SEALED_ENTRY, &encoded)
                    .map_err(|source| DocumentAcpError::KeysNotKept(Box::new(source)))?;
                Ok(HeldKeys::Sealed)
            }
        }
    }
}

/// The material [`Place::keep`] kept.
pub(super) fn load(held: HeldKeys, key: &StoreKey, root: &Path) -> Result<Held> {
    let encoded = match held {
        HeldKeys::Keychain => {
            keychain_get(key.keychain_label().ok_or(DocumentAcpError::KeysMissing)?)?
        }
        HeldKeys::Sealed => match sealed(key, root)?.get(SEALED_ENTRY) {
            Ok(encoded) => encoded,
            Err(keyring::Error::NotFound(_)) => return Err(DocumentAcpError::KeysMissing),
            Err(source) => return Err(DocumentAcpError::KeysUnreadable(Box::new(source))),
        },
    };
    decode(&encoded)
}

fn sealed(key: &StoreKey, root: &Path) -> Result<FileKeyring> {
    let mut password = Zeroizing::new(vec![0_u8; 32]);
    key.with_secret(|secret| {
        hkdf::Hkdf::<Sha256>::new(None, secret)
            .expand(SEALED_DOMAIN, &mut password)
            .expect("HKDF-SHA256 expands to 32 bytes")
    });
    FileKeyring::open(root.join(SEALED_DIR_NAME), password.to_vec())
        .map_err(|source| DocumentAcpError::KeysUnreadable(Box::new(source)))
}

/// The device key's seed, then on a validating device the validator key and
/// share, each after its four-byte big-endian length, then the genesis
/// record. Material without a deployment ends after the device key.
fn encode(held: &Held) -> Zeroizing<Vec<u8>> {
    let device_bytes = held.device.encode();
    let deployment_parts = held.deployment.as_ref().map(|deployment| {
        let keys = deployment.keys();
        (keys.validator_key(), keys.share(), deployment.record())
    });
    let capacity = 4
        + device_bytes.len()
        + deployment_parts
            .as_ref()
            .map_or(0, |(validator_key, share, record)| {
                4 + validator_key.len() + 4 + share.len() + record.len()
            });
    // Pre-size once so secret bytes are never copied and freed via Vec reallocation.
    let mut encoded = Zeroizing::new(Vec::with_capacity(capacity));
    put(&mut encoded, &device_bytes);
    if let Some((validator_key, share, record)) = deployment_parts {
        put(&mut encoded, &validator_key);
        put(&mut encoded, &share);
        encoded.extend_from_slice(record);
    }
    debug_assert_eq!(encoded.len(), capacity);
    encoded
}

fn put(encoded: &mut Vec<u8>, part: &[u8]) {
    let length = u32::try_from(part.len()).expect("key material is short");
    encoded.extend_from_slice(&length.to_be_bytes());
    encoded.extend_from_slice(part);
}

fn decode(encoded: &[u8]) -> Result<Held> {
    let (device, rest) = part(encoded)?;
    let device = DeviceKey::decode(device).map_err(|_| DocumentAcpError::KeysDamaged)?;
    if rest.is_empty() {
        return Ok(Held {
            device,
            deployment: None,
        });
    }
    let (validator_key, rest) = part(rest)?;
    let (share, record) = part(rest)?;
    let keys = SoloKeys::decode(validator_key, share).map_err(|_| DocumentAcpError::KeysDamaged)?;
    Ok(Held {
        device,
        deployment: Some(SoloDeployment::new(record, keys)),
    })
}

fn part(encoded: &[u8]) -> Result<(&[u8], &[u8])> {
    let (length, rest) = encoded
        .split_first_chunk::<4>()
        .ok_or(DocumentAcpError::KeysDamaged)?;
    let length =
        usize::try_from(u32::from_be_bytes(*length)).map_err(|_| DocumentAcpError::KeysDamaged)?;
    if rest.len() < length {
        return Err(DocumentAcpError::KeysDamaged);
    }
    Ok(rest.split_at(length))
}

#[cfg(target_os = "macos")]
fn keychain_set(label: &str, encoded: &[u8]) -> Result<()> {
    crate::identity::macos::macos_keychain_set(
        crate::local::store_key::MACOS_KEYCHAIN_BESIDE_SERVICE,
        label,
        encoded,
    )
    .map_err(|source| DocumentAcpError::KeysNotKept(Box::new(source)))
}

#[cfg(target_os = "macos")]
fn keychain_get(label: &str) -> Result<Zeroizing<Vec<u8>>> {
    match crate::identity::macos::macos_keychain_find(
        crate::local::store_key::MACOS_KEYCHAIN_BESIDE_SERVICE,
        label,
    )
    .map_err(|source| DocumentAcpError::KeysUnreadable(Box::new(source)))?
    {
        Ok(encoded) => Ok(Zeroizing::new(encoded.to_vec())),
        Err(crate::identity::macos::ERR_SEC_ITEM_NOT_FOUND) => Err(DocumentAcpError::KeysMissing),
        Err(code) => Err(DocumentAcpError::KeysLocked { code }),
    }
}

#[cfg(not(target_os = "macos"))]
fn keychain_set(_label: &str, _encoded: &[u8]) -> Result<()> {
    Err(DocumentAcpError::KeysMissing)
}

#[cfg(not(target_os = "macos"))]
fn keychain_get(_label: &str) -> Result<Zeroizing<Vec<u8>>> {
    Err(DocumentAcpError::KeysMissing)
}

#[cfg(test)]
mod tests;
