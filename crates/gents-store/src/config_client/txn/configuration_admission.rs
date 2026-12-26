use identity::Did;
use rapidhash::{RapidHashMap, RapidHashSet};
use serde_json::Value;

use super::apply_txn::TxnBackend;
use super::{ConfigApplyTxn, ConfigClientError};
use crate::collection::Collection;
use crate::config_client::Result;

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
pub fn admit(subject: Subject, tier: Tier, author: Author) -> Admission {
    match (tier, author) {
        (Tier::UnknownTenant, _) => Admission::Refused,
        (_, Author::Node | Author::NodeAdministrator) => Admission::Trusted,
        (Tier::RegisteredTenant, Author::TenantManager) => Admission::Contained,
        (_, Author::Agent) if subject == Subject::Configuration => Admission::Contained,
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
    /// `_docID` and, where the collection has one, `tenant_id`.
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

    /// [`Self::admitted_configuration`] of a rendered query.
    pub(crate) async fn admitted_rendered(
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

    /// Drops from `response`'s `collection` rows, before any of them is
    /// decoded, those whose document owner may not write a record of
    /// `node_did` (Lean `Identity.ConfigurationAdmission.admit`). Each row
    /// must select `_docID`. A client learns only whether it owns a row
    /// itself, so it keeps the rows it stored as the Node's administrator.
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
        /* An anonymous read returns only documents that have no owner, on a
        home without document access control. */
        if self.actor_did().is_none() {
            return Ok(());
        }
        let node = self
            .execute(&format!(
                r#"{{ Node(filter: {{ node_did: {{ _eq: "{}" }} }}, limit: 1) {{ _docID }} }}"#,
                crate::graphql::escape_graphql_string(node_did)
            ))
            .await?;
        let node_doc = gents_protocol::graphql::graphql_rows_from_response(&node, "Node")
            .first()
            .and_then(|row| row["_docID"].as_str())
            .map(str::to_owned);
        let registered = match &node_doc {
            Some(node_doc) => !self
                .document_owner_registration("Node", std::slice::from_ref(node_doc))
                .await?
                .iter()
                .any(|observed| observed.visible && !observed.registered),
            None => true,
        };
        if !registered {
            return Ok(());
        }
        self.retain_rows_of_node(node_did, node_doc.as_deref(), None, collection, rows)
            .await
    }

    /// `node_doc` is `None` when the reader cannot see the Node, which admits
    /// nothing but the Node's own rows. Owners are observed as `reader`, or as
    /// this transaction's actor.
    pub(super) async fn retain_rows_of_node(
        &self,
        node_did: &str,
        node_doc: Option<&str>,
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
                Some(owner) if node_doc.is_none() && owner.as_str() != node_did => {
                    Author::Unrelated
                }
                owner => standing.author(owner).await?,
            };
            let admitted =
                admit(subject(collection, row, false), Tier::Node, author) != Admission::Refused;
            if !admitted {
                tracing::warn!(
                    collection,
                    doc_id,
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
        families::identity_configuration_admission_admit::replay::<Admission, Author, Subject, Tier>(
            |input| admit(input.subject, input.tier, input.author),
        );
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
}
