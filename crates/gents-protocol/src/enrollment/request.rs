use serde::{Deserialize, Serialize};

use super::canonical::{
    canonical_domain_payload, canonical_enrollment_digest, derive_enrollment_id,
    parse_canonical_timestamp, validate_exact_field,
};
use super::error::{EnrollmentError, Result};
use super::offer::EnrollmentOfferRecord;
use super::{ENROLLMENT_PROTOCOL_VERSION, REQUEST_SIGNATURE_DOMAIN};

pub fn candidate_name_fields(name: Option<&str>) -> Vec<&str> {
    match name {
        None => Vec::new(),
        Some(name) => vec!["candidate-name-v1", name],
    }
}

/// The signed fields of the one-time key a candidate asks a sealed answer
/// under. A request without it, as every request written before it existed,
/// signs and verifies as before and receives nothing sealed.
pub fn candidate_sealing_key_fields(key: Option<&str>) -> Vec<&str> {
    match key {
        None => Vec::new(),
        Some(key) => vec!["candidate-sealing-key-v1", key],
    }
}

/// Bytes of the X25519 public key a request names, written as lowercase
/// hexadecimal.
pub const SEALING_KEY_BYTES: usize = 32;

/// The key `encoded` names, when it is lowercase hexadecimal of exactly
/// [`SEALING_KEY_BYTES`] bytes.
pub fn decode_sealing_key(encoded: &str) -> Option<[u8; SEALING_KEY_BYTES]> {
    if encoded.len() != SEALING_KEY_BYTES * 2
        || !encoded
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return None;
    }
    let mut key = [0_u8; SEALING_KEY_BYTES];
    let digit = |byte: u8| match byte {
        b'0'..=b'9' => byte - b'0',
        _ => byte - b'a' + 10,
    };
    for (byte, [high, low]) in key.iter_mut().zip(encoded.as_bytes().as_chunks::<2>().0) {
        *byte = digit(*high) << 4 | digit(*low);
    }
    Some(key)
}

/// The signed fields of the address a candidate's node listens on, which
/// the device approving it lists for the account's other devices to reach
/// it. A request without it signs and verifies as before.
pub fn candidate_listen_fields(listen: Option<&str>) -> Vec<&str> {
    match listen {
        None => Vec::new(),
        Some(listen) => vec!["candidate-listen-v1", listen],
    }
}

/// The address `encoded` names, when it is written exactly as Rust writes a
/// socket address, names a port and an address another device can dial.
pub fn decode_listen_address(encoded: &str) -> Option<std::net::SocketAddr> {
    let address: std::net::SocketAddr = encoded.parse().ok()?;
    (address.to_string() == encoded && address.port() != 0 && !address.ip().is_unspecified())
        .then_some(address)
}

#[cfg(test)]
mod candidate_listen_conformance {
    use super::{candidate_listen_fields, decode_listen_address, EnrollmentRequestRecord};

    #[test]
    fn fields_match_the_executable_model() {
        gents_lean_vocab::families::enrollment_candidate_listen_fields::replay(|i| {
            candidate_listen_fields(i.listen.as_deref())
                .into_iter()
                .map(str::to_owned)
                .collect()
        });
    }

    fn request(listen: Option<&str>) -> EnrollmentRequestRecord {
        EnrollmentRequestRecord {
            protocol_version: 2,
            request_id: "request".into(),
            request_digest: "digest".into(),
            offer_id: "offer".into(),
            offer_token: "token".into(),
            challenge: "challenge".into(),
            network_id: "network".into(),
            admin_did: "admin".into(),
            server_peer: "server".into(),
            candidate_did: "candidate".into(),
            candidate_peer: "peer".into(),
            candidate_name: None,
            candidate_sealing_key: None,
            candidate_listen: listen.map(str::to_owned),
            candidate_ticket: "ticket".into(),
            owner_node_did: "owner".into(),
            profile: "client".into(),
            client_nonce: "nonce".into(),
            issued_at: "issued".into(),
            expires_at: "expires".into(),
            candidate_sig: Vec::new(),
        }
    }

    #[test]
    fn a_request_without_an_address_signs_what_it_signed_before() {
        let fields = vec![
            "2",
            "request",
            "digest",
            "offer",
            "token",
            "challenge",
            "network",
            "admin",
            "server",
            "candidate",
            "peer",
            "ticket",
            "owner",
            "client",
            "nonce",
            "issued",
            "expires",
        ];
        assert_eq!(
            request(None).signing_payload(),
            super::canonical_domain_payload(super::REQUEST_SIGNATURE_DOMAIN, fields)
        );
        assert_eq!(
            request(None).computed_digest(),
            super::canonical_enrollment_digest(vec![
                "request",
                "offer",
                "challenge",
                "network",
                "admin",
                "server",
                "candidate",
                "peer",
                "owner",
                "client",
                "nonce",
                "issued",
                "expires",
            ])
        );
    }

    #[test]
    fn the_address_binds_the_digest_and_signature_payload() {
        let without = request(None);
        let first = request(Some("192.0.2.1:7000"));
        let second = request(Some("192.0.2.1:7001"));
        for (left, right) in [(&without, &first), (&first, &second), (&without, &second)] {
            assert_ne!(left.computed_digest(), right.computed_digest());
            assert_ne!(left.signing_payload(), right.signing_payload());
        }
    }

    #[test]
    fn only_a_dialable_address_written_one_way_is_an_address() {
        assert_eq!(
            decode_listen_address("192.0.2.1:7000"),
            Some("192.0.2.1:7000".parse().unwrap())
        );
        assert_eq!(
            decode_listen_address("[2001:db8::1]:7000"),
            Some("[2001:db8::1]:7000".parse().unwrap())
        );
        for refused in [
            "",
            "192.0.2.1",
            "192.0.2.1:0",
            "0.0.0.0:7000",
            "[::]:7000",
            "192.0.2.1:07000",
            " 192.0.2.1:7000",
            "[2001:DB8::1]:7000",
            "[2001:db8:0::1]:7000",
            "host.example:7000",
        ] {
            assert_eq!(decode_listen_address(refused), None, "{refused:?}");
        }
    }
}

#[cfg(test)]
mod candidate_sealing_key_conformance {
    use super::{candidate_sealing_key_fields, decode_sealing_key, EnrollmentRequestRecord};

    #[test]
    fn fields_match_the_executable_model() {
        gents_lean_vocab::families::enrollment_candidate_sealing_key_fields::replay(|i| {
            candidate_sealing_key_fields(i.key.as_deref())
                .into_iter()
                .map(str::to_owned)
                .collect()
        });
    }

    fn request(sealing_key: Option<&str>) -> EnrollmentRequestRecord {
        EnrollmentRequestRecord {
            protocol_version: 2,
            request_id: "request".into(),
            request_digest: "digest".into(),
            offer_id: "offer".into(),
            offer_token: "token".into(),
            challenge: "challenge".into(),
            network_id: "network".into(),
            admin_did: "admin".into(),
            server_peer: "server".into(),
            candidate_did: "candidate".into(),
            candidate_peer: "peer".into(),
            candidate_name: None,
            candidate_sealing_key: sealing_key.map(str::to_owned),
            candidate_listen: None,
            candidate_ticket: "ticket".into(),
            owner_node_did: "owner".into(),
            profile: "client".into(),
            client_nonce: "nonce".into(),
            issued_at: "issued".into(),
            expires_at: "expires".into(),
            candidate_sig: Vec::new(),
        }
    }

    #[test]
    fn a_request_without_a_key_signs_what_it_signed_before() {
        let request = request(None);
        let fields = vec![
            "2",
            "request",
            "digest",
            "offer",
            "token",
            "challenge",
            "network",
            "admin",
            "server",
            "candidate",
            "peer",
            "ticket",
            "owner",
            "client",
            "nonce",
            "issued",
            "expires",
        ];
        assert_eq!(
            request.signing_payload(),
            super::canonical_domain_payload(super::REQUEST_SIGNATURE_DOMAIN, fields)
        );
    }

    #[test]
    fn the_key_binds_the_digest_and_signature_payload() {
        let first = "11".repeat(32);
        let second = "22".repeat(32);
        let without = request(None);
        let with_first = request(Some(&first));
        let with_second = request(Some(&second));
        for (left, right) in [
            (&without, &with_first),
            (&with_first, &with_second),
            (&without, &with_second),
        ] {
            assert_ne!(left.computed_digest(), right.computed_digest());
            assert_ne!(left.signing_payload(), right.signing_payload());
        }
    }

    #[test]
    fn only_lowercase_hex_of_thirty_two_bytes_is_a_key() {
        assert_eq!(decode_sealing_key(&"ab".repeat(32)), Some([0xab; 32]));
        for refused in [
            "ab".repeat(31),
            "ab".repeat(33),
            "AB".repeat(32),
            format!("{}zz", "ab".repeat(31)),
            String::new(),
        ] {
            assert_eq!(decode_sealing_key(&refused), None, "{refused:?}");
        }
    }
}

#[cfg(test)]
mod candidate_name_conformance {
    use super::{candidate_name_fields, EnrollmentRequestRecord};

    #[test]
    fn fields_match_the_executable_model() {
        gents_lean_vocab::families::enrollment_candidate_name_fields::replay(|i| {
            candidate_name_fields(i.name.as_deref())
                .into_iter()
                .map(str::to_owned)
                .collect()
        });
    }

    #[test]
    fn name_changes_bind_both_the_digest_and_signature_payload() {
        let mut request = EnrollmentRequestRecord {
            protocol_version: 2,
            request_id: "request".into(),
            request_digest: "digest".into(),
            offer_id: "offer".into(),
            offer_token: "token".into(),
            challenge: "challenge".into(),
            network_id: "network".into(),
            admin_did: "admin".into(),
            server_peer: "server".into(),
            candidate_did: "candidate".into(),
            candidate_peer: "peer".into(),
            candidate_name: None,
            candidate_sealing_key: None,
            candidate_listen: None,
            candidate_ticket: "ticket".into(),
            owner_node_did: "owner".into(),
            profile: "client".into(),
            client_nonce: "nonce".into(),
            issued_at: "issued".into(),
            expires_at: "expires".into(),
            candidate_sig: Vec::new(),
        };
        let unnamed_digest = request.computed_digest();
        let unnamed_payload = request.signing_payload();
        request.candidate_name = Some("Ivan".into());
        assert_ne!(request.computed_digest(), unnamed_digest);
        assert_ne!(request.signing_payload(), unnamed_payload);
        let named_digest = request.computed_digest();
        let named_payload = request.signing_payload();
        request.candidate_name = Some("Other".into());
        assert_ne!(request.computed_digest(), named_digest);
        assert_ne!(request.signing_payload(), named_payload);
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollmentRequestRecord {
    pub protocol_version: u8,
    pub request_id: String,
    pub request_digest: String,
    pub offer_id: String,
    pub offer_token: String,
    pub challenge: String,
    pub network_id: String,
    pub admin_did: String,
    pub server_peer: String,
    pub candidate_did: String,
    pub candidate_peer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_name: Option<String>,
    /// The one-time X25519 public key, in lowercase hexadecimal, that an
    /// approval may seal what the candidate receives to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_sealing_key: Option<String>,
    /// The address the candidate's node listens on, written as
    /// [`decode_listen_address`] reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_listen: Option<String>,
    pub candidate_ticket: String,
    pub owner_node_did: String,
    pub profile: String,
    pub client_nonce: String,
    pub issued_at: String,
    pub expires_at: String,
    pub candidate_sig: Vec<u8>,
}

impl EnrollmentRequestRecord {
    pub fn canonical_text_fields(&self) -> Vec<&str> {
        let mut fields: Vec<&str> = vec![
            &self.request_id,
            &self.offer_id,
            &self.challenge,
            &self.network_id,
            &self.admin_did,
            &self.server_peer,
            &self.candidate_did,
            &self.candidate_peer,
            &self.owner_node_did,
            &self.profile,
            &self.client_nonce,
            &self.issued_at,
            &self.expires_at,
        ];
        fields.extend(candidate_name_fields(self.candidate_name.as_deref()));
        fields.extend(candidate_sealing_key_fields(
            self.candidate_sealing_key.as_deref(),
        ));
        fields.extend(candidate_listen_fields(self.candidate_listen.as_deref()));
        fields
    }

    pub fn computed_digest(&self) -> String {
        canonical_enrollment_digest(self.canonical_text_fields())
    }

    pub fn validate_against_offer(&self, offer: &EnrollmentOfferRecord) -> Result<()> {
        if self.protocol_version != ENROLLMENT_PROTOCOL_VERSION {
            return Err(EnrollmentError::UnsupportedRequestVersion {
                version: self.protocol_version,
            });
        }
        if self.offer_id != offer.offer_id {
            return Err(EnrollmentError::RequestOfferIdMismatch);
        }
        if self.challenge != offer.challenge {
            return Err(EnrollmentError::RequestChallengeMismatch);
        }
        if self.network_id != offer.network_id {
            return Err(EnrollmentError::RequestNetworkIdMismatch);
        }
        if self.admin_did != offer.admin_did {
            return Err(EnrollmentError::RequestAdminDidMismatch);
        }
        if self.server_peer != offer.server_peer {
            return Err(EnrollmentError::RequestServerPeerMismatch);
        }
        if self.owner_node_did != offer.owner_node_did {
            return Err(EnrollmentError::RequestOwnerNodeMismatch);
        }
        if self.profile != offer.profile {
            return Err(EnrollmentError::RequestProfileMismatch);
        }
        if self.expires_at != offer.expires_at {
            return Err(EnrollmentError::RequestExtendsOffer);
        }
        if self.request_digest != self.computed_digest() {
            return Err(EnrollmentError::RequestDigestMismatch);
        }
        let expected_id = format!(
            "enroll-{}",
            derive_enrollment_id(
                "gents-enrollment-request-id-v1",
                &[
                    &self.offer_id,
                    &self.candidate_did,
                    &self.candidate_peer,
                    &self.client_nonce,
                ],
            )
        );
        if self.request_id != expected_id {
            return Err(EnrollmentError::RequestIdMismatch);
        }
        for (name, value) in [
            ("request_id", self.request_id.as_str()),
            ("request_digest", self.request_digest.as_str()),
            ("offer_id", self.offer_id.as_str()),
            ("offer_token", self.offer_token.as_str()),
            ("challenge", self.challenge.as_str()),
            ("network_id", self.network_id.as_str()),
            ("admin_did", self.admin_did.as_str()),
            ("server_peer", self.server_peer.as_str()),
            ("candidate_did", self.candidate_did.as_str()),
            ("candidate_peer", self.candidate_peer.as_str()),
            ("candidate_ticket", self.candidate_ticket.as_str()),
            ("owner_node_did", self.owner_node_did.as_str()),
            ("profile", self.profile.as_str()),
            ("client_nonce", self.client_nonce.as_str()),
            ("issued_at", self.issued_at.as_str()),
            ("expires_at", self.expires_at.as_str()),
        ] {
            validate_exact_field(name, value)?;
        }
        if let Some(name) = &self.candidate_name {
            validate_exact_field("candidate_name", name)?;
        }
        if let Some(key) = &self.candidate_sealing_key {
            if decode_sealing_key(key).is_none() {
                return Err(EnrollmentError::RequestSealingKeyMalformed);
            }
        }
        if let Some(listen) = &self.candidate_listen {
            if decode_listen_address(listen).is_none() {
                return Err(EnrollmentError::RequestListenMalformed);
            }
        }
        if self.candidate_sig.len() != 64 {
            return Err(EnrollmentError::RequestSignatureLength);
        }
        let offer_issued = parse_canonical_timestamp("offer issued_at", &offer.issued_at)?;
        let request_issued = parse_canonical_timestamp("request issued_at", &self.issued_at)?;
        let offer_expires = parse_canonical_timestamp("offer expires_at", &offer.expires_at)?;
        if !(offer_issued <= request_issued && request_issued <= offer_expires) {
            return Err(EnrollmentError::RequestOutsideOfferWindow);
        }
        Ok(())
    }
}

impl EnrollmentRequestRecord {
    pub fn signing_payload(&self) -> Vec<u8> {
        let version = self.protocol_version.to_string();
        let mut fields: Vec<&str> = vec![
            version.as_str(),
            &self.request_id,
            &self.request_digest,
            &self.offer_id,
            &self.offer_token,
            &self.challenge,
            &self.network_id,
            &self.admin_did,
            &self.server_peer,
            &self.candidate_did,
            &self.candidate_peer,
            &self.candidate_ticket,
            &self.owner_node_did,
            &self.profile,
            &self.client_nonce,
            &self.issued_at,
            &self.expires_at,
        ];
        fields.extend(candidate_name_fields(self.candidate_name.as_deref()));
        fields.extend(candidate_sealing_key_fields(
            self.candidate_sealing_key.as_deref(),
        ));
        fields.extend(candidate_listen_fields(self.candidate_listen.as_deref()));
        canonical_domain_payload(REQUEST_SIGNATURE_DOMAIN, fields)
    }
}
