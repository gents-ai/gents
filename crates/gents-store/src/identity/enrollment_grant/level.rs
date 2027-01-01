use gents_protocol::operations::p2p::EnrollmentLevel;
#[cfg(feature = "embedded-node")]
use rapidhash::{RapidHashMap, RapidHashSet};

use super::{EnrollmentGrantError, EnrollmentGrantReceipt, EnrollmentGrantTuple};
use crate::config_client::{ConfigAccess, ConfigApplyTxn, ConfigClientError};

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

/// Which Agents in `agents` reach Node administration directly or transitively.
fn reaching_administration(agents: &[AgentReach]) -> Vec<bool> {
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
    reaching
}

/// Lean `Identity.EnrollmentGrant.shareable`: the Agents that neither
/// administer the Node nor reach one that does through the Agents they may
/// invoke, configure or administer.
pub fn shareable_agents(agents: &[AgentReach]) -> Vec<String> {
    let reaching = reaching_administration(agents);
    agents
        .iter()
        .zip(reaching)
        .filter(|(_, reaches)| !reaches)
        .map(|(agent, _)| agent.agent.clone())
        .collect()
}

/// Lean `Identity.EnrollmentGrant.reachChangeAdmitted` /
/// `participantAgentsShareable`: no live participant receipt names an Agent
/// that reaches Node administration under `after`.
pub fn reach_change_admitted(receipts: &[EnrollmentGrantReceipt], after: &[AgentReach]) -> bool {
    let reaching = reaching_administration(after);
    receipts.iter().all(|receipt| {
        receipt.withdrawn
            || receipt.tuples.iter().all(|tuple| match tuple {
                EnrollmentGrantTuple::AgentInvoker(agent) => !after
                    .iter()
                    .zip(&reaching)
                    .any(|(entry, reaches)| entry.agent == *agent && *reaches),
                _ => true,
            })
    })
}

#[derive(Debug, thiserror::Error)]
pub enum EnrollmentLevelError {
    #[error("reading this Node's Agents and who may use them failed")]
    Read(#[source] ConfigClientError),
    #[error("an Agent document is malformed")]
    Malformed(#[source] serde_json::Error),
    #[error(
        "no enabled Agent of this Node is {0:?}; name an Agent by its DID, document or display name"
    )]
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
    #[error(
        "participant approval requires an embedded runtime that can check Agent ownership and \
         relations in one snapshot; use the runtime’s p2p tool"
    )]
    SnapshotRequired,
}

#[cfg(feature = "embedded-node")]
#[derive(serde::Deserialize)]
struct AgentRow {
    #[serde(rename = "_docID")]
    doc_id: String,
    agent_did: String,
    #[serde(default)]
    tenant_id: Option<String>,
    provisioned_as_node_admin: Option<bool>,
    display_name: Option<String>,
    enabled: Option<bool>,
}

#[cfg(feature = "embedded-node")]
impl AgentRow {
    fn named(&self, name: &str) -> bool {
        self.doc_id == name || self.agent_did == name || self.display_name.as_deref() == Some(name)
    }

    fn is_node_tier(&self) -> bool {
        self.tenant_id.as_deref().is_none_or(str::is_empty)
    }
}

#[cfg(feature = "embedded-node")]
#[derive(serde::Deserialize)]
struct TenantRow {
    #[serde(rename = "_docID")]
    doc_id: String,
    tenant_id: String,
}

/// The relations of a Node or Agent document through which an actor uses,
/// configures or administers it.
#[cfg(feature = "embedded-node")]
const CONTROLLING_RELATIONS: [&str; 5] = [
    "session_writer",
    "executor",
    "administrator",
    "config_writer",
    "agent_manager",
];

/// The relations of a Tenant document through which an actor manages its
/// Agents.
#[cfg(feature = "embedded-node")]
const TENANT_CONTROLLING_RELATIONS: [&str; 4] = [
    "tenant_owner",
    "administrator",
    "agent_manager",
    "config_writer",
];

#[cfg(feature = "embedded-node")]
enum ClassifiedSubject {
    Actor(String),
    /// Standard Household parent entity set already accounted for by explicit
    /// Node or Tenant controller expansion.
    KnownParentSet,
    /// Wildcard, group, or unexpanded entity set: treated conservatively as
    /// matching every actor.
    ConservativeWildcard,
}

#[cfg(feature = "embedded-node")]
struct ControllerScope<'a> {
    node_doc_id: &'a str,
    tenant_doc_ids: &'a RapidHashSet<String>,
    allow_node_parent: bool,
    allow_tenant_parent: bool,
}

#[cfg(feature = "embedded-node")]
fn classify_subject(subject: &str, scope: &ControllerScope<'_>) -> ClassifiedSubject {
    if subject == "*" {
        return ClassifiedSubject::ConservativeWildcard;
    }
    if identity::Did::new(subject).is_ok() {
        return ClassifiedSubject::Actor(subject.to_owned());
    }
    if let Ok(acp::Subject::EntitySet {
        resource,
        object_id,
        relation,
    }) = acp::parse_target_subject(subject)
    {
        if scope.allow_node_parent
            && resource == "nodes"
            && object_id == scope.node_doc_id
            && matches!(relation.as_str(), "owner" | "administrator")
        {
            return ClassifiedSubject::KnownParentSet;
        }
        if scope.allow_tenant_parent
            && resource == "tenants"
            && scope.tenant_doc_ids.contains(&object_id)
            && matches!(
                relation.as_str(),
                "tenant_owner" | "administrator" | "agent_manager"
            )
        {
            return ClassifiedSubject::KnownParentSet;
        }
    }
    ClassifiedSubject::ConservativeWildcard
}

/// Whom `relationships` give control over `(collection, doc_id)`. Tries
/// `primary_manager`, falling back to `fallback_manager` when the primary
/// actor does not manage the document (for example, a custodian-owned `Tenant`
/// or a tenant-owned `Agent`). If neither actor may observe the document's
/// relationships, fails closed (`wildcard = true`).
#[cfg(feature = "embedded-node")]
async fn controllers(
    txn: &ConfigApplyTxn<'_>,
    primary_manager: &identity::Did,
    fallback_manager: Option<&identity::Did>,
    collection: &str,
    doc_id: &str,
    controlling_relations: &[&str],
    scope: &ControllerScope<'_>,
) -> Result<(Vec<String>, bool), ConfigClientError> {
    let observed = match txn
        .managed_relations(primary_manager, collection, doc_id)
        .await
    {
        Ok(pair) => Some(pair),
        Err(error) if error.is_permission_denied() => {
            if let Some(fallback) = fallback_manager.filter(|did| *did != primary_manager) {
                match txn.managed_relations(fallback, collection, doc_id).await {
                    Ok(pair) => Some(pair),
                    Err(error) if error.is_permission_denied() => None,
                    Err(error) => return Err(error),
                }
            } else {
                None
            }
        }
        Err(error) => return Err(error),
    };
    let Some((owner, relationships)) = observed else {
        return Ok((Vec::new(), true));
    };
    let mut actors = vec![owner.to_string()];
    let mut wildcard = false;
    for relationship in relationships {
        if !controlling_relations.contains(&relationship.relation.as_str()) {
            continue;
        }
        match classify_subject(&relationship.subject, scope) {
            ClassifiedSubject::Actor(did) => actors.push(did),
            ClassifiedSubject::KnownParentSet => {}
            ClassifiedSubject::ConservativeWildcard => wildcard = true,
        }
    }
    Ok((actors, wildcard))
}

#[cfg(feature = "embedded-node")]
async fn load_admitted_agents_and_tenants(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
) -> Result<(Vec<AgentRow>, Vec<TenantRow>), EnrollmentLevelError> {
    use gents_protocol::document_query::{
        fields::{agent as agent_fields, tenant as tenant_fields},
        Filter, Query, Selection,
    };
    let agent_query = Query::select(
        Selection::doc_id()
            .field(agent_fields::AGENT_DID)
            .field(agent_fields::TENANT_ID)
            .field(agent_fields::PROVISIONED_AS_NODE_ADMIN)
            .field(agent_fields::DISPLAY_NAME)
            .field(agent_fields::ENABLED),
    )
    .filter(Filter::eq(agent_fields::NODE_DID, node_did))
    .render();
    if !txn.acp_supports_transactions()
        && txn
            .has_unsettled_acp_changes()
            .await
            .map_err(EnrollmentLevelError::Read)?
    {
        return Err(EnrollmentLevelError::Read(
            ConfigClientError::DecisionReadUnanswered,
        ));
    }
    let agent_response = txn
        .run_configuration_for_decision(node_did, &agent_query, &["Agent"])
        .await
        .map_err(EnrollmentLevelError::Read)?;
    let agents = gents_protocol::graphql::graphql_rows_from_response(&agent_response, "Agent")
        .iter()
        .cloned()
        .map(serde_json::from_value::<AgentRow>)
        .collect::<Result<Vec<_>, _>>()
        .map_err(EnrollmentLevelError::Malformed)?;

    let tenants = if txn
        .has_collection("Tenant")
        .map_err(EnrollmentLevelError::Read)?
    {
        let tenant_query = Query::select(Selection::doc_id().field(tenant_fields::TENANT_ID))
            .filter(Filter::eq(tenant_fields::NODE_DID, node_did))
            .render();
        let response = txn
            .run_configuration_for_decision(node_did, &tenant_query, &["Tenant"])
            .await
            .map_err(EnrollmentLevelError::Read)?;
        gents_protocol::graphql::graphql_rows_from_response(&response, "Tenant")
            .iter()
            .cloned()
            .map(serde_json::from_value::<TenantRow>)
            .collect::<Result<Vec<_>, _>>()
            .map_err(EnrollmentLevelError::Malformed)?
    } else {
        Vec::new()
    };
    Ok((agents, tenants))
}

#[cfg(feature = "embedded-node")]
async fn agent_reaches(
    txn: &ConfigApplyTxn<'_>,
    manager: &identity::Did,
    runtime_did: &identity::Did,
    node_doc_id: &str,
    agents: &[AgentRow],
    tenants: &[TenantRow],
) -> Result<Vec<AgentReach>, ConfigClientError> {
    if !txn.acp_supports_transactions() {
        return agent_reaches_via_permissions(txn, node_doc_id, agents, tenants).await;
    }
    let tenant_doc_ids: RapidHashSet<String> =
        tenants.iter().map(|tenant| tenant.doc_id.clone()).collect();
    let node_scope = ControllerScope {
        node_doc_id,
        tenant_doc_ids: &tenant_doc_ids,
        allow_node_parent: false,
        allow_tenant_parent: false,
    };
    let agent_scope = ControllerScope {
        node_doc_id,
        tenant_doc_ids: &tenant_doc_ids,
        allow_node_parent: true,
        allow_tenant_parent: true,
    };
    let tenant_scope = ControllerScope {
        node_doc_id,
        tenant_doc_ids: &tenant_doc_ids,
        allow_node_parent: true,
        allow_tenant_parent: false,
    };
    let (administrators, node_wildcard) = controllers(
        txn,
        manager,
        None,
        "Node",
        node_doc_id,
        &CONTROLLING_RELATIONS,
        &node_scope,
    )
    .await?;
    let mut controls: RapidHashMap<String, Vec<String>> = RapidHashMap::default();
    let mut everyones: Vec<String> = Vec::new();
    for agent in agents {
        let (actors, wildcard) = controllers(
            txn,
            manager,
            Some(runtime_did),
            "Agent",
            &agent.doc_id,
            &CONTROLLING_RELATIONS,
            &agent_scope,
        )
        .await?;
        for subject in actors {
            controls
                .entry(subject)
                .or_default()
                .push(agent.doc_id.clone());
        }
        if wildcard {
            everyones.push(agent.doc_id.clone());
        }
    }
    for tenant in tenants {
        let tenant_agent_docs: Vec<String> = agents
            .iter()
            .filter(|agent| agent.tenant_id.as_deref() == Some(tenant.tenant_id.as_str()))
            .map(|agent| agent.doc_id.clone())
            .collect();
        if tenant_agent_docs.is_empty() {
            continue;
        }
        let (actors, wildcard) = controllers(
            txn,
            runtime_did,
            Some(manager),
            "Tenant",
            &tenant.doc_id,
            &TENANT_CONTROLLING_RELATIONS,
            &tenant_scope,
        )
        .await?;
        for subject in actors {
            controls
                .entry(subject)
                .or_default()
                .extend(tenant_agent_docs.iter().cloned());
        }
        if wildcard {
            everyones.extend(tenant_agent_docs);
        }
    }
    let mut result = Vec::with_capacity(agents.len());
    for agent in agents {
        let nac_admin = txn.nac_subject_administers_node(&agent.agent_did).await?;
        result.push(AgentReach {
            agent: agent.doc_id.clone(),
            administers: node_wildcard
                || nac_admin
                || agent.provisioned_as_node_admin == Some(true)
                || administrators.contains(&agent.agent_did),
            controls: controls
                .get(&agent.agent_did)
                .into_iter()
                .flatten()
                .chain(&everyones)
                .cloned()
                .collect(),
        });
    }
    Ok(result)
}

#[cfg(feature = "embedded-node")]
async fn holds_any_permission(
    txn: &ConfigApplyTxn<'_>,
    subject: &identity::Did,
    collection: &str,
    doc_id: &str,
    permissions: &[&str],
) -> Result<bool, ConfigClientError> {
    for permission in permissions {
        if txn
            .check_named_permission(subject, permission, collection, doc_id)
            .await?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Evaluates [`AgentReach`] against a remote document ACP provider (`Vera`) that
/// does not expose transaction-bound relationship listing.
///
/// External premise: Vera permission checks (`update`/`manage_agents` on `Node`
/// and `Tenant`, `update`/`invoke` on `Agent`) resolve ownership, inherited
/// parent relations and wildcards against Vera's settled state rather than the
/// local transaction's uncommitted outbox. Failing closed whenever the local
/// outbox holds unsettled ACP changes prevents approving a participant before a
/// staged control grant takes effect.
#[cfg(feature = "embedded-node")]
async fn agent_reaches_via_permissions(
    txn: &ConfigApplyTxn<'_>,
    node_doc_id: &str,
    agents: &[AgentRow],
    tenants: &[TenantRow],
) -> Result<Vec<AgentReach>, ConfigClientError> {
    const NODE_PERMS: &[&str] = &["update", "manage_agents"];
    const AGENT_PERMS: &[&str] = &["update", "invoke"];
    const TENANT_PERMS: &[&str] = &["update", "manage_agents"];

    if txn.has_unsettled_acp_changes().await? {
        return Err(ConfigClientError::DecisionReadUnanswered);
    }

    let mut result = Vec::with_capacity(agents.len());
    for agent in agents {
        let did: identity::Did = agent
            .agent_did
            .parse()
            .map_err(ConfigClientError::RelationshipTargetIdentity)?;
        let nac_admin = txn.nac_subject_administers_node(&agent.agent_did).await?;
        let administers = nac_admin
            || agent.provisioned_as_node_admin == Some(true)
            || holds_any_permission(txn, &did, "Node", node_doc_id, NODE_PERMS).await?;
        let mut controls = Vec::new();
        if !administers {
            for target in agents {
                if target.doc_id == agent.doc_id {
                    continue;
                }
                if holds_any_permission(txn, &did, "Agent", &target.doc_id, AGENT_PERMS).await? {
                    controls.push(target.doc_id.clone());
                }
            }
            for tenant in tenants {
                let tenant_agents: Vec<&str> = agents
                    .iter()
                    .filter(|row| row.tenant_id.as_deref() == Some(tenant.tenant_id.as_str()))
                    .map(|row| row.doc_id.as_str())
                    .collect();
                if tenant_agents.is_empty() {
                    continue;
                }
                if holds_any_permission(txn, &did, "Tenant", &tenant.doc_id, TENANT_PERMS).await? {
                    for doc_id in tenant_agents {
                        if doc_id != agent.doc_id && !controls.iter().any(|seen| seen == doc_id) {
                            controls.push(doc_id.to_owned());
                        }
                    }
                }
            }
        }
        result.push(AgentReach {
            agent: agent.doc_id.clone(),
            administers,
            controls,
        });
    }
    if txn.has_unsettled_acp_changes().await? {
        return Err(ConfigClientError::DecisionReadUnanswered);
    }
    Ok(result)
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
/// named ones, or every shareable enabled node-tier Agent when none is named.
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

/// Resolve `level` in `reader`'s snapshot using `manager` for Node/Agent
/// relationship management. Using `runtime` as `reader` lets participant
/// resolution observe custodian-owned `Tenant`s and tenant-scoped `Agent`s
/// alongside node-tier `Agent`s in one transaction.
pub(in crate::identity) async fn resolve_level_with_reader(
    reader: &ConfigAccess,
    manager: &ConfigAccess,
    node_did: &str,
    node_doc_id: &str,
    level: &EnrollmentLevel,
) -> Result<Vec<EnrollmentGrantTuple>, EnrollmentLevelError> {
    let EnrollmentLevel::Participant { agents: named } = level else {
        return Ok(EnrollmentGrantTuple::of_level(level));
    };
    #[cfg(not(feature = "embedded-node"))]
    let _ = (reader, manager, node_did, node_doc_id, named);
    #[cfg(feature = "embedded-node")]
    if reader.local_node().is_none() || manager.local_node().is_none() {
        return Err(EnrollmentLevelError::SnapshotRequired);
    }
    #[cfg(feature = "embedded-node")]
    {
        let manager_did: identity::Did = manager
            .actor_did()
            .ok_or(ConfigClientError::RelationshipActorRequired)?
            .parse()
            .map_err(ConfigClientError::RelationshipTargetIdentity)?;
        return reader
            .transact_readonly("enrollment_grant.level", |txn| {
                let manager_did = &manager_did;
                Box::pin(async move {
                    resolve_participant(txn, manager_did, node_did, node_doc_id, named).await
                })
            })
            .await;
    }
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
    let runtime_did: identity::Did = node_did
        .parse()
        .map_err(ConfigClientError::RelationshipTargetIdentity)?;
    let (rows, tenants) = load_admitted_agents_and_tenants(txn, node_did).await?;
    let shareable = shareable_agents(
        &agent_reaches(txn, manager, &runtime_did, node_doc_id, &rows, &tenants)
            .await
            .map_err(EnrollmentLevelError::Read)?,
    );
    let offered: Vec<&AgentRow> = rows
        .iter()
        .filter(|agent| agent.enabled != Some(false) && agent.is_node_tier())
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

/// Maintain the Lean `participantAgentsShareable` / `reachChangeAdmitted`
/// invariant across post-approval reach-changing writes (elevating an Agent
/// to Node administration, or adding `session_writer` / control edges from an
/// Agent toward another Agent).
///
/// `extra_admin_agents`: Agent DIDs being granted Node `administrator`.
/// `extra_control_edges`: `(controller_agent_did, target_agent_doc_id)` pairs
/// being added.
pub async fn ensure_participant_agents_stay_unprivileged(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    node_doc_id: &str,
    extra_admin_agents: &[&str],
    extra_control_edges: &[(&str, &str)],
) -> Result<(), EnrollmentGrantError> {
    #[cfg(not(feature = "embedded-node"))]
    {
        let _ = (
            txn,
            node_did,
            node_doc_id,
            extra_admin_agents,
            extra_control_edges,
        );
        Ok(())
    }
    #[cfg(feature = "embedded-node")]
    {
        if extra_admin_agents.is_empty() && extra_control_edges.is_empty() {
            return Ok(());
        }
        let runtime_did =
            identity::Did::new(node_did).map_err(EnrollmentGrantError::RuntimeIdentity)?;
        let receipts_query = {
            use gents_protocol::document_query::{
                fields::network_enrollment_grant as fields, Filter, Query, Selection,
            };
            Query::select(
                Selection::doc_id()
                    .field(fields::REQUEST_ID)
                    .field(fields::MEMBER_DID)
                    .field(fields::REQUESTED)
                    .field(fields::TUPLES)
                    .field(fields::WITHDRAWN_AT)
                    .field(fields::WITHDRAWAL_OWED_AT)
                    .field(fields::RESTORATION_OWED_AT),
            )
            .filter(
                Filter::eq(fields::NODE_DOC_ID, node_doc_id)
                    .and(Filter::is_null(fields::WITHDRAWN_AT)),
            )
            .render()
        };
        if !txn
            .has_collection(super::RECEIPT_COLLECTION)
            .map_err(EnrollmentGrantError::Read)?
        {
            return Ok(());
        }
        let response = txn
            .run(&receipts_query)
            .await
            .map_err(EnrollmentGrantError::Read)?;
        let live_receipts = super::keep_runtime_owned_in_txn(txn, &runtime_did, &response).await?;
        let has_live_participant = live_receipts.iter().any(|receipt| {
            !receipt.withdrawn
                && receipt
                    .tuples
                    .iter()
                    .any(|tuple| matches!(tuple, EnrollmentGrantTuple::AgentInvoker(_)))
        });
        if !has_live_participant {
            return Ok(());
        }
        let manager = txn
            .actor_did()
            .ok_or(ConfigClientError::RelationshipActorRequired)
            .map_err(EnrollmentGrantError::Observe)?
            .parse()
            .map_err(ConfigClientError::RelationshipTargetIdentity)
            .map_err(EnrollmentGrantError::Observe)?;
        let (agents, tenants) = load_admitted_agents_and_tenants(txn, node_did)
            .await
            .map_err(EnrollmentGrantError::LevelCheck)?;
        let mut reaches =
            agent_reaches(txn, &manager, &runtime_did, node_doc_id, &agents, &tenants)
                .await
                .map_err(EnrollmentGrantError::Observe)?;
        for (agent, reach) in agents.iter().zip(reaches.iter_mut()) {
            if extra_admin_agents.contains(&agent.agent_did.as_str()) {
                reach.administers = true;
            }
            for (controller_did, target_doc_id) in extra_control_edges {
                if agent.agent_did == *controller_did
                    && !reach.controls.iter().any(|doc| doc == target_doc_id)
                {
                    reach.controls.push((*target_doc_id).to_owned());
                }
            }
        }
        if !reach_change_admitted(&live_receipts, &reaches) {
            let reaching = reaching_administration(&reaches);
            for receipt in &live_receipts {
                if receipt.withdrawn {
                    continue;
                }
                for tuple in &receipt.tuples {
                    if let EnrollmentGrantTuple::AgentInvoker(agent_doc_id) = tuple {
                        if reaches
                            .iter()
                            .zip(&reaching)
                            .any(|(entry, reaches)| entry.agent == *agent_doc_id && *reaches)
                        {
                            return Err(
                                EnrollmentGrantError::ParticipantAgentWouldReachAdministration {
                                    agent_doc_id: agent_doc_id.clone(),
                                    request_id: receipt.request_id.clone(),
                                },
                            );
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
