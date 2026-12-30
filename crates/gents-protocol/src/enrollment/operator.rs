use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::canonical::{
    canonical_domain_payload, parse_canonical_timestamp, signed_command_staleness,
    validate_exact_field, SignedCommandStaleness,
};
use super::error::{EnrollmentError, Result};
use super::{
    ENROLLMENT_PROTOCOL_VERSION, MAX_ENROLLMENT_AUTHORIZATION_LEASE_SECONDS,
    OPERATOR_DECISION_COMMAND_SIGNATURE_DOMAIN, OPERATOR_QUERY_COMMAND_SIGNATURE_DOMAIN,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnrollmentOperatorAction {
    Approve,
    Deny,
    Revoke,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnrollmentOperatorQuery {
    Pending,
    Members,
    History,
}

impl EnrollmentOperatorQuery {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Members => "members",
            Self::History => "history",
        }
    }
}

impl EnrollmentOperatorAction {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Deny => "deny",
            Self::Revoke => "revoke",
        }
    }
}

/// Short-lived, admin-signed command accepted by the live runtime operator
/// surface; the durable decision and authorization revision remain the only
/// enrollment authority.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnrollmentOperatorDecisionCommand {
    pub protocol_version: u8,
    pub request_id: String,
    pub action: EnrollmentOperatorAction,
    /// Must be zero for deny/revoke.
    pub lease_seconds: u64,
    pub admin_did: String,
    pub issued_at: String,
    pub nonce: String,
    pub admin_sig: Vec<u8>,
}

/// Validates an approval authorization lease against the protocol bounds
/// (`1..=MAX_ENROLLMENT_AUTHORIZATION_LEASE_SECONDS`).
pub fn validate_approval_lease_seconds(lease_seconds: u64) -> Result<()> {
    if !(1..=MAX_ENROLLMENT_AUTHORIZATION_LEASE_SECONDS).contains(&lease_seconds) {
        return Err(EnrollmentError::ApprovalLeaseOutOfRange);
    }
    Ok(())
}

impl EnrollmentOperatorDecisionCommand {
    pub fn signing_payload(&self) -> Vec<u8> {
        let version = self.protocol_version.to_string();
        canonical_domain_payload(
            OPERATOR_DECISION_COMMAND_SIGNATURE_DOMAIN,
            [
                version.as_str(),
                &self.request_id,
                self.action.as_str(),
                &self.lease_seconds.to_string(),
                &self.admin_did,
                &self.issued_at,
                &self.nonce,
            ],
        )
    }

    pub fn validate_at(&self, now: DateTime<Utc>) -> Result<()> {
        if self.protocol_version != ENROLLMENT_PROTOCOL_VERSION {
            return Err(EnrollmentError::UnsupportedOperatorDecisionVersion {
                version: self.protocol_version,
            });
        }
        for (name, value) in [
            ("request_id", self.request_id.as_str()),
            ("admin_did", self.admin_did.as_str()),
            ("issued_at", self.issued_at.as_str()),
            ("nonce", self.nonce.as_str()),
        ] {
            validate_exact_field(name, value)?;
            if value.chars().any(char::is_control) {
                return Err(EnrollmentError::OperatorDecisionControlCharacters { name });
            }
        }
        if self.admin_sig.len() != 64 {
            return Err(EnrollmentError::OperatorDecisionSignatureLength);
        }
        match self.action {
            EnrollmentOperatorAction::Approve => {
                validate_approval_lease_seconds(self.lease_seconds)?;
            }
            EnrollmentOperatorAction::Deny | EnrollmentOperatorAction::Revoke => {
                if self.lease_seconds != 0 {
                    return Err(EnrollmentError::DenyOrRevokeWithLease);
                }
            }
        }
        let issued = parse_canonical_timestamp("operator command issued_at", &self.issued_at)?
            .with_timezone(&Utc);
        match signed_command_staleness(issued, now) {
            Some(SignedCommandStaleness::FromFuture) => {
                Err(EnrollmentError::OperatorDecisionFromFuture)
            }
            Some(SignedCommandStaleness::Expired) => Err(EnrollmentError::OperatorDecisionExpired),
            None => Ok(()),
        }
    }
}

/// Short-lived signed reads keep pending enrollment identities off unauthenticated endpoints.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnrollmentOperatorQueryCommand {
    pub protocol_version: u8,
    pub query: EnrollmentOperatorQuery,
    pub admin_did: String,
    pub issued_at: String,
    pub nonce: String,
    pub admin_sig: Vec<u8>,
}

impl EnrollmentOperatorQueryCommand {
    pub fn signing_payload(&self) -> Vec<u8> {
        let version = self.protocol_version.to_string();
        canonical_domain_payload(
            OPERATOR_QUERY_COMMAND_SIGNATURE_DOMAIN,
            [
                version.as_str(),
                self.query.as_str(),
                &self.admin_did,
                &self.issued_at,
                &self.nonce,
            ],
        )
    }

    pub fn validate_at(&self, now: DateTime<Utc>) -> Result<()> {
        if self.protocol_version != ENROLLMENT_PROTOCOL_VERSION {
            return Err(EnrollmentError::UnsupportedOperatorQueryVersion {
                version: self.protocol_version,
            });
        }
        for (name, value) in [
            ("admin_did", self.admin_did.as_str()),
            ("issued_at", self.issued_at.as_str()),
            ("nonce", self.nonce.as_str()),
        ] {
            validate_exact_field(name, value)?;
            if value.chars().any(char::is_control) {
                return Err(EnrollmentError::OperatorQueryControlCharacters { name });
            }
        }
        if self.admin_sig.len() != 64 {
            return Err(EnrollmentError::OperatorQuerySignatureLength);
        }
        let issued = parse_canonical_timestamp("operator query issued_at", &self.issued_at)?
            .with_timezone(&Utc);
        match signed_command_staleness(issued, now) {
            Some(SignedCommandStaleness::FromFuture) => {
                Err(EnrollmentError::OperatorQueryFromFuture)
            }
            Some(SignedCommandStaleness::Expired) => Err(EnrollmentError::OperatorQueryExpired),
            None => Ok(()),
        }
    }
}

/// Short-lived signed command instructing a local headless runtime to verify
/// an enrollment offer and submit a candidate request to the offering peer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnrollmentCandidateRequestCommand {
    pub protocol_version: u8,
    pub offer_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_name: Option<String>,
    pub admin_did: String,
    pub issued_at: String,
    pub nonce: String,
    pub admin_sig: Vec<u8>,
}

impl EnrollmentCandidateRequestCommand {
    pub fn signing_payload(&self) -> Vec<u8> {
        let version = self.protocol_version.to_string();
        canonical_domain_payload(
            super::OPERATOR_REQUEST_COMMAND_SIGNATURE_DOMAIN,
            [
                version.as_str(),
                &self.offer_token,
                self.candidate_name.as_deref().unwrap_or(""),
                &self.admin_did,
                &self.issued_at,
                &self.nonce,
            ],
        )
    }

    pub fn validate_at(&self, now: DateTime<Utc>) -> Result<()> {
        if self.protocol_version != ENROLLMENT_PROTOCOL_VERSION {
            return Err(EnrollmentError::UnsupportedOperatorRequestVersion {
                version: self.protocol_version,
            });
        }
        for (name, value) in [
            ("offer_token", self.offer_token.as_str()),
            ("admin_did", self.admin_did.as_str()),
            ("issued_at", self.issued_at.as_str()),
            ("nonce", self.nonce.as_str()),
        ] {
            if value.trim().is_empty() || value.chars().any(char::is_control) {
                return Err(EnrollmentError::OperatorRequestControlCharacters { name });
            }
        }
        if self.offer_token.len() > super::MAX_OFFER_TOKEN_BYTES {
            return Err(EnrollmentError::OperatorRequestOfferTooLarge);
        }
        if let Some(name) = self.candidate_name.as_deref() {
            validate_exact_field("candidate_name", name)?;
            if name.chars().any(char::is_control) {
                return Err(EnrollmentError::OperatorRequestControlCharacters {
                    name: "candidate_name",
                });
            }
        }
        if self.admin_sig.len() != 64 {
            return Err(EnrollmentError::OperatorRequestSignatureLength);
        }
        let issued = parse_canonical_timestamp("operator request issued_at", &self.issued_at)?
            .with_timezone(&Utc);
        match signed_command_staleness(issued, now) {
            Some(SignedCommandStaleness::FromFuture) => {
                Err(EnrollmentError::OperatorRequestFromFuture)
            }
            Some(SignedCommandStaleness::Expired) => Err(EnrollmentError::OperatorRequestExpired),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operator_query_signatures_bind_the_requested_view() {
        let mut command = EnrollmentOperatorQueryCommand {
            protocol_version: ENROLLMENT_PROTOCOL_VERSION,
            query: EnrollmentOperatorQuery::Pending,
            admin_did: "did:key:operator".into(),
            issued_at: "2026-11-05T00:00:00Z".into(),
            nonce: "nonce".into(),
            admin_sig: vec![0; 64],
        };
        let pending = command.signing_payload();
        command.query = EnrollmentOperatorQuery::Members;
        let members = command.signing_payload();
        command.query = EnrollmentOperatorQuery::History;
        let history = command.signing_payload();
        assert_ne!(pending, members);
        assert_ne!(pending, history);
        assert_ne!(members, history);
    }

    #[test]
    fn candidate_request_command_binds_offer_and_candidate_name() {
        let now = DateTime::parse_from_rfc3339("2026-11-05T00:00:10Z")
            .unwrap()
            .with_timezone(&Utc);
        let mut command = EnrollmentCandidateRequestCommand {
            protocol_version: ENROLLMENT_PROTOCOL_VERSION,
            offer_token: "offer-token-1".into(),
            candidate_name: Some("studio-2".into()),
            admin_did: "did:key:operator".into(),
            issued_at: "2026-11-05T00:00:00Z".into(),
            nonce: "nonce".into(),
            admin_sig: vec![0; 64],
        };
        command
            .validate_at(now)
            .expect("valid candidate request command");
        let first = command.signing_payload();
        command.offer_token = "offer-token-2".into();
        let second = command.signing_payload();
        command.candidate_name = None;
        let third = command.signing_payload();
        assert_ne!(first, second);
        assert_ne!(second, third);
    }
}
