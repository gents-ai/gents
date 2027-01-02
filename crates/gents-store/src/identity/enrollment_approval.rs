use std::future::Future;

use gents_protocol::enrollment::{
    decode_offer, validate_approval_lease_seconds, EnrollmentError, EnrollmentRequestRecord,
};
use gents_protocol::operations::p2p::EnrollmentLevel;

use super::enrollment_grant::{
    grant_enrollment_authority, load_enrollment_grant_receipts, principal,
    request_is_denied_in_txn, resolve_level_with_reader, EnrollmentGrantError,
    EnrollmentGrantOutcome, EnrollmentGrantReceipt, EnrollmentGrantWithdrawal,
    EnrollmentLevelError, NODE_ADMINISTRATOR_RELATION,
};
use super::{IdentityError, NodeIdentity};
use crate::config_client::{ConfigAccess, ConfigClientError};

/// What an approval does once its grant has run as the approver (Lean
/// `Identity.EnrollmentGrant.ApprovalStep`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStep {
    Approve,
    Refuse,
}

impl ApprovalStep {
    /// Lean `afterGrant`.
    pub fn after_grant(grant_committed: bool) -> Self {
        if grant_committed {
            Self::Approve
        } else {
            Self::Refuse
        }
    }
}

/// What a denial or revocation does once ACP has decided whether the decider
/// manages the Node's `administrator` relation (Lean
/// `Identity.EnrollmentGrant.DecisionStep`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionStep {
    Decide,
    Refuse,
}

impl DecisionStep {
    /// Lean `afterStanding`.
    pub fn after_standing(standing_admitted: bool) -> Self {
        if standing_admitted {
            Self::Decide
        } else {
            Self::Refuse
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum EnrollmentApprovalError {
    #[error("enrollment request {0} is not pending; nothing was granted or approved")]
    NotPending(String),
    #[error("enrollment request is not approvable: {0}; nothing was granted or approved")]
    Unapprovable(&'static str),
    #[error("enrollment request record is invalid; nothing was granted or approved")]
    Record(#[source] EnrollmentError),
    #[error("verifying an enrollment signature failed; nothing was granted or approved")]
    Verify(#[source] IdentityError),
    #[error("the approver cannot read this runtime's Node; nothing was granted or approved")]
    NodeRead(#[source] ConfigClientError),
    #[error(
        "the approver sees {0} Nodes for this runtime, not one; nothing was granted or approved"
    )]
    NodeCount(usize),
    #[error(
        "the decider may not manage this Node's administration, which only the Node owner or a \
         Node administrator may decide; nothing was changed"
    )]
    Standing(#[source] ConfigClientError),
    #[error("the approval's level was not resolved; nothing was granted or approved")]
    Level(#[source] EnrollmentLevelError),
    #[error(
        "this enrollment's access was not granted; only the Node owner or a Node administrator \
         may grant it, and nothing was approved"
    )]
    Grant(#[source] EnrollmentGrantError),
    #[error(
        "access was granted under this request but its approval did not commit; approve it \
         again to finish, or deny it to withdraw the access"
    )]
    Approve(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error(
        "access was granted under this request, its approval did not commit, and compensating \
         withdrawal after concurrent denial also failed: {compensation}"
    )]
    ApproveCompensationFailed {
        #[source]
        approve: Box<dyn std::error::Error + Send + Sync>,
        compensation: Box<EnrollmentGrantError>,
    },
    #[error("the runtime could not grant this enrollment")]
    RemoteGrant(#[source] crate::config_client::RuntimeRouteError),
    #[error("the enrollment decision did not commit")]
    Decide(#[source] Box<dyn std::error::Error + Send + Sync>),
}

/// The authority one non-approval enrollment decision (deny or revoke) is
/// decided with.
pub struct EnrollmentStanding<'a> {
    /// The deciding actor's own access: a User's signed client or an Agent's
    /// managed identity. ACP decides whether it administers this Node.
    pub decider: &'a ConfigAccess,
    /// The runtime's identity, which owns the enrollment.
    pub node: &'a dyn NodeIdentity,
}

/// The authority one approval is decided with.
pub struct EnrollmentApproval<'a> {
    /// The approving actor's own access: a User's signed client or an Agent's
    /// managed identity. ACP decides whether it may grant the level.
    pub approver: &'a ConfigAccess,
    /// The runtime principal that records the receipt.
    pub runtime: &'a ConfigAccess,
    /// The access the node permissions are issued with, as the NAC owner
    /// (`Identity.NodeProvisioning.nacOwner`): the runtime principal in
    /// process, whose NAC changes are issued as the owner, or the owning
    /// User's own signed client.
    pub nac_owner: &'a ConfigAccess,
    /// The runtime's identity, which signed the offer and owns the enrollment.
    pub node: &'a dyn NodeIdentity,
    /// The signed pending request, as the runtime's enrollment projection reports it.
    pub request: &'a EnrollmentRequestRecord,
    /// What the approver admits the member as.
    pub level: &'a EnrollmentLevel,
    /// Approval lease in seconds, validated against protocol bounds before any
    /// authority is granted when supplied.
    pub lease_seconds: Option<u64>,
    /// Managed pairing binds the approval to this Node and candidate.
    pub expected: Option<(&'a str, &'a str)>,
}

/// One enrollment approval for every surface (Lean
/// `Identity.EnrollmentGrant.approval`): validate the lease, verify the signed
/// request, grant its level as the approver, then run `decide`, the runtime's
/// Node-signed approval. ACP refusing the approver's grant approves nothing.
/// If `decide` fails because the request was concurrently denied, any live
/// grant recorded for this request is withdrawn so a denied request never
/// retains authority.
pub async fn approve_enrollment<T, E, D, F>(
    approval: EnrollmentApproval<'_>,
    decide: D,
) -> Result<(EnrollmentGrantOutcome, T), EnrollmentApprovalError>
where
    D: FnOnce() -> F,
    F: Future<Output = Result<T, E>>,
    E: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    if let Some(lease_seconds) = approval.lease_seconds {
        validate_approval_lease_seconds(lease_seconds).map_err(EnrollmentApprovalError::Record)?;
    }
    let granted = grant_as_approver(&approval).await;
    match (ApprovalStep::after_grant(granted.is_ok()), granted) {
        (ApprovalStep::Approve, Ok(outcome)) => match decide().await {
            Ok(decided) => Ok((outcome, decided)),
            Err(error) => {
                let approve = error.into();
                match compensate_if_denied(&approval).await {
                    Ok(()) => Err(EnrollmentApprovalError::Approve(approve)),
                    Err(compensation) => Err(EnrollmentApprovalError::ApproveCompensationFailed {
                        approve,
                        compensation: Box::new(compensation),
                    }),
                }
            }
        },
        (_, Err(refused)) => Err(refused),
        (ApprovalStep::Refuse, Ok(_)) => Err(EnrollmentApprovalError::Unapprovable(
            "its grant committed but the approval step refused it",
        )),
    }
}

/// If `decide` failed after a concurrent denial committed, withdraw any live
/// grant recorded for `approval.request.request_id` under `ClientAccessGuard`
/// so no denied request retains a receipt or permissions. Any read or
/// withdrawal failure is surfaced to the caller rather than silently ignored.
async fn compensate_if_denied(
    approval: &EnrollmentApproval<'_>,
) -> Result<(), EnrollmentGrantError> {
    let _guard = super::lock_client_access_gate_for_access(approval.runtime).await;
    let runtime_did = principal(approval.runtime)?;
    let request_id = approval.request.request_id.as_str();
    let denied = approval
        .runtime
        .transact_readonly("enrollment_approval.check_denied", |txn| {
            let runtime_did = &runtime_did;
            Box::pin(request_is_denied_in_txn(txn, runtime_did, request_id))
        })
        .await?;
    if !denied {
        return Ok(());
    }
    let node_doc_id = read_node_doc_id(approval.approver, approval.node.did())
        .await
        .map_err(|error| match error {
            EnrollmentApprovalError::NodeRead(source) => EnrollmentGrantError::Read(source),
            other => EnrollmentGrantError::MalformedReceipt(other.to_string()),
        })?;
    let receipts =
        load_enrollment_grant_receipts(approval.runtime, &approval.request.candidate_did).await?;
    let Some(withdrawal) = EnrollmentGrantWithdrawal::plan(request_id, &receipts)? else {
        return Ok(());
    };
    #[cfg(feature = "embedded-node")]
    let bound = if let Some(node) = approval.runtime.local_node() {
        super::enrollment_gate::on_node(node, approval.approver).await?
    } else {
        approval.approver.clone()
    };
    #[cfg(not(feature = "embedded-node"))]
    let bound = approval.approver.clone();
    withdrawal
        .withdraw_as(&bound, approval.runtime, approval.nac_owner, &node_doc_id)
        .await
}

/// One enrollment denial or revocation handler for every surface (Lean
/// `Identity.EnrollmentGrant.nonApprovalDecision`): verify that the decider
/// administers this Node through native document ACP, then run `decide`, the
/// runtime's Node-signed denial or revocation. ACP refusing the decider's
/// standing decides nothing.
pub async fn decide_enrollment<T, E, D, F>(
    standing: EnrollmentStanding<'_>,
    decide: D,
) -> Result<T, EnrollmentApprovalError>
where
    D: FnOnce() -> F,
    F: Future<Output = Result<T, E>>,
    E: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let checked = verify_node_administrator_standing(&standing).await;
    match (DecisionStep::after_standing(checked.is_ok()), checked) {
        (DecisionStep::Decide, Ok(())) => decide()
            .await
            .map_err(|error| EnrollmentApprovalError::Decide(error.into())),
        (_, Err(refused)) => Err(refused),
        (DecisionStep::Refuse, Ok(())) => Err(EnrollmentApprovalError::Unapprovable(
            "its standing check succeeded but the decision step refused it",
        )),
    }
}

/// Verify through native document ACP that `standing.decider` manages the
/// Node's `administrator` relation (Lean
/// `Identity.EnrollmentGrant.administrationStandingAdmitted`): the Node owner
/// and any Node `administrator` pass; `runtime_reader` and an unrelated actor
/// are refused by ACP.
pub async fn verify_node_administrator_standing(
    standing: &EnrollmentStanding<'_>,
) -> Result<(), EnrollmentApprovalError> {
    let node_doc_id = read_node_doc_id(standing.decider, standing.node.did()).await?;
    let probe = identity::Did::new(standing.node.did())
        .map_err(|_| EnrollmentApprovalError::Unapprovable("node DID is invalid"))?;
    standing
        .decider
        .observe_actor_relationship("Node", &node_doc_id, NODE_ADMINISTRATOR_RELATION, &probe)
        .await
        .map_err(EnrollmentApprovalError::Standing)?;
    Ok(())
}

async fn read_node_doc_id(
    actor: &ConfigAccess,
    node_did: &str,
) -> Result<String, EnrollmentApprovalError> {
    let rendered = {
        use gents_protocol::document_query::{fields::node as fields, Filter, Query, Selection};
        Query::select(Selection::doc_id())
            .filter(Filter::eq(fields::NODE_DID, node_did))
            .render()
    };
    let response = actor
        .read(&rendered)
        .await
        .map_err(EnrollmentApprovalError::NodeRead)?;
    let rows = gents_protocol::graphql::graphql_rows_from_response(&response, "Node");
    let [node] = rows.as_slice() else {
        return Err(EnrollmentApprovalError::NodeCount(rows.len()));
    };
    node["_docID"]
        .as_str()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .ok_or(EnrollmentApprovalError::NodeCount(0))
}

/// The grant half of [`approve_enrollment`], which `gents p2p enrollment
/// grant` also runs to finish a grant whose approval did not commit.
pub async fn grant_as_approver(
    approval: &EnrollmentApproval<'_>,
) -> Result<EnrollmentGrantOutcome, EnrollmentApprovalError> {
    verify_pending_client_request(approval).await?;
    let request = approval.request;
    if let (
        ConfigAccess::Graphql(endpoint),
        ConfigAccess::Graphql(_),
        EnrollmentLevel::Participant { agents },
    ) = (approval.approver, approval.runtime, approval.level)
    {
        if approval.runtime.actor_did().as_deref() != Some(approval.node.did()) {
            return Err(EnrollmentApprovalError::Level(
                EnrollmentLevelError::SnapshotRequired,
            ));
        }
        use gents_protocol::operations::p2p::{
            ParticipantGrantRequest, ParticipantGrantResponse, PARTICIPANT_GRANT_PATH,
        };
        let response: ParticipantGrantResponse = crate::config_client::post_runtime_json(
            endpoint,
            PARTICIPANT_GRANT_PATH,
            &ParticipantGrantRequest {
                node_did: approval.node.did().to_owned(),
                request_id: request.request_id.clone(),
                candidate_did: request.candidate_did.clone(),
                agents: agents.clone(),
            },
            64 * 1024,
        )
        .await
        .map_err(EnrollmentApprovalError::RemoteGrant)?;
        let recorded = response
            .recorded
            .iter()
            .map(|name| super::EnrollmentGrantTuple::parse(name))
            .collect::<Option<Vec<_>>>()
            .ok_or(EnrollmentApprovalError::Unapprovable(
                "invalid grant response",
            ))?;
        return Ok(EnrollmentGrantOutcome {
            recorded,
            reissued: response.reissued,
        });
    }
    let candidate = identity::Did::new(&request.candidate_did)
        .map_err(|_| EnrollmentApprovalError::Unapprovable("candidate DID is invalid"))?;
    let standing = EnrollmentStanding {
        decider: approval.approver,
        node: approval.node,
    };
    verify_node_administrator_standing(&standing).await?;
    let node_doc_id = read_node_doc_id(approval.approver, approval.node.did()).await?;
    #[cfg(feature = "embedded-node")]
    let bound = if let Some(node) = approval.runtime.local_node() {
        super::enrollment_gate::on_node(node, approval.approver)
            .await
            .map_err(EnrollmentApprovalError::Grant)?
    } else {
        approval.approver.clone()
    };
    #[cfg(not(feature = "embedded-node"))]
    let bound = approval.approver.clone();
    // On retries with no named Agents, resolve from the live receipt's
    // `requested` Agent list rather than a newly shifted shareable set.
    let retry_level;
    let effective_level = match approval.level {
        EnrollmentLevel::Participant { agents } if agents.is_empty() => {
            let receipts = load_enrollment_grant_receipts(approval.runtime, candidate.as_str())
                .await
                .map_err(EnrollmentApprovalError::Grant)?;
            retry_level = receipts
                .iter()
                .find(|receipt| receipt.request_id == request.request_id && !receipt.withdrawn)
                .map(EnrollmentGrantReceipt::level);
            match &retry_level {
                Some(level @ EnrollmentLevel::Participant { agents }) if !agents.is_empty() => {
                    level
                }
                _ => approval.level,
            }
        }
        other => other,
    };
    let want = resolve_level_with_reader(
        approval.runtime,
        &bound,
        approval.node.did(),
        &node_doc_id,
        effective_level,
    )
    .await
    .map_err(EnrollmentApprovalError::Level)?;
    grant_enrollment_authority(
        &bound,
        approval.runtime,
        approval.nac_owner,
        &node_doc_id,
        &request.request_id,
        &candidate,
        &want,
    )
    .await
    .map_err(EnrollmentApprovalError::Grant)
}

/// The runtime's own offer, a candidate signature over it, a current request
/// for this runtime, and the client profile, before any authority is granted.
pub async fn verify_pending_client_request(
    approval: &EnrollmentApproval<'_>,
) -> Result<(), EnrollmentApprovalError> {
    let (node, request) = (approval.node, approval.request);
    let offer = decode_offer(&request.offer_token).map_err(EnrollmentApprovalError::Record)?;
    request
        .validate_against_offer(&offer)
        .map_err(EnrollmentApprovalError::Record)?;
    let refuse = |reason| Err(EnrollmentApprovalError::Unapprovable(reason));
    if offer.admin_did != node.did() {
        return refuse("its offer has a different administrator");
    }
    if request.owner_node_did != node.did() {
        return refuse("it belongs to another runtime");
    }
    if request.profile != "client" {
        return refuse("only a client enrollment is granted access");
    }
    if let Some((node_did, client_did)) = approval.expected {
        if node.did() != node_did
            || request.owner_node_did != node_did
            || request.candidate_did != client_did
        {
            return refuse("it does not match the selected Node and desktop User");
        }
    }
    if !node
        .verify(&offer.admin_did, &offer.signing_payload(), &offer.admin_sig)
        .await
        .map_err(EnrollmentApprovalError::Verify)?
    {
        return refuse("its offer signature is invalid");
    }
    if !node
        .verify(
            &request.candidate_did,
            &request.signing_payload(),
            &request.candidate_sig,
        )
        .await
        .map_err(EnrollmentApprovalError::Verify)?
    {
        return refuse("its candidate signature is invalid");
    }
    let now = chrono::Utc::now();
    let current = chrono::DateTime::parse_from_rfc3339(&request.issued_at)
        .ok()
        .zip(chrono::DateTime::parse_from_rfc3339(&request.expires_at).ok())
        .is_some_and(|(issued, expires)| issued <= now && now <= expires);
    if !current {
        return refuse("it is not current");
    }
    Ok(())
}
