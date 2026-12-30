pub const ENROLLMENT_PROTOCOL_VERSION: u8 = 3;
pub const DEFAULT_ENROLLMENT_AUTHORIZATION_LEASE_SECONDS: u64 = 30 * 24 * 60 * 60;
pub const MAX_ENROLLMENT_AUTHORIZATION_LEASE_SECONDS: u64 = 90 * 24 * 60 * 60;
pub const ENROLLMENT_DIGEST_DOMAIN: &str = "gents-enrollment-request-v1";
pub const ENROLLMENT_DIGEST_PREFIX: &str = "utf8hex-v1:";
const OFFER_SIGNATURE_DOMAIN: &str = "gents-enrollment-offer-signature-v1";
const REQUEST_SIGNATURE_DOMAIN: &str = "gents-enrollment-request-signature-v1";
const DECISION_SIGNATURE_DOMAIN: &str = "gents-enrollment-decision-signature-v1";
const REVISION_SIGNATURE_DOMAIN: &str = "gents-network-authorization-signature-v1";
const ROUTE_RECEIPT_SIGNATURE_DOMAIN: &str = "gents-enrollment-route-receipt-signature-v1";
const OPERATOR_DECISION_COMMAND_SIGNATURE_DOMAIN: &str =
    "gents-enrollment-operator-decision-command-v1";
const OPERATOR_QUERY_COMMAND_SIGNATURE_DOMAIN: &str = "gents-enrollment-operator-query-command-v1";
const OPERATOR_REQUEST_COMMAND_SIGNATURE_DOMAIN: &str =
    "gents-enrollment-operator-request-command-v1";
const MAX_OFFER_TOKEN_BYTES: usize = 32 * 1024;
pub const MAX_LINKABLE_OFFER_CHARACTERS: usize = 1900;
const MAX_ENROLLMENT_FIELD_BYTES: usize = 16 * 1024;
/// The longest sealed answer a decision carries, in base64 characters: 48
/// KiB of ciphertext.
pub const MAX_SEALED_ANSWER_CHARACTERS: usize = 64 * 1024;
const ENROLLMENT_SCHEMA_DOMAIN: &str = "gents-enrollment-schema-v1";

mod canonical;
mod decision;
mod error;
mod fence;
mod invite;
mod lease;
mod offer;
mod operator;
mod renewal_intent;
mod request;
mod revision;
mod route_receipt;

pub use canonical::{
    authorization_lease_is_fresh_at, canonical_domain_payload, canonical_enrollment_digest,
    canonical_enrollment_payload, derive_enrollment_id, enrollment_schema_fingerprint,
    frame_enrollment_field, signed_command_staleness, SignedCommandStaleness,
    SIGNED_COMMAND_MAX_AGE_SECS, SIGNED_COMMAND_MAX_FUTURE_SKEW_SECS,
};
pub use decision::{
    derive_decision_id, sealed_answer_fields, EnrollmentDecisionKind, EnrollmentDecisionRecord,
    EnrollmentDecisionRefusalCode,
};
pub use error::EnrollmentError;
pub use fence::EnrollmentAuthorizationFence;
pub use invite::{
    invite_window_error_at, InviteWindowError, INVITE_DEFAULT_LIFETIME_SECONDS,
    INVITE_MAX_FUTURE_SKEW_SECONDS, INVITE_MAX_LIFETIME_SECONDS,
};
pub use lease::{
    AuthorizationLease, AuthorizationLeaseState, EnrollmentRenewalPolicy,
    ENROLLMENT_RENEWAL_WINDOW_SECONDS,
};
pub use offer::{
    decode_offer, encode_offer, linkable_offer_length, renewal_challenge,
    renewal_challenge_matches, EnrollmentOfferRecord,
};
pub use operator::{
    validate_approval_lease_seconds, EnrollmentCandidateRequestCommand, EnrollmentOperatorAction,
    EnrollmentOperatorDecisionCommand, EnrollmentOperatorQuery, EnrollmentOperatorQueryCommand,
};
pub use renewal_intent::{RenewalIntent, RenewalOfferResponse, RENEWAL_INTENT_VALIDITY_SECONDS};
pub use request::{
    candidate_listen_fields, candidate_name_fields, candidate_sealing_key_fields,
    decode_listen_address, DecodedEnrollmentSealingKeys, EnrollmentRequestRecord,
    EnrollmentSealingKeys, SEALING_KEM_KEY_BYTES, SEALING_KEY_BYTES,
};
pub use revision::{derive_revision_id, AuthorizationRevisionKind, AuthorizationRevisionRecord};
pub use route_receipt::{
    derive_route_receipt_id, EnrollmentRouteReceiptDirection, EnrollmentRouteReceiptRecord,
};
