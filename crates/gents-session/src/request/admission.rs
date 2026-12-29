//! Final, fresh `AgentRequest` authority check. Watcher delivery, replication,
//! queue residence, and caller-authored lineage are not authority.

#[cfg(feature = "embedded-node")]
use std::sync::Arc;

use anyhow::{Context, Result};
#[cfg(feature = "embedded-node")]
use chrono::Utc;
#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;
#[cfg(feature = "embedded-node")]
use gents_protocol::request_admission::RequestPurpose;
use gents_protocol::request_admission::{
    project_agent_request_admission_disposition, validate_signing_fields,
    AgentRequestAdmissionDisposition, AgentRequestAdmissionKind, AgentRequestAdmissionObservation,
    AgentRequestAdmissionRecord, RuntimeInternalSourceKind, SIGNED_REQUEST_FIELDS,
};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::row::{AgentRequest, AgentRequestRow};
#[cfg(feature = "embedded-node")]
use serde::Deserialize;

use gents_store::graphql::escape_graphql_string;
#[cfg(feature = "embedded-node")]
use gents_store::identity::request_receipt::verify_auxiliary_request_shape;
use gents_store::identity::request_receipt::{row_admission, row_signing_fields};
#[cfg(feature = "embedded-node")]
use gents_store::identity::EnrollmentAuthorizationLookup;
use gents_store::identity::NodeIdentity;

#[derive(Debug)]
pub enum AgentRequestAdmissionError {
    Denied(anyhow::Error),
    Unavailable(anyhow::Error),
}

impl AgentRequestAdmissionError {
    pub(crate) fn denied(error: impl Into<anyhow::Error>) -> Self {
        Self::Denied(error.into())
    }

    pub(crate) fn unavailable(error: impl Into<anyhow::Error>) -> Self {
        Self::Unavailable(error.into())
    }

    pub const fn is_denied(&self) -> bool {
        matches!(self, Self::Denied(_))
    }
}

impl std::fmt::Display for AgentRequestAdmissionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Denied(error) | Self::Unavailable(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for AgentRequestAdmissionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Denied(error) | Self::Unavailable(error) => error.source(),
        }
    }
}

pub(crate) type AdmissionResult<T> = std::result::Result<T, AgentRequestAdmissionError>;

pub fn final_claim_admission_disposition(
    observation_available: bool,
    observation: AgentRequestAdmissionObservation,
) -> AgentRequestAdmissionDisposition {
    project_agent_request_admission_disposition(observation_available, observation)
}

fn base_admission_observation(
    kind: AgentRequestAdmissionKind,
    runtime_source_kind: RuntimeInternalSourceKind,
) -> AgentRequestAdmissionObservation {
    AgentRequestAdmissionObservation {
        kind,
        signature_valid: false,
        signed_fields_match: false,
        branch_fields_exact: false,
        pending_deadline_absent: false,
        signer_matches_requester: false,
        requester_matches_target: false,
        signer_matches_target: false,
        signer_matches_issuer: false,
        requester_matches_session_scope: false,
        current_approval: false,
        exact_generation: false,
        authorization_fresh: false,
        runtime_evidence_present: false,
        runtime_source_kind,
        target_runtime_attestation_valid: false,
        source_binding_current: false,
        trigger_config_document_binding_current: false,
        source_document_binding_current: false,
        target_policy_allows: false,
        native_create_authorized: false,
        hop_within_bound: false,
    }
}

fn require_admitted_observation(
    observation: AgentRequestAdmissionObservation,
    denied: Option<anyhow::Error>,
) -> AdmissionResult<()> {
    match final_claim_admission_disposition(true, observation) {
        AgentRequestAdmissionDisposition::Admit => Ok(()),
        AgentRequestAdmissionDisposition::Deny => Err(AgentRequestAdmissionError::denied(
            denied.unwrap_or_else(|| anyhow::anyhow!(admission_denial_reason(&observation))),
        )),
        AgentRequestAdmissionDisposition::Retry => Err(AgentRequestAdmissionError::unavailable(
            anyhow::anyhow!("AgentRequest admission observation is unavailable"),
        )),
    }
}

fn admission_denial_reason(observation: &AgentRequestAdmissionObservation) -> &'static str {
    if !observation.pending_deadline_absent {
        "pending AgentRequest carries a caller-authored execution deadline"
    } else if !observation.signed_fields_match {
        "fresh durable AgentRequest does not match the queued request"
    } else if !observation.branch_fields_exact {
        "AgentRequest admission branch fields are invalid"
    } else if !observation.signature_valid {
        "AgentRequest admission signature is invalid"
    } else if !observation.hop_within_bound {
        "AgentRequest causal hop exceeds the target node's max_request_hop"
    } else {
        "fresh AgentRequest admission evidence was denied"
    }
}

fn deny_if(condition: bool, message: &'static str) -> AdmissionResult<()> {
    if condition {
        Ok(())
    } else {
        Err(AgentRequestAdmissionError::denied(anyhow::anyhow!(message)))
    }
}

#[cfg(feature = "embedded-node")]
pub async fn verify_fresh_local_self_request(
    node: &Arc<EmbeddedNode>,
    identity: &dyn NodeIdentity,
    request: &AgentRequest,
    target_agent_did: &str,
    operator_tool_root: Option<&std::path::Path>,
) -> AdmissionResult<AgentRequest> {
    let row = load_signed_request_as(node, &request.doc_id, target_agent_did).await?;
    deny_if(
        row.purpose == Some(RequestPurpose::Normal),
        "local-self claim cannot authorize auxiliary request purpose",
    )?;
    let admission = row_admission(&row).map_err(AgentRequestAdmissionError::denied)?;
    if admission.kind == AgentRequestAdmissionKind::Client
        && admission.signer_did != target_agent_did
    {
        return Err(AgentRequestAdmissionError::unavailable(anyhow::anyhow!(
            "atomic requester authorization at agent execution is unavailable"
        )));
    }
    let signing_fields = row_signing_fields(&row).map_err(AgentRequestAdmissionError::denied)?;
    let verified = identity
        .verify(
            &admission.signer_did,
            &admission.signing_payload(&signing_fields),
            &admission.signature,
        )
        .await
        .context("verify local-self AgentRequest signature")
        .map_err(AgentRequestAdmissionError::denied)?;
    let mut observation =
        base_admission_observation(admission.kind, RuntimeInternalSourceKind::LocalControl);
    observation.signature_valid = verified;
    observation.signed_fields_match = row.request_id == request.request_id
        && row.purpose == Some(request.purpose)
        && row.node_did.as_deref() == Some(request.node_did.as_str())
        && row.agent_did.as_deref() == Some(target_agent_did)
        && validate_signing_fields(&signing_fields).is_ok();
    observation.branch_fields_exact =
        admission.validate_canonical_fields().is_ok() && admission.validate_branch_fields().is_ok();
    observation.pending_deadline_absent = row.deadline.is_none();
    observation.signer_matches_requester =
        row.requester_did.as_deref() == Some(admission.signer_did.as_str());
    observation.requester_matches_target = row.requester_did.as_deref() == row.agent_did.as_deref();
    if admission.kind == AgentRequestAdmissionKind::Client {
        observation.requester_matches_session_scope =
            client_requester_scope_matches(node, &row).await?;
    }
    observation.hop_within_bound = request_hop_admitted(node, &row).await?;
    require_admitted_observation(observation, None)?;
    verify_request_input(
        node,
        &row,
        &admission,
        (identity.did() == target_agent_did).then_some(identity),
        operator_tool_root,
    )
    .await?;
    row_into_agent_request(row, &request.doc_id).map_err(AgentRequestAdmissionError::denied)
}

#[cfg(feature = "embedded-node")]
async fn client_requester_scope_matches(
    node: &Arc<EmbeddedNode>,
    row: &AgentRequestRow,
) -> AdmissionResult<bool> {
    let session_scope = crate::session::load_session_requester_scope(
        node,
        required_row_string(row.node_did.as_deref(), "node_did")?,
        required_row_string(row.session_id.as_deref(), "session_id")?,
        required_row_string(row.agent_did.as_deref(), "agent_did")?,
    )
    .await
    .map_err(AgentRequestAdmissionError::unavailable)?;
    Ok(session_scope.is_some() && row.requester_did.as_deref() == session_scope.as_deref())
}

pub async fn sign_agent_request_create(
    identity: &dyn NodeIdentity,
    request: &mut gents_protocol::request_admission::AgentRequestCreate,
) -> Result<()> {
    validate_signing_fields(&request.signing_fields())?;
    if request.admission.kind == AgentRequestAdmissionKind::Client {
        anyhow::ensure!(
            request
                .session_doc_id
                .as_deref()
                .is_some_and(|id| !id.is_empty())
                && request
                    .agent_doc_id
                    .as_deref()
                    .is_some_and(|id| !id.is_empty()),
            "client request requires signed physical session and agent identities"
        );
    }
    request.admission.validate_canonical_fields()?;
    anyhow::ensure!(
        request.admission.signer_did == identity.did(),
        "request admission signer does not match authoring identity"
    );
    request.admission.signature.clear();
    request.admission.signature = identity
        .sign(&request.signing_payload())
        .await
        .context("sign AgentRequest admission")?;
    request
        .admission
        .validate_branch_fields()
        .map_err(anyhow::Error::msg)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    test,
    derive(serde::Deserialize, serde::Serialize),
    serde(rename_all = "snake_case")
)]
pub enum PendingRejectionOutcome {
    Terminalized,
    NotMatched,
}

impl PendingRejectionOutcome {
    pub(super) fn confirmed(updated: bool) -> Self {
        if updated {
            Self::Terminalized
        } else {
            Self::NotMatched
        }
    }

    pub(super) fn report(self) -> bool {
        matches!(self, Self::Terminalized)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PendingRejectionError {
    #[error("invalid selected agent identity: {0}")]
    InvalidAgent(#[source] anyhow::Error),
    #[error("pending request rejection failed: {0}")]
    Transaction(#[source] anyhow::Error),
    #[error(transparent)]
    Transition(#[from] gents_protocol::request_lifecycle::RequestTransitionError),
}

#[cfg(feature = "embedded-node")]
pub async fn terminalize_pending_request_rejection(
    node: &Arc<EmbeddedNode>,
    doc_id: &str,
    node_did: &str,
    agent_did: &str,
    agent_identity: &dyn gents_store::identity::NodeIdentity,
    reason: &str,
    operation: &'static str,
) -> std::result::Result<PendingRejectionOutcome, PendingRejectionError> {
    if node.node_identity_did() != Some(node_did) || agent_did == node_did {
        return Err(PendingRejectionError::InvalidAgent(anyhow::anyhow!(
            "pending rejection requires the local runtime's distinct managed Agent"
        )));
    }
    let actor = identity::Did::new(agent_did)
        .map_err(|error| PendingRejectionError::InvalidAgent(error.into()))?;
    let access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        actor,
        agent_identity,
    )
    .map_err(|error| PendingRejectionError::InvalidAgent(error.into()))?;
    let escaped_agent = escape_graphql_string(agent_did);
    let owner = node_did.to_owned();
    let now = Utc::now().to_rfc3339();
    let escaped_doc_id = escape_graphql_string(doc_id);
    let node_did = escape_graphql_string(node_did);
    let failure_reason = escape_graphql_string(reason);
    let terminalized_at = escape_graphql_string(&now);
    let transition = RequestLifecycleState::Pending.transition_to(RequestLifecycleState::Failed)?;
    let mutation = format!(
        r#"mutation($terminal_output: JSON) {{
            update_AgentRequest(
                docID: "{escaped_doc_id}", filter: {{
                    _docID: {{ _eq: "{escaped_doc_id}" }},
                    node_did: {{ _eq: "{node_did}" }},
                    agent_did: {{ _eq: "{escaped_agent}" }},
                    lifecycle_state: {{ _eq: "{pending}" }}
                }},
                input: {{
                    lifecycle_state: "{failed}",
                    failure_reason: "{failure_reason}",
                    terminalized_at: "{terminalized_at}",
                    terminal_redrive_attempts: 0,
                    terminal_output: $terminal_output
                }}
            ) {{ _docID request_id purpose node_did requester_did agent_did session_id session_doc_id agent_doc_id content
                 input execution_origin created_at caused_by_parent_request_doc_id
                 workspace_id workspace_owner_node_did }}
        }}"#,
        pending = transition.from().as_str(),
        failed = transition.to().as_str()
    );
    let mutation = &mutation;
    access.transact_idempotent(
        gents_store::config_client::IdempotentTransactionRetry::Standard,
        operation,
        |txn| {
            let owner = &owner;
            let now = &now;
            Box::pin(async move {
                use crate::request::lifecycle::pending_settlement::{
                    settle_pending_in_txn, PendingDisposition,
                };
                match settle_pending_in_txn(txn, doc_id, owner, Some(agent_did), now).await? {
                    None => return Ok(PendingRejectionOutcome::NotMatched),
                    Some(PendingDisposition::Expired) => {
                        return Ok(PendingRejectionOutcome::Terminalized)
                    }
                    Some(PendingDisposition::Open) => {}
                }
                let response = txn
                    .execute_with_variables(
                        mutation,
                        &serde_json::json!({
                            "terminal_output": gents_protocol::output::TerminalOutput::NoMessage
                        }),
                    )
                    .await?;
                let rows = gents_store::graphql::mutation_documents(&response, "update_AgentRequest")?
                    .context("pending rejection mutation omitted its result")?;
                anyhow::ensure!(rows.len() <= 1, "pending rejection updated multiple requests");
                for row in rows {
                    crate::request::workspace_binding::release_terminal_writer_binding(txn, row).await?;
                    if let Some(request_id) = row["request_id"].as_str() {
                        crate::request::hooks::points::request_terminal(
                            txn, owner, doc_id, request_id, transition.to(), reason, now,
                        )
                        .await?;
                    }
                    match serde_json::from_value::<AgentRequestRow>(row.clone())
                        .map_err(anyhow::Error::from)
                        .and_then(|row| {
                            gents_protocol::row::AgentRequest::try_from(row)
                                .map_err(anyhow::Error::from)
                        })
                    {
                        Ok(request) => {
                            crate::request::lifecycle::materialize::project_refused_request_session_in_txn(
                                txn, &request, now,
                            )
                            .await?;
                        }
                        Err(error) => {
                            tracing::warn!(
                                target: crate::session::REFUSAL_PROJECTION_EVENT_TARGET,
                                request_id = row["request_id"].as_str().unwrap_or(""),
                                error = %error,
                                "refused row skipped session projection: decode failed"
                            );
                        }
                    }
                }
                Ok::<_, anyhow::Error>(PendingRejectionOutcome::confirmed(!rows.is_empty()))
            })
        },
    )
    .await
    .map_err(PendingRejectionError::Transaction)
}

pub async fn sign_agent_request_create_as_registered_target(
    request: &mut gents_protocol::request_admission::AgentRequestCreate,
) -> Result<()> {
    let identity = gents_store::identity::RegisteredIdentity::from_registered_did(
        request.agent_did.clone(),
        None,
    )
    .context("load registered target agent identity for AgentRequest authoring")?;
    sign_agent_request_create(&identity, request).await
}

/// Immutable signed admission retained until the native claim transaction.
#[derive(Debug, Clone)]
#[cfg(feature = "embedded-node")]
pub struct ClientClaimAdmission {
    row: AgentRequestRow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClientClaimAuthorization {
    Allowed,
    Denied,
    Unavailable,
}

#[cfg(feature = "embedded-node")]
impl ClientClaimAdmission {
    #[cfg(test)]
    pub(crate) fn alter_signed_content_for_test(&mut self) {
        self.row.content = Some("altered verified input".into());
    }

    /// Fence relationship readiness and rebind cross-actor native permissions
    /// to the claim transaction.
    pub(crate) async fn authorize_in_txn(
        &self,
        txn: &gents_store::config_client::ConfigApplyTxn<'_>,
        request: &AgentRequest,
    ) -> Result<ClientClaimAuthorization> {
        use gents_protocol::document_query::{
            fields::{
                agent as agent_fields, agent_request as request_fields,
                agent_session as session_fields,
            },
            Filter, Query, Selection,
        };
        use ClientClaimAuthorization::{Allowed, Denied, Unavailable};
        let rendered = Query::select(
            Selection::owned(SIGNED_REQUEST_FIELDS).field(request_fields::RELATIONSHIPS_PENDING),
        )
        .filter(Filter::eq(request_fields::DOC_ID, &request.doc_id))
        .limit(2)
        .render();
        let response = txn.run(&rendered).await?;
        let rows = response["data"]["AgentRequest"]
            .as_array()
            .context("claim admission query omitted rows")?;
        if rows.len() != 1 {
            return Ok(Unavailable);
        }
        if rows[0]["relationships_pending"].as_bool() != Some(false) {
            return Ok(Unavailable);
        }
        let row: AgentRequestRow = serde_json::from_value(rows[0].clone())?;
        let retained = row_admission(&self.row)?;
        let Some(session_doc) = self.row.session_doc_id.as_deref() else {
            return Ok(Unavailable);
        };
        let Some(agent_doc) = self.row.agent_doc_id.as_deref() else {
            return Ok(Unavailable);
        };
        let rendered =
            Query::select(Selection::doc_id().field(session_fields::RELATIONSHIPS_PENDING))
                .filter(Filter::eq(session_fields::DOC_ID, session_doc))
                .limit(2)
                .render();
        let response = txn.run(&rendered).await?;
        let Some(sessions) = response["data"]["AgentSession"].as_array() else {
            return Ok(Unavailable);
        };
        if !matches!(sessions.as_slice(), [row] if row["_docID"].as_str() == Some(session_doc)
            && row["relationships_pending"].as_bool() == Some(false))
        {
            return Ok(Unavailable);
        }
        let current = row_admission(&row);
        let bound = current.as_ref().is_ok_and(|current| {
            current.kind == AgentRequestAdmissionKind::Client
                && current.signer_did == retained.signer_did
                && current.signature == retained.signature
                && row_signing_fields(&row)
                    .ok()
                    .zip(row_signing_fields(&self.row).ok())
                    .is_some_and(|(live, signed)| {
                        current.signing_payload(&live) == retained.signing_payload(&signed)
                    })
                && row.doc_id.is_some()
                && row.doc_id == self.row.doc_id
                && row.doc_id.as_deref() == Some(request.doc_id.as_str())
                && row.request_id == request.request_id
                && row.node_did.as_deref() == Some(request.node_did.as_str())
                && row.session_id.as_deref() == Some(request.session_id.as_str())
                && row.agent_did.as_deref() == Some(request.agent_did.as_str())
        });
        if retained.signer_did == request.agent_did {
            let unrestricted = row
                .input
                .as_ref()
                .is_some_and(|input| input.unrestricted_run);
            return Ok(if bound && !unrestricted {
                Allowed
            } else {
                Denied
            });
        }
        let owners = txn
            .document_owners("AgentRequest", std::slice::from_ref(&request.doc_id))
            .await?;
        let Some(owner) = owners.first().and_then(|entry| entry.owner.as_ref()) else {
            return Ok(Unavailable);
        };
        let owner_matches = owners.len() == 1 && owner.as_str() == retained.signer_did;
        let Some(session) =
            gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
                txn,
                &request.node_did,
                &request.session_id,
            )
            .await?
        else {
            return Ok(Unavailable);
        };
        if session.doc_id != session_doc {
            return Ok(Denied);
        }
        let session_matches = session.session.agent_did == request.agent_did
            && session.session.requester_did == request.requester_did;
        let rendered = Query::select(
            Selection::doc_id()
                .field(agent_fields::NODE_DID)
                .field(agent_fields::AGENT_DID)
                .field(agent_fields::ENABLED),
        )
        .filter(Filter::eq(agent_fields::DOC_ID, agent_doc))
        .limit(2)
        .render();
        let target = txn.run(&rendered).await?;
        let agents = target["data"]["Agent"]
            .as_array()
            .context("claim agent query omitted rows")?;
        if agents.len() != 1 {
            return Ok(Unavailable);
        }
        let agent_matches = agents[0]["_docID"].as_str() == Some(agent_doc)
            && agents[0]["node_did"].as_str() == Some(request.node_did.as_str())
            && agents[0]["agent_did"].as_str() == Some(request.agent_did.as_str())
            && agents[0]["enabled"].as_bool() != Some(false);
        let subject = identity::Did::new(&retained.signer_did)?;
        let named = |permission: &str| defra_node::DocumentAccessMode::Named {
            permission: permission.to_owned(),
            node_permission: acp::nac::NodePermission::DocumentUpdate,
        };
        let session_permission = txn
            .actor_holds_document_permission(
                &subject,
                "AgentSession",
                &[session_doc.to_owned()],
                named("update"),
            )
            .await?;
        let reply_permission = match request.requester_did.as_deref() {
            Some(requester) if requester != retained.signer_did => {
                let requester_did = identity::Did::new(requester)?;
                txn.actor_holds_document_permission(
                    &subject,
                    "AgentSession",
                    &[session_doc.to_owned()],
                    named("reply"),
                )
                .await?
                    && txn
                        .actor_holds_document_permission(
                            &requester_did,
                            "Agent",
                            &[agent_doc.to_owned()],
                            named("invoke"),
                        )
                        .await?
            }
            _ => false,
        };
        let agent_permission = txn
            .actor_holds_document_permission(
                &subject,
                "Agent",
                &[agent_doc.to_owned()],
                named("invoke"),
            )
            .await?;
        if !bound
            || !owner_matches
            || !session_matches
            || !agent_matches
            || !((session_permission && agent_permission) || reply_permission)
        {
            return Ok(Denied);
        }
        if row
            .input
            .as_ref()
            .is_some_and(|input| input.unrestricted_run)
        {
            let admin_permission = txn
                .actor_holds_document_permission(
                    &subject,
                    "Agent",
                    &[agent_doc.to_owned()],
                    named("session_admin"),
                )
                .await?;
            let has_admin_standing = admin_permission
                && row.requester_did.as_deref() == Some(retained.signer_did.as_str());
            if !unrestricted_run_admitted(true, true, true, has_admin_standing) {
                return Ok(Denied);
            }
        }
        Ok(Allowed)
    }
}

#[derive(Clone)]
#[cfg(feature = "embedded-node")]
pub struct AgentRequestAdmissionVerifier {
    node: Arc<EmbeddedNode>,
    identity: Arc<dyn NodeIdentity>,
    enrollment: Arc<dyn EnrollmentAuthorizationLookup>,
    operator_tool_root: Option<std::path::PathBuf>,
}

#[cfg(feature = "embedded-node")]
impl AgentRequestAdmissionVerifier {
    pub fn new(
        node: Arc<EmbeddedNode>,
        identity: Arc<dyn NodeIdentity>,
        enrollment: Arc<dyn EnrollmentAuthorizationLookup>,
    ) -> Self {
        Self {
            node,
            identity,
            enrollment,
            operator_tool_root: None,
        }
    }

    /// The operator tool root that bounds the workspace and working directory
    /// a request may name.
    pub fn with_operator_tool_root(mut self, root: Option<std::path::PathBuf>) -> Self {
        self.operator_tool_root = root;
        self
    }

    pub async fn verify_fresh(
        &self,
        request: &AgentRequest,
        target_agent_did: &str,
    ) -> AdmissionResult<AgentRequest> {
        self.verify_fresh_with_observation(request, target_agent_did, None, false, None)
            .await
            .map(|(request, _)| request)
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub async fn verify_fresh_for_claim(
        &self,
        request: &AgentRequest,
        target_agent_did: &str,
    ) -> AdmissionResult<(AgentRequest, Option<ClientClaimAdmission>)> {
        self.verify_fresh_with_observation(request, target_agent_did, None, true, None)
            .await
    }

    pub async fn verify_fresh_for_claim_with_identity(
        &self,
        request: &AgentRequest,
        agent_identity: &dyn NodeIdentity,
    ) -> AdmissionResult<(AgentRequest, Option<ClientClaimAdmission>)> {
        self.verify_fresh_with_observation(
            request,
            agent_identity.did(),
            None,
            true,
            Some(agent_identity),
        )
        .await
    }

    pub async fn verify_folded_for_claim(
        &self,
        document: &str,
        agent_identity: &dyn NodeIdentity,
    ) -> AdmissionResult<(AgentRequest, Option<ClientClaimAdmission>)> {
        let row = load_signed_request_as(&self.node, document, agent_identity.did()).await?;
        let request = AgentRequest::try_from(row).map_err(AgentRequestAdmissionError::denied)?;
        self.verify_fresh_for_claim_with_identity(&request, agent_identity)
            .await
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub async fn verify_fresh_for_claim_at(
        &self,
        request: &AgentRequest,
        agent_identity: &dyn NodeIdentity,
        observed_at: chrono::DateTime<Utc>,
    ) -> AdmissionResult<(AgentRequest, Option<ClientClaimAdmission>)> {
        self.verify_fresh_with_observation(
            request,
            agent_identity.did(),
            Some(observed_at),
            true,
            Some(agent_identity),
        )
        .await
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub async fn verify_fresh_at(
        &self,
        request: &AgentRequest,
        target_agent_did: &str,
        observed_at: chrono::DateTime<Utc>,
    ) -> AdmissionResult<AgentRequest> {
        self.verify_fresh_with_observation(
            request,
            target_agent_did,
            Some(observed_at),
            false,
            None,
        )
        .await
        .map(|(request, _)| request)
    }

    async fn verify_fresh_with_observation(
        &self,
        request: &AgentRequest,
        target_agent_did: &str,
        test_observed_at: Option<chrono::DateTime<Utc>>,
        allow_cross_actor_client_claim: bool,
        agent_identity: Option<&dyn NodeIdentity>,
    ) -> AdmissionResult<(AgentRequest, Option<ClientClaimAdmission>)> {
        let row = load_signed_request_as(&self.node, &request.doc_id, target_agent_did).await?;
        let admission = row_admission(&row).map_err(AgentRequestAdmissionError::denied)?;
        let signing_fields =
            row_signing_fields(&row).map_err(AgentRequestAdmissionError::denied)?;
        let payload = admission.signing_payload(&signing_fields);
        let signature_valid = self
            .identity
            .verify(&admission.signer_did, &payload, &admission.signature)
            .await
            .context("verify AgentRequest admission signature")
            .map_err(AgentRequestAdmissionError::denied)?;
        let runtime_source_kind = admission
            .runtime_source_kind
            .unwrap_or(RuntimeInternalSourceKind::LocalControl);
        let mut observation = base_admission_observation(admission.kind, runtime_source_kind);
        observation.signature_valid = signature_valid;
        observation.signed_fields_match = row.request_id == request.request_id
            && row.purpose == Some(request.purpose)
            && row.node_did.as_deref() == Some(request.node_did.as_str())
            && row.agent_did.as_deref() == Some(target_agent_did)
            && validate_signing_fields(&signing_fields).is_ok();
        observation.branch_fields_exact = admission.validate_canonical_fields().is_ok()
            && admission.validate_branch_fields().is_ok();
        // The existing admission projection accepts the owner-installed deadline
        // only after reconstructing its exact, immutable claim version.
        observation.pending_deadline_absent =
            if row.lifecycle_state == Some(RequestLifecycleState::WaitingForBackend) {
                let actor = identity::Did::new(target_agent_did)
                    .map_err(AgentRequestAdmissionError::denied)?;
                let access =
                    gents_store::config_client::ConfigAccess::local_as(self.node.clone(), actor);
                verify_resumed_claim_version(&access, &row).await?
            } else {
                row.deadline.is_none()
            };
        observation.hop_within_bound = request_hop_admitted(self.node.as_ref(), &row).await?;
        if !observation.signature_valid
            || !observation.signed_fields_match
            || !observation.branch_fields_exact
            || !observation.pending_deadline_absent
            || !observation.hop_within_bound
        {
            require_admitted_observation(observation, None)?;
            unreachable!("negative common admission evidence cannot be admitted");
        }
        if row.purpose.is_some_and(RequestPurpose::is_auxiliary) {
            verify_auxiliary_request_shape(&row, &admission)
                .map_err(AgentRequestAdmissionError::denied)?;
        }
        // A default RequestInput is persisted as an absent field, so an absent
        // input is the canonical empty input, not a session creation.
        let local_agent_message = admission.kind == AgentRequestAdmissionKind::Client
            && row.caused_by_parent_tool_call_doc_id.is_some()
            && row
                .input
                .as_ref()
                .is_none_or(|input| input.session_creation.is_none());
        let mut denied = None;
        if admission.kind == AgentRequestAdmissionKind::Peer
            || (matches!(
                admission.kind,
                AgentRequestAdmissionKind::Client
                    | AgentRequestAdmissionKind::Enrollment
                    | AgentRequestAdmissionKind::LocalSelf
            ) && row.agent_did.as_deref() != Some(admission.signer_did.as_str())
                && !(allow_cross_actor_client_claim
                    && admission.kind == AgentRequestAdmissionKind::Client
                    && row.purpose == Some(RequestPurpose::Normal)
                    && client_claim_queue_candidate(row.input.as_ref(), local_agent_message)))
        {
            return Err(AgentRequestAdmissionError::unavailable(anyhow::anyhow!(
                "atomic requester authorization at agent execution is unavailable"
            )));
        }
        match admission.kind {
            AgentRequestAdmissionKind::Client => {
                observation.requester_matches_session_scope =
                    client_requester_scope_matches(&self.node, &row).await?;
                if local_agent_message {
                    let source = crate::session::origin::verified_agent_source(
                        &gents_store::config_client::ConfigAccess::local_as(
                            self.node.clone(),
                            identity::Did::new(admission.signer_did.clone())
                                .map_err(AgentRequestAdmissionError::denied)?,
                        ),
                        &row,
                    )
                    .await
                    .map_err(AgentRequestAdmissionError::unavailable)?;
                    if !source.is_some_and(|source| {
                        Some(source.node_did.as_str()) == row.node_did.as_deref()
                    }) {
                        return Err(AgentRequestAdmissionError::unavailable(anyhow::anyhow!(
                            "local agent-message source is unavailable"
                        )));
                    }
                }
            }
            AgentRequestAdmissionKind::LocalSelf => {
                observation.signer_matches_requester =
                    row.requester_did.as_deref() == Some(admission.signer_did.as_str());
                observation.requester_matches_target =
                    row.requester_did.as_deref() == row.agent_did.as_deref();
                if observation.signer_matches_requester && !observation.requester_matches_target {
                    observation.source_binding_current =
                        crate::session::origin::verified_agent_source(
                            &gents_store::config_client::ConfigAccess::local_as(
                                self.node.clone(),
                                identity::Did::new(admission.signer_did.clone())
                                    .map_err(AgentRequestAdmissionError::denied)?,
                            ),
                            &row,
                        )
                        .await
                        .map_err(AgentRequestAdmissionError::unavailable)?
                        .is_some_and(|source| {
                            Some(source.node_did.as_str()) == row.node_did.as_deref()
                        });
                }
            }
            AgentRequestAdmissionKind::Peer => {
                observation.signer_matches_requester =
                    row.requester_did.as_deref() == Some(admission.signer_did.as_str());
                observation.requester_matches_target =
                    row.requester_did.as_deref() == row.agent_did.as_deref();
            }
            AgentRequestAdmissionKind::Enrollment => {
                let requester = row
                    .requester_did
                    .as_deref()
                    .filter(|did| !did.trim().is_empty());
                observation.signer_matches_requester = requester == Some(&admission.signer_did);
                if !observation.signer_matches_requester {
                    denied = Some(anyhow::anyhow!("enrollment signer is not requester"));
                }
                if let Some(requester) = requester {
                    let current = self
                        .enrollment
                        .fresh_member_authorization(requester)
                        .await
                        .context("fresh enrollment request admission projection")
                        .map_err(AgentRequestAdmissionError::unavailable)?;
                    if let Some(current) = current {
                        let observed_at = test_observed_at.unwrap_or_else(Utc::now);
                        observation.current_approval =
                            row.node_did.as_deref() == Some(current.owner_node.as_str());
                        observation.exact_generation = admission.enrollment_request_id.as_deref()
                            == Some(current.request_id.as_str())
                            && admission.enrollment_request_digest.as_deref()
                                == Some(current.request_digest.as_str())
                            && admission.enrollment_admin_did.as_deref()
                                == Some(current.admin_did.as_str())
                            && admission.enrollment_authorization_sequence
                                == Some(current.authorization_sequence)
                            && admission.enrollment_authorization_expires_at.as_deref()
                                == Some(current.authorization_expires_at.as_str());
                        match chrono::DateTime::parse_from_rfc3339(
                            &current.authorization_expires_at,
                        ) {
                            Ok(expires) => observation.authorization_fresh = observed_at < expires,
                            Err(error) => {
                                denied = Some(
                                    anyhow::Error::new(error)
                                        .context("parse enrollment request authorization expiry"),
                                );
                            }
                        }
                        if !observation.current_approval {
                            denied = Some(anyhow::anyhow!("enrollment target agent mismatch"));
                        } else if !observation.exact_generation {
                            denied = Some(anyhow::anyhow!(
                                "request carries a stale or mixed enrollment generation"
                            ));
                        } else if !observation.authorization_fresh && denied.is_none() {
                            denied =
                                Some(anyhow::anyhow!("enrollment authorization lease expired"));
                        }
                    } else if denied.is_none() {
                        denied = Some(anyhow::anyhow!(
                            "requester has no current enrollment authorization"
                        ));
                    }
                } else if denied.is_none() {
                    denied = Some(anyhow::anyhow!("enrollment request has no requester DID"));
                }
            }
            AgentRequestAdmissionKind::RuntimeInternal => {
                let issuer = admission.runtime_issuer_did.as_deref();
                let source = admission.runtime_source_request_id.as_deref();
                observation.runtime_evidence_present =
                    issuer.is_some() && source.is_some() && admission.runtime_source_kind.is_some();
                observation.signer_matches_issuer = issuer == Some(&admission.signer_did);
                observation.signer_matches_target =
                    row.agent_did.as_deref() == Some(admission.signer_did.as_str());
                observation.requester_matches_target =
                    row.requester_did.as_deref() == row.agent_did.as_deref();
                observation.target_runtime_attestation_valid = issuer == row.agent_did.as_deref();
                let target = required_row_string(row.node_did.as_deref(), "node_did")?;
                let session_scope = if row.purpose.is_some_and(RequestPurpose::is_auxiliary) {
                    None
                } else {
                    crate::session::load_session_requester_scope(
                        &self.node,
                        target,
                        required_row_string(row.session_id.as_deref(), "session_id")?,
                        required_row_string(row.agent_did.as_deref(), "agent_did")?,
                    )
                    .await
                    .map_err(AgentRequestAdmissionError::unavailable)?
                };
                observation.requester_matches_session_scope = row.requester_did.as_deref()
                    == Some(
                        session_scope
                            .as_deref()
                            .unwrap_or(required_row_string(row.agent_did.as_deref(), "agent_did")?),
                    );
                if !observation.runtime_evidence_present
                    || !observation.signer_matches_issuer
                    || !observation.signer_matches_target
                    || !observation.requester_matches_session_scope
                    || !observation.target_runtime_attestation_valid
                {
                    require_admitted_observation(observation, None)?;
                    unreachable!("invalid runtime attestation cannot be admitted");
                }
                if let (Some(source), Some(source_kind)) = (source, admission.runtime_source_kind) {
                    match verify_runtime_source_binding(
                        self.node.clone(),
                        &row,
                        row.purpose
                            .context("AgentRequest is missing purpose")
                            .map_err(AgentRequestAdmissionError::denied)?,
                        source,
                        source_kind,
                        target_agent_did,
                    )
                    .await
                    {
                        Ok(()) => {
                            observation.source_binding_current = true;
                            match source_kind {
                                RuntimeInternalSourceKind::LocalControl => {
                                    observation.source_document_binding_current = true;
                                }
                                RuntimeInternalSourceKind::AutomatedTrigger => {
                                    observation.trigger_config_document_binding_current = true;
                                    observation.target_policy_allows = true;
                                }
                            }
                        }
                        Err(AgentRequestAdmissionError::Denied(error)) => denied = Some(error),
                        Err(error @ AgentRequestAdmissionError::Unavailable(_)) => {
                            return Err(error);
                        }
                    }
                }
            }
        }
        require_admitted_observation(observation, denied)?;
        verify_request_input(
            &self.node,
            &row,
            &admission,
            agent_identity,
            self.operator_tool_root.as_deref(),
        )
        .await?;
        let client_claim = (allow_cross_actor_client_claim
            && admission.kind == AgentRequestAdmissionKind::Client)
            .then(|| ClientClaimAdmission { row: row.clone() });
        let request = row_into_agent_request(row, &request.doc_id)
            .map_err(AgentRequestAdmissionError::denied)?;
        Ok((request, client_claim))
    }
}

fn client_claim_queue_candidate(
    input: Option<&gents_protocol::request_input::RequestInput>,
    local_agent_message: bool,
) -> bool {
    use gents_protocol::request_input::QueueSource;
    input.is_none_or(|input| {
        input.queue.as_ref().is_none_or(|queue| {
            queue.source == QueueSource::User
                || (local_agent_message && queue.source == QueueSource::Steering)
                || (queue.source == QueueSource::Goal && input.goal_continuation.is_some())
        })
    })
}

/// Lean `Enrollment.unrestrictedRunAdmitted`.
pub fn unrestricted_run_admitted(
    requested: bool,
    is_direct_client: bool,
    targets_default_agent: bool,
    has_admin_standing: bool,
) -> bool {
    !requested || (is_direct_client && targets_default_agent && has_admin_standing)
}

#[cfg(feature = "embedded-node")]
async fn verify_request_input(
    node: &Arc<EmbeddedNode>,
    row: &AgentRequestRow,
    admission: &AgentRequestAdmissionRecord,
    agent_identity: Option<&dyn NodeIdentity>,
    operator_tool_root: Option<&std::path::Path>,
) -> AdmissionResult<()> {
    use gents_protocol::request_input::QueueSource;
    let input = row.input.as_ref().unwrap_or(&DEFAULT_REQUEST_INPUT);
    if row.purpose.is_some_and(RequestPurpose::is_auxiliary) {
        return deny_if(
            input == &*DEFAULT_REQUEST_INPUT,
            "auxiliary request cannot carry ordinary request input",
        );
    }
    validate_authored_content(input)?;
    // Zero turns admits no dispatch, so refuse the request rather than claim a
    // run that cannot make its first call. The owner's refusal does not depend
    // on the ceiling, so any positive ceiling answers the only question
    // admission asks: does this request admit even one dispatch?
    if input.max_turns.is_some_and(|turns| {
        gents_inference::resolved::request_turn_budget(
            Some(turns),
            None,
            gents_inference::resolved::ResolvedMaxTurns {
                value: 1,
                provenance: gents_inference::resolved::MaxTurnsProvenance::Default,
            },
        )
        .is_err()
    }) {
        return deny_if(false, "requested max_turns must be positive");
    }
    if input.write_within == Some(0) {
        return deny_if(false, "requested write_within must be positive");
    }
    let owner = required_row_string(row.node_did.as_deref(), "node_did")?;
    let agent = required_row_string(row.agent_did.as_deref(), "agent_did")?;
    if input.unrestricted_run {
        let is_direct_client = admission.kind == AgentRequestAdmissionKind::Client
            && row.purpose == Some(RequestPurpose::Normal)
            && row.requester_did.as_deref() == Some(admission.signer_did.as_str())
            && row.caused_by_parent_request_doc_id.is_none()
            && row.caused_by_parent_tool_call_doc_id.is_none()
            && row.caused_by_trigger_doc_id.is_none()
            && input.session_creation.is_none()
            && input.goal_continuation.is_none()
            && input.started_by.is_none()
            && input
                .queue
                .as_ref()
                .is_none_or(|queue| queue.source == QueueSource::User)
            && row.agent_did.as_deref() != Some(admission.signer_did.as_str());
        let default_agent = gents_documents::load_default_agent_did(node, owner)
            .await
            .map_err(AgentRequestAdmissionError::unavailable)?;
        let targets_default_agent = default_agent.as_deref() == Some(agent);
        deny_if(
            unrestricted_run_admitted(
                input.unrestricted_run,
                is_direct_client,
                targets_default_agent,
                true,
            ),
            "unrestricted run requires a direct client request to the default agent",
        )?;
    }
    let (context, tools, _) = load_request_context(node, owner, agent).await?;
    let skills = context
        .as_ref()
        .map(|context| context.skill_ids.as_slice())
        .unwrap_or_default();
    validate_authored_skills(input, skills)?;
    let request =
        AgentRequest::try_from(row.clone()).map_err(AgentRequestAdmissionError::denied)?;
    let artifact_requested = tools
        .as_ref()
        .and_then(|tools| tools.host.as_ref())
        .and_then(|host| host.bash.as_ref())
        .and_then(|bash| bash.execution_mode)
        == Some(gents_loop::tool_policy::CommandExecutionMode::ArtifactWrite);
    if let Some(agent_identity) = agent_identity {
        crate::workspace::validate_request_workspace_input_with_identity(
            node,
            agent_identity,
            &request,
            artifact_requested,
            operator_tool_root,
        )
        .await
        .map_err(AgentRequestAdmissionError::denied)?;
    } else if request
        .workspace_id
        .as_deref()
        .is_some_and(|id| !id.trim().is_empty())
    {
        return Err(AgentRequestAdmissionError::unavailable(anyhow::anyhow!(
            "workspace admission requires the selected held Agent"
        )));
    } else {
        crate::workspace::validate_unbound_request_workspace_input(
            &request,
            artifact_requested,
            operator_tool_root,
        )
        .map_err(AgentRequestAdmissionError::denied)?;
    }
    let runtime_control = admission.kind == AgentRequestAdmissionKind::RuntimeInternal
        && admission.runtime_source_kind == Some(RuntimeInternalSourceKind::LocalControl);
    let client_goal =
        admission.kind == AgentRequestAdmissionKind::Client && input.goal_continuation.is_some();
    if let Some(queue) = &input.queue {
        let session_message_steering = queue.source == QueueSource::Steering
            && row.caused_by_parent_request_doc_id.is_some()
            && row.caused_by_parent_tool_call_doc_id.is_some();
        deny_if(
            queue.source == QueueSource::User
                || runtime_control
                || session_message_steering
                || (client_goal && queue.source == QueueSource::Goal),
            "runtime queue source requires authenticated local-control issuance",
        )?;
        if queue.position.is_some() {
            let actor = identity::Did::new(agent).map_err(AgentRequestAdmissionError::denied)?;
            gents_store::config_client::ConfigAccess::transact_local_readonly(
                node,
                Some(actor),
                "admission.queue_position",
                |txn| {
                    Box::pin(async move {
                        crate::request::lifecycle::queue::validate_position(txn, row).await
                    })
                },
            )
            .await
            .map_err(|error| match error.refusal() {
                Ok(invalid) => AgentRequestAdmissionError::denied(invalid),
                Err(other) => AgentRequestAdmissionError::unavailable(other),
            })?;
        }
    }
    if input.goal_continuation.is_some()
        || input
            .queue
            .as_ref()
            .is_some_and(|queue| queue.source == QueueSource::Goal)
    {
        deny_if(
            (runtime_control || client_goal) && input.goal_continuation.is_some(),
            "goal continuation requires authenticated original issuance facts",
        )?;
    }
    crate::request::hooks::points::request_admit_verify(node, row, agent).await
}

pub(crate) fn validate_authored_content(
    input: &gents_protocol::request_input::RequestInput,
) -> AdmissionResult<()> {
    deny_if(
        input
            .captured_context
            .iter()
            .all(|context| context.is_well_formed()),
        "captured context requires an ordered UTF-16 range and a positive buffer version when present",
    )?;
    input
        .validate_attachments()
        .map_err(AgentRequestAdmissionError::denied)
}

pub(crate) fn validate_authored_skills(
    input: &gents_protocol::request_input::RequestInput,
    skills: &[String],
) -> AdmissionResult<()> {
    deny_if(
        input
            .selected_skill_ids
            .iter()
            .all(|id| skills.contains(id)),
        "request activates a skill outside its context allowlist",
    )
}

#[cfg(feature = "embedded-node")]
async fn request_hop_admitted(node: &EmbeddedNode, row: &AgentRequestRow) -> AdmissionResult<bool> {
    let hop = row.request_hop.unwrap_or(0);
    let Ok(hop) = u32::try_from(hop) else {
        return Ok(false);
    };
    if hop == 0 {
        return Ok(true);
    }
    let target = required_row_string(row.node_did.as_deref(), "node_did")?;
    let max_request_hop = max_request_hop(node, target)
        .await
        .map_err(AgentRequestAdmissionError::unavailable)?;
    Ok(max_request_hop.admit(hop).unwrap_or(false))
}

#[cfg(feature = "embedded-node")]
pub async fn max_request_hop(
    node: &EmbeddedNode,
    node_did: &str,
) -> anyhow::Result<gents_protocol::request_lifecycle::RequestHopCapObservation> {
    Ok(
        gents_protocol::request_lifecycle::RequestHopCapObservation::of(
            gents_documents::load_node(node, node_did)
                .await?
                .map(|node_doc| node_doc.max_request_hop),
        ),
    )
}

fn request_workspace(row: &AgentRequestRow) -> crate::request::lifecycle::WorkspaceLineage {
    crate::request::lifecycle::WorkspaceLineage {
        workspace_id: row.workspace_id.clone(),
        workspace_owner_node_did: row.workspace_owner_node_did.clone(),
        workspace_authority: row.workspace_authority.clone(),
        workspace_seal_hash: row.workspace_seal_hash.clone(),
    }
}

#[cfg(feature = "embedded-node")]
async fn verify_runtime_source_binding(
    node: Arc<EmbeddedNode>,
    row: &AgentRequestRow,
    purpose: RequestPurpose,
    source: &str,
    source_kind: RuntimeInternalSourceKind,
    target_agent_did: &str,
) -> AdmissionResult<()> {
    match source_kind {
        RuntimeInternalSourceKind::LocalControl => {
            deny_if(
                row.caused_by_parent_request_id.as_deref() == Some(source)
                    && row.caused_by_parent_tool_call_id.is_none()
                    && row.caused_by_parent_tool_call_doc_id.is_none(),
                "local-control runtime source branch is mixed or incoherent",
            )?;
            let parent_doc_id =
                row.caused_by_parent_request_doc_id
                    .as_deref()
                    .ok_or_else(|| {
                        AgentRequestAdmissionError::denied(anyhow::anyhow!(
                            "local-control parent document binding is absent"
                        ))
                    })?;
            let parent = load_exact_parent_request(&node, parent_doc_id, target_agent_did).await?;
            deny_if(
                parent.request_id == source && parent.node_did == row.node_did,
                "local-control parent document does not exactly own the source",
            )?;
            if purpose.is_auxiliary() {
                return deny_if(
                    parent.session_id == row.session_id
                        && parent.agent_did.as_deref() == Some(target_agent_did),
                    "auxiliary request parent does not match its session and agent",
                );
            }
            deny_if(
                parent.session_id == row.session_id
                    && parent
                        .requester_did
                        .as_deref()
                        .or(parent.agent_did.as_deref())
                        == row.requester_did.as_deref(),
                "local-control parent is outside its session or requester scope",
            )?;
            request_workspace(row)
                .validate_source(&request_workspace(&parent), true)
                .map_err(AgentRequestAdmissionError::denied)
        }
        RuntimeInternalSourceKind::AutomatedTrigger => {
            deny_if(
                row.caused_by_trigger_id.as_deref() == Some(source)
                    && matches!(
                        row.caused_by_trigger_kind.as_deref(),
                        Some("event" | "schedule")
                    ),
                "automated-trigger runtime source branch is mixed or incoherent",
            )?;
            verify_automated_trigger_source(
                &node,
                row.caused_by_trigger_kind.as_deref().unwrap_or_default(),
                source,
                row.caused_by_trigger_doc_id.as_deref(),
                target_agent_did,
                required_row_string(row.node_did.as_deref(), "node_did")?,
            )
            .await
        }
    }
}

#[cfg(feature = "embedded-node")]
pub(crate) async fn load_exact_parent_request(
    node: &Arc<EmbeddedNode>,
    source_doc_id: &str,
    actor: &str,
) -> AdmissionResult<AgentRequestRow> {
    let row = load_signed_request_as(node, source_doc_id, actor).await?;
    deny_if(
        row.doc_id.as_deref() == Some(source_doc_id),
        "runtime source parent physical document binding changed",
    )?;
    Ok(row)
}

#[cfg(feature = "embedded-node")]
pub async fn load_request_context(
    node: &Arc<EmbeddedNode>,
    node_did: &str,
    agent_did: &str,
) -> AdmissionResult<(
    Option<gents_documents::AgentContext>,
    Option<gents_documents::Tools>,
    Vec<gents_documents::AgentTargetDocument>,
)> {
    use gents_store::config_client::ConfigAccess;
    let owner = node_did.to_owned();
    let agent_did = agent_did.to_owned();
    let actor =
        ::identity::Did::new(&agent_did).map_err(AgentRequestAdmissionError::unavailable)?;
    ConfigAccess::transact_local_readonly(
        node,
        Some(actor),
        "request_admission.context",
        move |txn| {
            let owner = owner.clone();
            let agent_did = agent_did.clone();
            Box::pin(async move { load_request_context_in_txn(txn, &owner, &agent_did).await })
        },
    )
    .await
    .map_err(classify_context_error)
}

pub(crate) fn classify_context_error(error: anyhow::Error) -> AgentRequestAdmissionError {
    match error.downcast::<AgentRequestAdmissionError>() {
        Ok(error) => error,
        Err(error) => AgentRequestAdmissionError::unavailable(error),
    }
}

/// [`load_request_context`] inside `txn`; a refusal is an
/// [`AgentRequestAdmissionError`] in the returned error.
pub async fn load_request_context_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    owner: &str,
    agent_did: &str,
) -> anyhow::Result<(
    Option<gents_documents::AgentContext>,
    Option<gents_documents::Tools>,
    Vec<gents_documents::AgentTargetDocument>,
)> {
    use gents_documents::read_desired_state_document_in_txn as read;
    use gents_documents::{Agent, AgentContext, AgentTargetDocument, Tools};
    use gents_store::collection::Collection;
    let agent: Agent = serde_json::from_value(
        read(txn, Collection::Agent, owner, agent_did)
            .await?
            .ok_or_else(|| {
                AgentRequestAdmissionError::denied(anyhow::anyhow!("request agent is missing"))
            })?,
    )?;
    deny_if(agent.enabled, "request agent is disabled")?;
    let Some(context_id) = agent.context_id else {
        return Ok((None, None, Vec::new()));
    };
    let context: AgentContext = serde_json::from_value(
        read(txn, Collection::AgentContext, owner, &context_id)
            .await?
            .ok_or_else(|| {
                AgentRequestAdmissionError::denied(anyhow::anyhow!("request context is missing"))
            })?,
    )?;
    let tools: Option<Tools> = match context.tools_id.as_deref() {
        None => None,
        Some(id) => Some(serde_json::from_value(
            read(txn, Collection::Tools, owner, id)
                .await?
                .ok_or_else(|| {
                    AgentRequestAdmissionError::denied(anyhow::anyhow!("request tools are missing"))
                })?,
        )?),
    };
    let mut targets = Vec::<AgentTargetDocument>::new();
    if let Some(agents) = tools.as_ref().and_then(|tools| tools.agents.as_ref()) {
        for id in &agents.target_ids {
            targets.push(serde_json::from_value(
                read(txn, Collection::AgentTarget, owner, id)
                    .await?
                    .ok_or_else(|| {
                        AgentRequestAdmissionError::denied(anyhow::anyhow!(
                            "request agent target is missing"
                        ))
                    })?,
            )?);
        }
    }
    Ok((Some(context), tools, targets))
}

#[cfg(feature = "embedded-node")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TriggerSourceObservation {
    Event,
    ScheduleRecurring,
    ScheduleOnce,
    ScheduleMissing,
}

#[cfg(feature = "embedded-node")]
fn automated_trigger_available(
    enabled: bool,
    source: TriggerSourceObservation,
    next_run_at_cleared: bool,
    last_status: gents_documents::TriggerRuntimeStatus,
) -> bool {
    enabled
        || (source == TriggerSourceObservation::ScheduleOnce
            && next_run_at_cleared
            && matches!(
                last_status,
                gents_documents::TriggerRuntimeStatus::Fired
                    | gents_documents::TriggerRuntimeStatus::Duplicate
            ))
}

#[cfg(feature = "embedded-node")]
async fn observe_automated_trigger_source(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    tenant_id: &str,
    source: &gents_documents::TriggerSource,
    enabled: bool,
) -> AdmissionResult<TriggerSourceObservation> {
    #[derive(Deserialize)]
    struct ScheduleRow {
        cadence: gents_documents::ScheduleCadence,
    }
    use gents_protocol::document_query::{
        fields::schedule as schedule_fields, Filter, Query, Selection,
    };
    match source {
        gents_documents::TriggerSource::Event { .. } => Ok(TriggerSourceObservation::Event),
        gents_documents::TriggerSource::Schedule { schedule_id } if !enabled => {
            let schedule_tenant_filter = if tenant_id.is_empty() {
                Filter::any([
                    Filter::eq(schedule_fields::TENANT_ID, ""),
                    Filter::is_null(schedule_fields::TENANT_ID),
                ])
            } else {
                Filter::eq(schedule_fields::TENANT_ID, tenant_id)
            };
            let schedule_query = Query::select(
                Selection::doc_id()
                    .field(schedule_fields::TENANT_ID)
                    .field(schedule_fields::CADENCE),
            )
            .filter(Filter::eq(schedule_fields::SCHEDULE_ID, schedule_id))
            .filter(Filter::eq(schedule_fields::NODE_DID, node_did))
            .filter(schedule_tenant_filter)
            .render();
            let schedules: Vec<ScheduleRow> = access
                .run_configuration(node_did, &schedule_query, &["Schedule"])
                .await
                .map_err(AgentRequestAdmissionError::unavailable)
                .and_then(|response| {
                    serde_json::from_value(response["data"]["Schedule"].clone())
                        .map_err(AgentRequestAdmissionError::denied)
                })?;
            Ok(match schedules.as_slice() {
                [schedule] => match schedule.cadence {
                    gents_documents::ScheduleCadence::Once { .. } => {
                        TriggerSourceObservation::ScheduleOnce
                    }
                    gents_documents::ScheduleCadence::Interval { .. }
                    | gents_documents::ScheduleCadence::Cron { .. } => {
                        TriggerSourceObservation::ScheduleRecurring
                    }
                },
                _ => TriggerSourceObservation::ScheduleMissing,
            })
        }
        gents_documents::TriggerSource::Schedule { .. } => {
            Ok(TriggerSourceObservation::ScheduleRecurring)
        }
    }
}

#[cfg(feature = "embedded-node")]
async fn verify_automated_trigger_source(
    node: &Arc<EmbeddedNode>,
    kind: &str,
    trigger_id: &str,
    trigger_doc_id: Option<&str>,
    target_agent_did: &str,
    node_did: &str,
) -> AdmissionResult<()> {
    #[derive(Deserialize)]
    struct TriggerRow {
        trigger_id: String,
        #[serde(default)]
        tenant_id: Option<String>,
        node_did: String,
        task_id: String,
        source: gents_documents::TriggerSource,
        enabled: bool,
        #[serde(default)]
        next_run_at: Option<String>,
        #[serde(default)]
        last_status: Option<String>,
    }
    #[derive(Deserialize)]
    struct TaskRow {
        agent_did: String,
        enabled: bool,
    }
    use gents_protocol::document_query::{
        fields::{task as task_fields, trigger as trigger_fields},
        Filter, Query, Selection,
    };
    let doc = required_row_string(trigger_doc_id, "trigger document ID")?;
    let access = gents_store::config_client::ConfigAccess::local_as_served_node(node)
        .map_err(AgentRequestAdmissionError::unavailable)?;
    let trigger_query = Query::select(
        Selection::doc_id()
            .field(trigger_fields::TRIGGER_ID)
            .field(trigger_fields::TENANT_ID)
            .field(trigger_fields::NODE_DID)
            .field(trigger_fields::TASK_ID)
            .field(trigger_fields::SOURCE)
            .field(trigger_fields::ENABLED)
            .field(trigger_fields::NEXT_RUN_AT)
            .field(trigger_fields::LAST_STATUS),
    )
    .filter(Filter::eq(trigger_fields::DOC_ID, doc))
    .limit(1)
    .render();
    let triggers: Vec<TriggerRow> = access
        .run_configuration(node_did, &trigger_query, &["Trigger"])
        .await
        .map_err(AgentRequestAdmissionError::unavailable)
        .and_then(|response| {
            serde_json::from_value(response["data"]["Trigger"].clone())
                .map_err(AgentRequestAdmissionError::denied)
        })?;
    deny_if(
        triggers.len() == 1,
        "runtime trigger no longer exists; it was removed before this fire ran",
    )?;
    let trigger = &triggers[0];
    let tenant_id = trigger.tenant_id.as_deref().unwrap_or("");
    let identity_matches = trigger.trigger_id == trigger_id
        && trigger.node_did == node_did
        && matches!(
            (&trigger.source, kind),
            (gents_documents::TriggerSource::Event { .. }, "event")
                | (gents_documents::TriggerSource::Schedule { .. }, "schedule")
        );
    let source_observation = observe_automated_trigger_source(
        &access,
        node_did,
        tenant_id,
        &trigger.source,
        trigger.enabled,
    )
    .await?;
    let available = automated_trigger_available(
        trigger.enabled,
        source_observation,
        trigger
            .next_run_at
            .as_deref()
            .is_none_or(|value| value.trim().is_empty()),
        gents_documents::TriggerRuntimeStatus::from_wire(trigger.last_status.as_deref()),
    );
    deny_if(
        identity_matches && available,
        "runtime trigger physical source, node, kind, or availability changed",
    )?;
    let task_tenant_filter = if tenant_id.is_empty() {
        Filter::any([
            Filter::eq(task_fields::TENANT_ID, ""),
            Filter::is_null(task_fields::TENANT_ID),
        ])
    } else {
        Filter::eq(task_fields::TENANT_ID, tenant_id)
    };
    let task_query = Query::select(
        Selection::doc_id()
            .field(task_fields::TENANT_ID)
            .field(task_fields::COMMAND)
            .field(task_fields::HOOKS)
            .field(task_fields::AGENT_DID)
            .field(task_fields::ENABLED),
    )
    .filter(Filter::eq(task_fields::TASK_ID, &trigger.task_id))
    .filter(Filter::eq(task_fields::NODE_DID, node_did))
    .filter(task_tenant_filter)
    .render();
    let tasks: Vec<TaskRow> = access
        .run_configuration(node_did, &task_query, &["Task"])
        .await
        .map_err(AgentRequestAdmissionError::unavailable)
        .and_then(|response| {
            serde_json::from_value(response["data"]["Task"].clone())
                .map_err(AgentRequestAdmissionError::denied)
        })?;
    deny_if(
        tasks.len() == 1 && tasks[0].enabled && tasks[0].agent_did == target_agent_did,
        "runtime trigger task is missing, disabled, ambiguous, or targets another agent",
    )
}

static DEFAULT_REQUEST_INPUT: std::sync::LazyLock<gents_protocol::request_input::RequestInput> =
    std::sync::LazyLock::new(Default::default);

pub fn row_into_agent_request(row: AgentRequestRow, expected_doc_id: &str) -> Result<AgentRequest> {
    anyhow::ensure!(
        row.doc_id.as_deref() == Some(expected_doc_id),
        "fresh AgentRequest document binding changed before admission"
    );
    Ok(AgentRequest::try_from(row)?)
}

pub(crate) fn required_row_string<'a>(
    value: Option<&'a str>,
    field: &str,
) -> AdmissionResult<&'a str> {
    value.ok_or_else(|| {
        AgentRequestAdmissionError::denied(anyhow::anyhow!("AgentRequest is missing {field}"))
    })
}

#[cfg(feature = "embedded-node")]
async fn load_signed_request_as(
    node: &Arc<EmbeddedNode>,
    doc_id: &str,
    actor: &str,
) -> AdmissionResult<AgentRequestRow> {
    use gents_protocol::document_query::{
        fields::agent_request as request_fields, Filter, Query, Selection,
    };
    let actor = identity::Did::new(actor).map_err(AgentRequestAdmissionError::denied)?;
    let query = Query::select(Selection::owned(SIGNED_REQUEST_FIELDS))
        .filter(Filter::eq(request_fields::DOC_ID, doc_id))
        .limit(1)
        .render();
    let response = gents_store::config_client::ConfigAccess::transact_local_readonly(
        node,
        Some(actor),
        "request.admission.read_as_agent",
        |txn| {
            let query = &query;
            Box::pin(async move { txn.run(query).await })
        },
    )
    .await
    .map_err(AgentRequestAdmissionError::unavailable)?;
    let row = response
        .pointer("/data/AgentRequest/0")
        .cloned()
        .ok_or_else(|| {
            AgentRequestAdmissionError::unavailable(anyhow::anyhow!(
                "AgentRequest is unavailable to selected agent"
            ))
        })?;
    serde_json::from_value(row).map_err(AgentRequestAdmissionError::denied)
}

#[cfg(all(test, feature = "embedded-node"))]
async fn load_signed_request(
    node: &EmbeddedNode,
    doc_id: &str,
) -> AdmissionResult<AgentRequestRow> {
    use gents_protocol::document_query::{
        fields::agent_request as request_fields, Filter, Query, Selection,
    };
    let query = Query::select(Selection::owned(SIGNED_REQUEST_FIELDS))
        .filter(Filter::eq(request_fields::DOC_ID, doc_id))
        .limit(1)
        .render();
    let response =
        gents_store::graphql::read_rendered(node, &query, "reload AgentRequest admission row")
            .await
            .map_err(AgentRequestAdmissionError::unavailable)?;
    gents_store::graphql::first_row(&response, "AgentRequest")
        .map_err(AgentRequestAdmissionError::denied)?
        .ok_or_else(|| {
            AgentRequestAdmissionError::unavailable(anyhow::anyhow!(
                "AgentRequest disappeared before admission"
            ))
        })
}

#[derive(Debug)]
struct ResumeClaimFacts {
    waiting: bool,
    version_present: bool,
    claimed: bool,
    same_identity: bool,
    same_deadline: bool,
    same_backend: bool,
}

fn resume_claim_valid(facts: &ResumeClaimFacts) -> bool {
    facts.waiting
        && facts.version_present
        && facts.claimed
        && facts.same_identity
        && facts.same_deadline
        && facts.same_backend
}

/// Reads as the Agent that parked the request: it owns both the wait record
/// and the claim version being reconstructed.
pub async fn verify_resumed_claim_version(
    access: &gents_store::config_client::ConfigAccess,
    current: &AgentRequestRow,
) -> AdmissionResult<bool> {
    let Some(doc) = current.doc_id.as_deref() else {
        return Ok(false);
    };
    let doc_gql = escape_graphql_string(doc);
    let filed = gents_protocol::session::filed_under_filter(
        current.node_did.as_deref().unwrap_or_default(),
        current.session_id.as_deref().unwrap_or_default(),
    );
    let wait = access
        .execute(&format!(r#"{{ AgentRequestBackendWait(filter: {{ request_doc_id: {{ _eq: "{doc_gql}" }}, {filed} }}, limit: 1) {{ node_did claim_cid wait_kind }} }}"#))
        .await
        .map_err(AgentRequestAdmissionError::unavailable)?;
    let Some(wait) = wait.pointer("/data/AgentRequestBackendWait/0") else {
        return Ok(false);
    };
    let wait_kind = crate::request::lifecycle::WaitKind::from_persisted(
        wait.get("wait_kind").and_then(serde_json::Value::as_str),
    );
    if wait.get("node_did").and_then(serde_json::Value::as_str) != current.node_did.as_deref() {
        return Ok(false);
    }
    let Some(cid) = wait
        .get("claim_cid")
        .and_then(serde_json::Value::as_str)
        .filter(|cid| !cid.trim().is_empty())
    else {
        return Ok(false);
    };
    let cid_gql = escape_graphql_string(cid);
    let response = access
        .execute(&format!(r#"query {{ AgentRequest(cid: ["{cid_gql}"], docID: "{doc_gql}", showDeleted: true) {{ {SIGNED_REQUEST_FIELDS} }} }}"#))
        .await
        .map_err(AgentRequestAdmissionError::unavailable)?;
    let versions: Vec<AgentRequestRow> = serde_json::from_value(
        response
            .pointer("/data/AgentRequest")
            .cloned()
            .unwrap_or_else(|| serde_json::Value::Array(Vec::new())),
    )
    .map_err(AgentRequestAdmissionError::denied)?;
    if versions.is_empty() {
        return Err(AgentRequestAdmissionError::unavailable(anyhow::anyhow!(
            "original request claim version is unavailable"
        )));
    }
    if versions.len() != 1 {
        return Ok(false);
    }
    let claimed = &versions[0];
    let current_admission = row_admission(current).map_err(AgentRequestAdmissionError::denied)?;
    let claimed_admission = row_admission(claimed).map_err(AgentRequestAdmissionError::denied)?;
    let current_fields = row_signing_fields(current).map_err(AgentRequestAdmissionError::denied)?;
    let claimed_fields = row_signing_fields(claimed).map_err(AgentRequestAdmissionError::denied)?;
    let facts = ResumeClaimFacts {
        waiting: current.lifecycle_state == Some(RequestLifecycleState::WaitingForBackend),
        version_present: claimed.doc_id.as_deref() == Some(doc),
        claimed: claimed.lifecycle_state == Some(RequestLifecycleState::Claimed)
            && claimed
                .execution_generation
                .as_deref()
                .is_some_and(|generation| !generation.trim().is_empty()),
        same_identity: current_admission.signature == claimed_admission.signature
            && current_admission.signing_payload(&current_fields)
                == claimed_admission.signing_payload(&claimed_fields)
            && current.max_total_tokens == claimed.max_total_tokens
            && current.execution_lease_secs == claimed.execution_lease_secs
            && current.background_completion_input_through_sequence
                == claimed.background_completion_input_through_sequence
            && current.background_completion_notification_keys_json
                == claimed.background_completion_notification_keys_json,
        same_deadline: current
            .deadline
            .as_deref()
            .is_some_and(|deadline| !deadline.trim().is_empty())
            && current.deadline == claimed.deadline,
        same_backend: current
            .backend_id
            .as_deref()
            .is_some_and(|backend| !backend.trim().is_empty())
            && crate::request::lifecycle::wake_backend_allowed(
                wait_kind,
                current.backend_id == claimed.backend_id,
            ),
    };
    Ok(resume_claim_valid(&facts))
}

#[cfg(test)]
#[test]
fn resumed_claim_admission_matches_the_generated_model() {
    gents_lean_vocab::families::backend_wake_resume_admission::replay(|i| {
        resume_claim_valid(&ResumeClaimFacts {
            waiting: i.waiting,
            version_present: i.version_present,
            claimed: i.claimed,
            same_identity: i.same_identity,
            same_deadline: i.same_deadline,
            same_backend: i.same_backend,
        })
    });
}

#[cfg(test)]
pub(crate) async fn load_request_for_admission_test(
    node: &EmbeddedNode,
    doc_id: &str,
) -> Result<AgentRequest> {
    let row = load_signed_request(node, doc_id)
        .await
        .map_err(anyhow::Error::from)?;
    row_into_agent_request(row, doc_id)
}

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn load_request_for_admission_test_as(
    node: &Arc<EmbeddedNode>,
    doc_id: &str,
    actor: &str,
) -> Result<AgentRequest> {
    let row = load_signed_request_as(node, doc_id, actor)
        .await
        .map_err(anyhow::Error::from)?;
    row_into_agent_request(row, doc_id)
}

#[cfg(test)]
mod title_tests;

#[cfg(test)]
mod captured_context_tests;

#[cfg(test)]
mod relationship_readiness_tests;

#[cfg(test)]
mod projection_conformance;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::AgentRequestAdmissionVerifier;
    use crate::request::lifecycle::{ExecutionOrigin, RequestIdentity};
    use gents_protocol::request_admission::{
        AgentRequestAdmissionRecord, AgentRequestCreate, RequestScope,
    };
    use gents_store::identity::{KeyIdentity, NodeIdentity};

    #[nuclei::test]
    async fn unrestricted_run_admits_only_direct_client_requests_to_the_default_agent() {
        let fixture = AdmissionFixture::new("unrestricted-run-admission").await;
        let verifier = AgentRequestAdmissionVerifier::new(
            fixture.node().clone(),
            fixture.runtime().clone(),
            gents_store::test_support::no_enrollment_authority(),
        );
        let default_did = fixture.agent().did().to_owned();
        let node_did = fixture.runtime().did().to_owned();
        let user_did = fixture.home.user.did().to_owned();

        // 1. Direct User-signed Client request targeting the default Agent -> admitted.
        let yolo_input = gents_protocol::request_input::RequestInput {
            unrestricted_run: true,
            ..Default::default()
        };
        let request = fixture
            .submit_and_load(
                &fixture.home.user_access,
                &fixture.home.user,
                RequestIdentity {
                    request_id: "yolo-client-default".into(),
                    node_did: node_did.clone(),
                    requester_did: Some(user_did.clone()),
                    agent_did: default_did.clone(),
                    session_id: "yolo-client-session".into(),
                    content: "run yolo".into(),
                    execution_origin: ExecutionOrigin::Interactive,
                    created_at: "2026-09-01T00:00:01Z".into(),
                },
                yolo_input.clone(),
            )
            .await;
        let (admitted, client_claim) = verifier
            .verify_fresh_for_claim_with_identity(&request, fixture.agent().as_ref())
            .await
            .expect("direct User Client request to default Agent with unrestricted_run must admit");
        assert!(admitted.input.unrestricted_run);
        let client_claim = client_claim.expect("direct Client request retains claim admission");
        let authz = fixture
            .home
            .agent_access
            .transact_readonly("test.unrestricted_run.owner_authz", |txn| {
                let admitted = &admitted;
                let client_claim = &client_claim;
                Box::pin(async move { client_claim.authorize_in_txn(txn, admitted).await })
            })
            .await
            .unwrap();
        assert_eq!(authz, super::ClientClaimAuthorization::Allowed);

        // 2. LocalSelf request signed by the Agent itself with unrestricted_run -> denied.
        fixture
            .ensure_agent_session("yolo-local-self-session", Some(&default_did))
            .await;
        let mut local_self = fixture.local_self_create(
            "yolo-local-self",
            "yolo-local-self-session",
            &default_did,
            Some(serde_json::json!({ "unrestricted_run": true })),
        );
        local_self.requester_did = default_did.clone();
        local_self.admission = AgentRequestAdmissionRecord::local_self(&default_did);
        super::sign_agent_request_create(fixture.agent().as_ref(), &mut local_self)
            .await
            .unwrap();
        let self_doc_id = fixture.insert_signed_request(&local_self).await;
        let self_req = fixture.load_as(&self_doc_id, &default_did).await;
        let self_err = verifier
            .verify_fresh_for_claim_with_identity(&self_req, fixture.agent().as_ref())
            .await
            .expect_err("LocalSelf request with unrestricted_run must be denied");
        assert!(self_err.is_denied(), "{self_err}");

        // 3. Direct User-signed Client request targeting a non-default sibling Agent -> denied.
        let sibling_binding = gents_store::identity::provision_agent_identity_authorized(
            fixture.node(),
            fixture.runtime().as_ref(),
            &identity::Did::new(&user_did).unwrap(),
        )
        .await
        .unwrap();
        let sibling_did = sibling_binding.agent_did.clone();
        let sibling_identity = gents_store::identity::resolve_agent_identity(
            fixture.runtime().as_ref(),
            &sibling_binding,
        )
        .unwrap();
        let sibling_doc = serde_json::json!({
            "node_did": node_did,
            "agent_did": sibling_did,
            "creation_nonce": sibling_binding.creation_nonce,
            "display_name": "Sibling",
            "inference_profile_id": format!("{default_did}:inference"),
            "enabled": true,
        });
        let plan = gents_documents::DesiredStateApplyPlan::new(vec![
            gents_documents::DesiredStateApplyDocument {
                collection: gents_store::collection::Collection::Agent,
                add: sibling_doc.clone(),
                update: sibling_doc,
            },
        ])
        .unwrap();
        fixture
            .home
            .user_access
            .transact_write("test.unrestricted_run.sibling", |txn| {
                let plan = &plan;
                Box::pin(async move {
                    gents_documents::apply_desired_state_plan(
                        txn,
                        plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                })
            })
            .await
            .unwrap();
        let sibling_req = fixture
            .submit_and_load(
                &fixture.home.user_access,
                &fixture.home.user,
                RequestIdentity {
                    request_id: "yolo-client-sibling".into(),
                    node_did: node_did.clone(),
                    requester_did: Some(user_did.clone()),
                    agent_did: sibling_did.clone(),
                    session_id: "yolo-sibling-session".into(),
                    content: "run yolo on sibling".into(),
                    execution_origin: ExecutionOrigin::Interactive,
                    created_at: "2026-09-01T00:00:02Z".into(),
                },
                yolo_input,
            )
            .await;
        let sibling_err = verifier
            .verify_fresh_for_claim_with_identity(&sibling_req, sibling_identity.as_ref())
            .await
            .expect_err("non-default sibling Agent with unrestricted_run must be denied");
        assert!(sibling_err.is_denied(), "{sibling_err}");

        // 4. A sibling Agent holding only `session_writer` (`agents.invoke`) on
        // the default Agent can invoke normal requests, but is denied at
        // claim-transaction authorization when setting `unrestricted_run: true`.
        gents_store::identity::GrantSet::AgentBaseline
            .grant(&fixture.admin, &identity::Did::new(&sibling_did).unwrap())
            .await
            .unwrap();
        let default_agent_doc = fixture
            .home
            .user_access
            .transact_readonly("test.unrestricted_run.default_doc", |txn| {
                let node_did = &node_did;
                let default_did = &default_did;
                Box::pin(async move {
                    let (doc_id, _) = gents_documents::read_desired_state_record_in_txn(
                        txn,
                        gents_store::collection::Collection::Agent,
                        node_did,
                        default_did,
                    )
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("default Agent document is missing"))?;
                    Ok::<_, anyhow::Error>(doc_id)
                })
            })
            .await
            .unwrap();
        fixture
            .home
            .user_access
            .add_actor_relationship(
                "Agent",
                &default_agent_doc,
                "session_writer",
                &identity::Did::new(&sibling_did).unwrap(),
            )
            .await
            .unwrap();
        let sibling_access = gents_store::config_client::ConfigAccess::local_managed_agent(
            fixture.node().clone(),
            identity::Did::new(&sibling_did).unwrap(),
            sibling_identity.as_ref(),
        )
        .unwrap();
        for (request_id, session_id, unrestricted_run, expected_authz) in [
            (
                "sibling-invoke-normal",
                "sibling-invoke-normal-session",
                false,
                super::ClientClaimAuthorization::Allowed,
            ),
            (
                "sibling-invoke-yolo",
                "sibling-invoke-yolo-session",
                true,
                super::ClientClaimAuthorization::Denied,
            ),
        ] {
            let req = fixture
                .submit_and_load(
                    &sibling_access,
                    sibling_identity.as_ref(),
                    RequestIdentity {
                        request_id: request_id.into(),
                        node_did: node_did.clone(),
                        requester_did: Some(sibling_did.clone()),
                        agent_did: default_did.clone(),
                        session_id: session_id.into(),
                        content: "invoke default agent".into(),
                        execution_origin: ExecutionOrigin::Interactive,
                        created_at: "2026-09-01T00:00:03Z".into(),
                    },
                    gents_protocol::request_input::RequestInput {
                        unrestricted_run,
                        ..Default::default()
                    },
                )
                .await;
            let (admitted, claim) = verifier
                .verify_fresh_for_claim_with_identity(&req, fixture.agent().as_ref())
                .await
                .unwrap();
            let claim = claim.expect("sibling Client request retains claim admission");
            let authz = fixture
                .home
                .agent_access
                .transact_readonly("test.unrestricted_run.sibling_authz", |txn| {
                    let admitted = &admitted;
                    let claim = &claim;
                    Box::pin(async move { claim.authorize_in_txn(txn, admitted).await })
                })
                .await
                .unwrap();
            assert_eq!(
                authz, expected_authz,
                "{request_id}: unrestricted_run={unrestricted_run}"
            );
        }

        // 5. Direct Client request with `started_by` and `unrestricted_run: true` -> denied.
        let sb_req = fixture
            .submit_and_load(
                &fixture.home.user_access,
                &fixture.home.user,
                RequestIdentity {
                    request_id: "yolo-client-started-by".into(),
                    node_did: node_did.clone(),
                    requester_did: Some(user_did.clone()),
                    agent_did: default_did.clone(),
                    session_id: "yolo-started-by-session".into(),
                    content: "run yolo with started_by".into(),
                    execution_origin: ExecutionOrigin::Interactive,
                    created_at: "2026-09-01T00:00:04Z".into(),
                },
                gents_protocol::request_input::RequestInput {
                    unrestricted_run: true,
                    started_by: Some(gents_protocol::session::SessionReference {
                        node_did: node_did.clone(),
                        session_id: "parent-session".into(),
                        requester_did: None,
                    }),
                    ..Default::default()
                },
            )
            .await;
        let sb_err = verifier
            .verify_fresh_for_claim_with_identity(&sb_req, fixture.agent().as_ref())
            .await
            .expect_err("started_by request with unrestricted_run must be denied");
        assert!(sb_err.is_denied(), "{sb_err}");
    }

    #[test]
    fn unrestricted_run_admission_matches_lean() {
        gents_lean_vocab::families::enrollment_unrestricted_run_admitted::replay(|case| {
            super::unrestricted_run_admitted(
                case.requested,
                case.is_direct_client,
                case.targets_default_agent,
                case.has_admin_standing,
            )
        });
    }

    #[test]
    fn generated_client_claim_queue_candidates_match_the_model() {
        gents_lean_vocab::families::request_input_contracts_claim_queue_candidate::replay(|case| {
            let input: gents_protocol::request_input::RequestInput =
                gents_lean_vocab::production_request_input(&case.input);
            gents_lean_vocab::families::request_input_contracts_claim_queue_candidate::Candidates {
                client_claim_queue_candidate: super::client_claim_queue_candidate(
                    Some(&input),
                    false,
                ),
                agent_message_claim_queue_candidate: super::client_claim_queue_candidate(
                    Some(&input),
                    true,
                ),
            }
        });
        assert!(super::client_claim_queue_candidate(None, false));
    }

    #[nuclei::test]
    async fn unconfigured_node_hop_cap_follows_the_lean_default() {
        let node_db = gents_store::test_support::TestStore::start(
            "unconfigured-node-hop-cap",
            crate::test_support::no_lifecycle_plugins(),
        )
        .await;
        let node = node_db.node.clone();
        let node_did = node_db.node_identity.did().to_string();
        gents_documents::test_support::ensure_test_node(&node, &node_did).await;
        for case in gents_lean_vocab::families::causal_hop_contracts_default_cap::cases() {
            let cap = super::max_request_hop(&node, &node_did).await.unwrap();
            assert_ne!(
                cap,
                gents_protocol::request_lifecycle::RequestHopCapObservation::Unavailable,
                "{}: the runtime reads its own Node",
                case.input.name
            );
            case.check(cap.bound().map(u64::from));
        }
        node.shutdown().await.unwrap();
    }

    #[nuclei::test]
    async fn pending_rejection_selection_matches_lean() {
        let dir = tempfile::tempdir().unwrap();
        let node_db = gents_store::test_support::TestStore::start(
            "pending-rejection-selection-matches-lean",
            crate::test_support::no_lifecycle_plugins(),
        )
        .await;
        let node = node_db.node.clone();
        let root = gents_store::test_support::held_runtime_identity(node_db.node_identity.did());
        let other_root = KeyIdentity::load_or_create(dir.path().join("other.key"), None).unwrap();
        let binding = gents_store::identity::provision_agent_identity(&root).unwrap();
        let agent = gents_store::identity::resolve_agent_identity(&root, &binding).unwrap();
        let other_binding = gents_store::identity::provision_agent_identity(&other_root).unwrap();
        let other_agent =
            gents_store::identity::resolve_agent_identity(&other_root, &other_binding).unwrap();
        gents_store::identity::GrantSet::AgentBaseline
            .grant(
                &gents_store::config_client::ConfigAccess::local_as(
                    node.clone(),
                    identity::Did::new(root.did()).unwrap(),
                ),
                &identity::Did::new(agent.did()).unwrap(),
            )
            .await
            .unwrap();
        for case in gents_lean_vocab::families::pending_rejection_selection::cases::<String>() {
            let node_did = if case.input.node_is_local {
                root.did()
            } else {
                other_root.did()
            };
            let agent_did = if case.input.agent_is_node {
                node_did
            } else {
                agent.did()
            };
            let selected: &dyn NodeIdentity = if case.input.identity_is_agent {
                agent.as_ref()
            } else {
                other_agent.as_ref()
            };
            let outcome = match super::terminalize_pending_request_rejection(
                &node,
                "missing-doc",
                node_did,
                agent_did,
                selected,
                "rejected",
                "test.pending_rejection_selection",
            )
            .await
            {
                Err(super::PendingRejectionError::InvalidAgent(_)) => "invalid_agent".to_owned(),
                Ok(super::PendingRejectionOutcome::NotMatched) => "not_matched".to_owned(),
                unexpected => panic!("unexpected pending rejection result: {unexpected:?}"),
            };
            case.check(
                gents_lean_vocab::families::pending_rejection_selection::RejectionOutput {
                    outcome,
                },
            );
        }
        node.shutdown().await.unwrap();
    }

    #[nuclei::test]
    async fn runtime_receipt_authenticates_terminal_expired_child_and_rejects_forgery() {
        let temp = tempfile::tempdir().unwrap();
        let identity = KeyIdentity::load_or_create(temp.path().join("receipt.key"), None).unwrap();
        let binding = gents_store::identity::provision_agent_identity(&identity).unwrap();
        let agent = gents_store::identity::resolve_agent_identity(&identity, &binding).unwrap();
        let node_db = gents_store::test_support::TestStore::start(
            "runtime-receipt-authenticates-terminal-e",
            crate::test_support::no_lifecycle_plugins(),
        )
        .await;
        let node = node_db.node.clone();
        let identity =
            gents_store::test_support::held_runtime_identity(node_db.node_identity.did());
        // A runtime-local-control receipt is issued and signed by the target Agent itself.
        let mut create = AgentRequestCreate::base(
            gents_protocol::request_admission::RequestPurpose::Normal,
            "receipt-child",
            RequestScope::new(
                identity.did(),
                identity.did(),
                agent.did(),
                "receipt-session",
            ),
            "original continuation",
            "scheduled",
            "2020-01-01T00:00:00Z",
            AgentRequestAdmissionRecord::runtime_local_control(agent.did(), "receipt-parent"),
        );
        create.caused_by_parent_request_id = Some("receipt-parent".into());
        create.caused_by_parent_request_doc_id = Some("receipt-parent-doc".into());
        create.valid_until = Some("2020-01-01T00:00:01Z".into());
        crate::request::admission::sign_agent_request_create(agent.as_ref(), &mut create)
            .await
            .unwrap();
        let response = node
            .execute(
                &gents_store::test_support::filed_rows(&node, &create.graphql_mutation().unwrap())
                    .await,
            )
            .await;
        assert!(!response.has_errors(), "{:?}", response.errors);
        let query = format!("{{ AgentRequest {{ {} }} }}", super::SIGNED_REQUEST_FIELDS);
        let response = node.execute(&query).await;
        assert!(!response.has_errors(), "{:?}", response.errors);
        let mut row: gents_protocol::row::AgentRequestRow =
            gents_store::graphql::first_row(&response, "AgentRequest")
                .unwrap()
                .unwrap();
        row.lifecycle_state =
            Some(gents_protocol::request_lifecycle::RequestLifecycleState::Completed);
        row.deadline = Some("2020-01-01T00:00:01Z".into());
        gents_store::identity::request_receipt::verify_runtime_local_control_receipt(
            &row,
            identity.did(),
            "receipt-parent",
            identity.did(),
        )
        .expect("terminal and expired original receipt remains authenticated");
        assert!(
            gents_store::identity::request_receipt::verify_runtime_local_control_receipt(
                &row,
                identity.did(),
                "different-parent",
                identity.did(),
            )
            .is_err()
        );
        let foreign = KeyIdentity::load_or_create(temp.path().join("foreign.key"), None).unwrap();
        assert!(
            gents_store::identity::request_receipt::verify_runtime_local_control_receipt(
                &row,
                foreign.did(),
                "receipt-parent",
                foreign.did(),
            )
            .is_err()
        );
        assert!(
            gents_store::identity::request_receipt::verify_runtime_local_control_receipt(
                &row,
                identity.did(),
                "receipt-parent",
                foreign.did(),
            )
            .is_err()
        );
        row.content = Some("forged continuation".into());
        assert!(
            gents_store::identity::request_receipt::verify_runtime_local_control_receipt(
                &row,
                identity.did(),
                "receipt-parent",
                identity.did(),
            )
            .is_err()
        );
        row.content = Some("original continuation".into());
        row.admission_signature = Some("not-a-valid-signature".into());
        assert!(
            gents_store::identity::request_receipt::verify_runtime_local_control_receipt(
                &row,
                identity.did(),
                "receipt-parent",
                identity.did(),
            )
            .is_err()
        );
        node.shutdown().await.expect("shut down test node");
    }

    #[nuclei::test]
    async fn runtime_trigger_source_requires_current_trigger_and_target_policy() {
        let node_db = gents_store::test_support::TestStore::start(
            "runtime-trigger-source-requires-current-",
            crate::test_support::no_lifecycle_plugins(),
        )
        .await;
        let node = node_db.node.clone();
        let response = node
            .execute(
                r#"mutation {
                    task: create_Task(input: {
                        task_id: "task-1", node_did: "did:key:target", agent_did: "agent-1",
                        prompt_template: "run", enabled: true
                    }) { _docID }
                    trigger: create_Trigger(input: {
                        trigger_id: "trigger-1", node_did: "did:key:target", task_id: "task-1",
                        source: {kind: "event", event_source_id: "events"}, enabled: true, concurrency: "serial"
                    }) { _docID }
                }"#,
            )
            .await;
        assert!(
            !response.has_errors(),
            "seed trigger policy: {:?}",
            response.errors
        );
        let trigger_doc_id = response
            .data
            .as_ref()
            .and_then(|data| data.get("trigger"))
            .and_then(|rows| rows.as_array())
            .and_then(|rows| rows.first())
            .and_then(|row| row.get("_docID"))
            .and_then(|value| value.as_str())
            .expect("trigger doc id")
            .to_string();
        super::verify_automated_trigger_source(
            &node,
            "event",
            "trigger-1",
            Some(&trigger_doc_id),
            "agent-1",
            "did:key:target",
        )
        .await
        .unwrap();

        let response = node
            .execute(
                r#"mutation {
                    update_Trigger(
                        filter: { trigger_id: { _eq: "trigger-1" } },
                        input: { enabled: false }
                    ) { _docID }
                }"#,
            )
            .await;
        assert!(
            !response.has_errors(),
            "disable trigger: {:?}",
            response.errors
        );
        assert!(super::verify_automated_trigger_source(
            &node,
            "event",
            "trigger-1",
            Some(&trigger_doc_id),
            "agent-1",
            "did:key:target"
        )
        .await
        .is_err());

        let response = node
            .execute(
                r#"mutation {
                    update_Trigger(
                        filter: { trigger_id: { _eq: "trigger-1" } },
                        input: { enabled: true }
                    ) { _docID }
                    update_Task(
                        filter: { task_id: { _eq: "task-1" } },
                        input: { enabled: false }
                    ) { _docID }
                }"#,
            )
            .await;
        assert!(
            !response.has_errors(),
            "disable trigger task: {:?}",
            response.errors
        );
        assert!(super::verify_automated_trigger_source(
            &node,
            "event",
            "trigger-1",
            Some(&trigger_doc_id),
            "agent-1",
            "did:key:target"
        )
        .await
        .is_err());
    }

    #[nuclei::test]
    async fn automated_trigger_availability_conformance_matches_verify_automated_trigger_source() {
        use super::TriggerSourceObservation;
        use gents_documents::TriggerRuntimeStatus;
        use gents_lean_vocab::families::enrollment_automated_trigger_available as family;
        use gents_protocol::document_query::{fields::trigger as fields, Filter, Input, Update};

        fn wire_status(status: TriggerRuntimeStatus) -> Option<&'static str> {
            match status {
                TriggerRuntimeStatus::None => None,
                TriggerRuntimeStatus::Fired => Some("fired"),
                TriggerRuntimeStatus::Duplicate => Some("duplicate"),
                TriggerRuntimeStatus::Skipped => Some("skipped"),
                TriggerRuntimeStatus::Error => Some("error"),
                TriggerRuntimeStatus::Unacknowledged => Some("unacknowledged"),
                TriggerRuntimeStatus::BudgetExhausted => {
                    Some(gents_documents::BUDGET_EXHAUSTED_STATUS)
                }
            }
        }

        let node_db = gents_store::test_support::TestStore::start(
            "automated-trigger-availability-conformance",
            crate::test_support::no_lifecycle_plugins(),
        )
        .await;
        let node = node_db.node.clone();
        let node_did = node_db.node_identity.did().to_owned();
        let seed = format!(
            r#"mutation {{
                task: create_Task(input: {{
                    task_id: "task-1", node_did: "{node_did}", agent_did: "agent-1",
                    prompt_template: "run", enabled: true
                }}) {{ _docID }}
                sched_recurring: create_Schedule(input: {{
                    schedule_id: "sched-recurring", node_did: "{node_did}",
                    cadence: {{ kind: "interval", interval_secs: 60 }}
                }}) {{ _docID }}
                sched_once: create_Schedule(input: {{
                    schedule_id: "sched-once", node_did: "{node_did}",
                    cadence: {{ kind: "once", at: "2030-01-01T00:00:00Z" }}
                }}) {{ _docID }}
                trig_event: create_Trigger(input: {{
                    trigger_id: "trig-event", node_did: "{node_did}", task_id: "task-1",
                    source: {{ kind: "event", event_source_id: "events" }}, enabled: true, concurrency: "serial"
                }}) {{ _docID }}
                trig_recurring: create_Trigger(input: {{
                    trigger_id: "trig-recurring", node_did: "{node_did}", task_id: "task-1",
                    source: {{ kind: "schedule", schedule_id: "sched-recurring" }}, enabled: true, concurrency: "serial"
                }}) {{ _docID }}
                trig_once: create_Trigger(input: {{
                    trigger_id: "trig-once", node_did: "{node_did}", task_id: "task-1",
                    source: {{ kind: "schedule", schedule_id: "sched-once" }}, enabled: true, concurrency: "serial"
                }}) {{ _docID }}
                trig_missing: create_Trigger(input: {{
                    trigger_id: "trig-missing", node_did: "{node_did}", task_id: "task-1",
                    source: {{ kind: "schedule", schedule_id: "sched-missing" }}, enabled: true, concurrency: "serial"
                }}) {{ _docID }}
            }}"#,
        );
        let response = node.execute(&seed).await;
        assert!(
            !response.has_errors(),
            "seed automated trigger conformance fixtures: {:?}",
            response.errors
        );
        let doc_id_of = |alias: &str| -> String {
            response
                .data
                .as_ref()
                .and_then(|data| data.get(alias))
                .and_then(|rows| rows.as_array())
                .and_then(|rows| rows.first())
                .and_then(|row| row.get("_docID"))
                .and_then(|value| value.as_str())
                .unwrap_or_else(|| panic!("missing _docID for {alias}"))
                .to_owned()
        };
        let event_doc = doc_id_of("trig_event");
        let recurring_doc = doc_id_of("trig_recurring");
        let once_doc = doc_id_of("trig_once");
        let missing_doc = doc_id_of("trig_missing");

        let cases = family::cases::<TriggerRuntimeStatus, TriggerSourceObservation>();
        assert!(!cases.is_empty());
        for case in cases {
            let (kind, trigger_id, trigger_doc_id) = match case.input.source {
                TriggerSourceObservation::Event => ("event", "trig-event", event_doc.as_str()),
                TriggerSourceObservation::ScheduleRecurring => {
                    ("schedule", "trig-recurring", recurring_doc.as_str())
                }
                TriggerSourceObservation::ScheduleOnce => {
                    ("schedule", "trig-once", once_doc.as_str())
                }
                TriggerSourceObservation::ScheduleMissing => {
                    ("schedule", "trig-missing", missing_doc.as_str())
                }
            };
            let mut input = Input::new().set(fields::ENABLED, case.input.enabled);
            input = if case.input.next_run_at_cleared {
                input.set_null(fields::NEXT_RUN_AT)
            } else {
                input.set(fields::NEXT_RUN_AT, "2030-01-01T00:00:00Z")
            };
            input = match wire_status(case.input.last_status) {
                Some(status) => input.set(fields::LAST_STATUS, status),
                None => input.set_null(fields::LAST_STATUS),
            };
            let update =
                Update::matching(Filter::eq(fields::DOC_ID, trigger_doc_id), input).render();
            gents_store::config_client::ConfigAccess::write_local_rendered(
                &node,
                "test.automated_trigger_availability_case",
                &update,
            )
            .await
            .expect("update Trigger conformance case");
            let observed = super::verify_automated_trigger_source(
                &node,
                kind,
                trigger_id,
                Some(trigger_doc_id),
                "agent-1",
                &node_did,
            )
            .await
            .is_ok();
            case.check(observed);
        }
        node.shutdown().await.expect("shut down test node");
    }

    #[nuclei::test]
    async fn tenant_manager_self_disarmed_once_trigger_is_admitted_and_operator_disable_is_denied()
    {
        use gents_protocol::document_query::{fields::trigger as fields, Filter, Input, Update};
        use gents_store::identity::KeyIdentity;

        async fn create_tenant_doc(
            access: &gents_store::config_client::ConfigAccess,
            collection: &str,
            sdl: &str,
            input: serde_json::Value,
            relation: &str,
            node: &identity::Did,
        ) -> String {
            access
                .transact_write("test.tenant_once_admission", |txn| {
                    let input = serde_json::json!({ "input": input });
                    Box::pin(async move {
                        let created = txn
                            .execute_client_signed_create(
                                &format!(
                                    "mutation($input: {collection}MutationInputArg!) {{ create_{collection}(input: $input) {{ _docID }} }}"
                                ),
                                &input,
                                sdl,
                            )
                            .await?;
                        let document = gents_store::graphql::created_doc_id(&created, collection)?;
                        txn.add_actor_relationship(collection, &document, relation, node)
                            .await?;
                        Ok::<_, anyhow::Error>(document)
                    })
                })
                .await
                .unwrap()
        }

        let home = crate::test_support::AgentHome::start("tenant-once-admission").await;
        let node_did = home.node_identity.did().to_owned();
        let node: identity::Did = node_did.parse().unwrap();
        let key =
            std::env::temp_dir().join(format!("tenant-once-manager-{}.key", uuid::Uuid::new_v4()));
        let tenant_owner =
            nuclei::task::spawn_blocking(|| KeyIdentity::load_or_create(key, None).unwrap()).await;
        let tenant_id = "tenant-once";
        gents_store::identity::tenant::create_tenant(
            &home.user_access,
            &home.node_access(),
            &node_did,
            tenant_id,
            "Tenant Once",
            tenant_owner.did(),
            false,
        )
        .await
        .unwrap();
        let tenant_access = home.client_access(&tenant_owner);

        create_tenant_doc(
            &tenant_access,
            "Task",
            gents_protocol::schemas::TASK,
            serde_json::json!({
                "task_id": "tenant-task",
                "node_did": node_did,
                "tenant_id": tenant_id,
                "agent_did": home.agent_did(),
                "prompt_template": "recheck",
                "enabled": true,
            }),
            "reader",
            &node,
        )
        .await;
        create_tenant_doc(
            &tenant_access,
            "Schedule",
            gents_protocol::schemas::SCHEDULE,
            serde_json::json!({
                "schedule_id": "tenant-once-sched",
                "node_did": node_did,
                "tenant_id": tenant_id,
                "cadence": { "kind": "once", "at": "2030-01-01T00:00:00Z" },
            }),
            "reader",
            &node,
        )
        .await;
        let trigger_doc_id = create_tenant_doc(
            &tenant_access,
            "Trigger",
            gents_protocol::schemas::TRIGGER,
            serde_json::json!({
                "trigger_id": "tenant-once-trig",
                "node_did": node_did,
                "tenant_id": tenant_id,
                "task_id": "tenant-task",
                "source": { "kind": "schedule", "schedule_id": "tenant-once-sched" },
                "enabled": true,
                "next_run_at": "2030-01-01T00:00:00Z",
                "concurrency": "serial",
            }),
            "writer",
            &node,
        )
        .await;

        let scoped_trigger_id =
            gents_protocol::trigger_delivery::scoped_automation_key(tenant_id, "tenant-once-trig");
        gents_documents::disarm_one_shot_trigger_runtime_fields(
            &home.node,
            &node_did,
            &scoped_trigger_id,
            "2030-01-01T00:00:00Z",
            gents_documents::TriggerRuntimeUpdate {
                last_attempt_at: Some("2030-01-01T00:00:00Z".to_owned()),
                last_status: Some("fired".to_owned()),
                fire_count_delta: Some(1),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        super::verify_automated_trigger_source(
            &home.node,
            "schedule",
            "tenant-once-trig",
            Some(&trigger_doc_id),
            home.agent_did(),
            &node_did,
        )
        .await
        .unwrap();

        let operator_disabled = Update::matching(
            Filter::eq(fields::DOC_ID, trigger_doc_id.as_str()),
            Input::new()
                .set(fields::ENABLED, false)
                .set(fields::NEXT_RUN_AT, "2030-01-01T00:00:00Z")
                .set(fields::LAST_STATUS, "fired"),
        )
        .render();
        gents_store::config_client::ConfigAccess::write_local_rendered(
            &home.node,
            "test.tenant_once_operator_disabled",
            &operator_disabled,
        )
        .await
        .unwrap();

        assert!(super::verify_automated_trigger_source(
            &home.node,
            "schedule",
            "tenant-once-trig",
            Some(&trigger_doc_id),
            home.agent_did(),
            &node_did,
        )
        .await
        .is_err());
    }

    #[nuclei::test]
    async fn a_task_of_an_actor_without_standing_does_not_stop_a_trigger() {
        use gents_store::identity::{GrantSet, KeyIdentity};
        async fn create(
            access: &gents_store::config_client::ConfigAccess,
            collection: &str,
            sdl: &str,
            input: serde_json::Value,
            node: &identity::Did,
        ) -> String {
            let created = access
                .transact_write("test.trigger_source", |txn| {
                    let input = serde_json::json!({ "input": input });
                    Box::pin(async move {
                        let created = txn.execute_client_signed_create(
                            &format!("mutation($input: {collection}MutationInputArg!) {{ create_{collection}(input: $input) {{ _docID }} }}"),
                            &input,
                            sdl,
                        )
                        .await?;
                        let document = gents_store::graphql::created_doc_id(&created, collection)?;
                        // The Node reads the row, so only its owner decides whether it counts.
                        txn.add_actor_relationship(collection, &document, "reader", node).await?;
                        Ok::<_, anyhow::Error>(document)
                    })
                })
                .await
                .unwrap();
            created
        }
        let home = crate::test_support::AgentHome::start("trigger-source-unrelated").await;
        let node_did = home.node_identity.did().to_owned();
        let node: identity::Did = node_did.parse().unwrap();
        let task = |tenant: serde_json::Value| {
            serde_json::json!({
                "task_id": "task-1", "node_did": node_did, "tenant_id": tenant,
                "agent_did": home.agent_did(), "prompt_template": "run", "enabled": true,
            })
        };
        create(
            &home.user_access,
            "Task",
            gents_protocol::schemas::TASK,
            task("".into()),
            &node,
        )
        .await;
        let trigger = create(
            &home.user_access,
            "Trigger",
            gents_protocol::schemas::TRIGGER,
            serde_json::json!({
                "trigger_id": "trigger-1", "node_did": node_did, "tenant_id": "",
                "task_id": "task-1", "enabled": true, "concurrency": "serial",
                "source": {"kind": "event", "event_source_id": "events"},
            }),
            &node,
        )
        .await;
        let key =
            std::env::temp_dir().join(format!("trigger-unrelated-{}.key", uuid::Uuid::new_v4()));
        let unrelated =
            nuclei::task::spawn_blocking(|| KeyIdentity::load_or_create(key, None).unwrap()).await;
        GrantSet::AgentBaseline
            .grant(&home.node_access(), &unrelated.did().parse().unwrap())
            .await
            .unwrap();
        for prompt in ["first", "second", "third"] {
            let mut elsewhere = task(serde_json::Value::Null);
            elsewhere["prompt_template"] = prompt.into();
            create(
                &home.client_access(&unrelated),
                "Task",
                gents_protocol::schemas::TASK,
                elsewhere,
                &node,
            )
            .await;
        }
        let visible = home
            .node_access()
            .execute("{ Task { _docID } }")
            .await
            .unwrap();
        assert_eq!(visible["data"]["Task"].as_array().map(Vec::len), Some(4));
        super::verify_automated_trigger_source(
            &home.node,
            "event",
            "trigger-1",
            Some(&trigger),
            home.agent_did(),
            &node_did,
        )
        .await
        .unwrap();
    }

    /// Signed admission fixture backed by [`crate::test_support::AgentHome`]
    /// with the Agent granted `executor` on its own Agent document.
    struct AdmissionFixture {
        home: crate::test_support::AgentHome,
        admin: gents_store::config_client::ConfigAccess,
    }

    impl AdmissionFixture {
        async fn new(name: &str) -> Self {
            let home = crate::test_support::AgentHome::start(name).await;
            let runtime_did = home.node_identity.did().to_owned();
            let agent_did = home.agent_did().to_owned();
            let admin = gents_store::config_client::ConfigAccess::local_as(
                home.node.clone(),
                identity::Did::new(&runtime_did).unwrap(),
            );
            home.user_access
                .transact_write("test.admission_fixture_executor", |txn| {
                    let runtime_did = &runtime_did;
                    let agent_did = &agent_did;
                    Box::pin(async move {
                        let (agent_doc, _) = gents_documents::read_desired_state_record_in_txn(
                            txn,
                            gents_store::collection::Collection::Agent,
                            runtime_did,
                            agent_did,
                        )
                        .await?
                        .ok_or_else(|| anyhow::anyhow!("fixture Agent document is missing"))?;
                        txn.add_actor_relationship(
                            "Agent",
                            &agent_doc,
                            "executor",
                            &identity::Did::new(agent_did)?,
                        )
                        .await?;
                        Ok::<_, anyhow::Error>(())
                    })
                })
                .await
                .unwrap();
            Self { home, admin }
        }

        fn node(&self) -> &Arc<defra_node::Node> {
            &self.home.node
        }

        fn runtime(&self) -> &Arc<dyn NodeIdentity> {
            &self.home.node_identity
        }

        fn agent(&self) -> &Arc<dyn NodeIdentity> {
            &self.home.agent_identity
        }

        fn local_self_create(
            &self,
            request_id: &str,
            session_id: &str,
            agent_did: &str,
            input: Option<serde_json::Value>,
        ) -> AgentRequestCreate {
            let mut create = AgentRequestCreate::base(
                gents_protocol::request_admission::RequestPurpose::Normal,
                request_id,
                RequestScope::new(
                    self.runtime().did(),
                    self.runtime().did(),
                    agent_did,
                    session_id,
                ),
                "run the disallowed skill",
                "interactive",
                "2026-09-01T00:00:00Z",
                AgentRequestAdmissionRecord::local_self(self.runtime().did()),
            );
            if let Some(input) = input {
                create.input = serde_json::from_value(input).unwrap();
            }
            create
        }

        async fn create_signed_request(&self, mut create: AgentRequestCreate) -> String {
            super::sign_agent_request_create(self.runtime().as_ref(), &mut create)
                .await
                .unwrap();
            self.insert_signed_request(&create).await
        }

        async fn create_agent_signed_request(&self, mut create: AgentRequestCreate) -> String {
            super::sign_agent_request_create(self.agent().as_ref(), &mut create)
                .await
                .unwrap();
            self.insert_signed_request(&create).await
        }

        fn agent_self_create(
            &self,
            request_id: &str,
            session_id: &str,
            content: &str,
            input: Option<serde_json::Value>,
        ) -> AgentRequestCreate {
            let agent_did = self.agent().did();
            let mut create = AgentRequestCreate::base(
                gents_protocol::request_admission::RequestPurpose::Normal,
                request_id,
                RequestScope::new(self.runtime().did(), agent_did, agent_did, session_id),
                content,
                "interactive",
                "2026-09-01T00:00:00Z",
                AgentRequestAdmissionRecord::local_self(agent_did),
            );
            if let Some(input) = input {
                create.input = serde_json::from_value(input).unwrap();
            }
            create
        }

        async fn insert_signed_request(&self, create: &AgentRequestCreate) -> String {
            let doc_id = self
                .write_as(
                    &self.home.agent_access,
                    create.graphql_mutation().unwrap(),
                    "AgentRequest",
                )
                .await;
            self.grant_working_agent(&doc_id, &create.agent_did).await;
            doc_id
        }

        async fn submit_and_load(
            &self,
            access: &gents_store::config_client::ConfigAccess,
            signer: &dyn NodeIdentity,
            identity: RequestIdentity,
            input: gents_protocol::request_input::RequestInput,
        ) -> gents_protocol::row::AgentRequest {
            let requester = identity.requester_did.clone().unwrap();
            let agent_did = identity.agent_did.clone();
            let create = crate::request::lifecycle::build_signed_reserved_client_request(
                access,
                crate::request::lifecycle::RequestSpec {
                    input,
                    ..crate::request::lifecycle::RequestSpec::new(
                        gents_protocol::request_admission::RequestPurpose::Normal,
                        identity,
                        AgentRequestAdmissionRecord::client(&requester),
                    )
                },
                crate::request::lifecycle::RequestSigner::Identity(signer),
            )
            .await
            .unwrap();
            crate::request::lifecycle::submit_client_request(access, &create)
                .await
                .unwrap();
            let escaped = gents_store::graphql::escape_graphql_string(&create.request_id);
            let row = access
                .execute(&format!(
                    r#"{{ AgentRequest(filter: {{request_id: {{_eq: "{escaped}"}}}}) {{ _docID }} }}"#
                ))
                .await
                .unwrap();
            let doc_id = row["data"]["AgentRequest"][0]["_docID"].as_str().unwrap();
            self.load_as(doc_id, &agent_did).await
        }

        async fn load_as(&self, doc_id: &str, actor: &str) -> gents_protocol::row::AgentRequest {
            let loaded = super::load_signed_request_as(self.node(), doc_id, actor)
                .await
                .unwrap();
            gents_protocol::row::AgentRequest::try_from(loaded).unwrap()
        }

        async fn grant_working_agent(&self, doc_id: &str, agent_did: &str) {
            self.home
                .agent_access
                .add_actor_relationship(
                    "AgentRequest",
                    doc_id,
                    "working_agent",
                    &identity::Did::new(agent_did).unwrap(),
                )
                .await
                .unwrap();
        }

        async fn ensure_agent_session(&self, session_id: &str, requester_did: Option<&str>) {
            let node_did = self.runtime().did().to_owned();
            let agent_did = self.agent().did().to_owned();
            self.home
                .agent_access
                .transact_write("test.admission_fixture_session", |txn| {
                    let node_did = &node_did;
                    let agent_did = &agent_did;
                    Box::pin(async move {
                        crate::session::ensure_session_in_txn(
                            txn,
                            crate::session::NewAgentSession {
                                session_id,
                                node_did,
                                agent_did,
                                requester_did,
                                title: None,
                                provenance: None,
                                created_at: "2026-09-01T00:00:00Z",
                            },
                        )
                        .await
                    })
                })
                .await
                .unwrap();
        }

        async fn write_as(
            &self,
            access: &gents_store::config_client::ConfigAccess,
            mutation: String,
            collection: &'static str,
        ) -> String {
            access
                .transact_write("test.admission_fixture_write", |txn| {
                    let mutation = &mutation;
                    Box::pin(async move {
                        let response = txn
                            .execute(
                                &gents_store::test_support::filed_rows_in_txn(txn, mutation).await,
                            )
                            .await?;
                        let doc_id = gents_store::graphql::created_doc_id(&response, collection)?;
                        Ok::<_, anyhow::Error>(doc_id)
                    })
                })
                .await
                .unwrap()
        }

        async fn read_as_agent(&self, document: &str) -> defra_node::QueryResponse {
            self.home
                .agent_access
                .transact_readonly("test.admission_fixture_agent_read", |txn| {
                    Box::pin(async move { txn.execute_local_response(document).await })
                })
                .await
                .unwrap()
        }

        async fn read_session_rows(&self, session_id: &str) -> Vec<serde_json::Value> {
            let owner = gents_store::graphql::escape_graphql_string(self.runtime().did());
            let query = format!(
                r#"{{ AgentSession(filter: {{ node_did: {{ _eq: "{owner}" }}, session_id: {{ _eq: "{}" }} }}) {{ {} }} }}"#,
                gents_store::graphql::escape_graphql_string(session_id),
                gents_protocol::session::AGENT_SESSION_FIELDS,
            );
            let selected = self.read_as_agent(&query).await;
            assert!(!selected.has_errors(), "{:?}", selected.errors);
            selected.data.as_ref().unwrap()["AgentSession"]
                .as_array()
                .cloned()
                .unwrap()
        }

        async fn request_state(&self, doc_id: &str) -> serde_json::Value {
            let selected = self
                .home
                .agent_access
                .execute(&format!(
                    r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ lifecycle_state }} }}"#,
                    gents_store::graphql::escape_graphql_string(doc_id),
                ))
                .await
                .unwrap();
            selected["data"]["AgentRequest"][0]["lifecycle_state"].clone()
        }
    }

    async fn refused_pending_request_under_session(
        fixture: &AdmissionFixture,
        request_id: &str,
        session_id: &str,
        agent_did: &str,
    ) -> String {
        let create = fixture.local_self_create(
            request_id,
            session_id,
            agent_did,
            Some(serde_json::json!({"selected_skill_ids": ["unconfigured"]})),
        );
        fixture.create_signed_request(create).await
    }

    #[nuclei::test]
    async fn signed_admission_verification_and_rejection_projection_scenarios() {
        let temp = tempfile::tempdir().unwrap();
        let foreign = KeyIdentity::load_or_create(temp.path().join("foreign.key"), None).unwrap();
        let fixture = AdmissionFixture::new("admission-scenarios").await;
        let agent_did = fixture.agent().did().to_owned();
        let escaped_agent_did = gents_store::graphql::escape_graphql_string(&agent_did);
        let owner = fixture.runtime().did().to_owned();
        let node_did = gents_store::graphql::escape_graphql_string(&owner);
        let context = format!("{agent_did}:context");
        let refusal_reason =
            "request admission denied: request activates a skill outside its context allowlist";

        // Signed input cannot expand context or spoof runtime queue.
        fixture
            .home
            .user_access
            .transact_write("test.admission_context_allowlist", |txn| {
                let owner = &owner;
                let context = &context;
                Box::pin(async move {
                    let (_, mut record) = gents_documents::read_desired_state_record_in_txn(
                        txn,
                        gents_store::collection::Collection::AgentContext,
                        owner,
                        context,
                    )
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("fixture AgentContext is missing"))?;
                    record["skill_ids"] = serde_json::json!(["allowed"]);
                    let skill = serde_json::json!({
                        "skill_id": "allowed", "node_did": owner, "name": "Allowed skill",
                        "instructions": "Admitted by the context allowlist.", "enabled": true,
                    });
                    let plan = gents_documents::DesiredStateApplyPlan::new(vec![
                        gents_documents::DesiredStateApplyDocument {
                            collection: gents_store::collection::Collection::Skill,
                            add: skill.clone(),
                            update: skill,
                        },
                        gents_documents::DesiredStateApplyDocument {
                            collection: gents_store::collection::Collection::AgentContext,
                            add: record.clone(),
                            update: record,
                        },
                    ])?;
                    gents_documents::apply_desired_state_plan(
                        txn,
                        &plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                })
            })
            .await
            .unwrap();
        for (index, input, allowed) in [
            (
                0,
                serde_json::json!({"selected_skill_ids":["allowed"]}),
                true,
            ),
            (
                1,
                serde_json::json!({"selected_skill_ids":["unconfigured"]}),
                false,
            ),
            (
                2,
                serde_json::json!({"queue":{"source":"steering","policy":"append"}}),
                false,
            ),
            (
                3,
                serde_json::json!({"queue":{"source":"goal","policy":"coalesce"},"goal_continuation":{"sequence":1,"wrapup":false}}),
                false,
            ),
        ] {
            let create = fixture.agent_self_create(
                &format!("input-{index}"),
                "signed-input-session",
                "work",
                Some(input),
            );
            let doc_id = fixture.create_agent_signed_request(create).await;
            let request =
                super::load_request_for_admission_test_as(fixture.node(), &doc_id, &agent_did)
                    .await
                    .unwrap();
            let admitted = super::verify_fresh_local_self_request(
                fixture.node(),
                fixture.runtime().as_ref(),
                &request,
                &agent_did,
                None,
            )
            .await;
            assert_eq!(admitted.is_ok(), allowed, "case {index}: {admitted:?}");
        }

        // Admission rejection projects the failed turn into the request-owned session only.
        fixture
            .ensure_agent_session("foreign-session", Some(foreign.did()))
            .await;
        for (request_id, session_id) in [
            ("refused-skill", "reject-own-session"),
            ("foreign-scope", "foreign-session"),
        ] {
            let doc_id =
                refused_pending_request_under_session(&fixture, request_id, session_id, &agent_did)
                    .await;
            let request =
                super::load_request_for_admission_test_as(fixture.node(), &doc_id, &agent_did)
                    .await
                    .unwrap();
            assert!(
                super::verify_fresh_local_self_request(
                    fixture.node(),
                    fixture.runtime().as_ref(),
                    &request,
                    &agent_did,
                    None,
                )
                .await
                .is_err(),
                "{request_id} must be denied by the context allowlist"
            );
            super::terminalize_pending_request_rejection(
                fixture.node(),
                &doc_id,
                fixture.runtime().did(),
                &agent_did,
                fixture.agent().as_ref(),
                refusal_reason,
                "test.admission_rejection_projection",
            )
            .await
            .unwrap();
            let rows = fixture.read_session_rows(session_id).await;
            assert_eq!(rows.len(), 1, "{request_id} must not add session rows");
            let session = gents_protocol::session::decode_session_row(&rows[0])
                .unwrap()
                .session;
            if session_id == "reject-own-session" {
                assert_eq!(
                    session.requester_did.as_deref(),
                    Some(fixture.runtime().did())
                );
                let latest = session
                    .observation
                    .expect("refused request advances the session observation")
                    .latest_request
                    .expect("observation names the refused request");
                assert_eq!(latest.request_id, request_id);
                assert_eq!(
                    latest.lifecycle_state,
                    gents_protocol::request_lifecycle::RequestLifecycleState::Failed
                );
            } else {
                assert!(
                    session.observation.is_none(),
                    "a refusal must not touch a session owned by another requester"
                );
                assert_eq!(session.requester_did.as_deref(), Some(foreign.did()));
            }
        }

        // Refusal survives undecodable session rows sharing its label.
        for (session_id, requester_did) in [
            ("corrupt-foreign-scope", foreign.did()),
            ("corrupt-own-scope", fixture.runtime().did()),
        ] {
            let requester = gents_store::graphql::escape_graphql_string(requester_did);
            fixture
                .write_as(
                    &fixture.home.agent_access,
                    format!(
                        r#"mutation {{ create_AgentSession(input: {{
                        session_id: "{}", node_did: "{node_did}", requester_did: "{requester}",
                        agent_did: "{escaped_agent_did}", created_at: "not-an-rfc3339-timestamp"
                    }}) {{ _docID }} }}"#,
                        gents_store::graphql::escape_graphql_string(session_id),
                    ),
                    "AgentSession",
                )
                .await;
            let doc_id = refused_pending_request_under_session(
                &fixture,
                &format!("refused-under-{session_id}"),
                session_id,
                &agent_did,
            )
            .await;
            super::terminalize_pending_request_rejection(
                fixture.node(),
                &doc_id,
                fixture.runtime().did(),
                &agent_did,
                fixture.agent().as_ref(),
                refusal_reason,
                "test.admission_rejection_corrupt_session_row",
            )
            .await
            .unwrap_or_else(|error| panic!("{session_id}: the refusal must persist: {error}"));
            assert_eq!(
                fixture.request_state(&doc_id).await,
                "failed",
                "{session_id}: the refused request must not stay pending"
            );
            let rows = fixture.read_session_rows(session_id).await;
            assert_eq!(
                rows.len(),
                1,
                "{session_id}: the refusal must not mint beside an undecodable row"
            );
            assert!(
                gents_protocol::session::decode_session_row(&rows[0]).is_err(),
                "{session_id}: the refusal must leave the undecodable row untouched"
            );
        }

        // Refusal survives unreadable scoped request facts.
        for (session_id, sibling_request_id, sibling_created_at) in [
            ("facts-invalid-created-at", "sibling-invalid", "yesterday"),
            (
                "facts-duplicate-roots",
                "refused-dup-root",
                "2026-09-01T00:00:00Z",
            ),
        ] {
            fixture
                .ensure_agent_session(session_id, Some(fixture.runtime().did()))
                .await;
            let request_id = if session_id == "facts-duplicate-roots" {
                "refused-dup-root".to_owned()
            } else {
                format!("refused-{session_id}")
            };
            let doc_id = refused_pending_request_under_session(
                &fixture,
                &request_id,
                session_id,
                &agent_did,
            )
            .await;
            let sibling = fixture
                .write_as(
                    &fixture.home.agent_access,
                    format!(
                        r#"mutation {{ create_AgentRequest(input: {{
                        request_id: "{}", purpose: "normal", node_did: "{node_did}",
                        requester_did: "{node_did}", agent_did: "{escaped_agent_did}", session_id: "{}",
                        content: "sibling turn", lifecycle_state: "pending",
                        created_at: "{}", retry_count: 0, request_hop: 0
                    }}) {{ _docID }} }}"#,
                        gents_store::graphql::escape_graphql_string(sibling_request_id),
                        gents_store::graphql::escape_graphql_string(session_id),
                        gents_store::graphql::escape_graphql_string(sibling_created_at),
                    ),
                    "AgentRequest",
                )
                .await;
            fixture.grant_working_agent(&sibling, &agent_did).await;
            super::terminalize_pending_request_rejection(
                fixture.node(),
                &doc_id,
                fixture.runtime().did(),
                &agent_did,
                fixture.agent().as_ref(),
                refusal_reason,
                "test.admission_rejection_unreadable_facts",
            )
            .await
            .unwrap_or_else(|error| panic!("{session_id}: the refusal must persist: {error}"));
            assert_eq!(
                fixture.request_state(&doc_id).await,
                "failed",
                "{session_id}: the refused request must not stay pending"
            );
            let rows = fixture.read_session_rows(session_id).await;
            assert_eq!(rows.len(), 1, "{session_id}: one session row");
            let session = gents_protocol::session::decode_session_row(&rows[0])
                .unwrap()
                .session;
            assert!(
                session.observation.is_none(),
                "{session_id}: a projection the facts cannot order must leave the session untouched, got {:?}",
                session.observation
            );
        }

        // Final verifier returns the exact fresh signed snapshot and rejects pre-claim deadline.
        let request_id = uuid::Uuid::new_v4().to_string();
        let session_id = uuid::Uuid::new_v4().to_string();
        let create =
            fixture.agent_self_create(&request_id, &session_id, "durable signed content", None);
        let doc_id = fixture.create_agent_signed_request(create).await;
        let row = super::load_signed_request_as(fixture.node(), &doc_id, &agent_did)
            .await
            .unwrap();
        gents_store::identity::request_receipt::verify_request_receipt_signature(&row)
            .expect("original local-self immutable receipt signature");
        let mut queued = super::row_into_agent_request(row, &doc_id).unwrap();
        queued.content = "stale queued content".to_string();
        fixture
            .home
            .agent_access
            .write(
                "test.final_verifier.runtime_state",
                &format!(
                    r#"mutation {{ update_AgentRequest(filter: {{_docID: {{_eq:"{}"}}}}, input: {{execution_generation:"previous-claim",max_total_tokens:0}}) {{_docID}} }}"#,
                    gents_store::graphql::escape_graphql_string(&doc_id)
                ),
            )
            .await
            .unwrap();
        let authority = gents_store::test_support::no_enrollment_authority();
        let verifier = AgentRequestAdmissionVerifier::new(
            fixture.node().clone(),
            fixture.runtime().clone(),
            authority,
        );
        let verified = verifier.verify_fresh(&queued, &agent_did).await.unwrap();
        assert_eq!(verified.content, "durable signed content");
        assert_ne!(verified.content, queued.content);
        assert_eq!(
            verified.execution_generation.as_deref(),
            Some("previous-claim")
        );
        assert_eq!(verified.max_total_tokens, Some(0));

        fixture
            .home
            .agent_access
            .write(
                "test.final_verifier.preclaim_deadline",
                &format!(
                    r#"mutation {{ update_AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}, input: {{ deadline: "2099-01-01T00:00:00Z" }}) {{ _docID }} }}"#,
                    gents_store::graphql::escape_graphql_string(&queued.doc_id),
                ),
            )
            .await
            .unwrap();
        let error = verifier
            .verify_fresh(&queued, &agent_did)
            .await
            .unwrap_err();
        assert!(error
            .to_string()
            .contains("caller-authored execution deadline"));
        fixture
            .node()
            .shutdown()
            .await
            .expect("shut down test node");
    }

    #[nuclei::test]
    async fn route_refusal_settles_the_request_and_opens_only_a_persons_session() {
        let fixture = AdmissionFixture::new("route-refusal-ttl").await;
        let agent_did = fixture.agent().did().to_owned();
        let node_did = gents_store::graphql::escape_graphql_string(fixture.runtime().did());
        let passed = "2020-01-01T00:00:00Z";
        let live = "2999-01-01T00:00:00Z";
        let unassigned = gents_protocol::row::BEHAVIOR_NOT_ASSIGNED_MESSAGE;
        let invalid_origin = "request admission denied: invalid execution origin";
        let cases = [
            (passed, "interactive", true, "dead", "Stale", false),
            (passed, "interactive", false, "dead", "Stale", false),
            (live, "interactive", true, "failed", unassigned, true),
            (live, "interactive", false, "failed", invalid_origin, true),
            (live, "scheduled", true, "failed", unassigned, true),
            (live, "scheduled", false, "failed", invalid_origin, true),
        ];
        for (index, (valid_until, origin, via_lifecycle, state, failure_reason, projected)) in
            cases.into_iter().enumerate()
        {
            let request_id = format!("route-refusal-{index}");
            let session_id = format!("route-refusal-session-{index}");
            let mut create = fixture.local_self_create(&request_id, &session_id, &agent_did, None);
            create.valid_until = Some(valid_until.to_owned());
            create.execution_origin = origin.to_owned();
            let doc_id = fixture.create_signed_request(create).await;
            if via_lifecycle {
                let request = crate::request::binding::load_agent_request_by_doc_id_with_access(
                    &fixture.home.agent_access,
                    &doc_id,
                )
                .await
                .unwrap()
                .unwrap();
                let execution_origin = crate::request::lifecycle::ExecutionOrigin::from_persisted(
                    request.execution_origin.as_deref(),
                )
                .unwrap();
                let mut lifecycle =
                    crate::request::lifecycle::RequestLifecycle::new_with_execution_binding(
                        fixture.node().clone(),
                        request,
                        30,
                        execution_origin,
                        "",
                    );
                lifecycle
                    .bind_managed_agent(fixture.agent().as_ref())
                    .unwrap();
                lifecycle.reject_admission(unassigned).await.unwrap();
            } else {
                let outcome = super::terminalize_pending_request_rejection(
                    fixture.node(),
                    &doc_id,
                    fixture.runtime().did(),
                    &agent_did,
                    fixture.agent().as_ref(),
                    invalid_origin,
                    "test.route_refusal_ttl",
                )
                .await
                .unwrap();
                assert_eq!(outcome, super::PendingRejectionOutcome::Terminalized);
            }
            let observed = fixture
                .read_as_agent(&format!(
                    r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ lifecycle_state failure_reason }}
                        AgentSession(filter: {{ node_did: {{ _eq: "{node_did}" }}, session_id: {{ _eq: "{}" }} }}) {{ observation }} }}"#,
                    gents_store::graphql::escape_graphql_string(&doc_id),
                    gents_store::graphql::escape_graphql_string(&session_id),
                ))
                .await;
            assert!(!observed.has_errors(), "{:?}", observed.errors);
            let data = observed.data.as_ref().unwrap();
            let row = &data["AgentRequest"][0];
            assert_eq!(row["lifecycle_state"], state, "{request_id}: {row}");
            assert_eq!(row["failure_reason"], failure_reason, "{request_id}: {row}");
            assert_eq!(
                !data["AgentSession"][0]["observation"].is_null(),
                projected,
                "{request_id}: only a person's live refusal is projected onto its session: {data}"
            );
        }
        fixture
            .node()
            .shutdown()
            .await
            .expect("shut down test node");
    }

    #[nuclei::test]
    async fn expired_refusal_of_a_row_without_request_id_lands() {
        let fixture = AdmissionFixture::new("expired-refusal-no-request-id").await;
        let agent_did = fixture.agent().did().to_owned();
        let escaped_agent_did = gents_store::graphql::escape_graphql_string(&agent_did);
        let node_did = gents_store::graphql::escape_graphql_string(fixture.runtime().did());
        let doc_id = fixture
            .write_as(
                &fixture.home.agent_access,
                format!(
                    r#"mutation {{ create_AgentRequest(input: {{
                    purpose: "normal", node_did: "{node_did}", requester_did: "{node_did}",
                    agent_did: "{escaped_agent_did}", session_id: "no-request-id",
                    content: "malformed turn", lifecycle_state: "pending",
                    created_at: "2026-09-01T00:00:00Z", retry_count: 0, request_hop: 0,
                    valid_until: "2020-01-01T00:00:00Z"
                }}) {{ _docID }} }}"#
                ),
                "AgentRequest",
            )
            .await;
        fixture.grant_working_agent(&doc_id, &agent_did).await;
        let outcome = super::terminalize_pending_request_rejection(
            fixture.node(),
            &doc_id,
            fixture.runtime().did(),
            &agent_did,
            fixture.agent().as_ref(),
            "request rejected at ingest: malformed durable AgentRequest row",
            "test.expired_refusal_without_request_id",
        )
        .await
        .unwrap_or_else(|error| panic!("the refusal must land: {error}"));
        assert_eq!(outcome, super::PendingRejectionOutcome::Terminalized);
        let observed = fixture
            .read_as_agent(&format!(
                r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ request_id lifecycle_state failure_reason }} }}"#,
                gents_store::graphql::escape_graphql_string(&doc_id),
            ))
            .await;
        assert!(!observed.has_errors(), "{:?}", observed.errors);
        let row = &observed.data.as_ref().unwrap()["AgentRequest"][0];
        assert!(row["request_id"].is_null(), "{row}");
        assert_eq!(row["lifecycle_state"], "dead", "{row}");
        assert_eq!(row["failure_reason"], "Stale", "{row}");
        fixture
            .node()
            .shutdown()
            .await
            .expect("shut down test node");
    }

    #[derive(Clone)]
    struct WarnCapture(Arc<std::sync::Mutex<String>>);

    #[test]
    fn version_skewed_refused_row_keeps_its_refusal_and_warns_on_the_skipped_projection() {
        crate::test_support::enable_scoped_event_capture();
        let captured = Arc::new(std::sync::Mutex::new(String::new()));
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_writer(WarnCapture(captured.clone()))
            .finish();
        let runtime = nuclei::Builder::new()
            .worker_threads(0)
            .thread_stack_size(gents_store::edge_runtime::GENTS_EDGE_STACK_SIZE)
            .build()
            .unwrap();
        tracing::subscriber::with_default(subscriber, || {
            runtime.block_on(async {
                let fixture = AdmissionFixture::new("version-skew").await;
                let agent_did = fixture.agent().did().to_owned();
                let escaped_agent_did = gents_store::graphql::escape_graphql_string(&agent_did);
                let node_did = gents_store::graphql::escape_graphql_string(fixture.runtime().did());
                let doc_id = fixture
                    .write_as(
                        &fixture.home.agent_access,
                        format!(
                            r#"mutation {{ create_AgentRequest(input: {{
                            request_id: "version-skewed", purpose: "normal", node_did: "{node_did}",
                            requester_did: "{node_did}", agent_did: "{escaped_agent_did}",
                            session_id: "skew-session", content: "run the disallowed skill",
                            lifecycle_state: "pending", created_at: "2026-09-01T00:00:00Z",
                            input: {{ future_field: "written by a newer runtime" }},
                            retry_count: 0, request_hop: 0
                        }}) {{ _docID }} }}"#
                        ),
                        "AgentRequest",
                    )
                    .await;
                fixture.grant_working_agent(&doc_id, &agent_did).await;

                super::terminalize_pending_request_rejection(
                    fixture.node(),
                    &doc_id,
                    fixture.runtime().did(),
                    &agent_did,
                    fixture.agent().as_ref(),
                    "request admission denied: request activates a skill outside its context allowlist",
                    "test.admission_rejection_version_skew",
                )
                .await
                .unwrap();

                let selected = fixture
                    .read_as_agent(&format!(
                        r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ lifecycle_state }} AgentSession(filter: {{ session_id: {{ _eq: "skew-session" }} }}) {{ observation }} }}"#,
                        gents_store::graphql::escape_graphql_string(&doc_id),
                    ))
                    .await;
                assert!(!selected.has_errors(), "{:?}", selected.errors);
                let data = selected.data.as_ref().unwrap();
                assert_eq!(data["AgentRequest"][0]["lifecycle_state"], "failed");
                assert_eq!(
                    data["AgentSession"],
                    serde_json::json!([{ "observation": null }]),
                    "an undecodable row is not projected onto its session"
                );
                fixture.node().shutdown().await.expect("shut down test node");
            });
        });
        let logs = captured.lock().unwrap().clone();
        assert!(
            logs.contains("refused row skipped session projection"),
            "the version-skew skip must be observable, log: {logs}"
        );
    }

    impl std::io::Write for WarnCapture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap()
                .push_str(&String::from_utf8_lossy(buf));
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for WarnCapture {
        type Writer = WarnCapture;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }
}

#[cfg(test)]
mod child_scope_fixture;

#[cfg(test)]
mod auxiliary_repair_tests;

#[cfg(test)]
mod auxiliary_binding_contract_tests;
