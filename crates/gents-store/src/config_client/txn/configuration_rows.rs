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

fn event_source_cursor_tenant_id(node_did: &str, row: &Value) -> Option<String> {
    let cursor_key = text(row, "cursor_key");
    let owner_did = text(row, "owner_did");
    let source_collection = text(row, "source_collection");
    if owner_did != node_did || source_collection.is_empty() {
        return None;
    }
    let consumer =
        gents_protocol::event_delivery::EventConsumer::deserialize(row.get("consumer")?).ok()?;
    if cursor_key != consumer.cursor_key(owner_did, source_collection) {
        return None;
    }
    Some(consumer.tenant_id().unwrap_or_default().to_owned())
}

fn row_tenant_id<'v>(collection: &str, node_did: &str, row: &'v Value) -> Option<Cow<'v, str>> {
    if collection == gents_protocol::schemas::EVENT_SOURCE_CURSOR_NAME {
        return event_source_cursor_tenant_id(node_did, row).map(Cow::Owned);
    }
    Some(Cow::Borrowed(text(row, "tenant_id")))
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
            let Some(tenant_id) = row_tenant_id(collection, self.node.as_str(), row) else {
                tracing::warn!(
                    collection,
                    doc_id,
                    node_state = ?self.node_state,
                    "leaving out a configuration row with invalid scope metadata"
                );
                admitted.push(false);
                continue;
            };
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
    /// `cursor_key`, `owner_did`, `consumer`, and `source_collection` for
    /// `EventSourceCursor`, and `metadata_doc_id` for an observation. Returns
    /// the document IDs of the contained rows.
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
    use gents_protocol::event_delivery::EventConsumer;
    use gents_protocol::schemas::EVENT_SOURCE_CURSOR_NAME;
    use serde_json::json;

    const TEST_NODE_DID: &str = "did:key:zNodeTest";

    #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum CursorConsumerScope {
        Invalid,
        Node,
        Tenant,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum CursorScope {
        Refused,
        Node,
        Tenant,
    }

    #[test]
    fn event_source_cursor_scope_matches_the_lean_model() {
        gents_lean_vocab::families::identity_configuration_admission_cursor_scope::replay::<
            CursorConsumerScope,
            CursorScope,
        >(|input| {
            let owner_did = if input.owner_matches_node {
                TEST_NODE_DID
            } else {
                "did:key:zOtherNode"
            };
            let source_collection = if input.source_collection_non_empty {
                "AlertItem"
            } else {
                ""
            };
            let (consumer_value, canonical_key) = match input.consumer {
                CursorConsumerScope::Invalid => (
                    json!({ "kind": "bogus", "trigger_id": "tenant-a::on-alert" }),
                    "invalid-consumer-key".to_owned(),
                ),
                CursorConsumerScope::Node => {
                    let consumer = EventConsumer::Trigger {
                        trigger_id: "on-alert".into(),
                    };
                    let key = consumer.cursor_key(owner_did, source_collection);
                    (json!(consumer), key)
                }
                CursorConsumerScope::Tenant => {
                    let consumer = EventConsumer::Trigger {
                        trigger_id: "tenant-a::on-alert".into(),
                    };
                    let key = consumer.cursor_key(owner_did, source_collection);
                    (json!(consumer), key)
                }
            };
            let cursor_key = if input.cursor_key_matches {
                canonical_key
            } else {
                EventConsumer::Trigger {
                    trigger_id: "tenant-b::mismatched".into(),
                }
                .cursor_key(TEST_NODE_DID, "AlertItem")
            };
            let row = json!({
                "cursor_key": cursor_key,
                "owner_did": owner_did,
                "consumer": consumer_value,
                "source_collection": source_collection,
            });
            match row_tenant_id(EVENT_SOURCE_CURSOR_NAME, TEST_NODE_DID, &row) {
                None => CursorScope::Refused,
                Some(tenant) if tenant.is_empty() => CursorScope::Node,
                Some(_) => CursorScope::Tenant,
            }
        });
    }

    fn cursor_row(owner_did: &str, consumer: &EventConsumer, source_collection: &str) -> Value {
        json!({
            "cursor_key": consumer.cursor_key(owner_did, source_collection),
            "owner_did": owner_did,
            "consumer": consumer,
            "source_collection": source_collection,
        })
    }

    #[test]
    fn row_tenant_id_reads_top_level_field_for_regular_collections() {
        assert_eq!(
            row_tenant_id(
                "Trigger",
                TEST_NODE_DID,
                &json!({ "tenant_id": "tenant-a" })
            ),
            Some(Cow::Borrowed("tenant-a"))
        );
        assert_eq!(
            row_tenant_id("Trigger", TEST_NODE_DID, &json!({ "tenant_id": "" })),
            Some(Cow::Borrowed(""))
        );
        assert_eq!(
            row_tenant_id("Trigger", TEST_NODE_DID, &json!({})),
            Some(Cow::Borrowed(""))
        );
        assert_eq!(
            row_tenant_id("Trigger", TEST_NODE_DID, &json!({ "tenant_id": 42 })),
            Some(Cow::Borrowed(""))
        );
    }

    #[test]
    fn row_tenant_id_extracts_tenant_from_valid_event_source_cursor() {
        let tenant_trigger = EventConsumer::Trigger {
            trigger_id: "tenant-a::on-alert".into(),
        };
        let tenant_callback = EventConsumer::CallbackBinding {
            binding_id: "tenant-b::on-alert-cb".into(),
        };
        let node_trigger = EventConsumer::Trigger {
            trigger_id: "node-alert".into(),
        };
        let node_callback = EventConsumer::CallbackBinding {
            binding_id: "node-cb".into(),
        };

        assert_eq!(
            row_tenant_id(
                EVENT_SOURCE_CURSOR_NAME,
                TEST_NODE_DID,
                &cursor_row(TEST_NODE_DID, &tenant_trigger, "AlertItem"),
            ),
            Some(Cow::Owned("tenant-a".into()))
        );
        assert_eq!(
            row_tenant_id(
                EVENT_SOURCE_CURSOR_NAME,
                TEST_NODE_DID,
                &cursor_row(TEST_NODE_DID, &tenant_callback, "AlertItem"),
            ),
            Some(Cow::Owned("tenant-b".into()))
        );
        assert_eq!(
            row_tenant_id(
                EVENT_SOURCE_CURSOR_NAME,
                TEST_NODE_DID,
                &cursor_row(TEST_NODE_DID, &node_trigger, "AlertItem"),
            ),
            Some(Cow::Owned(String::new()))
        );
        assert_eq!(
            row_tenant_id(
                EVENT_SOURCE_CURSOR_NAME,
                TEST_NODE_DID,
                &cursor_row(TEST_NODE_DID, &node_callback, "AlertItem"),
            ),
            Some(Cow::Owned(String::new()))
        );
    }

    #[test]
    fn row_tenant_id_refuses_invalid_or_mismatched_event_source_cursor() {
        let tenant_a = EventConsumer::Trigger {
            trigger_id: "tenant-a::decoy".into(),
        };
        let tenant_b = EventConsumer::Trigger {
            trigger_id: "tenant-b::on-alert".into(),
        };
        let node_trigger = EventConsumer::Trigger {
            trigger_id: "on-alert".into(),
        };
        let valid_key = tenant_a.cursor_key(TEST_NODE_DID, "AlertItem");

        for row in [
            json!({}),
            json!({ "tenant_id": "tenant-a" }),
            json!({
                "cursor_key": valid_key,
                "owner_did": TEST_NODE_DID,
                "source_collection": "AlertItem",
            }),
            json!({
                "cursor_key": valid_key,
                "owner_did": TEST_NODE_DID,
                "consumer": null,
                "source_collection": "AlertItem",
            }),
            json!({
                "cursor_key": valid_key,
                "owner_did": TEST_NODE_DID,
                "consumer": "tenant-a::decoy",
                "source_collection": "AlertItem",
            }),
            json!({
                "cursor_key": valid_key,
                "owner_did": TEST_NODE_DID,
                "consumer": { "kind": "unknown", "trigger_id": "tenant-a::decoy" },
                "source_collection": "AlertItem",
            }),
            json!({
                "cursor_key": valid_key,
                "owner_did": TEST_NODE_DID,
                "consumer": { "kind": "trigger", "trigger_id": "tenant-a::decoy", "extra": true },
                "source_collection": "AlertItem",
            }),
            json!({
                "cursor_key": node_trigger.cursor_key(TEST_NODE_DID, "AlertItem"),
                "owner_did": TEST_NODE_DID,
                "consumer": tenant_a,
                "source_collection": "AlertItem",
            }),
            json!({
                "cursor_key": tenant_b.cursor_key(TEST_NODE_DID, "AlertItem"),
                "owner_did": TEST_NODE_DID,
                "consumer": tenant_a,
                "source_collection": "AlertItem",
            }),
            json!({
                "cursor_key": tenant_a.cursor_key("did:key:zOtherNode", "AlertItem"),
                "owner_did": "did:key:zOtherNode",
                "consumer": tenant_a,
                "source_collection": "AlertItem",
            }),
            json!({
                "cursor_key": tenant_a.cursor_key(TEST_NODE_DID, "OtherCollection"),
                "owner_did": TEST_NODE_DID,
                "consumer": tenant_a,
                "source_collection": "AlertItem",
            }),
            json!({
                "cursor_key": tenant_a.cursor_key(TEST_NODE_DID, ""),
                "owner_did": TEST_NODE_DID,
                "consumer": tenant_a,
                "source_collection": "",
            }),
        ] {
            assert_eq!(
                row_tenant_id(EVENT_SOURCE_CURSOR_NAME, TEST_NODE_DID, &row),
                None,
                "invalid or mismatched EventSourceCursor must be refused outright: {row}"
            );
        }
    }
}
