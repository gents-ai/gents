use anyhow::Result;
#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;
use serde::{Deserialize, Serialize};

#[cfg(feature = "embedded-node")]
use super::serde_helpers::first_row_with_doc_id;

/// DefraDB DID identity for the runtime node. One active instance is an
/// operating convention without runtime enforcement. No host identity.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct Node {
    pub node_did: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub display_name: Option<String>,
    /// The desktop's portrait for the node, by number. Cosmetic; a node
    /// without one is drawn with the portrait its name picks.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub avatar: Option<String>,
    #[serde(
        default = "super::serde_helpers::default_enabled",
        deserialize_with = "super::serde_helpers::deserialize_enabled",
        skip_serializing_if = "super::serde_helpers::is_enabled"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<bool>", optional = nullable))]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub created_by: Option<String>,
    /// Optional admission bound on a request's causal hop; absent disables the cap.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub max_request_hop: Option<u32>,
    /// How this node cuts text for the session index and `memory ingest`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub memory_chunking: Option<crate::memory_chunking::MemoryChunking>,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<String>>", optional = nullable))]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    pub tags: Vec<String>,
}

/// Lean `SelfConfig.initDefaultSelection`: a Node's default Agent selection,
/// one document per Node, keyed by `node_did`. Its update is the Node's
/// `manage_agents` (the agent catalog), so choosing the default never needs
/// Node update. Node initialisation creates it as the init User in the
/// transaction that publishes the Node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct DefaultAgentSelection {
    pub node_did: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub default_agent_did: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub updated_at: Option<String>,
}

impl DefaultAgentSelection {
    pub fn new(node_did: &str, default_agent_did: &str) -> Self {
        Self {
            node_did: node_did.to_owned(),
            default_agent_did: Some(default_agent_did.to_owned()),
            updated_at: None,
        }
    }

    /// The selected Agent; a blank selection selects none.
    pub fn selected(&self) -> Option<&str> {
        self.default_agent_did
            .as_deref()
            .filter(|did| !did.trim().is_empty())
    }
}

/// [`load_default_agent_did_in_txn`] as the Node `node` serves.
#[cfg(feature = "embedded-node")]
pub async fn load_default_agent_did(
    node: &std::sync::Arc<EmbeddedNode>,
    node_did: &str,
) -> Result<Option<String>> {
    gents_store::config_client::ConfigAccess::local_as_served_node(node)?
        .transact_readonly("default_agent.read", |txn| {
            Box::pin(load_default_agent_did_in_txn(txn, node_did))
        })
        .await
}

/// The Node's own default Agent as this transaction's actor sees its selection
/// document: never a Tenant's, nor one whose owner may not choose it.
pub async fn load_default_agent_did_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node_did: &str,
) -> Result<Option<String>> {
    const NAME: &str = "DefaultAgentSelection";
    let rendered = {
        use gents_protocol::document_query::{
            fields::default_agent_selection as fields, Filter, Query, Selection,
        };
        Query::select(
            Selection::doc_id()
                .field(fields::TENANT_ID)
                .field(fields::DEFAULT_AGENT_DID),
        )
        .filter(Filter::eq(fields::NODE_DID, node_did))
        .filter(Filter::any([
            Filter::eq(fields::TENANT_ID, gents_store::identity::DEFAULT_TENANT_ID),
            Filter::is_null(fields::TENANT_ID),
        ]))
        .render()
    };
    let response = txn.run_configuration(node_did, &rendered, &[NAME]).await?;
    Ok(
        gents_protocol::graphql::graphql_rows_from_response(&response, NAME)
            .iter()
            .filter_map(|row| row["default_agent_did"].as_str())
            .find(|did| !did.trim().is_empty())
            .map(str::to_owned),
    )
}

#[cfg(feature = "embedded-node")]
pub async fn load_node(node: &EmbeddedNode, node_did: &str) -> Result<Option<Node>> {
    Ok(load_node_record(node, node_did)
        .await?
        .map(|(_, principal)| principal))
}

#[cfg(feature = "embedded-node")]
pub(crate) async fn load_node_record(
    node: &EmbeddedNode,
    node_did: &str,
) -> Result<Option<(String, Node)>> {
    let rendered = {
        use gents_protocol::document_query::{fields::node as fields, Filter, Query, Selection};
        Query::select(
            Selection::doc_id()
                .field(fields::NODE_DID)
                .field(fields::DISPLAY_NAME)
                .field(fields::AVATAR)
                .field(fields::ENABLED)
                .field(fields::CREATED_AT)
                .field(fields::CREATED_BY)
                .field(fields::MAX_REQUEST_HOP)
                .field(fields::MEMORY_CHUNKING)
                .field(fields::TAGS),
        )
        .filter(Filter::eq(fields::NODE_DID, node_did))
        .limit(1)
        .render()
    };

    let resp = gents_store::graphql::read_rendered(node, &rendered, "query Node").await?;

    Ok(first_row_with_doc_id(resp.data.as_ref(), "Node"))
}
