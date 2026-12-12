//! Sealing a [`Pairing`] to the device that asked to join, so it can travel
//! in the active device's signed enrolment decision.
//!
//! The joining device signs its one-time X25519 and ML-KEM-768 public keys
//! into the enrolment request. The approval carries the sender's fresh X25519
//! public key and ML-KEM ciphertext. Both shared secrets feed HKDF-SHA256,
//! and the entire transcript binds the AES-256-GCM key and associated data.
//! Private keys live in memory until opening consumes them. Restarting the
//! joining device requires a new invitation.

use base64::{engine::general_purpose::STANDARD, Engine as _};
use gents_protocol::enrollment::{
    canonical_domain_payload, EnrollmentDecisionKind, EnrollmentDecisionRecord,
    EnrollmentRequestRecord, EnrollmentSealingKeys, SEALING_KEY_BYTES,
};
use pinc_crypto::{
    provider::KEM_CIPHERTEXT_LEN, software::KemDecapsKey, Provider, Secret, Software,
};
use rand::{rngs::SysRng, TryRng as _};
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use gents_store::identity::NodeIdentity;

use super::{embedded_vera, encoding, DevicePart, DocumentAcpError, Pairing, Result};

const VERSION: u8 = 2;
const DOMAIN: &str = "gents-sealed-pairing-v2";

/// The joining device's one-time key for one enrolment request. Its private
/// half never leaves memory and is erased when the key is dropped, which
/// [`open_pairing`] does once it has opened the answer.
pub struct PairingKey {
    x25519: Secret<32>,
    kem: KemDecapsKey,
}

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
        let x25519 = Software.x25519_secret(&*random_seed()?);
        let (kem, _) = Software.kem_keygen(&*random_seed()?, &*random_seed()?);
        Ok(Self { x25519, kem })
    }

    pub fn public_key(&self) -> EnrollmentSealingKeys {
        EnrollmentSealingKeys {
            x25519: hex::encode(Software.x25519_public(&self.x25519)),
            ml_kem: STANDARD.encode(Software.kem_encaps_key_bytes(self.kem.encapsulation_key())),
        }
    }
}

fn random_seed() -> Result<Zeroizing<[u8; 32]>> {
    let mut seed = Zeroizing::new([0; 32]);
    SysRng
        .try_fill_bytes(seed.as_mut())
        .map_err(|source| DocumentAcpError::KeysNotCreated(Box::new(source)))?;
    Ok(seed)
}

/// `Enrollment.canOpenSealedAnswer`: opening requires both hybrid decapsulation
/// results for the exact request and its authenticated approval.
pub(super) fn can_open_sealed_answer(
    x25519: bool,
    ml_kem: bool,
    request_matches: bool,
    approval_matches: bool,
) -> bool {
    x25519 && ml_kem && request_matches && approval_matches
}

/// Validate that `request` carries usable hybrid sealing keys (valid X25519
/// contributory public key and valid ML-KEM-768 encapsulation key) before
/// mutating home membership or Vera state.
pub(super) fn validate_sealing_request(request: &EnrollmentRequestRecord) -> Result<()> {
    let requester = request
        .sealing_keys(true)?
        .ok_or(DocumentAcpError::PairingUnsealed)?;
    let not_paired = |source| DocumentAcpError::NotPaired(Box::new(source));
    let probe = Software.x25519_secret(&*random_seed()?);
    Software
        .x25519_dh(&probe, &requester.x25519)
        .map_err(not_paired)?;
    Software
        .kem_encaps_key(&requester.ml_kem)
        .map_err(not_paired)?;
    Ok(())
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
        .sealing_keys(true)?
        .ok_or(DocumentAcpError::PairingUnsealed)?;
    lists_the_candidate(&pairing, request)?;
    if active_node(&pairing) != Some(request.admin_did.as_str()) {
        return Err(DocumentAcpError::PairingNotFromActive);
    }
    let responder = Software.x25519_secret(&*random_seed()?);
    let not_paired = |source| DocumentAcpError::NotPaired(Box::new(source));
    let x25519 = Software
        .x25519_dh(&responder, &requester.x25519)
        .map_err(not_paired)?;
    let encapsulation_key = Software
        .kem_encaps_key(&requester.ml_kem)
        .map_err(not_paired)?;
    let (kem_ciphertext, ml_kem) = Software
        .kem_encapsulate(&encapsulation_key, &*random_seed()?)
        .map_err(not_paired)?;
    let header = Header {
        responder: Software.x25519_public(&responder),
        kem_ciphertext: Software.kem_ciphertext_bytes(&kem_ciphertext),
        genesis: Sha256::digest(pairing.deployment.record()).into(),
        account: pairing.account.as_str().to_owned(),
        consensus_key: pairing.consensus_key.clone(),
    };
    let plaintext = encoding::encode(&pairing)?;
    drop(pairing);
    let aad = associated_data(request, &header);
    let key = sealing_key(&x25519, &ml_kem, &aad)?;
    let (ciphertext, _) = crypto::encrypt_aes(&plaintext, key.as_ref(), &aad, true)
        .map_err(|source| DocumentAcpError::NotPaired(Box::new(source)))?;
    let mut sealed = header.encode()?;
    sealed.extend_from_slice(&ciphertext);
    let sealed = STANDARD.encode(sealed);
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
    let named = request
        .sealing_keys(true)?
        .ok_or(DocumentAcpError::PairingUnsealed)?;
    let sealed = decision
        .sealed_answer
        .as_deref()
        .ok_or(DocumentAcpError::PairingUnsealed)?;
    let x25519_matches = named.x25519 == Software.x25519_public(&key.x25519);
    let ml_kem_matches = named.ml_kem == Software.kem_encaps_key_bytes(key.kem.encapsulation_key());
    if !x25519_matches || !ml_kem_matches {
        return Err(DocumentAcpError::PairingWrongKey);
    }
    let request_matches = decision.decision == EnrollmentDecisionKind::Approved
        && decision.validate_against_request(request).is_ok()
        && signed(
            verifier,
            &request.candidate_did,
            &request.signing_payload(),
            &request.candidate_sig,
        )
        .await;
    if !request_matches {
        return Err(DocumentAcpError::PairingMismatch);
    }
    let approval_matches = signed(
        verifier,
        &decision.signer_did,
        &decision.signing_payload(),
        &decision.admin_sig,
    )
    .await;
    if !can_open_sealed_answer(
        x25519_matches,
        ml_kem_matches,
        request_matches,
        approval_matches,
    ) {
        return Err(DocumentAcpError::PairingNotFromActive);
    }
    let sealed = STANDARD
        .decode(sealed)
        .map_err(|_| DocumentAcpError::PairingDamaged)?;
    let (header, ciphertext) = Header::decode(&sealed)?;
    if header.account != account.as_str() {
        return Err(DocumentAcpError::PairingOtherAccount);
    }
    let plaintext = open_ciphertext(&key.x25519, &key.kem, request, &header, ciphertext)?;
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

fn open_ciphertext(
    x25519: &Secret<32>,
    kem: &KemDecapsKey,
    request: &EnrollmentRequestRecord,
    header: &Header,
    ciphertext: &[u8],
) -> Result<Zeroizing<Vec<u8>>> {
    let not_opened = |_| DocumentAcpError::PairingNotOpened;
    let x25519 = Software
        .x25519_dh(x25519, &header.responder)
        .map_err(not_opened)?;
    let kem_ciphertext = Software
        .kem_ciphertext(&header.kem_ciphertext)
        .map_err(not_opened)?;
    let ml_kem = Software
        .kem_decapsulate(kem, &kem_ciphertext)
        .map_err(not_opened)?;
    let aad = associated_data(request, header);
    let key = sealing_key(&x25519, &ml_kem, &aad)?;
    crypto::decrypt_aes(None, ciphertext, key.as_ref(), &aad)
        .map(Zeroizing::new)
        .map_err(|_| DocumentAcpError::PairingNotOpened)
}

fn sealing_key(
    x25519: &Secret<32>,
    ml_kem: &Secret<32>,
    transcript: &[u8],
) -> Result<Zeroizing<[u8; 32]>> {
    let mut shared = Zeroizing::new([0; 64]);
    let (x, kem) = shared.split_at_mut(32);
    x.copy_from_slice(x25519.expose());
    kem.copy_from_slice(ml_kem.expose());
    let mut key = Zeroizing::new([0; 32]);
    hkdf::Hkdf::<Sha256>::new(None, shared.as_ref())
        .expand(transcript, key.as_mut())
        .map_err(|_| DocumentAcpError::PairingNotOpened)?;
    Ok(key)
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
    let responder = hex::encode(header.responder);
    let kem_ciphertext = STANDARD.encode(header.kem_ciphertext);
    canonical_domain_payload(
        DOMAIN,
        [
            request.request_id.as_str(),
            &request.request_digest,
            &request.candidate_did,
            &request.admin_did,
            request.candidate_sealing_key.as_deref().unwrap_or_default(),
            request
                .candidate_sealing_kem_key
                .as_deref()
                .unwrap_or_default(),
            &responder,
            &kem_ciphertext,
            &header.account,
            &header.consensus_key,
            &genesis,
        ],
    )
}

struct Header {
    responder: [u8; SEALING_KEY_BYTES],
    kem_ciphertext: [u8; KEM_CIPHERTEXT_LEN],
    genesis: [u8; 32],
    account: String,
    consensus_key: String,
}

impl Header {
    fn encode(&self) -> Result<Vec<u8>> {
        let mut encoded = vec![VERSION];
        encoded.extend_from_slice(&self.responder);
        encoded.extend_from_slice(&self.kem_ciphertext);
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
            return Err(DocumentAcpError::PairingEnvelopeVersion { version });
        }
        let (responder, rest) = rest
            .split_first_chunk::<SEALING_KEY_BYTES>()
            .ok_or_else(damaged)?;
        let (kem_ciphertext, rest) = rest
            .split_first_chunk::<KEM_CIPHERTEXT_LEN>()
            .ok_or_else(damaged)?;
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
                kem_ciphertext: *kem_ciphertext,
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
