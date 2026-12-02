//! The one encoding a [`Pairing`] has: what [`super::sealed`] seals to the
//! joining device. Nothing else writes it, so it never reaches a file, a
//! record or a log.
//!
//! A version byte, then each part after its four-byte big-endian length:
//! the account, the consensus key, the joining device's key seed, the
//! validator key, the consensus share, the genesis record, the address of
//! the active device and the device list as JSON. Nothing follows the last
//! part.

use std::net::SocketAddr;

use vera_embedded::{DeviceKey, SoloDeployment, SoloKeys};
use zeroize::Zeroizing;

use super::{DocumentAcpError, HomeDevice, Pairing, Result};

const VERSION: u8 = 1;

/// The longest encoding a pairing has; a sealed pairing adds its envelope.
pub(super) const MAX_PAIRING_BYTES: usize = 40 * 1024;

pub(super) fn encode(pairing: &Pairing) -> Result<Zeroizing<Vec<u8>>> {
    let keys = pairing.deployment.keys();
    let devices =
        serde_json::to_vec(&pairing.devices).map_err(|_| DocumentAcpError::PairingDamaged)?;
    let (seed, validator_key, share) =
        (pairing.device.encode(), keys.validator_key(), keys.share());
    let active = pairing.active.to_string();
    let parts: [&[u8]; 8] = [
        pairing.account.as_str().as_bytes(),
        pairing.consensus_key.as_bytes(),
        &seed,
        &validator_key,
        &share,
        pairing.deployment.record(),
        active.as_bytes(),
        &devices,
    ];
    let length = 1 + parts.iter().map(|part| 4 + part.len()).sum::<usize>();
    if length > MAX_PAIRING_BYTES {
        return Err(DocumentAcpError::PairingTooLarge);
    }
    // Sized once, so no reallocation leaves a copy of a key behind.
    let mut encoded = Zeroizing::new(Vec::with_capacity(length));
    encoded.push(VERSION);
    for part in parts {
        let size = u32::try_from(part.len()).map_err(|_| DocumentAcpError::PairingTooLarge)?;
        encoded.extend_from_slice(&size.to_be_bytes());
        encoded.extend_from_slice(part);
    }
    Ok(encoded)
}

pub(super) fn decode(encoded: &[u8]) -> Result<Pairing> {
    if encoded.len() > MAX_PAIRING_BYTES {
        return Err(DocumentAcpError::PairingDamaged);
    }
    let (&version, mut rest) = encoded
        .split_first()
        .ok_or(DocumentAcpError::PairingDamaged)?;
    if version != VERSION {
        return Err(DocumentAcpError::PairingDamaged);
    }
    let mut next = || -> Result<&[u8]> {
        let (part, remaining) = part(rest)?;
        rest = remaining;
        Ok(part)
    };
    let account = text(next()?)?;
    let consensus_key = text(next()?)?.to_owned();
    let device = DeviceKey::decode(next()?).map_err(|_| DocumentAcpError::PairingDamaged)?;
    let validator_key = next()?;
    let share = next()?;
    let keys =
        SoloKeys::decode(validator_key, share).map_err(|_| DocumentAcpError::PairingDamaged)?;
    let record = next()?;
    let active: SocketAddr = text(next()?)?
        .parse()
        .map_err(|_| DocumentAcpError::PairingDamaged)?;
    let devices: Vec<HomeDevice> =
        serde_json::from_slice(next()?).map_err(|_| DocumentAcpError::PairingDamaged)?;
    if !rest.is_empty() {
        return Err(DocumentAcpError::PairingDamaged);
    }
    Ok(Pairing {
        account: identity::Did::new(account).map_err(|_| DocumentAcpError::PairingDamaged)?,
        consensus_key,
        device,
        deployment: SoloDeployment::new(record, keys),
        devices,
        active,
    })
}

fn part(encoded: &[u8]) -> Result<(&[u8], &[u8])> {
    let (length, rest) = encoded
        .split_first_chunk::<4>()
        .ok_or(DocumentAcpError::PairingDamaged)?;
    let length = usize::try_from(u32::from_be_bytes(*length))
        .map_err(|_| DocumentAcpError::PairingDamaged)?;
    if rest.len() < length {
        return Err(DocumentAcpError::PairingDamaged);
    }
    Ok(rest.split_at(length))
}

fn text(part: &[u8]) -> Result<&str> {
    std::str::from_utf8(part).map_err(|_| DocumentAcpError::PairingDamaged)
}
