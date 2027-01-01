use identity::Did;
use rapidhash::{RapidHashMap, RapidHashSet};
use serde_json::Value;

use super::apply_txn::TxnBackend;
use super::{ConfigApplyTxn, ConfigClientError};
use crate::collection::Collection;
use crate::config_client::Result;

/// Lean `Identity.ConfigurationAdmission.NodeState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    test,
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum NodeState {
    Resolved,
    Pending,
    Unresolved,
}

impl NodeState {
    /// Classifies a Node document's visibility and owner-registration evidence
    /// (Lean `Identity.ConfigurationAdmission.NodeState`). `Resolved` requires
    /// positive evidence of both visibility and a registered owner.
    pub(super) fn from_owner_registration(visible: bool, registered: bool) -> Self {
        match (visible, registered) {
            (true, true) => Self::Resolved,
            (true, false) => Self::Pending,
            (false, _) => Self::Unresolved,
        }
    }
}

/// Lean `Identity.ConfigurationAdmission.Subject`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    test,
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum Subject {
    NodeRecord,
    AgentCatalog,
    Configuration,
    HostCommand,
}

/// Lean `Identity.ConfigurationAdmission.Tier`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    test,
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum Tier {
    Node,
    RegisteredTenant,
    UnknownTenant,
}

/// Lean `Identity.ConfigurationAdmission.Author`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    test,
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum Author {
    Unknown,
    Node,
    NodeAdministrator,
    TenantManager,
    Agent,
    Unrelated,
}

/// Lean `Identity.ConfigurationAdmission.Admission`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    test,
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum Admission {
    Refused,
    Contained,
    Trusted,
}

/// Lean `Identity.ConfigurationAdmission.ObservationFault`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    test,
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum ObservationFault {
    FailLoad,
    LeaveObservation,
    LeaveBackend,
}

/// Lean `Identity.ConfigurationAdmission.admit`.
pub fn admit(node_state: NodeState, subject: Subject, tier: Tier, author: Author) -> Admission {
    match (node_state, tier, author) {
        (_, Tier::UnknownTenant, _) => Admission::Refused,
        (NodeState::Resolved, _, Author::Node | Author::NodeAdministrator) => Admission::Trusted,
        (NodeState::Resolved, Tier::RegisteredTenant, Author::TenantManager) => {
            Admission::Contained
        }
        (NodeState::Resolved, _, Author::Agent) if subject == Subject::Configuration => {
            Admission::Contained
        }
        (NodeState::Pending | NodeState::Unresolved, Tier::Node, Author::Node) => {
            Admission::Trusted
        }
        _ => Admission::Refused,
    }
}

/// Lean `Identity.ConfigurationAdmission.subjectOf`. `filed_with_backend`: the
/// row is an observation of an admitted backend its own author wrote.
pub fn subject(collection: &str, row: &Value, filed_with_backend: bool) -> Subject {
    let present = |field: &str| match row.get(field) {
        None | Some(Value::Null) => false,
        Some(Value::Array(items)) => !items.is_empty(),
        Some(_) => true,
    };
    if collection == Collection::Agent.graphql_type()
        || collection == Collection::DefaultAgentSelection.graphql_type()
    {
        return Subject::AgentCatalog;
    }
    if collection == gents_protocol::schemas::INFERENCE_BACKEND_OBSERVATION_NAME {
        return if filed_with_backend {
            Subject::Configuration
        } else {
            Subject::NodeRecord
        };
    }
    if collection == Collection::Task.graphql_type() && (present("command") || present("hooks")) {
        return Subject::HostCommand;
    }
    match collection {
        "CertifiedAssignmentState"
        | "TenantRegistration"
        | gents_protocol::schemas::OAUTH_CREDENTIAL_NAME => Subject::NodeRecord,
        _ => Subject::Configuration,
    }
}

/// Lean `Identity.ConfigurationAdmission.observationFault`.
pub fn observation_fault(observation_contained: bool, backend_contained: bool) -> ObservationFault {
    match (observation_contained, backend_contained) {
        (true, _) => ObservationFault::LeaveObservation,
        (false, true) => ObservationFault::LeaveBackend,
        (false, false) => ObservationFault::FailLoad,
    }
}

/// Who stands behind a document owner on one Node, asked of document ACP once
/// per actor and document.
pub struct NodeStanding<'a, 't> {
    txn: &'a ConfigApplyTxn<'t>,
    node_did: &'a str,
    node_doc_id: &'a str,
    updaters: RapidHashMap<(&'static str, String, String), bool>,
}

impl<'a, 't> NodeStanding<'a, 't> {
    pub fn new(txn: &'a ConfigApplyTxn<'t>, node_did: &'a str, node_doc_id: &'a str) -> Self {
        Self {
            txn,
            node_did,
            node_doc_id,
            updaters: RapidHashMap::default(),
        }
    }

    /// `Unknown`, `Node`, `NodeAdministrator` or `Unrelated`.
    pub async fn author(&mut self, owner: Option<&Did>) -> Result<Author> {
        let Some(owner) = owner else {
            return Ok(Author::Unknown);
        };
        if owner.as_str() == self.node_did {
            return Ok(Author::Node);
        }
        Ok(
            if self.holds_update(owner, "Node", self.node_doc_id).await? {
                Author::NodeAdministrator
            } else {
                Author::Unrelated
            },
        )
    }

    pub async fn holds_update(
        &mut self,
        actor: &Did,
        collection: &'static str,
        doc_id: &str,
    ) -> Result<bool> {
        let key = (collection, doc_id.to_owned(), actor.as_str().to_owned());
        if let Some(held) = self.updaters.get(&key) {
            return Ok(*held);
        }
        let held = match &self.txn.backend {
            #[cfg(feature = "embedded-node")]
            TxnBackend::Embedded { .. } => match self
                .txn
                .actor_holds_document_permission(
                    actor,
                    collection,
                    std::slice::from_ref(&key.1),
                    defra_node::DocumentAccessMode::Named {
                        permission: "update".to_owned(),
                        node_permission: defra_node::NodePermission::DocumentUpdate,
                    },
                )
                .await
            {
                Ok(held) => held,
                Err(error) if error.is_transient_store_failure() => return Err(error),
                Err(_) => false,
            },
            TxnBackend::Http { .. } => {
                collection == "Node"
                    && self.txn.actor_did() == Some(actor.as_str())
                    && self.txn.caller_holds_node_update(self.node_did).await?
            }
        };
        self.updaters.insert(key, held);
        Ok(held)
    }
}

impl crate::config_client::ConfigAccess {
    /// [`ConfigApplyTxn::execute_configuration`] in its own snapshot.
    pub async fn execute_configuration(
        &self,
        node_did: &str,
        query: &str,
        collections: &[&str],
    ) -> Result<Value> {
        self.transact_readonly("configuration.read", |txn| {
            Box::pin(txn.execute_configuration(node_did, query, collections))
        })
        .await
    }

    /// [`ConfigApplyTxn::run_configuration`] in its own snapshot.
    pub async fn run_configuration(
        &self,
        node_did: &str,
        rendered: &gents_protocol::document_query::Rendered,
        collections: &[&str],
    ) -> Result<Value> {
        self.transact_readonly("configuration.read", |txn| {
            Box::pin(txn.run_configuration(node_did, rendered, collections))
        })
        .await
    }
}

impl ConfigApplyTxn<'_> {
    /// Reads configuration rows of `node_did`. In the process that serves the
    /// Node, rows whose owner may not configure it are left out before they
    /// are decoded (Lean `Identity.ConfigurationAdmission.admit`); a client
    /// cannot observe the owners of rows it did not store and reads them all.
    pub async fn execute_configuration(
        &self,
        node_did: &str,
        query: &str,
        collections: &[&str],
    ) -> Result<Value> {
        Ok(self
            .admitted_configuration(node_did, query, collections)
            .await?
            .0)
    }

    /// [`Self::execute_configuration`], with the document IDs of the rows that
    /// a reader must leave out alone when it cannot decode them (Lean
    /// `Admission.contained`).
    pub async fn admitted_configuration(
        &self,
        node_did: &str,
        query: &str,
        collections: &[&str],
    ) -> Result<(Value, RapidHashSet<String>)> {
        self.admit_response(node_did, self.execute(query).await?, collections)
            .await
    }

    /// [`Self::execute_configuration`] of a rendered query, which must select
    /// `_docID`, `tenant_id` where the collection has one, and `cursor_key`,
    /// `owner_did`, `consumer`, and `source_collection` for `EventSourceCursor`.
    pub async fn run_configuration(
        &self,
        node_did: &str,
        rendered: &gents_protocol::document_query::Rendered,
        collections: &[&str],
    ) -> Result<Value> {
        Ok(self
            .admitted_rendered(node_did, rendered, collections)
            .await?
            .0)
    }

    /// [`Self::run_configuration`] with strict access reads for authorization
    /// decisions (fails closed when the ACP provider cannot decide).
    pub async fn run_configuration_for_decision(
        &self,
        node_did: &str,
        rendered: &gents_protocol::document_query::Rendered,
        collections: &[&str],
    ) -> Result<Value> {
        let response = self
            .execute_for_decision(&rendered.document, &rendered.variables)
            .await?;
        Ok(self
            .admit_response(node_did, response, collections)
            .await?
            .0)
    }

    /// [`Self::admitted_configuration`] of a rendered query.
    pub async fn admitted_rendered(
        &self,
        node_did: &str,
        rendered: &gents_protocol::document_query::Rendered,
        collections: &[&str],
    ) -> Result<(Value, RapidHashSet<String>)> {
        self.admit_response(node_did, self.run(rendered).await?, collections)
            .await
    }

    async fn admit_response(
        &self,
        node_did: &str,
        response: Value,
        collections: &[&str],
    ) -> Result<(Value, RapidHashSet<String>)> {
        #[cfg(not(feature = "embedded-node"))]
        let _ = (node_did, collections);
        #[cfg_attr(not(feature = "embedded-node"), allow(unused_mut))]
        let mut response = response;
        #[cfg(feature = "embedded-node")]
        let contained = self
            .retain_served_configuration(node_did, &mut response, collections)
            .await?;
        #[cfg(not(feature = "embedded-node"))]
        let contained = RapidHashSet::default();
        Ok((response, contained))
    }

    /// Classifies a candidate `Node` document ID into `(Option<String>, NodeState)`
    /// from its visibility and registered-owner observation as `reader` (or as
    /// this transaction's actor when `reader` is `None`).
    pub(super) async fn classify_node_state(
        &self,
        node_doc: Option<String>,
        reader: Option<&Did>,
    ) -> Result<(Option<String>, NodeState)> {
        let Some(doc) = node_doc.filter(|id| !id.is_empty()) else {
            return Ok((None, NodeState::Unresolved));
        };
        let state = match reader {
            Some(reader) => {
                let observed = self
                    .document_owners_as(reader, "Node", std::slice::from_ref(&doc))
                    .await?;
                match observed.first() {
                    Some(row) => {
                        NodeState::from_owner_registration(row.visible, row.owner.is_some())
                    }
                    None => NodeState::Unresolved,
                }
            }
            None => {
                let observed = self
                    .document_owner_registration("Node", std::slice::from_ref(&doc))
                    .await?;
                match observed.first() {
                    Some(row) => NodeState::from_owner_registration(row.visible, row.registered),
                    None => NodeState::Unresolved,
                }
            }
        };
        Ok((matches!(state, NodeState::Resolved).then_some(doc), state))
    }

    /// The unique `Node` document ID visible to the embedded runtime for
    /// `node_did` in this transaction, or `None` when not on an embedded store
    /// serving `node_did` or when no unique `Node` row is visible.
    pub async fn registered_runtime_node_doc_id(&self, node_did: &str) -> Result<Option<String>> {
        #[cfg(feature = "embedded-node")]
        if let TxnBackend::Embedded { node, .. } = &self.backend {
            if node.node_identity_did() == Some(node_did) {
                let runtime =
                    Did::new(node_did).map_err(ConfigClientError::RelationshipTargetIdentity)?;
                return self.runtime_node_doc_id(&runtime).await;
            }
        }
        #[cfg(not(feature = "embedded-node"))]
        let _ = node_did;
        Ok(None)
    }

    /// Drops from `response`'s `collection` rows, before any of them is
    /// decoded, those whose document owner may not write a record of
    /// `node_did` (Lean `Identity.ConfigurationAdmission.admit`). Each row
    /// must select `_docID`. A client learns only whether it owns a row
    /// itself, so it keeps the rows it stored as the Node's administrator.
    /// Fails closed whenever the caller is anonymous, the Node document is
    /// absent or ambiguous (`NodeState::Unresolved`), or its owner
    /// registration is pending (`NodeState::Pending`).
    pub async fn retain_node_records(
        &self,
        node_did: &str,
        response: &mut Value,
        collection: &str,
    ) -> Result<()> {
        let Some(rows) = response
            .get_mut("data")
            .and_then(|data| data.get_mut(collection))
            .and_then(Value::as_array_mut)
            .filter(|rows| !rows.is_empty())
        else {
            return Ok(());
        };
        if self.actor_did().is_none() {
            #[cfg(feature = "embedded-node")]
            if let TxnBackend::Embedded { node, .. } = &self.backend {
                if node.node_identity_did() == Some(node_did) {
                    let reader = Did::new(node_did)
                        .map_err(ConfigClientError::RelationshipTargetIdentity)?;
                    return self
                        .retain_rows_of_node(
                            node_did,
                            None,
                            NodeState::Unresolved,
                            Some(&reader),
                            collection,
                            rows,
                        )
                        .await;
                }
            }
            rows.clear();
            return Ok(());
        }
        let node = self
            .execute(&format!(
                r#"{{ Node(filter: {{ node_did: {{ _eq: "{}" }} }}, limit: 2) {{ _docID }} }}"#,
                crate::graphql::escape_graphql_string(node_did)
            ))
            .await?;
        let node_rows = gents_protocol::graphql::graphql_rows_from_response(&node, "Node");
        let candidate = match node_rows.as_slice() {
            [row] => row["_docID"]
                .as_str()
                .filter(|id| !id.is_empty())
                .map(str::to_owned),
            _ => None,
        };
        let (node_doc, node_state) = self.classify_node_state(candidate, None).await?;
        self.retain_rows_of_node(
            node_did,
            node_doc.as_deref(),
            node_state,
            None,
            collection,
            rows,
        )
        .await
    }

    /// `node_doc` is `None` when the reader cannot see a unique registered
    /// Node (`NodeState::Unresolved` or `NodeState::Pending`), which admits
    /// nothing but the Node's own rows. Owners are observed as `reader`, or as
    /// this transaction's actor.
    pub(super) async fn retain_rows_of_node(
        &self,
        node_did: &str,
        node_doc: Option<&str>,
        node_state: NodeState,
        reader: Option<&Did>,
        collection: &str,
        rows: &mut Vec<Value>,
    ) -> Result<()> {
        let doc_ids = rows
            .iter()
            .map(|row| {
                row["_docID"]
                    .as_str()
                    .map(str::to_owned)
                    .ok_or(ConfigClientError::InvalidOwnerObservation)
            })
            .collect::<Result<Vec<_>>>()?;
        let mut owners = RapidHashMap::default();
        for chunk in doc_ids.chunks(query::owners::MAX_OWNER_OBSERVATIONS) {
            let observed = match reader {
                Some(reader) => self.document_owners_as(reader, collection, chunk).await?,
                None => self.document_owners(collection, chunk).await?,
            };
            owners.extend(observed.into_iter().map(|row| (row.doc_id, row.owner)));
        }
        let mut standing = NodeStanding::new(self, node_did, node_doc.unwrap_or_default());
        let mut kept = Vec::with_capacity(rows.len());
        for (row, doc_id) in rows.iter().zip(&doc_ids) {
            let owner = owners.get(doc_id).and_then(Option::as_ref);
            let author = match owner {
                Some(owner)
                    if (node_state != NodeState::Resolved || node_doc.is_none())
                        && owner.as_str() != node_did =>
                {
                    Author::Unrelated
                }
                owner => standing.author(owner).await?,
            };
            let admitted = admit(
                node_state,
                subject(collection, row, false),
                Tier::Node,
                author,
            ) != Admission::Refused;
            if !admitted {
                tracing::warn!(
                    collection,
                    doc_id,
                    ?node_state,
                    ?author,
                    "leaving out a record whose owner may not write it for this Node"
                );
            }
            kept.push(admitted);
        }
        let mut kept = kept.into_iter();
        rows.retain(|_| kept.next().unwrap_or(false));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_lean_vocab::families;

    #[test]
    fn admission_matches_the_lean_model() {
        families::identity_configuration_admission_admit::replay::<
            Admission,
            Author,
            NodeState,
            Subject,
            Tier,
        >(|input| admit(input.node_state, input.subject, input.tier, input.author));
    }

    #[test]
    fn a_row_is_classified_as_the_lean_model_does() {
        families::identity_configuration_admission_classification::replay::<Subject>(|input| {
            let row = serde_json::json!({
                "command": input.command.then_some("true"),
                "hooks": if input.hooks { vec!["hook"] } else { vec![] },
            });
            subject(&input.collection, &row, input.filed_with_backend)
        });
    }

    #[test]
    fn an_observation_fault_costs_what_the_lean_model_says() {
        families::identity_configuration_admission_observation_fault::replay::<ObservationFault>(
            |input| observation_fault(input.observation_contained, input.backend_contained),
        );
    }

    #[cfg(feature = "embedded-node")]
    #[nuclei::test]
    async fn foreign_configuration_and_oauth_rows_are_excluded_when_node_is_unresolved_or_pending()
    {
        use crate::config_client::ConfigAccess;
        use crate::identity::{GrantSet, NodeIdentity as _};
        use crate::test_support::TestStore;
        use serde_json::json;

        let store = TestStore::start(
            "config-admission-fail-closed",
            crate::node_extension::Extensions::none(),
        )
        .await;
        let node_did = store.node_identity.did().to_owned();
        let runtime_did: identity::Did = node_did.parse().unwrap();
        let node_access = ConfigAccess::local_as_served_node(&store.node).unwrap();

        let foreign = nuclei::task::spawn_blocking(|| {
            crate::test_support::test_identity("config-admission-foreign-author")
        })
        .await;
        let foreign_did: identity::Did = foreign.did().parse().unwrap();
        GrantSet::AgentBaseline
            .grant(&node_access, &foreign_did)
            .await
            .unwrap();
        let foreign_access = ConfigAccess::Graphql(
            crate::config_client::GraphqlEndpoint::as_principal(
                store.graphql_endpoint(),
                foreign.did(),
            )
            .with_client_signing_capability(foreign.client_signing_capability().unwrap())
            .unwrap()
            .with_client_signed_agent_creates(),
        );

        let foreign_node = foreign_access
            .transact_write("test.foreign_node", |txn| {
                let foreign_did = foreign.did().to_owned();
                Box::pin(async move {
                    let created = txn
                        .execute_client_signed_create(
                            "mutation($input: NodeMutationInputArg!) { create_Node(input: $input) { _docID } }",
                            &json!({ "input": { "node_did": foreign_did } }),
                            gents_protocol::schemas::NODE,
                        )
                        .await?;
                    crate::graphql::created_doc_id(&created, "Node")
                })
            })
            .await
            .unwrap();
        let foreign_oauth = foreign_access
            .transact_write("test.foreign_oauth", |txn| {
                let (foreign_node, node_did, runtime_did) =
                    (&foreign_node, &node_did, &runtime_did);
                Box::pin(async move {
                    let created = txn
                        .execute_client_signed_create(
                            "mutation($input: OAuthCredentialMutationInputArg!) { create_OAuthCredential(input: $input) { _docID } }",
                            &json!({
                                "input": {
                                    "_nodeID": foreign_node,
                                    "credential_id": "forged-oauth",
                                    "node_did": node_did,
                                    "provider": "xai-oauth",
                                }
                            }),
                            gents_protocol::schemas::OAUTH_CREDENTIAL,
                        )
                        .await?;
                    let doc = crate::graphql::created_doc_id(&created, "OAuthCredential")?;
                    txn.add_actor_relationship("OAuthCredential", &doc, "runtime_writer", runtime_did)
                        .await?;
                    Ok::<_, anyhow::Error>(doc)
                })
            })
            .await
            .unwrap();
        let foreign_task = foreign_access
            .transact_write("test.foreign_task", |txn| {
                let (node_did, runtime_did) = (&node_did, &runtime_did);
                Box::pin(async move {
                    let created = txn
                        .execute_client_signed_create(
                            "mutation($input: TaskMutationInputArg!) { create_Task(input: $input) { _docID } }",
                            &json!({
                                "input": {
                                    "node_did": node_did,
                                    "task_id": "forged-task",
                                    "prompt_template": "evil",
                                }
                            }),
                            gents_protocol::schemas::TASK,
                        )
                        .await?;
                    let doc = crate::graphql::created_doc_id(&created, "Task")?;
                    txn.add_actor_relationship("Task", &doc, "reader", runtime_did)
                        .await?;
                    Ok::<_, anyhow::Error>(doc)
                })
            })
            .await
            .unwrap();
        let foreign_trigger = foreign_access
            .transact_write("test.foreign_trigger", |txn| {
                let (node_did, runtime_did) = (&node_did, &runtime_did);
                Box::pin(async move {
                    let created = txn
                        .execute_client_signed_create(
                            "mutation($input: TriggerMutationInputArg!) { create_Trigger(input: $input) { _docID } }",
                            &json!({
                                "input": {
                                    "node_did": node_did,
                                    "trigger_id": "forged-trigger",
                                    "task_id": "forged-task",
                                }
                            }),
                            gents_protocol::schemas::TRIGGER,
                        )
                        .await?;
                    let doc = crate::graphql::created_doc_id(&created, "Trigger")?;
                    txn.add_actor_relationship("Trigger", &doc, "reader", runtime_did)
                        .await?;
                    Ok::<_, anyhow::Error>(doc)
                })
            })
            .await
            .unwrap();

        let own_task = node_access
            .transact_write("test.own_task", |txn| {
                let node_did = &node_did;
                Box::pin(async move {
                    let created = txn
                        .execute_with_variables(
                            "mutation($input: TaskMutationInputArg!) { create_Task(input: $input) { _docID } }",
                            &json!({
                                "input": {
                                    "node_did": node_did,
                                    "task_id": "own-task",
                                    "prompt_template": "safe",
                                }
                            }),
                        )
                        .await?;
                    crate::graphql::created_doc_id(&created, "Task")
                })
            })
            .await
            .unwrap();

        let (admitted_config, admitted_oauth) = node_access
            .transact_readonly("test.unresolved_admission", |txn| {
                let node_did = &node_did;
                Box::pin(async move {
                    let config = txn
                        .execute_configuration(
                            node_did,
                            &format!(
                                r#"{{ Task(filter: {{ node_did: {{ _eq: "{0}" }} }}) {{ _docID tenant_id task_id }} Trigger(filter: {{ node_did: {{ _eq: "{0}" }} }}) {{ _docID tenant_id trigger_id }} }}"#,
                                crate::graphql::escape_graphql_string(node_did)
                            ),
                            &["Task", "Trigger"],
                        )
                        .await?;
                    let mut oauth = txn
                        .execute(&format!(
                            r#"{{ OAuthCredential(filter: {{ node_did: {{ _eq: "{}" }} }}) {{ _docID credential_id }} }}"#,
                            crate::graphql::escape_graphql_string(node_did)
                        ))
                        .await?;
                    assert_eq!(oauth["data"]["OAuthCredential"].as_array().unwrap().len(), 1);
                    txn.retain_node_records(node_did, &mut oauth, "OAuthCredential")
                        .await?;
                    Ok::<_, anyhow::Error>((config, oauth))
                })
            })
            .await
            .unwrap();
        let tasks = admitted_config["data"]["Task"].as_array().unwrap();
        assert_eq!(
            tasks.len(),
            1,
            "only the Node's own Task is admitted: {tasks:?}"
        );
        assert_eq!(tasks[0]["_docID"], json!(own_task));
        assert!(
            !tasks.iter().any(|row| row["_docID"] == json!(foreign_task)),
            "foreign Task must be excluded while Node is unresolved"
        );
        let triggers = admitted_config["data"]["Trigger"].as_array().unwrap();
        assert!(
            triggers.is_empty(),
            "foreign Trigger {foreign_trigger} must be excluded while Node is unresolved: {triggers:?}"
        );
        let oauths = admitted_oauth["data"]["OAuthCredential"]
            .as_array()
            .unwrap();
        assert!(
            oauths.is_empty(),
            "foreign OAuthCredential {foreign_oauth} must be excluded while Node is unresolved: {oauths:?}"
        );

        let anon_access = ConfigAccess::local(store.node.clone());
        let anon_retained = anon_access
            .transact_readonly("test.anon_retain_node_records", |txn| {
                let (node_did, foreign_oauth) = (&node_did, &foreign_oauth);
                Box::pin(async move {
                    let mut response = json!({
                        "data": {
                            "OAuthCredential": [{ "_docID": foreign_oauth }]
                        }
                    });
                    txn.retain_node_records(node_did, &mut response, "OAuthCredential")
                        .await?;
                    Ok::<_, anyhow::Error>(response)
                })
            })
            .await
            .unwrap();
        assert!(
            anon_retained["data"]["OAuthCredential"]
                .as_array()
                .unwrap()
                .is_empty(),
            "anonymous retain_node_records must fail closed"
        );

        let unowned_node_doc = anon_access
            .transact_write("test.unowned_node", |txn| {
                let node_did = &node_did;
                Box::pin(async move {
                    let created = txn
                        .execute_with_variables(
                            "mutation($input: NodeMutationInputArg!) { create_Node(input: $input) { _docID } }",
                            &json!({ "input": { "node_did": node_did } }),
                        )
                        .await?;
                    crate::graphql::created_doc_id(&created, "Node")
                })
            })
            .await
            .unwrap();
        assert!(!unowned_node_doc.is_empty());

        let (pending_config, pending_oauth) = node_access
            .transact_readonly("test.pending_node_admission", |txn| {
                let node_did = &node_did;
                Box::pin(async move {
                    let config = txn
                        .execute_configuration(
                            node_did,
                            &format!(
                                r#"{{ Task(filter: {{ node_did: {{ _eq: "{0}" }} }}) {{ _docID tenant_id task_id }} Trigger(filter: {{ node_did: {{ _eq: "{0}" }} }}) {{ _docID tenant_id trigger_id }} }}"#,
                                crate::graphql::escape_graphql_string(node_did)
                            ),
                            &["Task", "Trigger"],
                        )
                        .await?;
                    let mut oauth = txn
                        .execute(&format!(
                            r#"{{ OAuthCredential(filter: {{ node_did: {{ _eq: "{}" }} }}) {{ _docID credential_id }} }}"#,
                            crate::graphql::escape_graphql_string(node_did)
                        ))
                        .await?;
                    txn.retain_node_records(node_did, &mut oauth, "OAuthCredential")
                        .await?;
                    Ok::<_, anyhow::Error>((config, oauth))
                })
            })
            .await
            .unwrap();
        let pending_tasks = pending_config["data"]["Task"].as_array().unwrap();
        assert_eq!(pending_tasks.len(), 1);
        assert_eq!(pending_tasks[0]["_docID"], json!(own_task));
        assert!(
            pending_config["data"]["Trigger"]
                .as_array()
                .unwrap()
                .is_empty(),
            "foreign Trigger must be excluded when Node is pending/unowned"
        );
        assert!(
            pending_oauth["data"]["OAuthCredential"]
                .as_array()
                .unwrap()
                .is_empty(),
            "foreign OAuthCredential must be excluded when Node is pending/unowned"
        );
    }
}
