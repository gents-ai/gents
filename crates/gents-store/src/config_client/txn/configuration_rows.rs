use std::borrow::Cow;

use identity::Did;
use rapidhash::{RapidHashMap, RapidHashSet};
use serde::Deserialize;
use serde_json::Value;

use super::apply_txn::TxnBackend;
use super::configuration_admission::{
    admit, subject, Admission, Author, NodeStanding, NodeState, Subject, Tier,
};
use super::{ConfigApplyTxn, ConfigClientError};
use crate::collection::Collection;
use crate::config_client::Result;
use crate::graphql::escape_graphql_string;

/// Decides, before any row is decoded, which configuration rows of one Node
/// the actor that stored them may write (Lean
/// `Identity.ConfigurationAdmission.admit`), as the Node observes their owners.
pub struct ConfigurationRows<'a, 't> {
    txn: &'a ConfigApplyTxn<'t>,
    node: Did,
    node_state: NodeState,
    standing: Option<NodeStanding<'a, 't>>,
    tenants: Option<RapidHashMap<String, String>>,
    agents: RapidHashMap<(String, Did), bool>,
}

fn text<'v>(row: &'v Value, field: &str) -> &'v str {
    row.get(field).and_then(Value::as_str).unwrap_or_default()
}

fn row_tenant_id<'v>(collection: &str, row: &'v Value) -> Cow<'v, str> {
    if collection == gents_protocol::schemas::EVENT_SOURCE_CURSOR_NAME {
        return row
            .get("consumer")
            .and_then(|value| {
                gents_protocol::event_delivery::EventConsumer::deserialize(value).ok()
            })
            .and_then(|consumer| consumer.tenant_id().map(str::to_owned))
            .map(Cow::Owned)
            .unwrap_or(Cow::Borrowed(""));
    }
    Cow::Borrowed(text(row, "tenant_id"))
}

fn rows<'v>(data: &'v Value, collection: &str) -> &'v [Value] {
    data.get(collection)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

impl<'a, 't> ConfigurationRows<'a, 't> {
    /// Begins configuration admission for `node_did` backed by `node_doc_id`.
    /// When the Node document has no recorded owner yet or is not visible to
    /// the Node, admission fails closed in `NodeState::Pending` /
    /// `NodeState::Unresolved` (Node-owned rows only, never unfiltered).
    pub async fn begin(
        txn: &'a ConfigApplyTxn<'t>,
        node_did: &'a str,
        node_doc_id: &'a str,
    ) -> Result<Self> {
        let node = Did::new(node_did).map_err(ConfigClientError::RelationshipTargetIdentity)?;
        let (resolved_doc, node_state) = txn
            .classify_node_state(Some(node_doc_id.to_owned()), Some(&node))
            .await?;
        let standing = resolved_doc.map(|_| NodeStanding::new(txn, node_did, node_doc_id));
        Ok(Self {
            txn,
            node,
            node_state,
            standing,
            tenants: None,
            agents: RapidHashMap::default(),
        })
    }

    /// Fails closed when no unique Node document could be resolved (zero or
    /// multiple visible Node rows). Only rows owned by `node_did` itself at
    /// `Tier::Node` are admitted.
    pub(crate) fn begin_unresolved(
        txn: &'a ConfigApplyTxn<'t>,
        node_did: &'a str,
        node_state: NodeState,
    ) -> Result<Self> {
        let node = Did::new(node_did).map_err(ConfigClientError::RelationshipTargetIdentity)?;
        Ok(Self {
            txn,
            node,
            node_state,
            standing: None,
            tenants: None,
            agents: RapidHashMap::default(),
        })
    }

    /// Removes the refused rows of `collection` from `data` and returns the
    /// document IDs of the contained ones.
    pub async fn admit(
        &mut self,
        collection: &str,
        data: &mut Value,
    ) -> Result<RapidHashSet<String>> {
        let owners = self
            .owners(collection, rows(data, collection), "_docID")
            .await?;
        let backends = if collection == gents_protocol::schemas::INFERENCE_BACKEND_OBSERVATION_NAME
        {
            self.owners(
                Collection::InferenceBackend.graphql_type(),
                rows(data, collection),
                "metadata_doc_id",
            )
            .await?
        } else {
            RapidHashMap::default()
        };
        let mut admitted = Vec::with_capacity(rows(data, collection).len());
        let mut contained = RapidHashSet::default();
        for row in rows(data, collection) {
            let doc_id = text(row, "_docID");
            let tenant_id = row_tenant_id(collection, row);
            let tenant_doc = if self.node_state == NodeState::Resolved {
                self.tenant_document(&tenant_id).await?
            } else {
                None
            };
            let tier = match (&tenant_doc, tenant_id.is_empty()) {
                (_, true) => Tier::Node,
                (Some(_), false) => Tier::RegisteredTenant,
                (None, false) => Tier::UnknownTenant,
            };
            let owner = owners.get(doc_id);
            let filed_with_backend =
                owner.is_some() && backends.get(text(row, "metadata_doc_id")) == owner;
            let subject = subject(collection, row, filed_with_backend);
            let mut author = self
                .author_without_agents(owner, tenant_doc.as_deref())
                .await?;
            if self.node_state == NodeState::Resolved {
                if let Some(owner) = owner.filter(|_| {
                    author == Author::Unrelated
                        && !matches!(subject, Subject::AgentCatalog | Subject::NodeRecord)
                }) {
                    if self
                        .is_agent(owner, &tenant_id, tenant_doc.as_deref())
                        .await?
                    {
                        author = Author::Agent;
                    }
                }
            }
            let admission = admit(self.node_state, subject, tier, author);
            if admission == Admission::Refused {
                tracing::warn!(
                    collection,
                    doc_id,
                    node_state = ?self.node_state,
                    ?tier,
                    ?author,
                    "leaving out a configuration row whose owner may not write it"
                );
            } else if admission == Admission::Contained {
                contained.insert(doc_id.to_owned());
            }
            admitted.push(admission != Admission::Refused);
        }
        if let Some(rows) = data.get_mut(collection).and_then(Value::as_array_mut) {
            let mut admitted = admitted.into_iter();
            rows.retain(|_| admitted.next().unwrap_or(false));
        }
        Ok(contained)
    }

    /// The registered owners of the documents `rows` name in `field`. External
    /// premise (defradb.rs `owed_reader`): until an external provider holds a
    /// new document's registration only its creator reads it, so a document the
    /// Node cannot see yet is asked for as this transaction's actor.
    async fn owners(
        &self,
        collection: &str,
        rows: &[Value],
        field: &str,
    ) -> Result<RapidHashMap<String, Did>> {
        let doc_ids = rows
            .iter()
            .map(|row| text(row, field))
            .filter(|doc_id| !doc_id.is_empty())
            .collect::<RapidHashSet<_>>()
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let mut owners = RapidHashMap::default();
        let mut unseen = Vec::new();
        for chunk in doc_ids.chunks(query::owners::MAX_OWNER_OBSERVATIONS) {
            for observed in self
                .txn
                .document_owners_as(&self.node, collection, chunk)
                .await?
            {
                match observed.owner {
                    Some(owner) => {
                        owners.insert(observed.doc_id, owner);
                    }
                    None if !observed.visible => unseen.push(observed.doc_id),
                    None => {}
                }
            }
        }
        if self.txn.actor_did().is_some() {
            for chunk in unseen.chunks(query::owners::MAX_OWNER_OBSERVATIONS) {
                for observed in self.txn.document_owners(collection, chunk).await? {
                    if let Some(owner) = observed.owner {
                        owners.insert(observed.doc_id, owner);
                    }
                }
            }
        }
        Ok(owners)
    }

    async fn author_without_agents(
        &mut self,
        owner: Option<&Did>,
        tenant_doc: Option<&str>,
    ) -> Result<Author> {
        let Some(standing) = self.standing.as_mut() else {
            return Ok(match owner {
                None => Author::Unknown,
                Some(owner) if owner == &self.node => Author::Node,
                Some(_) => Author::Unrelated,
            });
        };
        let author = standing.author(owner).await?;
        let (Author::Unrelated, Some(owner), Some(tenant_doc)) = (author, owner, tenant_doc) else {
            return Ok(author);
        };
        Ok(
            if standing.holds_update(owner, "Tenant", tenant_doc).await? {
                Author::TenantManager
            } else {
                author
            },
        )
    }

    /// Whether an admitted Agent row of the same Tenant, or of the Node, names
    /// `actor`.
    async fn is_agent(
        &mut self,
        actor: &Did,
        tenant_id: &str,
        tenant_doc: Option<&str>,
    ) -> Result<bool> {
        let key = (tenant_id.to_owned(), actor.clone());
        if let Some(known) = self.agents.get(&key) {
            return Ok(*known);
        }
        let collection = Collection::Agent.graphql_type();
        let data = self
            .read(&format!(
                r#"{{ {collection}(filter: {{ node_did: {{ _eq: "{}" }}, agent_did: {{ _eq: "{}" }} }}) {{ _docID tenant_id }} }}"#,
                escape_graphql_string(self.node.as_str()),
                escape_graphql_string(actor.as_str()),
            ))
            .await?;
        let found = rows(&data, collection);
        let owners = self.owners(collection, found, "_docID").await?;
        let tier = if tenant_doc.is_some() {
            Tier::RegisteredTenant
        } else {
            Tier::Node
        };
        let mut known = false;
        for row in found
            .iter()
            .filter(|row| text(row, "tenant_id") == tenant_id)
        {
            let author = self
                .author_without_agents(owners.get(text(row, "_docID")), tenant_doc)
                .await?;
            known |=
                admit(self.node_state, Subject::AgentCatalog, tier, author) != Admission::Refused;
        }
        self.agents.insert(key, known);
        Ok(known)
    }

    async fn tenant_document(&mut self, tenant_id: &str) -> Result<Option<String>> {
        if tenant_id.is_empty() {
            return Ok(None);
        }
        if self.tenants.is_none() {
            self.tenants = Some(self.registered_tenants().await?);
        }
        Ok(self
            .tenants
            .as_ref()
            .and_then(|tenants| tenants.get(tenant_id))
            .cloned())
    }

    async fn registered_tenants(&mut self) -> Result<RapidHashMap<String, String>> {
        let collection = gents_protocol::schemas::TENANT_REGISTRATION_NAME;
        let data = self
            .read(&format!(
                r#"{{ {collection}(filter: {{ node_did: {{ _eq: "{}" }} }}) {{ _docID tenant_id tenant_doc_id }} }}"#,
                escape_graphql_string(self.node.as_str())
            ))
            .await?;
        let registrations = rows(&data, collection);
        let owners = self.owners(collection, registrations, "_docID").await?;
        let mut tenants = RapidHashMap::default();
        for row in registrations {
            let author = self
                .author_without_agents(owners.get(text(row, "_docID")), None)
                .await?;
            if admit(
                self.node_state,
                subject(collection, row, false),
                Tier::Node,
                author,
            ) != Admission::Refused
            {
                tenants.insert(
                    text(row, "tenant_id").to_owned(),
                    text(row, "tenant_doc_id").to_owned(),
                );
            }
        }
        Ok(tenants)
    }

    async fn read(&self, query: &str) -> Result<Value> {
        let response = self
            .txn
            .execute_local_response_with_actor(query, None, Some(self.node.clone()), None)
            .await?;
        Ok(response.data.unwrap_or(Value::Null))
    }
}

impl ConfigApplyTxn<'_> {
    /// Removes from `response`, before decoding, the rows of `collections` whose
    /// owner may not configure the Node this process serves, whoever reads
    /// them (Lean `Identity.ConfigurationAdmission.admit`, including the remote
    /// HTTP client premise documented there). Fails closed in
    /// `NodeState::Unresolved` / `NodeState::Pending` when the served Node
    /// document is absent, ambiguous, or lacks a registered owner.
    /// Each row must select `_docID`, `tenant_id` when its collection has one,
    /// `consumer` for `EventSourceCursor`, and `metadata_doc_id` for an
    /// observation. Returns the document IDs of the contained rows.
    pub(in crate::config_client) async fn retain_served_configuration(
        &self,
        node_did: &str,
        response: &mut Value,
        collections: &[&str],
    ) -> Result<RapidHashSet<String>> {
        let mut contained = RapidHashSet::default();
        let Some(data) = response
            .get_mut("data")
            .filter(|data| collections.iter().any(|name| !rows(data, name).is_empty()))
        else {
            return Ok(contained);
        };
        let TxnBackend::Embedded { node, .. } = &self.backend else {
            return Ok(contained);
        };
        if node.node_identity_did() != Some(node_did) {
            return Ok(contained);
        }
        let node = Did::new(node_did).map_err(ConfigClientError::RelationshipTargetIdentity)?;
        let node_doc = self.runtime_node_doc_id(&node).await?;
        let mut admission = match node_doc.as_deref() {
            Some(node_doc) => ConfigurationRows::begin(self, node_did, node_doc).await?,
            None => ConfigurationRows::begin_unresolved(self, node_did, NodeState::Unresolved)?,
        };
        for collection in collections {
            contained.extend(admission.admit(collection, data).await?);
        }
        Ok(contained)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_protocol::schemas::EVENT_SOURCE_CURSOR_NAME;
    use serde_json::json;

    #[test]
    fn row_tenant_id_reads_top_level_field_for_regular_collections() {
        assert_eq!(
            row_tenant_id("Trigger", &json!({ "tenant_id": "tenant-a" })),
            "tenant-a"
        );
        assert_eq!(row_tenant_id("Trigger", &json!({ "tenant_id": "" })), "");
        assert_eq!(row_tenant_id("Trigger", &json!({})), "");
        assert_eq!(row_tenant_id("Trigger", &json!({ "tenant_id": 42 })), "");
    }

    #[test]
    fn row_tenant_id_extracts_tenant_from_event_source_cursor_consumer() {
        assert_eq!(
            row_tenant_id(
                EVENT_SOURCE_CURSOR_NAME,
                &json!({
                    "consumer": {
                        "kind": "trigger",
                        "trigger_id": "tenant-a::on-alert",
                    }
                }),
            ),
            "tenant-a"
        );
        assert_eq!(
            row_tenant_id(
                EVENT_SOURCE_CURSOR_NAME,
                &json!({
                    "consumer": {
                        "kind": "callback_binding",
                        "binding_id": "tenant-b::on-alert-cb",
                    }
                }),
            ),
            "tenant-b"
        );
        assert_eq!(
            row_tenant_id(
                EVENT_SOURCE_CURSOR_NAME,
                &json!({
                    "consumer": {
                        "kind": "trigger",
                        "trigger_id": "node-alert",
                    }
                }),
            ),
            ""
        );
        assert_eq!(
            row_tenant_id(
                EVENT_SOURCE_CURSOR_NAME,
                &json!({
                    "consumer": {
                        "kind": "callback_binding",
                        "binding_id": "node-cb",
                    }
                }),
            ),
            ""
        );
    }

    #[test]
    fn row_tenant_id_fails_closed_for_missing_or_malformed_cursor_consumer() {
        for row in [
            json!({}),
            json!({ "tenant_id": "tenant-a" }),
            json!({ "consumer": null }),
            json!({ "consumer": "tenant-a::on-alert" }),
            json!({ "consumer": { "kind": "unknown", "trigger_id": "tenant-a::on-alert" } }),
            json!({
                "consumer": {
                    "kind": "trigger",
                    "trigger_id": "tenant-a::on-alert",
                    "extra": true,
                }
            }),
            json!({
                "consumer": {
                    "kind": "trigger",
                    "trigger_id": "::on-alert",
                }
            }),
        ] {
            assert_eq!(
                row_tenant_id(EVENT_SOURCE_CURSOR_NAME, &row),
                "",
                "row must fail closed to Node tier: {row}"
            );
        }
    }
}
