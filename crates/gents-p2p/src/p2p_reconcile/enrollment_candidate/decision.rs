use std::sync::Arc;

use defra_node::Node;
use gents_protocol::enrollment::{
    EnrollmentDecisionRecord, EnrollmentError, EnrollmentRequestRecord,
};
use gents_store::config_client::ConfigAccess;
use gents_store::identity::{IdentityError, NodeIdentity};
use gents_store::views::ViewError;

use crate::views::EnrollmentDecisionForRequest;

#[derive(Debug, thiserror::Error)]
pub enum CandidateDecisionError {
    #[error("the enrollment request must belong to this Node")]
    WrongCandidate,
    #[error("could not read the enrollment decision as the candidate")]
    Read(#[from] ViewError),
    #[error("the enrollment request has conflicting decision rows")]
    Conflict,
    #[error("could not decode the enrollment decision")]
    Decode(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("the enrollment decision does not match this request")]
    Mismatch(#[from] EnrollmentError),
    #[error("could not verify the enrollment signature")]
    Verify(#[from] IdentityError),
    #[error("the enrollment signature is invalid")]
    Signature,
}

/// Read a decision delivered to this Node for the request it sent. The result
/// includes any sealed answer and authenticates it as part of the decision.
/// The enrollment authority projection establishes current authorization.
pub async fn read_candidate_decision(
    node: &Arc<Node>,
    identity: &dyn NodeIdentity,
    request: &EnrollmentRequestRecord,
) -> Result<Option<EnrollmentDecisionRecord>, CandidateDecisionError> {
    if request.candidate_did != identity.did() || node.node_identity_did() != Some(identity.did()) {
        return Err(CandidateDecisionError::WrongCandidate);
    }
    let candidate =
        identity::Did::new(identity.did()).map_err(|_| CandidateDecisionError::WrongCandidate)?;
    if !identity
        .verify(
            candidate.as_str(),
            &request.signing_payload(),
            &request.candidate_sig,
        )
        .await?
    {
        return Err(CandidateDecisionError::Signature);
    }
    let mut rows = ConfigAccess::local_as(node.clone(), candidate)
        .read_view(&EnrollmentDecisionForRequest(&request.request_id))
        .await?;
    if rows.len() > 1 {
        return Err(CandidateDecisionError::Conflict);
    }
    let Some(row) = rows.pop() else {
        return Ok(None);
    };
    let decision = row.to_record().map_err(|error| {
        CandidateDecisionError::Decode(error.reallocate_into_boxed_dyn_error_without_backtrace())
    })?;
    decision.validate_against_request(request)?;
    if !identity
        .verify(
            &decision.signer_did,
            &decision.signing_payload(),
            &decision.admin_sig,
        )
        .await?
    {
        return Err(CandidateDecisionError::Signature);
    }
    Ok(Some(decision))
}
