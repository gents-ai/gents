use std::sync::Arc;

use anyhow::{Context, Result};
use chrono::Utc;
use gents::defra_node::Node as EmbeddedNode;
use gents_protocol::enrollment::{
    EnrollmentCandidateRequestCommand, EnrollmentOfferRecord, EnrollmentOperatorDecisionCommand,
    EnrollmentOperatorQuery, EnrollmentOperatorQueryCommand, EnrollmentRequestRecord,
};
use gents_store::identity::NodeIdentity;
use nuclei::sync::RwLock;
use serde::Serialize;

use super::{access::failure, router::RuntimeHttpState};
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use gents_protocol::operations::p2p::{ParticipantGrantRequest, ParticipantGrantResponse};
use gents_store::config_client::{client_authentication::ClientAuthorization, ConfigAccess};

pub(super) async fn grant(
    State(state): State<RuntimeHttpState>,
    identity: defra_http::ExtractIdentity,
    headers: HeaderMap,
    Json(input): Json<ParticipantGrantRequest>,
) -> Response {
    let Ok(caller) = ClientAuthorization::from_http(&identity, &headers) else {
        return failure(StatusCode::UNAUTHORIZED, "Connect this client first.");
    };
    let Some(service) = state.enrollment_decisions.read().await.clone() else {
        return failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "Enrollment authority is not ready.",
        );
    };
    match service.grant(caller, &input).await {
        Ok(response) => super::private_reader::private(Json(response).into_response()),
        Err(error) => failure(refusal_status(&error), &format!("{error:#}")),
    }
}

pub type EnrollmentOfferIssuerHandle =
    Arc<RwLock<Option<gents_p2p::p2p_reconcile::EnrollmentOfferIssuer>>>;
pub type EnrollmentDecisionServiceHandle = Arc<RwLock<Option<EnrollmentDecisionService>>>;

#[derive(Clone)]
pub struct EnrollmentDecisionService {
    identity: Arc<dyn NodeIdentity>,
    node: Arc<EmbeddedNode>,
    store: gents_p2p::p2p_reconcile::GraphqlEnrollmentStore,
}

impl EnrollmentDecisionService {
    pub fn new(identity: Arc<dyn NodeIdentity>, node: Arc<EmbeddedNode>) -> Self {
        Self {
            store: gents_p2p::p2p_reconcile::GraphqlEnrollmentStore::new(
                node.clone(),
                identity.clone(),
            ),
            identity,
            node,
        }
    }

    async fn grant(
        &self,
        caller: ClientAuthorization,
        input: &ParticipantGrantRequest,
    ) -> Result<ParticipantGrantResponse> {
        gents_store::local::document_acp::ensure_enrollment(
            &self.node,
            gents_store::local::document_acp::EnrollmentRequest::Decision,
        )
        .await?;
        let runtime = ConfigAccess::local_runtime(self.node.clone(), self.identity.clone())?;
        let approver = ConfigAccess::local_as(self.node.clone(), caller.actor().clone())
            .with_client_authorization(caller)?;
        let projection = self.store.load_projection().await?;
        let pending = projection.pending_for_decision(&input.request_id)?;
        let outcome =
            gents_store::identity::grant_as_approver(&gents_store::identity::EnrollmentApproval {
                approver: &approver,
                runtime: &runtime,
                nac_owner: &runtime,
                node: self.identity.as_ref(),
                request: &pending.request,
                level: &gents_protocol::operations::p2p::EnrollmentLevel::Participant {
                    agents: input.agents.clone(),
                },
                lease_seconds: None,
                expected: Some((&input.node_did, &input.candidate_did)),
            })
            .await?;
        Ok(ParticipantGrantResponse {
            recorded: outcome
                .recorded
                .iter()
                .map(|tuple| tuple.name().into_owned())
                .collect(),
            reissued: outcome.reissued,
        })
    }

    pub async fn decide(
        &self,
        command: &EnrollmentOperatorDecisionCommand,
    ) -> Result<gents_p2p::p2p_reconcile::EnrollmentDecisionOutcome> {
        gents_p2p::p2p_reconcile::decide_operator_command(
            self.identity.as_ref(),
            &self.node,
            &self.store,
            command,
        )
        .await
    }

    pub async fn query(
        &self,
        command: &EnrollmentOperatorQueryCommand,
    ) -> Result<serde_json::Value> {
        gents_store::local::document_acp::ensure_enrollment(
            &self.node,
            gents_store::local::document_acp::EnrollmentRequest::Pending,
        )
        .await?;
        let now = Utc::now();
        gents_p2p::p2p_reconcile::authenticate_operator_query(self.identity.as_ref(), command, now)
            .await?;
        gents_p2p::p2p_reconcile::consume_operator_nonce(
            &self.node,
            &command.admin_did,
            &command.nonce,
            now,
        )
        .await?;
        let projection = self.store.load_projection().await?;
        let mut view =
            gents_p2p::p2p_reconcile::operator_query_view(projection, &command.query, now)?;
        let field = match &command.query {
            EnrollmentOperatorQuery::Pending => return Ok(view),
            EnrollmentOperatorQuery::Members => "members",
            EnrollmentOperatorQuery::History => "history",
        };
        let entries = view[field]
            .as_array_mut()
            .context("invalid enrollment query result")?;
        let request_ids: Vec<_> = entries
            .iter()
            .filter_map(|entry| entry["request_id"].as_str())
            .collect();
        let runtime = ConfigAccess::local_runtime(self.node.clone(), self.identity.clone())?;
        let receipts = gents_store::identity::load_enrollment_grant_receipts_for_requests(
            &runtime,
            &request_ids,
        )
        .await?;
        for entry in entries {
            if let Some(receipt) = entry["request_id"]
                .as_str()
                .and_then(|id| receipts.get(id))
                .filter(|receipt| entry["candidate_did"] == receipt.member_did)
            {
                entry["level"] = serde_json::to_value(receipt.level())?;
            }
        }
        Ok(view)
    }

    pub async fn submit_request(
        &self,
        command: &EnrollmentCandidateRequestCommand,
    ) -> Result<EnrollmentRequestRecord> {
        gents_store::local::document_acp::ensure_enrollment(
            &self.node,
            gents_store::local::document_acp::EnrollmentRequest::Request,
        )
        .await?;
        let now = Utc::now();
        gents_p2p::p2p_reconcile::authenticate_operator_candidate_request(
            self.identity.as_ref(),
            command,
            now,
        )
        .await?;
        gents_p2p::p2p_reconcile::consume_operator_nonce(
            &self.node,
            &command.admin_did,
            &command.nonce,
            now,
        )
        .await?;
        gents_p2p::p2p_reconcile::enrollment_candidate::request_enrollment_named(
            &self.node,
            self.identity.as_ref(),
            command.offer_token.trim(),
            command.candidate_name.clone(),
        )
        .await
    }
}

impl EnrollmentDecisionService {
    pub async fn authenticate_node_reader(
        &self,
        signer_did: &str,
        payload: &[u8],
        sig: &[u8],
        nonce: &str,
    ) -> Result<()> {
        anyhow::ensure!(
            self.identity.verify(signer_did, payload, sig).await?,
            "operator command signature is invalid"
        );
        let access = gents_store::config_client::ConfigAccess::local_as(
            self.node.clone(),
            identity::Did::new(signer_did)?,
        );
        let rows = access
            .read_view(&gents_documents::views::config::NodeList::new(self.identity.did()).limit(2))
            .await?;
        anyhow::ensure!(rows.len() == 1, "the client cannot read this Node");
        gents_p2p::p2p_reconcile::consume_operator_nonce(&self.node, signer_did, nonce, Utc::now())
            .await
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum EnrollmentStatus {
    Available {
        token: String,
        offer: Box<EnrollmentOfferRecord>,
    },
    Unavailable {
        reason: &'static str,
    },
}

/// Why the status offers no enrollment while no offer issuer is installed: a
/// home that serves without an enrollment root never installs one
/// (`Identity.NodePublication.enrollment`).
pub fn unavailable_reason(provider: gents_store::local::document_acp::DocumentAcp) -> &'static str {
    use gents_store::local::document_acp::{enrollment, EnrollmentAnswer, EnrollmentRequest};
    match enrollment(provider, EnrollmentRequest::Offer) {
        EnrollmentAnswer::Served => "runtime_not_ready",
        EnrollmentAnswer::PeerNetworkingUnavailable => "peer_networking_unavailable",
    }
}

/// The HTTP status of a refused enrollment request: one a home cannot serve
/// at all is not a malformed request.
pub fn refusal_status(error: &anyhow::Error) -> axum::http::StatusCode {
    use gents_store::local::document_acp::DocumentAcpError;
    match DocumentAcpError::in_chain(error.as_ref()) {
        Some(DocumentAcpError::TransportGrantsAwaitProvider) => {
            axum::http::StatusCode::NOT_IMPLEMENTED
        }
        Some(DocumentAcpError::TransportMembership(_)) => {
            axum::http::StatusCode::SERVICE_UNAVAILABLE
        }
        _ => axum::http::StatusCode::BAD_REQUEST,
    }
}

pub fn empty_issuer_handle() -> EnrollmentOfferIssuerHandle {
    Arc::new(RwLock::new(None))
}

pub fn empty_decision_service_handle() -> EnrollmentDecisionServiceHandle {
    Arc::new(RwLock::new(None))
}

#[cfg(test)]
mod tests {
    use gents_store::local::document_acp::{DocumentAcp, DocumentAcpError};

    /// Lean `Identity.NodePublication.a_vera_home_refuses_every_enrollment_request`
    /// and `a_home_on_the_node_store_enrolls_as_before`, as the runtime's HTTP
    /// surface reports them.
    #[test]
    fn a_vera_home_reports_enrollment_unavailable_and_a_local_home_as_before() {
        assert_eq!(
            super::unavailable_reason(DocumentAcp::Vera),
            "peer_networking_unavailable"
        );
        assert_eq!(
            super::unavailable_reason(DocumentAcp::Local),
            "runtime_not_ready"
        );
        let refused = anyhow::Error::new(DocumentAcpError::TransportGrantsAwaitProvider)
            .context("deciding an enrollment request");
        assert_eq!(
            super::refusal_status(&refused),
            axum::http::StatusCode::NOT_IMPLEMENTED
        );
        assert_eq!(
            super::refusal_status(&anyhow::anyhow!("operator command signature is invalid")),
            axum::http::StatusCode::BAD_REQUEST
        );
    }
}
