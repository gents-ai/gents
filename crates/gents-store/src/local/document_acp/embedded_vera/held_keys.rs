//! What a device of a home holds of its embedded node beside the node's own
//! directory: its device key, the transport identity the account's other
//! devices know it by. The home keeps it where it keeps its store key: in the
//! Keychain beside a Keychain store key, and otherwise sealed under the store
//! key in the home's encrypted keyring. No device holds another device's key:
//! each node votes under the voter key it generated in its own directory.

use std::path::Path;

use defra_node::keyring::{self, FileKeyring, Keyring as _};
use sha2::Sha256;
use vera_embedded::DeviceKey;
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
}

/// Where a home whose store key is `key` keeps its device key; `root`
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

/// The device key's seed after its four-byte big-endian length. Nothing
/// follows it.
fn encode(held: &Held) -> Zeroizing<Vec<u8>> {
    let device = held.device.encode();
    // Sized once, so no reallocation leaves a copy of the key behind.
    let mut encoded = Zeroizing::new(Vec::with_capacity(4 + device.len()));
    let length = u32::try_from(device.len()).expect("key material is short");
    encoded.extend_from_slice(&length.to_be_bytes());
    encoded.extend_from_slice(&device);
    encoded
}

fn decode(encoded: &[u8]) -> Result<Held> {
    let (device, rest) = part(encoded)?;
    if !rest.is_empty() {
        return Err(DocumentAcpError::KeysDamaged);
    }
    let device = DeviceKey::decode(device).map_err(|_| DocumentAcpError::KeysDamaged)?;
    Ok(Held { device })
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
