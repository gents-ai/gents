use std::sync::Arc;

use chrono::{DateTime, Utc};
use gents_protocol::{
    client_access::{
        admit_request, ClientAccessDecision, ClientAccessReceipt, ClientAccessRequest,
        ClientAccessState, DecideClientAccess, RequestAdmission, RequestAdmissionInput,
    },
    document_query::{
        fields::{client_runtime_access_request as fields, node as node_fields},
        Filter, Input, Query, Selection, Update,
    },
    runtime_invite::{
        CreateRuntimeInvite, RuntimeInviteError, RuntimeInviteRecord, RuntimeInviteView,
        RUNTIME_INVITE_DEFAULT_VALIDITY_SECS, RUNTIME_INVITE_MAX_VALIDITY_SECS,
        RUNTIME_INVITE_SCOPE_NODE, RUNTIME_INVITE_VERSION,
    },
};
use serde::Deserialize;
use serde_json::json;

use crate::{
    config_client::{
        client_authentication::ClientAuthorization, ConfigAccess, ConfigClientError, NodePermission,
    },
    identity::{
        grant_enrollment_authority, load_enrollment_grant_receipts, EnrollmentGrantError,
        EnrollmentGrantWithdrawal, IdentityError, NodeIdentity,
    },
};

#[derive(Debug, thiserror::Error)]
pub enum ClientAccessError {
    #[error("this client access request is not authorized")]
    Refused,
    #[error("the client access request expired before this runtime retained it")]
    ExpiredUnretained,
    #[error("the client access request expired before it was approved")]
    Expired,
    #[error("the client access request has an invalid retained record")]
    Record,
    #[error("the client access operation stopped before it finished")]
    Interrupted,
    #[error(fmt = gents_protocol::error_chain::held)]
    Access(#[from] ConfigClientError),
    #[error(transparent)]
    Identity(#[from] IdentityError),
    #[error(transparent)]
    Did(#[from] identity::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Grant(#[from] EnrollmentGrantError),
    #[error(transparent)]
    Invite(#[from] gents_protocol::runtime_invite::RuntimeInviteError),
}

impl crate::config_client::TransactionFailure for ClientAccessError {
    fn config_client_error(&self) -> Option<&ConfigClientError> {
        match self {
            Self::Access(error) => Some(error),
            Self::Grant(error) => error.config_client_error(),
            _ => None,
        }
    }
}

#[derive(Deserialize)]
struct RetainedRequest {
    #[serde(rename = "_docID")]
    doc_id: String,
    intent_json: String,
    state: String,
    node_doc_id: String,
}

impl RetainedRequest {
    fn request(&self) -> Result<ClientAccessRequest, ClientAccessError> {
        Ok(serde_json::from_str(&self.intent_json)?)
    }

    fn receipt(&self) -> Result<ClientAccessReceipt, ClientAccessError> {
        let request = self.request()?;
        Ok(ClientAccessReceipt {
            request_id: request.request_id,
            node_did: request.node_did,
            client_did: request.client_did,
            state: serde_json::from_value(json!(self.state))?,
        })
    }
}

fn request_freshness(request: &ClientAccessRequest, now: DateTime<Utc>) -> (bool, bool) {
    DateTime::parse_from_rfc3339(&request.issued_at)
        .ok()
        .zip(DateTime::parse_from_rfc3339(&request.expires_at).ok())
        .map(|(issued, expires)| {
            let valid = issued < expires && expires - issued <= chrono::Duration::minutes(5);
            (
                valid && issued <= now && now < expires,
                valid && expires <= now,
            )
        })
        .unwrap_or((false, false))
}

fn client_pending_requests_query(
    node_did: &str,
    client_did: &str,
) -> gents_protocol::document_query::Rendered {
    Query::select(
        Selection::doc_id()
            .field(fields::INTENT_JSON)
            .field(fields::STATE)
            .field(fields::NODE_DOC_ID),
    )
    .filter(
        Filter::eq(fields::NODE_DID, node_did)
            .and(Filter::eq(fields::CLIENT_DID, client_did))
            .and(Filter::eq(fields::STATE, "pending")),
    )
    .render()
}

fn retained_many(response: &serde_json::Value) -> Result<Vec<RetainedRequest>, ClientAccessError> {
    let rows = response["data"]["ClientRuntimeAccessRequest"]
        .as_array()
        .ok_or(ClientAccessError::Record)?;
    rows.iter()
        .cloned()
        .map(serde_json::from_value)
        .collect::<Result<Vec<_>, _>>()
        .map_err(Into::into)
}

fn state_token(state: ClientAccessState) -> Result<String, ClientAccessError> {
    serde_json::to_value(state)?
        .as_str()
        .map(str::to_owned)
        .ok_or(ClientAccessError::Record)
}

fn request_query(request_id: &str) -> gents_protocol::document_query::Rendered {
    Query::select(
        Selection::doc_id()
            .field(fields::INTENT_JSON)
            .field(fields::STATE)
            .field(fields::NODE_DOC_ID),
    )
    .filter(Filter::eq(fields::REQUEST_ID, request_id))
    .limit(2)
    .render()
}

fn retained(response: &serde_json::Value) -> Result<Option<RetainedRequest>, ClientAccessError> {
    let rows = response["data"]["ClientRuntimeAccessRequest"]
        .as_array()
        .ok_or(ClientAccessError::Record)?;
    if rows.len() > 1 {
        return Err(ClientAccessError::Record);
    }
    rows.first()
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(Into::into)
}

#[cfg(feature = "embedded-node")]
#[derive(Clone)]
pub struct ClientAccessOwner {
    node: Arc<defra_node::Node>,
    identity: Arc<dyn NodeIdentity>,
}

/// Run `operation` to its end even when its caller stops waiting: a request
/// dropped halfway would release the client access gate while a relationship
/// change it started still lands.
#[cfg(feature = "embedded-node")]
async fn to_completion<T, F>(operation: F) -> Result<T, ClientAccessError>
where
    T: Send + 'static,
    F: std::future::Future<Output = Result<T, ClientAccessError>> + Send + 'static,
{
    use tracing::Instrument as _;
    let (send, receive) = nuclei::sync::oneshot::channel();
    nuclei::spawn(
        async move {
            let _ = send.send(operation.await);
        }
        .in_current_span(),
    )
    .detach();
    receive.await.map_err(|_| ClientAccessError::Interrupted)?
}

#[cfg(feature = "embedded-node")]
impl ClientAccessOwner {
    pub fn new(node: Arc<defra_node::Node>, identity: Arc<dyn NodeIdentity>) -> Self {
        Self { node, identity }
    }

    async fn decisions(&self) -> nuclei::sync::OwnedMutexGuard<()> {
        crate::identity::client_access_gate(&self.node)
            .lock_owned()
            .await
    }

    fn runtime(&self) -> Result<ConfigAccess, ClientAccessError> {
        if self.node.node_identity_did() != Some(self.identity.did()) {
            return Err(ClientAccessError::Refused);
        }
        Ok(ConfigAccess::local_as(
            self.node.clone(),
            self.identity.did().parse()?,
        ))
    }

    async fn node_document(&self, runtime: &ConfigAccess) -> Result<String, ClientAccessError> {
        let query = Query::select(Selection::doc_id())
            .filter(Filter::eq(node_fields::NODE_DID, self.identity.did()))
            .limit(2)
            .render();
        let response = runtime.read(&query).await?;
        let Some([node]) = response["data"]["Node"].as_array().map(Vec::as_slice) else {
            return Err(ClientAccessError::Record);
        };
        node["_docID"]
            .as_str()
            .map(str::to_owned)
            .ok_or(ClientAccessError::Record)
    }

    async fn caller_may_administer_node(
        &self,
        caller: &ClientAuthorization,
        node_doc_id: &str,
    ) -> Result<bool, ClientAccessError> {
        let approver = ConfigAccess::local_as(self.node.clone(), caller.actor().clone())
            .with_client_authorization(caller.clone())?;
        let doc_ids = [node_doc_id.to_owned()];
        approver
            .transact_readonly("client_access.approver", |txn| {
                let doc_ids = &doc_ids;
                let actor = caller.actor();
                Box::pin(async move {
                    Ok::<_, ClientAccessError>(matches!(
                        txn.observe_document_access(
                            actor,
                            "Node",
                            doc_ids,
                            defra_node::DocumentAccessMode::Document {
                                permission: acp::DocumentPermission::Update,
                                node_permission: NodePermission::DocumentUpdate,
                            }
                        )
                        .await?
                        .as_slice(),
                        [defra_node::DocumentAccessDecision::Visible]
                    ))
                })
            })
            .await
    }

    pub async fn create_invite(
        &self,
        caller: ClientAuthorization,
        request: CreateRuntimeInvite,
        graphql: &str,
    ) -> Result<RuntimeInviteView, ClientAccessError> {
        if request.node_did != self.identity.did() {
            return Err(ClientAccessError::Refused);
        }
        let runtime = self.runtime()?;
        let node_doc_id = self.node_document(&runtime).await?;
        if !self
            .caller_may_administer_node(&caller, &node_doc_id)
            .await?
        {
            return Err(ClientAccessError::Refused);
        }
        let validity = request
            .valid_for_seconds
            .unwrap_or(RUNTIME_INVITE_DEFAULT_VALIDITY_SECS);
        if validity == 0 || validity > RUNTIME_INVITE_MAX_VALIDITY_SECS {
            return Err(RuntimeInviteError::InvalidValidity.into());
        }
        let issued = Utc::now();
        let mut record = RuntimeInviteRecord {
            version: RUNTIME_INVITE_VERSION,
            invite_id: format!("invite-{}", uuid::Uuid::new_v4().simple()),
            node_did: self.identity.did().to_owned(),
            admin_did: caller.actor().as_str().to_owned(),
            graphql: graphql.to_owned(),
            label: request.label,
            scope: RUNTIME_INVITE_SCOPE_NODE.to_owned(),
            issued_at: issued.to_rfc3339(),
            expires_at: (issued + chrono::Duration::seconds(validity as i64)).to_rfc3339(),
            signature: vec![0; 64],
        };
        record.validate_shaped()?;
        record.signature = self.identity.sign(&record.signing_payload()).await?;
        RuntimeInviteView::from_record(&record).map_err(Into::into)
    }

    pub async fn request(
        &self,
        caller: ClientAuthorization,
        request: ClientAccessRequest,
    ) -> Result<ClientAccessReceipt, ClientAccessError> {
        let _decision = self.decisions().await;
        let runtime = self.runtime()?;
        let existing = retained(
            &runtime
                .read_for_decision(&request_query(&request.request_id))
                .await?,
        )?;
        let same = existing
            .as_ref()
            .map(|row| row.request())
            .transpose()?
            .as_ref()
            == Some(&request);
        let now = Utc::now();
        let (fresh, expired) = request_freshness(&request, now);
        let signature = crate::identity::verify_did_signature(
            &request.client_did,
            &request.signing_payload()?,
            &request.signature,
        )
        .unwrap_or(false);
        let retained_pending = existing.as_ref().is_some_and(|row| row.state == "pending");
        let retained_granted = if retained_pending {
            load_enrollment_grant_receipts(&runtime, &request.client_did)
                .await?
                .iter()
                .any(|grant| !grant.withdrawn && grant.request_id == request.request_id)
        } else {
            false
        };
        if request.request_id.is_empty() || request.label.trim().is_empty() {
            return Err(ClientAccessError::Refused);
        }
        match admit_request(RequestAdmissionInput {
            caller_matches: caller.actor().as_str() == request.client_did,
            node_matches: request.node_did == self.identity.did(),
            signature_verified: signature,
            retained_exists: existing.is_some(),
            retained_same: same,
            retained_pending,
            retained_granted,
            fresh,
            expired,
        }) {
            RequestAdmission::Accepted => {}
            RequestAdmission::Refused => return Err(ClientAccessError::Refused),
            RequestAdmission::Expired => {
                if let Some(existing) = existing {
                    let node_doc_id = self.node_document(&runtime).await?;
                    if existing.node_doc_id != node_doc_id {
                        return Err(ClientAccessError::Refused);
                    }
                    return Err(ClientAccessError::Expired);
                }
                return Err(ClientAccessError::ExpiredUnretained);
            }
        }
        let node_doc_id = self.node_document(&runtime).await?;
        if let Some(existing) = existing {
            if existing.node_doc_id != node_doc_id {
                return Err(ClientAccessError::Refused);
            }
            return existing.receipt();
        }
        let prior_pending = retained_many(
            &runtime
                .read_for_decision(&client_pending_requests_query(
                    &request.node_did,
                    &request.client_did,
                ))
                .await?,
        )?;
        let live_grants = load_enrollment_grant_receipts(&runtime, &request.client_did).await?;
        let mut supersede_queries = Vec::new();
        for row in &prior_pending {
            if row.node_doc_id != node_doc_id {
                continue;
            }
            let Ok(prior) = row.request() else {
                continue;
            };
            let Ok(prior_state) = serde_json::from_value::<ClientAccessState>(json!(row.state))
            else {
                continue;
            };
            let has_live_grant = live_grants
                .iter()
                .any(|grant| !grant.withdrawn && grant.request_id == prior.request_id);
            let next = prior_state.supersede_on_new_request(
                prior.client_did == request.client_did,
                prior.request_id != request.request_id,
                has_live_grant,
            );
            if next != prior_state {
                let token = state_token(next)?;
                supersede_queries.push(
                    Update::doc(&row.doc_id, Input::new().set(fields::STATE, token)).render(),
                );
            }
        }
        let input = json!({
            "request_id": request.request_id, "node_did": request.node_did, "client_did": request.client_did,
            "intent_json": serde_json::to_string(&request)?, "state": "pending", "node_doc_id": node_doc_id, "parent_linked": true,
        });
        runtime.transact_write("client_access.request", |txn| {
            let input = &input;
            let node_doc_id = &node_doc_id;
            let supersede_queries = &supersede_queries;
            Box::pin(async move {
                for supersede in supersede_queries {
                    txn.run(supersede).await?;
                }
                let response = txn.execute_client_signed_create(
                    "mutation($input: ClientRuntimeAccessRequestMutationInputArg!) { create_ClientRuntimeAccessRequest(input: $input) { _docID } }",
                    &json!({"input": input}), gents_protocol::schemas::CLIENT_RUNTIME_ACCESS_REQUEST,
                ).await?;
                let doc_id = gents_protocol::graphql::extract_mutation_doc_id(&response, "ClientRuntimeAccessRequest").map_err(|_| ClientAccessError::Record)?;
                txn.add_resource_relationship("ClientRuntimeAccessRequest", &doc_id, "parent", "nodes", node_doc_id).await?;
                Ok::<_, ClientAccessError>(())
            })
        }).await?;
        Ok(ClientAccessReceipt {
            request_id: request.request_id,
            node_did: request.node_did,
            client_did: request.client_did,
            state: ClientAccessState::Pending,
        })
    }

    pub async fn decide(
        &self,
        caller: ClientAuthorization,
        decision: DecideClientAccess,
    ) -> Result<ClientAccessReceipt, ClientAccessError> {
        let owner = self.clone();
        to_completion(async move { owner.decide_serialized(caller, decision).await }).await
    }

    async fn decide_serialized(
        &self,
        caller: ClientAuthorization,
        decision: DecideClientAccess,
    ) -> Result<ClientAccessReceipt, ClientAccessError> {
        let _decision = self.decisions().await;
        if decision.node_did != self.identity.did() {
            return Err(ClientAccessError::Refused);
        }
        let runtime = self.runtime()?;
        let approver = ConfigAccess::local_as(self.node.clone(), caller.actor().clone())
            .with_client_authorization(caller.clone())?;
        let existing = retained(
            &runtime
                .read_for_decision(&request_query(&decision.request_id))
                .await?,
        )?
        .ok_or(ClientAccessError::Record)?;
        let mut receipt = existing.receipt()?;
        let signed = existing.request()?;
        if receipt.request_id != decision.request_id
            || receipt.node_did != self.identity.did()
            || existing.node_doc_id != self.node_document(&runtime).await?
            || !crate::identity::verify_did_signature(
                &signed.client_did,
                &signed.signing_payload()?,
                &signed.signature,
            )?
        {
            return Err(ClientAccessError::Refused);
        }
        let allowed = self
            .caller_may_administer_node(&caller, &existing.node_doc_id)
            .await?;
        if !allowed {
            return Err(ClientAccessError::Refused);
        }
        let now = Utc::now();
        let (request_fresh, _) = request_freshness(&signed, now);
        let grant_receipts = load_enrollment_grant_receipts(&runtime, &receipt.client_did).await?;
        let grant_recorded = grant_receipts
            .iter()
            .any(|grant| !grant.withdrawn && grant.request_id == receipt.request_id);
        if receipt.state == ClientAccessState::Pending
            && decision.decision == ClientAccessDecision::Approve
            && !request_fresh
            && !grant_recorded
        {
            return Err(ClientAccessError::Expired);
        }
        let next =
            receipt
                .state
                .settle(decision.decision, request_fresh, grant_recorded, true, true);
        if next == receipt.state {
            return Ok(receipt);
        }
        let member = receipt.client_did.parse()?;
        match decision.decision {
            ClientAccessDecision::Approve => {
                grant_enrollment_authority(
                    &approver,
                    &runtime,
                    &runtime,
                    &existing.node_doc_id,
                    &receipt.request_id,
                    &member,
                )
                .await?;
            }
            ClientAccessDecision::Reject | ClientAccessDecision::Revoke => {
                if let Some(withdrawal) =
                    EnrollmentGrantWithdrawal::plan(&receipt.request_id, &grant_receipts)?
                {
                    withdrawal
                        .withdraw_as(&approver, &runtime, &runtime, &existing.node_doc_id)
                        .await?;
                }
            }
        }
        let sibling_settlements = self
            .sibling_settlement_updates(&runtime, &existing, &receipt, decision.decision, now)
            .await?;
        for (sibling_request_id, _) in &sibling_settlements {
            let current_receipts =
                load_enrollment_grant_receipts(&runtime, &receipt.client_did).await?;
            if let Some(withdrawal) =
                EnrollmentGrantWithdrawal::plan(sibling_request_id, &current_receipts)?
            {
                withdrawal
                    .withdraw_as(&approver, &runtime, &runtime, &existing.node_doc_id)
                    .await?;
            }
        }
        let next_token = state_token(next)?;
        let query = Update::doc(
            &existing.doc_id,
            Input::new().set(fields::STATE, next_token),
        )
        .render();
        let response = runtime
            .transact_write("client_access.settle", |txn| {
                let query = &query;
                let sibling_settlements = &sibling_settlements;
                Box::pin(async move {
                    let response = txn.run(query).await?;
                    for (_, update) in sibling_settlements {
                        txn.run(update).await?;
                    }
                    Ok::<_, ClientAccessError>(response)
                })
            })
            .await?;
        if gents_protocol::graphql::graphql_rows_from_response(
            &response,
            "update_ClientRuntimeAccessRequest",
        )
        .len()
            != 1
        {
            return Err(ClientAccessError::Record);
        }
        receipt.state = next;
        Ok(receipt)
    }

    async fn sibling_settlement_updates(
        &self,
        runtime: &ConfigAccess,
        existing: &RetainedRequest,
        receipt: &ClientAccessReceipt,
        decision: ClientAccessDecision,
        now: DateTime<Utc>,
    ) -> Result<Vec<(String, gents_protocol::document_query::Rendered)>, ClientAccessError> {
        let pending_siblings = retained_many(
            &runtime
                .read_for_decision(&client_pending_requests_query(
                    &receipt.node_did,
                    &receipt.client_did,
                ))
                .await?,
        )?;
        let mut updates = Vec::new();
        for sibling in pending_siblings {
            if sibling.node_doc_id != existing.node_doc_id {
                continue;
            }
            let Ok(sibling_request) = sibling.request() else {
                continue;
            };
            let Ok(sibling_state) =
                serde_json::from_value::<ClientAccessState>(json!(sibling.state))
            else {
                continue;
            };
            let (sibling_fresh, _) = request_freshness(&sibling_request, now);
            let next_sibling = sibling_state.settle_sibling(
                true,
                sibling_request.client_did == receipt.client_did,
                sibling_request.request_id != receipt.request_id,
                decision,
                sibling_fresh,
            );
            if next_sibling != sibling_state {
                let token = state_token(next_sibling)?;
                updates.push((
                    sibling_request.request_id,
                    Update::doc(&sibling.doc_id, Input::new().set(fields::STATE, token)).render(),
                ));
            }
        }
        Ok(updates)
    }
}

#[cfg(feature = "embedded-node")]
impl ClientAccessOwner {
    /// One owed-settlement pass's withdrawals for `caller`: the runtime acts
    /// as the caller under the credential its request carried and signs
    /// nothing (Lean `Identity.EnrollmentGrant.settlementStep`), serialized
    /// with this node's client-access decisions and deliberate administration
    /// grants (`client_access_gate`).
    pub async fn settle_withdrawals(
        &self,
        caller: ClientAuthorization,
    ) -> Result<Vec<gents_protocol::owed_settlement::OwedStanding>, ClientAccessError> {
        let owner = self.clone();
        to_completion(async move { owner.settle_serialized(caller).await }).await
    }

    async fn settle_serialized(
        &self,
        caller: ClientAuthorization,
    ) -> Result<Vec<gents_protocol::owed_settlement::OwedStanding>, ClientAccessError> {
        let _decision = self.decisions().await;
        let runtime = self.runtime()?;
        let node_doc_id = self.node_document(&runtime).await?;
        let issuer = ConfigAccess::local_as(self.node.clone(), caller.actor().clone())
            .with_client_authorization(caller)?;
        Ok(crate::identity::settle_owed_withdrawals(&issuer, &runtime, &node_doc_id).await?)
    }

    /// The administration removals this home owes that `caller` may
    /// complete, for a client to show its person.
    pub async fn owed_removals(
        &self,
        caller: ClientAuthorization,
    ) -> Result<Vec<gents_protocol::owed_settlement::OwedRemoval>, ClientAccessError> {
        let runtime = self.runtime()?;
        let node_doc_id = self.node_document(&runtime).await?;
        let observer = ConfigAccess::local_as(self.node.clone(), caller.actor().clone())
            .with_client_authorization(caller)?;
        Ok(crate::identity::owed_removals(&observer, &runtime, &node_doc_id).await?)
    }
}

async fn live_grant_request_ids_for_listing(
    access: &ConfigAccess,
    node_did: &str,
    client_did: &str,
) -> Result<rapidhash::RapidHashSet<String>, ClientAccessError> {
    use gents_protocol::document_query::fields::network_enrollment_grant as grant_fields;
    if let Ok(runtime_did) = identity::Did::new(node_did) {
        match crate::identity::load_enrollment_grant_receipts_owned_by(
            access,
            &runtime_did,
            client_did,
        )
        .await
        {
            Ok(receipts) => {
                return Ok(receipts
                    .into_iter()
                    .filter(|receipt| !receipt.withdrawn)
                    .map(|receipt| receipt.request_id)
                    .collect());
            }
            Err(EnrollmentGrantError::Read(
                ConfigClientError::OwnerObservationRequiresEmbedded,
            )) => {}
            Err(error) => return Err(error.into()),
        }
    }
    let query = Query::select(
        Selection::new()
            .field(grant_fields::REQUEST_ID)
            .field(grant_fields::WITHDRAWN_AT),
    )
    .filter(Filter::eq(grant_fields::MEMBER_DID, client_did))
    .render();
    let response = access.read(&query).await?;
    Ok(gents_protocol::graphql::graphql_rows_from_response(
        &response,
        gents_protocol::schemas::NETWORK_ENROLLMENT_GRANT_NAME,
    )
    .into_iter()
    .filter(|row| row["withdrawn_at"].is_null())
    .filter_map(|row| row["request_id"].as_str().map(str::to_owned))
    .collect())
}

pub async fn list_requests(
    access: &ConfigAccess,
    node_did: &str,
) -> Result<Vec<ClientAccessReceipt>, ClientAccessError> {
    let query = Query::select(
        Selection::doc_id()
            .field(fields::INTENT_JSON)
            .field(fields::STATE)
            .field(fields::NODE_DOC_ID),
    )
    .filter(Filter::eq(fields::NODE_DID, node_did))
    .render();
    let response = access.read(&query).await?;
    let retained: Vec<RetainedRequest> =
        serde_json::from_value(response["data"]["ClientRuntimeAccessRequest"].clone())?;
    let now = Utc::now();
    let mut grants_by_client =
        rapidhash::RapidHashMap::<String, rapidhash::RapidHashSet<String>>::default();
    let mut receipts = Vec::with_capacity(retained.len());
    for row in &retained {
        let request = row.request()?;
        if request.node_did != node_did
            || !crate::identity::verify_did_signature(
                &request.client_did,
                &request.signing_payload()?,
                &request.signature,
            )
            .unwrap_or(false)
        {
            return Err(ClientAccessError::Record);
        }
        let receipt = row.receipt()?;
        let (fresh, _) = request_freshness(&request, now);
        let grant_recorded = if receipt.state == ClientAccessState::Pending && !fresh {
            if !grants_by_client.contains_key(&request.client_did) {
                let ids = live_grant_request_ids_for_listing(access, node_did, &request.client_did)
                    .await?;
                grants_by_client.insert(request.client_did.clone(), ids);
            }
            grants_by_client
                .get(&request.client_did)
                .is_some_and(|ids| ids.contains(&request.request_id))
        } else {
            false
        };
        if receipt.state.listed(fresh, grant_recorded) {
            receipts.push(receipt);
        }
    }
    Ok(receipts)
}

#[cfg(all(test, feature = "embedded-node"))]
mod conformance;

#[cfg(all(test, feature = "vera"))]
mod native;
