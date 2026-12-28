use gents_protocol::operations::p2p::EnrollmentLevel;
#[cfg(feature = "embedded-node")]
use rapidhash::RapidHashMap;

use super::{EnrollmentGrantError, EnrollmentGrantReceipt, EnrollmentGrantTuple};
#[cfg(feature = "embedded-node")]
use crate::config_client::ConfigApplyTxn;
use crate::config_client::{ConfigAccess, ConfigClientError};

/// Lean `Identity.EnrollmentGrant.LevelStep`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LevelStep {
    Admit,
    Differs,
    SettleFirst,
    RevokeFirst,
}

impl LevelStep {
    pub(super) fn admitted(self, request_id: &str) -> Result<(), EnrollmentGrantError> {
        match self {
            Self::Admit => Ok(()),
            Self::Differs => Err(EnrollmentGrantError::LevelDiffers {
                request_id: request_id.to_owned(),
            }),
            Self::SettleFirst => Err(EnrollmentGrantError::LevelUnsettled),
            Self::RevokeFirst => Err(EnrollmentGrantError::LevelExceeded),
        }
    }
}

/// Lean `covers`.
fn covers(want: &[EnrollmentGrantTuple], tuple: &EnrollmentGrantTuple) -> bool {
    want.contains(tuple)
        || (matches!(tuple, EnrollmentGrantTuple::AgentInvoker(_))
            && want.contains(&EnrollmentGrantTuple::NodeAdministrator))
}

/// Lean `Identity.EnrollmentGrant.levelStep`.
pub fn level_step(
    receipts: &[EnrollmentGrantReceipt],
    request_id: &str,
    member: &str,
    want: &[EnrollmentGrantTuple],
) -> LevelStep {
    let exceeds = |receipt: &EnrollmentGrantReceipt,
                   within: &dyn Fn(&EnrollmentGrantTuple) -> bool| {
        !receipt.withdrawn
            && receipt
                .tuples
                .iter()
                .any(|tuple| tuple.derivable() && !within(tuple))
    };
    if receipts.iter().any(|receipt| {
        receipt.request_id == request_id
            && !receipt.withdrawn
            && (receipt.requested.iter().any(|tuple| !want.contains(tuple))
                || want.iter().any(|tuple| !receipt.requested.contains(tuple)))
    }) {
        LevelStep::Differs
    } else if receipts.iter().any(|receipt| {
        receipt.member_did == member
            && (receipt.owed || receipt.restore)
            && receipt
                .tuples
                .iter()
                .any(|tuple| tuple.is_relation() && !want.contains(tuple))
    }) {
        LevelStep::SettleFirst
    } else if receipts.iter().any(|receipt| {
        receipt.member_did == member && exceeds(receipt, &|tuple| covers(want, tuple))
    }) {
        LevelStep::RevokeFirst
    } else {
        LevelStep::Admit
    }
}

/// Lean `Identity.EnrollmentGrant.AgentReach`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AgentReach {
    pub agent: String,
    pub administers: bool,
    pub controls: Vec<String>,
}

/// Lean `Identity.EnrollmentGrant.shareable`: the Agents that neither
/// administer the Node nor reach one that does through the Agents they may
/// invoke, configure or administer.
pub fn shareable_agents(agents: &[AgentReach]) -> Vec<String> {
    let mut reaching: Vec<bool> = agents.iter().map(|agent| agent.administers).collect();
    loop {
        let next: Vec<bool> = agents
            .iter()
            .zip(&reaching)
            .map(|(agent, reaches)| {
                *reaches
                    || agents.iter().zip(&reaching).any(|(other, other_reaches)| {
                        *other_reaches && agent.controls.contains(&other.agent)
                    })
            })
            .collect();
        if next == reaching {
            break;
        }
        reaching = next;
    }
    agents
        .iter()
        .zip(reaching)
        .filter(|(_, reaches)| !reaches)
        .map(|(agent, _)| agent.agent.clone())
        .collect()
}

#[derive(Debug, thiserror::Error)]
pub enum EnrollmentLevelError {
    #[error("reading this Node's Agents and who may use them failed")]
    Read(#[source] ConfigClientError),
    #[error("an Agent document is malformed")]
    Malformed(#[source] serde_json::Error),
    #[error("no enabled Agent of this Node is {0:?}; name an Agent by its DID, document or display name")]
    UnknownAgent(String),
    #[error("{0:?} names more than one Agent of this Node; name it by its DID")]
    AmbiguousAgent(String),
    #[error(
        "Agent {0:?} administers this Node, or may use or configure an Agent that does, so \
         sharing it would grant Node administration; name another Agent, or approve as operator"
    )]
    AgentAdministers(String),
    #[error(
        "this Node has no Agent a participant may use: every enabled one administers the Node or \
         reaches one that does; create an Agent that does not, or approve as operator"
    )]
    NoShareableAgent,
    #[error("participant approval requires an embedded runtime that can check Agent ownership and relations in one snapshot; use the runtime’s p2p tool")]
    SnapshotRequired,
}

#[cfg(feature = "embedded-node")]
#[derive(serde::Deserialize)]
struct AgentRow {
    #[serde(rename = "_docID")]
    doc_id: String,
    agent_did: String,
    provisioned_as_node_admin: Option<bool>,
    display_name: Option<String>,
    enabled: Option<bool>,
}

#[cfg(feature = "embedded-node")]
impl AgentRow {
    fn named(&self, name: &str) -> bool {
        self.doc_id == name || self.agent_did == name || self.display_name.as_deref() == Some(name)
    }
}

/// The relations of a document through which an Agent uses, configures or
/// administers it.
#[cfg(feature = "embedded-node")]
const CONTROLLING_RELATIONS: [&str; 5] = [
    "session_writer",
    "executor",
    "administrator",
    "config_writer",
    "agent_manager",
];

/// Whom `relationships` give control, by DID, `*` being everyone.
#[cfg(feature = "embedded-node")]
async fn controllers(
    txn: &ConfigApplyTxn<'_>,
    manager: &identity::Did,
    collection: &str,
    doc_id: &str,
) -> Result<Vec<String>, ConfigClientError> {
    let (owner, relationships) = txn.managed_relations(manager, collection, doc_id).await?;
    Ok(std::iter::once(owner.to_string())
        .chain(
            relationships
                .into_iter()
                .filter(|relationship| {
                    CONTROLLING_RELATIONS.contains(&relationship.relation.as_str())
                })
                .map(|relationship| relationship.subject),
        )
        .collect())
}

#[cfg(feature = "embedded-node")]
async fn agent_reaches(
    txn: &ConfigApplyTxn<'_>,
    manager: &identity::Did,
    node_doc_id: &str,
    agents: &[AgentRow],
) -> Result<Vec<AgentReach>, ConfigClientError> {
    let administrators = controllers(txn, manager, "Node", node_doc_id).await?;
    let mut controls: RapidHashMap<String, Vec<String>> = RapidHashMap::default();
    for agent in agents {
        for subject in controllers(txn, manager, "Agent", &agent.doc_id).await? {
            controls
                .entry(subject)
                .or_default()
                .push(agent.doc_id.clone());
        }
    }
    let everyones = controls.remove("*").unwrap_or_default();
    Ok(agents
        .iter()
        .map(|agent| AgentReach {
            agent: agent.doc_id.clone(),
            administers: agent.provisioned_as_node_admin == Some(true)
                || administrators
                    .iter()
                    .any(|subject| subject == "*" || *subject == agent.agent_did),
            controls: controls
                .get(&agent.agent_did)
                .into_iter()
                .flatten()
                .chain(&everyones)
                .cloned()
                .collect(),
        })
        .collect())
}

impl From<ConfigClientError> for EnrollmentLevelError {
    fn from(error: ConfigClientError) -> Self {
        Self::Read(error)
    }
}

impl crate::config_client::TransactionFailure for EnrollmentLevelError {
    fn config_client_error(&self) -> Option<&ConfigClientError> {
        match self {
            Self::Read(error) => Some(error),
            _ => None,
        }
    }
}

/// The native tuples an approval at `level` grants on this Node, a
/// participant's Agents resolved to documents as the approver reads them: the
/// named ones, or every shareable Agent of the Node when none is named.
pub async fn resolve_level(
    approver: &ConfigAccess,
    node_did: &str,
    node_doc_id: &str,
    level: &EnrollmentLevel,
) -> Result<Vec<EnrollmentGrantTuple>, EnrollmentLevelError> {
    let EnrollmentLevel::Participant { agents: named } = level else {
        return Ok(EnrollmentGrantTuple::of_level(level));
    };
    #[cfg(not(feature = "embedded-node"))]
    let _ = (approver, node_did, node_doc_id, named);
    #[cfg(feature = "embedded-node")]
    if approver.local_node().is_none() {
        return Err(EnrollmentLevelError::SnapshotRequired);
    }
    #[cfg(feature = "embedded-node")]
    return approver
        .transact_readonly("enrollment_grant.level", |txn| {
            Box::pin(async move {
                let manager = txn
                    .actor_did()
                    .ok_or(ConfigClientError::RelationshipActorRequired)?
                    .parse()
                    .map_err(ConfigClientError::RelationshipTargetIdentity)?;
                resolve_participant(txn, &manager, node_did, node_doc_id, named).await
            })
        })
        .await;
    #[cfg(not(feature = "embedded-node"))]
    Err(EnrollmentLevelError::SnapshotRequired)
}

#[cfg(feature = "embedded-node")]
pub(super) async fn resolve_participant(
    txn: &ConfigApplyTxn<'_>,
    manager: &identity::Did,
    node_did: &str,
    node_doc_id: &str,
    named: &[String],
) -> Result<Vec<EnrollmentGrantTuple>, EnrollmentLevelError> {
    use gents_protocol::document_query::{fields::agent as fields, Filter, Query, Selection};
    let query = Query::select(
        Selection::doc_id()
            .field(fields::AGENT_DID)
            .field(fields::PROVISIONED_AS_NODE_ADMIN)
            .field(fields::DISPLAY_NAME)
            .field(fields::ENABLED),
    )
    .filter(Filter::eq(fields::NODE_DID, node_did).and(Filter::any([
        Filter::eq(fields::TENANT_ID, ""),
        Filter::is_null(fields::TENANT_ID),
    ])))
    .render();
    let response = txn.run(&query).await.map_err(EnrollmentLevelError::Read)?;
    let rows = gents_protocol::graphql::graphql_rows_from_response(&response, "Agent")
        .iter()
        .cloned()
        .map(serde_json::from_value::<AgentRow>)
        .collect::<Result<Vec<_>, _>>()
        .map_err(EnrollmentLevelError::Malformed)?;
    let shareable = shareable_agents(
        &agent_reaches(txn, manager, node_doc_id, &rows)
            .await
            .map_err(EnrollmentLevelError::Read)?,
    );
    let offered: Vec<&AgentRow> = rows
        .iter()
        .filter(|agent| agent.enabled != Some(false))
        .collect();
    let mut agents: Vec<String> = Vec::new();
    for name in named {
        let agent = match offered
            .iter()
            .filter(|agent| agent.named(name))
            .collect::<Vec<_>>()
            .as_slice()
        {
            [] => return Err(EnrollmentLevelError::UnknownAgent(name.clone())),
            [agent] => agent.doc_id.clone(),
            _ => return Err(EnrollmentLevelError::AmbiguousAgent(name.clone())),
        };
        if !shareable.contains(&agent) {
            return Err(EnrollmentLevelError::AgentAdministers(name.clone()));
        }
        if !agents.contains(&agent) {
            agents.push(agent);
        }
    }
    if named.is_empty() {
        agents = offered
            .iter()
            .filter(|agent| shareable.contains(&agent.doc_id))
            .map(|agent| agent.doc_id.clone())
            .collect();
    }
    if agents.is_empty() {
        return Err(EnrollmentLevelError::NoShareableAgent);
    }
    Ok(EnrollmentGrantTuple::of_level(
        &EnrollmentLevel::Participant { agents },
    ))
}
