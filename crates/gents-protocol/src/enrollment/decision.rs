use serde::{Deserialize, Serialize};

use super::canonical::{canonical_domain_payload, derive_enrollment_id, parse_canonical_timestamp};
use super::error::{EnrollmentError, Result};
use super::request::EnrollmentRequestRecord;
use super::{
    DECISION_SIGNATURE_DOMAIN, ENROLLMENT_PROTOCOL_VERSION,
    MAX_ENROLLMENT_AUTHORIZATION_LEASE_SECONDS, MAX_SEALED_ANSWER_CHARACTERS,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnrollmentDecisionKind {
    Approved,
    Denied,
}

/// Why the runtime refused an operator's enrollment decision, as the
/// decision endpoint reports it beside the error text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnrollmentDecisionRefusalCode {
    /// The request is not (yet) a fresh pending request in this projection.
    NotPending,
    /// Two requests used one offer's challenge; both are refused.
    ChallengeReused,
    /// The request conflicts with other enrollment rows.
    Conflicted,
}

impl EnrollmentDecisionKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::Denied => "denied",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollmentDecisionRecord {
    pub protocol_version: u8,
    pub decision_id: String,
    pub request_id: String,
    pub request_digest: String,
    pub network_id: String,
    pub admin_did: String,
    pub candidate_did: String,
    pub candidate_peer: String,
    pub owner_node_did: String,
    pub decision: EnrollmentDecisionKind,
    pub authorization_sequence: u64,
    pub authorization_expires_at: String,
    pub decided_at: String,
    pub signer_did: String,
    /// What an approval seals to the request's sealing key, in standard
    /// base64; only the candidate holding the key's private half opens it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed_answer: Option<String>,
    pub admin_sig: Vec<u8>,
}

/// The signed fields of a decision's sealed answer. A decision without one,
/// as every decision written before it existed, signs and verifies as before.
pub fn sealed_answer_fields(sealed: Option<&str>) -> Vec<&str> {
    match sealed {
        None => Vec::new(),
        Some(sealed) => vec!["sealed-answer-v1", sealed],
    }
}

impl EnrollmentDecisionRecord {
    pub fn signing_payload(&self) -> Vec<u8> {
        let version = self.protocol_version.to_string();
        let sequence = self.authorization_sequence.to_string();
        canonical_domain_payload(
            DECISION_SIGNATURE_DOMAIN,
            [
                version.as_str(),
                &self.decision_id,
                &self.request_id,
                &self.request_digest,
                &self.network_id,
                &self.admin_did,
                &self.candidate_did,
                &self.candidate_peer,
                &self.owner_node_did,
                self.decision.as_str(),
                sequence.as_str(),
                &self.authorization_expires_at,
                &self.decided_at,
                &self.signer_did,
            ]
            .into_iter()
            .chain(sealed_answer_fields(self.sealed_answer.as_deref())),
        )
    }

    pub fn validate_against_request(&self, request: &EnrollmentRequestRecord) -> Result<()> {
        if self.protocol_version != ENROLLMENT_PROTOCOL_VERSION {
            return Err(EnrollmentError::UnsupportedDecisionVersion {
                version: self.protocol_version,
            });
        }
        if self.request_id != request.request_id {
            return Err(EnrollmentError::DecisionRequestIdMismatch);
        }
        if self.request_digest != request.request_digest {
            return Err(EnrollmentError::DecisionRequestDigestMismatch);
        }
        if self.network_id != request.network_id {
            return Err(EnrollmentError::DecisionNetworkIdMismatch);
        }
        if self.admin_did != request.admin_did {
            return Err(EnrollmentError::DecisionAdminDidMismatch);
        }
        if self.candidate_did != request.candidate_did {
            return Err(EnrollmentError::DecisionCandidateDidMismatch);
        }
        if self.candidate_peer != request.candidate_peer {
            return Err(EnrollmentError::DecisionCandidatePeerMismatch);
        }
        if self.owner_node_did != request.owner_node_did {
            return Err(EnrollmentError::DecisionOwnerNodeMismatch);
        }
        if self.signer_did != request.admin_did {
            return Err(EnrollmentError::DecisionSignerMismatch);
        }
        if self.decision_id != derive_decision_id(&request.request_id, &request.request_digest) {
            return Err(EnrollmentError::DecisionIdMismatch);
        }
        match self.decision {
            EnrollmentDecisionKind::Approved => {
                if self.authorization_sequence == 0 {
                    return Err(EnrollmentError::ApprovedWithoutSequence);
                }
                let expires = parse_canonical_timestamp(
                    "decision authorization_expires_at",
                    &self.authorization_expires_at,
                )?;
                let decided = parse_canonical_timestamp("decision decided_at", &self.decided_at)?;
                if expires <= decided {
                    return Err(EnrollmentError::ApprovalLeaseNotAfterDecision);
                }
                if expires - decided
                    > chrono::Duration::seconds(MAX_ENROLLMENT_AUTHORIZATION_LEASE_SECONDS as i64)
                {
                    return Err(EnrollmentError::ApprovalLeaseTooLong);
                }
            }
            EnrollmentDecisionKind::Denied => {
                if self.authorization_sequence != 0 {
                    return Err(EnrollmentError::DeniedWithSequence);
                }
                if self.authorization_expires_at != self.decided_at {
                    return Err(EnrollmentError::DeniedLeaseNotDecision);
                }
                parse_canonical_timestamp(
                    "denied decision authorization_expires_at",
                    &self.authorization_expires_at,
                )?;
            }
        }
        let request_has_keys =
            request.candidate_sealing_key.is_some() || request.candidate_sealing_kem_key.is_some();
        match (
            &self.decision,
            request_has_keys,
            self.sealed_answer.as_deref(),
        ) {
            (EnrollmentDecisionKind::Denied, _, Some(_)) => {
                return Err(EnrollmentError::SealedAnswerOnDenial);
            }
            (EnrollmentDecisionKind::Approved, true, None) => {
                return Err(EnrollmentError::SealedAnswerRequired);
            }
            (EnrollmentDecisionKind::Approved, _, Some(sealed)) => {
                request.sealing_keys(true)?;
                if sealed.is_empty() || sealed.len() > MAX_SEALED_ANSWER_CHARACTERS {
                    return Err(EnrollmentError::SealedAnswerSize);
                }
            }
            (EnrollmentDecisionKind::Approved, false, None)
            | (EnrollmentDecisionKind::Denied, _, None) => {}
        }
        if self.authorization_sequence > i64::MAX as u64 {
            return Err(EnrollmentError::DecisionSequenceOverflow);
        }
        if self.admin_sig.len() != 64 {
            return Err(EnrollmentError::DecisionSignatureLength);
        }
        let request_issued = parse_canonical_timestamp("request issued_at", &request.issued_at)?;
        let request_expires = parse_canonical_timestamp("request expires_at", &request.expires_at)?;
        let decided = parse_canonical_timestamp("decision decided_at", &self.decided_at)?;
        if !(request_issued <= decided && decided <= request_expires) {
            return Err(EnrollmentError::DecisionOutsideRequestWindow);
        }
        Ok(())
    }
}

pub fn derive_decision_id(request_id: &str, request_digest: &str) -> String {
    format!(
        "decision-{}",
        derive_enrollment_id(
            "gents-enrollment-decision-id-v1",
            &[request_id, request_digest],
        )
    )
}

#[cfg(test)]
mod sealed_answer_tests {
    use base64::{engine::general_purpose::STANDARD, Engine as _};

    use super::*;

    fn request(sealing_key: Option<String>) -> EnrollmentRequestRecord {
        EnrollmentRequestRecord {
            protocol_version: ENROLLMENT_PROTOCOL_VERSION,
            request_id: "enroll-request".into(),
            request_digest: "digest".into(),
            offer_id: "offer".into(),
            offer_token: "token".into(),
            challenge: "challenge".into(),
            network_id: "network".into(),
            admin_did: "did:key:admin".into(),
            server_peer: "server".into(),
            candidate_did: "did:key:candidate".into(),
            candidate_peer: "peer".into(),
            candidate_name: None,
            candidate_sealing_kem_key: sealing_key
                .as_ref()
                .map(|_| STANDARD.encode([0; crate::enrollment::SEALING_KEM_KEY_BYTES])),
            candidate_sealing_key: sealing_key,
            candidate_listen: None,
            candidate_ticket: "ticket".into(),
            owner_node_did: "did:key:owner".into(),
            profile: "client".into(),
            client_nonce: "nonce".into(),
            issued_at: "2030-01-01T00:00:00Z".into(),
            expires_at: "2030-01-01T01:00:00Z".into(),
            candidate_sig: vec![1; 64],
        }
    }

    fn approval(
        request: &EnrollmentRequestRecord,
        sealed: Option<String>,
    ) -> EnrollmentDecisionRecord {
        EnrollmentDecisionRecord {
            protocol_version: ENROLLMENT_PROTOCOL_VERSION,
            decision_id: derive_decision_id(&request.request_id, &request.request_digest),
            request_id: request.request_id.clone(),
            request_digest: request.request_digest.clone(),
            network_id: request.network_id.clone(),
            admin_did: request.admin_did.clone(),
            candidate_did: request.candidate_did.clone(),
            candidate_peer: request.candidate_peer.clone(),
            owner_node_did: request.owner_node_did.clone(),
            decision: EnrollmentDecisionKind::Approved,
            authorization_sequence: 1,
            authorization_expires_at: "2030-01-02T00:00:00Z".into(),
            decided_at: "2030-01-01T00:01:00Z".into(),
            signer_did: request.admin_did.clone(),
            sealed_answer: sealed,
            admin_sig: vec![2; 64],
        }
    }

    #[test]
    fn a_decision_without_an_answer_signs_the_version_and_decision_fields() {
        let request = request(None);
        let decision = approval(&request, None);
        let expected = canonical_domain_payload(
            DECISION_SIGNATURE_DOMAIN,
            [
                "3",
                &decision.decision_id,
                "enroll-request",
                "digest",
                "network",
                "did:key:admin",
                "did:key:candidate",
                "peer",
                "did:key:owner",
                "approved",
                "1",
                "2030-01-02T00:00:00Z",
                "2030-01-01T00:01:00Z",
                "did:key:admin",
            ],
        );
        assert_eq!(decision.signing_payload(), expected);
        decision.validate_against_request(&request).unwrap();
    }

    #[test]
    fn the_answer_binds_the_signature_payload() {
        let request = request(Some("ab".repeat(32)));
        let without = approval(&request, None);
        let first = approval(&request, Some("Zmlyc3Q=".into()));
        let second = approval(&request, Some("c2Vjb25k".into()));
        assert_ne!(without.signing_payload(), first.signing_payload());
        assert_ne!(first.signing_payload(), second.signing_payload());
        first.validate_against_request(&request).unwrap();
    }

    #[test]
    fn only_an_approval_of_a_keyed_request_carries_a_bounded_answer() {
        let keyed = request(Some("ab".repeat(32)));
        let mut denial = approval(&keyed, Some("Zmlyc3Q=".into()));
        denial.decision = EnrollmentDecisionKind::Denied;
        denial.authorization_sequence = 0;
        denial.authorization_expires_at = denial.decided_at.clone();
        assert!(matches!(
            denial.validate_against_request(&keyed),
            Err(EnrollmentError::SealedAnswerOnDenial)
        ));

        let unkeyed = request(None);
        assert!(matches!(
            approval(&unkeyed, Some("Zmlyc3Q=".into())).validate_against_request(&unkeyed),
            Err(EnrollmentError::RequestSealingKeyMissing {
                version: ENROLLMENT_PROTOCOL_VERSION,
                algorithm: "ML-KEM-768"
            })
        ));

        for size in [0, MAX_SEALED_ANSWER_CHARACTERS + 1] {
            assert!(matches!(
                approval(&keyed, Some("A".repeat(size))).validate_against_request(&keyed),
                Err(EnrollmentError::SealedAnswerSize)
            ));
        }
        assert!(matches!(
            approval(&keyed, None).validate_against_request(&keyed),
            Err(EnrollmentError::SealedAnswerRequired)
        ));
        approval(&keyed, Some("A".repeat(MAX_SEALED_ANSWER_CHARACTERS)))
            .validate_against_request(&keyed)
            .unwrap();
    }

    #[test]
    fn sealed_decision_validity_matches_the_lean_model() {
        gents_lean_vocab::families::enrollment_candidate_sealing_keys_decision_valid::replay(
            |input| {
                let req = request(input.request_has_keys.then(|| "ab".repeat(32)));
                let answer = input.decision_has_answer.then(|| "Zmlyc3Q=".to_owned());
                let mut decision = approval(&req, answer);
                if !input.approved {
                    decision.decision = EnrollmentDecisionKind::Denied;
                    decision.authorization_sequence = 0;
                    decision.authorization_expires_at = decision.decided_at.clone();
                }
                decision.validate_against_request(&req).is_ok()
            },
        );
    }
}
