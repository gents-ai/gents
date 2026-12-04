//! Sealing a [`Pairing`] to the device that asked to join, so it can travel
//! in the active device's signed enrolment decision.
//!
//! The joining device names the public half of a one-time X25519 key
//! ([`PairingKey`]) in its signed enrolment request. A joining device
//! checkpoints its key with the original request in its protected store.
//! The active device seals the pairing to that key as DefraDB's key exchange answers a
//! requester's ephemeral key: a fresh responder key per answer, ECIES
//! (X25519, HKDF-SHA256, AES-256-GCM) with the responder's public key
//! carried beside the ciphertext, and associated data that binds the
//! answer to one request.
//!
//! A sealed pairing, in standard base64: a version byte, the responder's
//! public key, the SHA-256 of the home's genesis record, the account and the
//! consensus key (each after a two-byte big-endian length), then the
//! ciphertext. Its associated data frames the request's id, digest,
//! candidate Node and enrolment admin, the request's sealing key, the
//! account, the consensus key and the genesis digest, so an answer opens
//! only for the request it was sealed to and names the home it pairs with.

use base64::Engine as _;
use gents_protocol::enrollment::{
    canonical_domain_payload, decode_sealing_key, EnrollmentDecisionKind, EnrollmentDecisionRecord,
    EnrollmentRequestRecord,
};
use sha2::{Digest as _, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};

use super::{embedded_vera, encoding, DevicePart, DocumentAcpError, Pairing, Result};
use crate::identity::NodeIdentity;
use crate::local::store_key::StoreKey;
use defra_node::keyring::{Error as KeyringError, FileKeyring, Keyring};
use serde::{Deserialize, Serialize};
use std::path::Path;
use zeroize::Zeroizing;

const VERSION: u8 = 1;
const DOMAIN: &str = "gents-sealed-pairing-v1";
const KEY_BYTES: usize = 32;

/// The joining device's one-time opening key, erased from memory on drop.
pub struct PairingKey(StaticSecret);

impl std::fmt::Debug for PairingKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_tuple("PairingKey")
            .field(&self.public_key())
            .finish()
    }
}

impl PairingKey {
    pub fn generate() -> Result<Self> {
        crypto::generate_x25519()
            .map(Self)
            .map_err(|source| DocumentAcpError::KeysNotCreated(Box::new(source)))
    }

    /// The public half, as the enrolment request names it: lowercase
    /// hexadecimal.
    pub fn public_key(&self) -> String {
        hex::encode(PublicKey::from(&self.0).as_bytes())
    }
}

const CHECKPOINT_KEY: &str = "pending";
const CHECKPOINT_DOMAIN: &[u8] = b"gents pairing checkpoint v1";

/// The joining device's protected request and opening key.
pub struct PairingCheckpoint(FileKeyring);

#[derive(Serialize, Deserialize)]
struct CheckpointRequest {
    account: identity::Did,
    request: EnrollmentRequestRecord,
}

impl PairingCheckpoint {
    pub(crate) fn open(path: &Path, key: &StoreKey) -> Result<Self> {
        let mut password = Zeroizing::new(vec![0; KEY_BYTES]);
        key.with_secret(|secret| {
            hkdf::Hkdf::<Sha256>::new(None, secret)
                .expand(CHECKPOINT_DOMAIN, &mut password)
                .expect("HKDF-SHA256 expands to 32 bytes");
        });
        FileKeyring::open(path, password.to_vec())
            .map(Self)
            .map_err(checkpoint_error)
    }

    pub fn save(
        &self,
        account: &identity::Did,
        request: &EnrollmentRequestRecord,
        key: &PairingKey,
    ) -> Result<()> {
        let mut payload = serde_json::to_vec(&CheckpointRequest {
            account: account.clone(),
            request: request.clone(),
        })
        .map_err(checkpoint_error)?;
        payload.reserve(KEY_BYTES);
        let mut payload = Zeroizing::new(payload);
        payload.extend_from_slice(key.0.as_bytes());
        self.0
            .set(CHECKPOINT_KEY, &payload)
            .map_err(checkpoint_error)
    }

    pub fn read(&self) -> Result<Option<(identity::Did, EnrollmentRequestRecord, PairingKey)>> {
        let payload = match self.0.get(CHECKPOINT_KEY) {
            Ok(payload) => payload,
            Err(KeyringError::NotFound(_)) => return Ok(None),
            Err(error) => return Err(checkpoint_error(error)),
        };
        let (request, key) = payload
            .split_last_chunk::<KEY_BYTES>()
            .ok_or(DocumentAcpError::PairingDamaged)?;
        let CheckpointRequest { account, request } =
            serde_json::from_slice(request).map_err(checkpoint_error)?;
        let key = PairingKey(StaticSecret::from(*key));
        if request.candidate_sealing_key.as_deref() != Some(key.public_key().as_str()) {
            return Err(DocumentAcpError::PairingWrongKey);
        }
        Ok(Some((account, request, key)))
    }

    pub fn clear(&self) -> Result<()> {
        match self.0.delete(CHECKPOINT_KEY) {
            Ok(()) | Err(KeyringError::NotFound(_)) => Ok(()),
            Err(error) => Err(checkpoint_error(error)),
        }
    }
}

fn checkpoint_error(error: impl std::error::Error + Send + Sync + 'static) -> DocumentAcpError {
    DocumentAcpError::NotPaired(Box::new(error))
}

/// On the active device: seal `pairing` to the key `request` names and
/// return the answer its approval carries. The pairing, with the joining
/// device's private key, is dropped here, so nothing of it stays behind.
///
/// `request` must be the verified pending request the pairing was made
/// for: its candidate is the backup the pairing lists, and its enrolment
/// admin is the active device's Node.
pub fn seal_pairing(pairing: Pairing, request: &EnrollmentRequestRecord) -> Result<String> {
    let requester = request
        .candidate_sealing_key
        .as_deref()
        .and_then(decode_sealing_key)
        .ok_or(DocumentAcpError::PairingUnsealed)?;
    lists_the_candidate(&pairing, request)?;
    if active_node(&pairing) != Some(request.admin_did.as_str()) {
        return Err(DocumentAcpError::PairingNotFromActive);
    }
    let header = Header {
        responder: [0; KEY_BYTES],
        genesis: Sha256::digest(pairing.deployment.record()).into(),
        account: pairing.account.as_str().to_owned(),
        consensus_key: pairing.consensus_key.clone(),
    };
    let plaintext = encoding::encode(&pairing)?;
    drop(pairing);
    let responder = crypto::generate_x25519()
        .map_err(|source| DocumentAcpError::KeysNotCreated(Box::new(source)))?;
    let header = Header {
        responder: *PublicKey::from(&responder).as_bytes(),
        ..header
    };
    let options = crypto::EciesOptions::builder()
        .prepend_public_key(false)
        .with_private_key(responder)
        .with_aad(associated_data(request, &header))
        .build();
    let ciphertext = crypto::encrypt_ecies(&plaintext, &PublicKey::from(requester), options)
        .map_err(|source| DocumentAcpError::NotPaired(Box::new(source)))?;
    let mut sealed = header.encode()?;
    sealed.extend_from_slice(&ciphertext);
    let sealed = base64::engine::general_purpose::STANDARD.encode(sealed);
    if sealed.len() > gents_protocol::enrollment::MAX_SEALED_ANSWER_CHARACTERS {
        return Err(DocumentAcpError::PairingTooLarge);
    }
    Ok(sealed)
}

/// On the joining device: open the answer `decision` carries to `request`,
/// which this device made under `key`, for a home of `account`. The
/// request's and the decision's signatures are checked with `verifier`, the
/// decision must approve exactly this request and come from the device the
/// home runs on, and the pairing must list this device. `key` is dropped,
/// and its private half erased, whatever the outcome.
pub async fn open_pairing(
    key: PairingKey,
    request: &EnrollmentRequestRecord,
    decision: &EnrollmentDecisionRecord,
    account: &identity::Did,
    verifier: &dyn NodeIdentity,
) -> Result<Pairing> {
    let (Some(named), Some(sealed)) = (
        request.candidate_sealing_key.as_deref(),
        decision.sealed_answer.as_deref(),
    ) else {
        return Err(DocumentAcpError::PairingUnsealed);
    };
    if named != key.public_key() {
        return Err(DocumentAcpError::PairingWrongKey);
    }
    if decision.decision != EnrollmentDecisionKind::Approved
        || decision.validate_against_request(request).is_err()
        || !signed(
            verifier,
            &request.candidate_did,
            &request.signing_payload(),
            &request.candidate_sig,
        )
        .await
    {
        return Err(DocumentAcpError::PairingMismatch);
    }
    if !signed(
        verifier,
        &decision.signer_did,
        &decision.signing_payload(),
        &decision.admin_sig,
    )
    .await
    {
        return Err(DocumentAcpError::PairingNotFromActive);
    }
    let sealed = base64::engine::general_purpose::STANDARD
        .decode(sealed)
        .map_err(|_| DocumentAcpError::PairingDamaged)?;
    let (header, ciphertext) = Header::decode(&sealed)?;
    if header.account != account.as_str() {
        return Err(DocumentAcpError::PairingOtherAccount);
    }
    let options = crypto::EciesOptions::builder()
        .prepend_public_key(false)
        .with_public_key_bytes(header.responder.to_vec())
        .with_aad(associated_data(request, &header))
        .build();
    let plaintext = zeroize::Zeroizing::new(
        crypto::decrypt_ecies(ciphertext, &key.0, options)
            .map_err(|_| DocumentAcpError::PairingNotOpened)?,
    );
    drop(key);
    let pairing = encoding::decode(&plaintext)?;
    if pairing.account.as_str() != header.account
        || pairing.consensus_key != header.consensus_key
        || <[u8; 32]>::from(Sha256::digest(pairing.deployment.record())) != header.genesis
    {
        return Err(DocumentAcpError::PairingDamaged);
    }
    lists_the_candidate(&pairing, request)?;
    if active_node(&pairing) != Some(decision.signer_did.as_str()) {
        return Err(DocumentAcpError::PairingNotFromActive);
    }
    Ok(pairing)
}

async fn signed(verifier: &dyn NodeIdentity, did: &str, payload: &[u8], signature: &[u8]) -> bool {
    verifier
        .verify(did, payload, signature)
        .await
        .unwrap_or(false)
}

/// The pairing lists its own device key as a backup of `request`'s
/// candidate Node.
fn lists_the_candidate(pairing: &Pairing, request: &EnrollmentRequestRecord) -> Result<()> {
    let own = embedded_vera::transport_key(&pairing.device);
    if pairing.devices.iter().any(|listed| {
        listed.key == own
            && listed.part == DevicePart::Backup
            && listed.node == request.candidate_did
            && listed
                .node_document
                .as_deref()
                .is_none_or(|document| document == pairing.transport.device_node)
    }) {
        Ok(())
    } else {
        Err(DocumentAcpError::PairingMismatch)
    }
}

/// The Node of the one device the pairing lists as active.
fn active_node(pairing: &Pairing) -> Option<&str> {
    let mut active = pairing
        .devices
        .iter()
        .filter(|listed| listed.part == DevicePart::Active);
    match (active.next(), active.next()) {
        (Some(device), None) => Some(device.node.as_str()),
        _ => None,
    }
}

fn associated_data(request: &EnrollmentRequestRecord, header: &Header) -> Vec<u8> {
    let genesis = hex::encode(header.genesis);
    canonical_domain_payload(
        DOMAIN,
        [
            request.request_id.as_str(),
            &request.request_digest,
            &request.candidate_did,
            &request.admin_did,
            request.candidate_sealing_key.as_deref().unwrap_or_default(),
            &header.account,
            &header.consensus_key,
            &genesis,
        ],
    )
}

struct Header {
    responder: [u8; KEY_BYTES],
    genesis: [u8; 32],
    account: String,
    consensus_key: String,
}

impl Header {
    fn encode(&self) -> Result<Vec<u8>> {
        let mut encoded = vec![VERSION];
        encoded.extend_from_slice(&self.responder);
        encoded.extend_from_slice(&self.genesis);
        for text in [&self.account, &self.consensus_key] {
            let length =
                u16::try_from(text.len()).map_err(|_| DocumentAcpError::PairingTooLarge)?;
            encoded.extend_from_slice(&length.to_be_bytes());
            encoded.extend_from_slice(text.as_bytes());
        }
        Ok(encoded)
    }

    fn decode(sealed: &[u8]) -> Result<(Self, &[u8])> {
        let damaged = || DocumentAcpError::PairingDamaged;
        let (&version, rest) = sealed.split_first().ok_or_else(damaged)?;
        if version != VERSION {
            return Err(damaged());
        }
        let (responder, rest) = rest.split_first_chunk::<KEY_BYTES>().ok_or_else(damaged)?;
        let (genesis, mut rest) = rest.split_first_chunk::<32>().ok_or_else(damaged)?;
        let mut text = || -> Result<String> {
            let (length, remaining) = rest.split_first_chunk::<2>().ok_or_else(damaged)?;
            let length = usize::from(u16::from_be_bytes(*length));
            if remaining.len() < length {
                return Err(damaged());
            }
            let (text, remaining) = remaining.split_at(length);
            rest = remaining;
            String::from_utf8(text.to_vec()).map_err(|_| damaged())
        };
        let account = text()?;
        let consensus_key = text()?;
        Ok((
            Self {
                responder: *responder,
                genesis: *genesis,
                account,
                consensus_key,
            },
            rest,
        ))
    }
}

#[cfg(test)]
mod tests;
