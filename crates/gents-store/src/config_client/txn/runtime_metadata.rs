use serde_json::Value;

use super::apply_txn::TxnBackend;
use super::{graphql, ConfigApplyTxn, ConfigClientError};
use crate::config_client::Result;

impl ConfigApplyTxn<'_> {
    /// Read only account-selection metadata as this transaction's bound
    /// runtime. Native document ACP still filters and authorizes the read, and
    /// only accounts the Node's side stored are returned.
    /// The credential owner supplies `query`; store holds no OAuthCredential
    /// selection of its own.
    pub async fn execute_runtime_account_metadata_query(
        &self,
        node_did: &str,
        query: &str,
    ) -> Result<defra_node::QueryResponse> {
        let collection = gents_protocol::schemas::OAUTH_CREDENTIAL_NAME;
        let mut response = self
            .execute_runtime_metadata_query(node_did, collection, query)
            .await?;
        let runtime =
            identity::Did::new(node_did).map_err(ConfigClientError::RelationshipTargetIdentity)?;
        if let Some(rows) = response
            .data
            .as_mut()
            .and_then(|data| data.get_mut(collection))
            .and_then(Value::as_array_mut)
            .filter(|rows| !rows.is_empty())
        {
            let node_doc = self.runtime_node_doc_id(&runtime).await?;
            let (node_doc, node_state) = match node_doc {
                Some(doc) => {
                    let observed = self
                        .document_owners_as(&runtime, "Node", std::slice::from_ref(&doc))
                        .await?;
                    match observed.first() {
                        Some(row) if row.visible && row.owner.is_some() => (
                            Some(doc),
                            super::configuration_admission::NodeState::Resolved,
                        ),
                        Some(row) if row.visible => {
                            (None, super::configuration_admission::NodeState::Pending)
                        }
                        _ => (None, super::configuration_admission::NodeState::Unresolved),
                    }
                }
                None => (None, super::configuration_admission::NodeState::Unresolved),
            };
            self.retain_rows_of_node(
                node_did,
                node_doc.as_deref(),
                node_state,
                Some(&runtime),
                collection,
                rows,
            )
            .await?;
        }
        Ok(response)
    }

    /// Read only the runtime Node's hop cap as this transaction's bound
    /// runtime. Native document ACP still filters the Node row.
    pub(super) async fn execute_runtime_hop_cap_query(
        &self,
        node_did: &str,
    ) -> Result<defra_node::QueryResponse> {
        self.execute_runtime_metadata_query(
            node_did,
            crate::collection::Collection::Node.graphql_type(),
            &super::runtime_hop_cap::runtime_hop_cap_query(node_did),
        )
        .await
    }

    async fn execute_runtime_metadata_query(
        &self,
        node_did: &str,
        collection: &str,
        query: &str,
    ) -> Result<defra_node::QueryResponse> {
        let TxnBackend::Embedded {
            node,
            agent_signer: Some(agent_signer),
            ..
        } = &self.backend
        else {
            return Err(ConfigClientError::EmbeddedAccessRequired);
        };
        if node.node_identity_did() != Some(node_did)
            || agent_signer.node_did() != node_did
            || self.actor_did() != Some(agent_signer.did())
        {
            return Err(ConfigClientError::TransactionActorMismatch);
        }
        let runtime =
            identity::Did::new(node_did).map_err(ConfigClientError::RelationshipTargetIdentity)?;
        graphql::ensure_query_document(query)?;
        let mut response = self
            .execute_local_response_with_actor(query, None, Some(runtime.clone()), None)
            .await?;
        let data = response
            .data
            .as_mut()
            .and_then(Value::as_object_mut)
            .ok_or(ConfigClientError::InvalidOwnerObservation)?;
        if data.len() != 1 {
            return Err(ConfigClientError::InvalidOwnerObservation);
        }
        let rows = data
            .get_mut(collection)
            .and_then(Value::as_array_mut)
            .ok_or(ConfigClientError::InvalidOwnerObservation)?;
        if rows.is_empty() {
            return Ok(response);
        }
        let doc_ids = rows
            .iter()
            .map(|row| {
                row["_docID"]
                    .as_str()
                    .map(str::to_owned)
                    .ok_or(ConfigClientError::InvalidOwnerObservation)
            })
            .collect::<Result<Vec<_>>>()?;
        let decisions = self.runtime_may_use(&runtime, collection, &doc_ids).await?;
        if decisions.len() != doc_ids.len() {
            return Err(ConfigClientError::InvalidOwnerObservation);
        }
        let mut decisions = decisions.into_iter();
        rows.retain(|_| decisions.next() == Some(true));
        Ok(response)
    }
}
