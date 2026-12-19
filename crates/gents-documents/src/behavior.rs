use anyhow::Result;
#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;
use serde::{Deserialize, Serialize};

use super::references::ConfigReferences;
use super::serde_helpers::{
    default_enabled, deserialize_default_on_null, deserialize_enabled, is_enabled,
};
#[cfg(feature = "embedded-node")]
use super::serde_helpers::{first_row_with_doc_id, rows_with_doc_id};

mod persistence;

pub use persistence::write_agent_document;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct Agent {
    pub agent_did: String,
    pub creation_nonce: String,
    pub node_did: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub context_id: Option<String>,
    pub inference_profile_id: String,
    #[serde(
        default = "default_enabled",
        deserialize_with = "deserialize_enabled",
        skip_serializing_if = "is_enabled"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<bool>", optional = nullable))]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    pub enabled: bool,
    #[serde(
        default,
        deserialize_with = "deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<String>>", optional = nullable))]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    pub tags: Vec<String>,
    /// Requests this Agent works on at once per level; unset takes the default.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub request_workers: Option<i64>,
    /// Requests of one level that may wait with their worker given back; unset
    /// takes the level's workers (Lean `WorkerLevels.resolveWaitCap`).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub wait_cap: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub created_at: Option<String>,
}

/// Lean `WorkerLevels.maxLevelWorkers`.
pub const MAX_LEVEL_WORKERS: i64 = 256;

/// Lean `WorkerLevels.requestWorkersValid`.
pub fn request_workers_valid(workers: i64) -> bool {
    (1..=MAX_LEVEL_WORKERS).contains(&workers)
}

/// Lean `WorkerLevels.waitCapValid`: an Agent may cap its workerless waits at
/// up to its level's workers; zero lets none wait.
pub fn wait_cap_valid(cap: i64) -> bool {
    (0..=MAX_LEVEL_WORKERS).contains(&cap)
}

/// Lean `WorkerLevels.resolveWaitCap`: an Agent's cap on the requests of a level
/// that wait with their worker given back, its own count when valid and the
/// level's workers otherwise.
pub fn resolve_wait_cap(level_workers: usize, requested: Option<usize>) -> usize {
    requested
        .filter(|cap| i64::try_from(*cap).is_ok_and(|cap| (0..=MAX_LEVEL_WORKERS).contains(&cap)))
        .unwrap_or(level_workers)
}

impl Agent {
    pub fn identity_binding(&self) -> gents_protocol::agent_identity::AgentIdentityBinding {
        gents_protocol::agent_identity::AgentIdentityBinding {
            agent_did: self.agent_did.clone(),
            creation_nonce: self.creation_nonce.clone(),
        }
    }

    pub fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            self.request_workers.is_none_or(request_workers_valid),
            "Agent {} request_workers must be between 1 and {MAX_LEVEL_WORKERS}",
            self.agent_did
        );
        anyhow::ensure!(
            self.wait_cap.is_none_or(wait_cap_valid),
            "Agent {} wait_cap must be between 0 and {MAX_LEVEL_WORKERS}",
            self.agent_did
        );
        Ok(())
    }

    pub fn reference_violations(&self, refs: &ConfigReferences) -> Vec<String> {
        self.validate_references(refs)
            .err()
            .map(|error| vec![error.to_string()])
            .unwrap_or_default()
    }

    pub fn validate_references(&self, refs: &ConfigReferences) -> Result<()> {
        refs.validate_document(
            gents_store::collection::Collection::Agent,
            &serde_json::to_value(self)?,
        )?;
        refs.validate()
    }
}

#[cfg(feature = "embedded-node")]
pub async fn load_agent(
    node: &EmbeddedNode,
    node_did: &str,
    agent_did: &str,
) -> Result<Option<Agent>> {
    Ok(load_agent_record(node, node_did, agent_did)
        .await?
        .map(|(_, behavior)| behavior))
}

#[cfg(feature = "embedded-node")]
pub async fn load_agent_record(
    node: &EmbeddedNode,
    node_did: &str,
    agent_did: &str,
) -> Result<Option<(String, Agent)>> {
    use gents_protocol::document_query::{fields::agent as fields, Filter, Query, Selection};
    let rendered = Query::select(
        Selection::doc_id()
            .field(fields::AGENT_DID)
            .field(fields::CREATION_NONCE)
            .field(fields::NODE_DID)
            .field(fields::DISPLAY_NAME)
            .field(fields::DESCRIPTION)
            .field(fields::CONTEXT_ID)
            .field(fields::INFERENCE_PROFILE_ID)
            .field(fields::ENABLED)
            .field(fields::TAGS)
            .field(fields::REQUEST_WORKERS)
            .field(fields::WAIT_CAP)
            .field(fields::CREATED_AT),
    )
    .filter(Filter::eq(fields::AGENT_DID, agent_did).and(Filter::eq(fields::NODE_DID, node_did)))
    .limit(1)
    .render();

    let resp = gents_store::graphql::read_rendered(node, &rendered, "query Agent").await?;

    Ok(first_row_with_doc_id(resp.data.as_ref(), "Agent"))
}

#[cfg(feature = "embedded-node")]
pub async fn list_agents(node: &EmbeddedNode, node_did: &str) -> Result<Vec<Agent>> {
    Ok(list_agent_records(node, node_did)
        .await?
        .into_iter()
        .map(|(_, behavior)| behavior)
        .collect())
}

#[cfg(feature = "embedded-node")]
pub(crate) async fn list_agent_records(
    node: &EmbeddedNode,
    node_did: &str,
) -> Result<Vec<(String, Agent)>> {
    use gents_protocol::document_query::{
        fields::agent as fields, Direction, Filter, Query, Selection,
    };
    let rendered = Query::select(
        Selection::doc_id()
            .field(fields::AGENT_DID)
            .field(fields::CREATION_NONCE)
            .field(fields::NODE_DID)
            .field(fields::DISPLAY_NAME)
            .field(fields::DESCRIPTION)
            .field(fields::CONTEXT_ID)
            .field(fields::INFERENCE_PROFILE_ID)
            .field(fields::ENABLED)
            .field(fields::TAGS)
            .field(fields::REQUEST_WORKERS)
            .field(fields::WAIT_CAP)
            .field(fields::CREATED_AT),
    )
    .filter(Filter::eq(fields::NODE_DID, node_did))
    .order_by(fields::CREATED_AT, Direction::Asc)
    .render();

    let resp = gents_store::graphql::read_rendered(node, &rendered, "list Agent").await?;

    Ok(rows_with_doc_id(resp.data.as_ref(), "Agent"))
}

#[cfg(test)]
mod request_workers_tests {
    use super::*;

    #[test]
    fn request_workers_validity_matches_lean() {
        gents_lean_vocab::families::agent_workers_request_workers_valid::replay(|input| {
            request_workers_valid(i64::try_from(input.requested).unwrap_or(i64::MAX))
        });
    }

    #[test]
    fn wait_cap_validity_matches_lean() {
        gents_lean_vocab::families::agent_workers_wait_cap_valid::replay(|input| {
            wait_cap_valid(i64::try_from(input.requested).unwrap_or(i64::MAX))
        });
    }
}
