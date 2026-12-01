//! The embedded node's validator key, consensus share and genesis record,
//! which the home keeps where it keeps its store key: in the Keychain beside
//! a Keychain store key, and otherwise sealed under the store key in the
//! home's encrypted keyring. The node's directory never holds them.

use std::path::Path;

use defra_node::keyring::{self, FileKeyring, Keyring as _};
use sha2::Sha256;
use vera_embedded::{SoloDeployment, SoloKeys};
use zeroize::Zeroizing;

use super::super::{DocumentAcpError, HeldKeys};
use crate::local::store_key::StoreKey;

const SEALED_DIR_NAME: &str = "signing";
const SEALED_ENTRY: &str = "deployment";
const SEALED_DOMAIN: &[u8] = b"gents embedded vera signing keyring v1";

type Result<T> = std::result::Result<T, DocumentAcpError>;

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
    pub(super) fn keep(&self, deployment: &SoloDeployment) -> Result<HeldKeys> {
        let encoded = encode(deployment);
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

/// The deployment [`Place::keep`] kept.
pub(super) fn load(held: HeldKeys, key: &StoreKey, root: &Path) -> Result<SoloDeployment> {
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

/// Validator key and share, each after its four-byte big-endian length,
/// then the genesis record.
fn encode(deployment: &SoloDeployment) -> Zeroizing<Vec<u8>> {
    let keys = deployment.keys();
    let mut encoded = Zeroizing::new(Vec::new());
    for part in [keys.validator_key(), keys.share()] {
        let length = u32::try_from(part.len()).expect("key material is short");
        encoded.extend_from_slice(&length.to_be_bytes());
        encoded.extend_from_slice(&part);
    }
    encoded.extend_from_slice(deployment.record());
    encoded
}

fn decode(encoded: &[u8]) -> Result<SoloDeployment> {
    let (validator_key, rest) = part(encoded)?;
    let (share, record) = part(rest)?;
    let keys = SoloKeys::decode(validator_key, share).map_err(|_| DocumentAcpError::KeysDamaged)?;
    Ok(SoloDeployment::new(record, keys))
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
