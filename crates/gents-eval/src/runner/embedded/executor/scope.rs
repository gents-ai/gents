//! Trial-scoped ownership and causal lineage resolution over authenticated
//! `ConfigAccess` reads.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::Value;

use super::install::InstalledTrial;
use crate::runner::executor::TrialScopeRecord;
use gents_protocol::document_query::{fields, Filter, Query, QuerySet, Selection};
use gents_store::config_client::ConfigAccess;
use gents_store::provenance::document_signers;

type GenesisSignerCache = Arc<Mutex<BTreeMap<String, Option<String>>>>;

/// Known roots of one trial's activity on a node, paired with a shared cache of
/// immutable genesis signers keyed by `_docID`.
#[derive(Clone, Debug, Default)]
pub(in crate::runner::embedded) struct TrialScope {
    pub(in crate::runner::embedded) node_did: String,
    pub(in crate::runner::embedded) session_id: String,
    pub(in crate::runner::embedded) agent_dids: BTreeSet<String>,
    pub(in crate::runner::embedded) trigger_ids: BTreeSet<String>,
    pub(in crate::runner::embedded) session_ids: BTreeSet<String>,
    pub(in crate::runner::embedded) stage_request_ids: BTreeSet<String>,
    pub(in crate::runner::embedded) seed_doc_ids: BTreeSet<String>,
    signer_cache: GenesisSignerCache,
}

impl TrialScope {
    pub(in crate::runner::embedded) fn new(
        node_did: impl Into<String>,
        session_id: impl Into<String>,
    ) -> Self {
        let session_id = session_id.into();
        let mut session_ids = BTreeSet::new();
        if !session_id.is_empty() {
            session_ids.insert(session_id.clone());
        }
        Self {
            node_did: node_did.into(),
            session_id,
            session_ids,
            ..Self::default()
        }
    }

    pub(in crate::runner::embedded) fn from_installed(
        node_did: &str,
        session_id: &str,
        installed: &InstalledTrial,
    ) -> Self {
        let mut scope = Self::new(node_did, session_id);
        scope
            .agent_dids
            .extend(installed.agent_dids.iter().cloned());
        scope
            .trigger_ids
            .extend(installed.trigger_ids.iter().cloned());
        scope
            .session_ids
            .extend(installed.session_ids.iter().cloned());
        scope
            .stage_request_ids
            .extend(installed.request_ids.iter().cloned());
        scope
    }

    pub(in crate::runner::embedded) fn to_record(&self) -> TrialScopeRecord {
        TrialScopeRecord {
            agent_dids: self.agent_dids.iter().cloned().collect(),
            trigger_ids: self.trigger_ids.iter().cloned().collect(),
            session_ids: self.session_ids.iter().cloned().collect(),
            stage_request_ids: self.stage_request_ids.iter().cloned().collect(),
            seed_doc_ids: self.seed_doc_ids.iter().cloned().collect(),
        }
    }

    pub(in crate::runner::embedded) fn from_record(
        node_did: &str,
        session_id: &str,
        record: Option<&TrialScopeRecord>,
    ) -> Self {
        let mut scope = Self::new(node_did, session_id);
        if let Some(record) = record {
            scope.agent_dids.extend(record.agent_dids.iter().cloned());
            scope.trigger_ids.extend(record.trigger_ids.iter().cloned());
            scope.session_ids.extend(record.session_ids.iter().cloned());
            scope
                .stage_request_ids
                .extend(record.stage_request_ids.iter().cloned());
            scope
                .seed_doc_ids
                .extend(record.seed_doc_ids.iter().cloned());
        }
        scope
    }

    fn seed_sessions(&self) -> BTreeSet<String> {
        let mut sessions = self.session_ids.clone();
        if !self.session_id.is_empty() {
            sessions.insert(self.session_id.clone());
        }
        sessions
    }

    fn cached_signer(&self, doc_id: &str) -> Option<Option<String>> {
        self.signer_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(doc_id)
            .cloned()
    }

    fn cache_signer(&self, doc_id: &str, signer: Option<String>) {
        self.signer_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(doc_id.to_owned(), signer);
    }
}

/// Shared trial scope updated as stages submit requests, write seeds, and
/// discover trial agents. Locks are never held across an await point.
#[derive(Clone, Debug, Default)]
pub(in crate::runner::embedded) struct TrialScopeHandle(Arc<Mutex<TrialScope>>);

impl TrialScopeHandle {
    pub(in crate::runner::embedded) fn new(scope: TrialScope) -> Self {
        Self(Arc::new(Mutex::new(scope)))
    }

    pub(in crate::runner::embedded) fn snapshot(&self) -> TrialScope {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(in crate::runner::embedded) fn record_stage_request(&self, request_id: &str) {
        if !request_id.is_empty() {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .stage_request_ids
                .insert(request_id.to_owned());
        }
    }

    pub(in crate::runner::embedded) fn record_seed_doc(&self, doc_id: &str) {
        if !doc_id.is_empty() {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .seed_doc_ids
                .insert(doc_id.to_owned());
        }
    }

    pub(in crate::runner::embedded) fn record_trigger(&self, trigger_id: &str) {
        if !trigger_id.is_empty() {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .trigger_ids
                .insert(trigger_id.to_owned());
        }
    }

    pub(in crate::runner::embedded) fn record_agent(&self, agent_did: &str) {
        if !agent_did.is_empty() {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .agent_dids
                .insert(agent_did.to_owned());
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(in crate::runner::embedded) struct RequestRow {
    #[serde(rename = "_docID")]
    pub(in crate::runner::embedded) doc_id: String,
    #[serde(default)]
    pub(in crate::runner::embedded) request_id: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) purpose: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) node_did: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) session_id: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) agent_did: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) requester_did: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) lifecycle_state: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) claimed_at: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) terminalized_at: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) caused_by_parent_request_id: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) caused_by_parent_request_doc_id: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) retry_parent_request: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) retry_parent_request_doc_id: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) retry_root_request: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) runtime_source_request_id: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) caused_by_trigger_id: Option<String>,
    #[serde(default)]
    pub(in crate::runner::embedded) caused_by_source_doc_id: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub(in crate::runner::embedded) struct TrialRequestSet {
    pub(in crate::runner::embedded) requests: Vec<RequestRow>,
    pub(in crate::runner::embedded) request_doc_nodes: BTreeMap<String, Option<String>>,
    pub(in crate::runner::embedded) request_ids: BTreeSet<String>,
    pub(in crate::runner::embedded) session_ids: BTreeSet<String>,
    pub(in crate::runner::embedded) agent_dids: BTreeSet<String>,
    pub(in crate::runner::embedded) enabled_agent_dids: BTreeSet<String>,
    pub(in crate::runner::embedded) existing_agent_docs: usize,
    pub(in crate::runner::embedded) existing_trigger_docs: usize,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct AgentRefRow {
    #[serde(rename = "_docID")]
    doc_id: String,
    #[serde(default)]
    agent_did: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct TaskRefRow {
    #[serde(default)]
    task_id: Option<String>,
    #[serde(default)]
    agent_did: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct TriggerRefRow {
    #[serde(rename = "_docID")]
    doc_id: String,
    #[serde(default)]
    trigger_id: Option<String>,
    #[serde(default)]
    task_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct SessionRefRow {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    started_by_session_id: Option<String>,
}

pub(super) fn non_empty(value: &Option<String>) -> Option<&str> {
    value.as_deref().filter(|text| !text.is_empty())
}

pub(super) fn decode_rows<Row>(data: &Value, collection: &str) -> Result<Vec<Row>>
where
    Row: serde::de::DeserializeOwned,
{
    let rows = data
        .get(collection)
        .filter(|rows| rows.is_array())
        .with_context(|| format!("trial scope read omitted {collection} rows"))?;
    serde_json::from_value(rows.clone())
        .with_context(|| format!("decoding the trial's {collection} rows"))
}

pub(super) fn agent_ref_query(node_did: &str) -> Query<fields::agent::Doc> {
    use fields::agent;
    Query::select(
        Selection::doc_id()
            .field(agent::AGENT_DID)
            .field(agent::ENABLED),
    )
    .filter(Filter::eq(agent::NODE_DID, node_did))
}

pub(super) fn task_ref_query(node_did: &str) -> Query<fields::task::Doc> {
    use fields::task;
    Query::select(Selection::new().field(task::TASK_ID).field(task::AGENT_DID))
        .filter(Filter::eq(task::NODE_DID, node_did))
}

pub(super) fn trigger_ref_query(node_did: &str) -> Query<fields::trigger::Doc> {
    use fields::trigger;
    Query::select(
        Selection::doc_id()
            .field(trigger::TRIGGER_ID)
            .field(trigger::TASK_ID),
    )
    .filter(Filter::eq(trigger::NODE_DID, node_did))
}

pub(super) fn session_ref_query(node_did: &str) -> Query<fields::agent_session::Doc> {
    use fields::agent_session as session;
    Query::select(
        Selection::new()
            .field(session::SESSION_ID)
            .field(session::STARTED_BY_SESSION_ID),
    )
    .filter(Filter::eq(session::NODE_DID, node_did))
}

/// Unfiltered by `node_did` so physical delegation edges (`caused_by_parent_request_doc_id`
/// and `retry_parent_request_doc_id`) can traverse to synced remote child requests;
/// root matching restricts strictly to `scope.node_did`.
pub(super) fn request_row_query() -> Query<fields::agent_request::Doc> {
    use fields::agent_request as request;
    Query::select(
        Selection::doc_id()
            .field(request::REQUEST_ID)
            .field(request::PURPOSE)
            .field(request::NODE_DID)
            .field(request::SESSION_ID)
            .field(request::AGENT_DID)
            .field(request::REQUESTER_DID)
            .field(request::LIFECYCLE_STATE)
            .field(request::CLAIMED_AT)
            .field(request::TERMINALIZED_AT)
            .field(request::CAUSED_BY_PARENT_REQUEST_ID)
            .field(request::CAUSED_BY_PARENT_REQUEST_DOC_ID)
            .field(request::RETRY_PARENT_REQUEST)
            .field(request::RETRY_PARENT_REQUEST_DOC_ID)
            .field(request::RETRY_ROOT_REQUEST)
            .field(request::RUNTIME_SOURCE_REQUEST_ID)
            .field(request::CAUSED_BY_TRIGGER_ID)
            .field(request::CAUSED_BY_SOURCE_DOC_ID),
    )
}

async fn genesis_signer(
    access: &ConfigAccess,
    scope: &TrialScope,
    doc_id: &str,
    kind: &str,
) -> Option<String> {
    if let Some(cached) = scope.cached_signer(doc_id) {
        return cached;
    }
    match document_signers(access, doc_id).await {
        Ok(signers) => {
            scope.cache_signer(doc_id, signers.created.clone());
            signers.created
        }
        Err(error) => {
            tracing::debug!(
                error = %format!("{error:#}"),
                doc_id,
                kind,
                "unreadable document provenance treated as not owned by this trial"
            );
            None
        }
    }
}

/// Every Agent belonging to `scope`: its provisioned agents plus any Agent
/// whose genesis commit was signed by a trial agent (transitively).
pub(in crate::runner::embedded) async fn resolve_trial_agents(
    access: &ConfigAccess,
    scope: &TrialScope,
) -> Result<BTreeSet<String>> {
    if scope.agent_dids.is_empty() {
        return Ok(BTreeSet::new());
    }
    let query = agent_ref_query(&scope.node_did).render();
    let response = access.read(&query).await?;
    let data = response
        .get("data")
        .context("trial agent scope read omitted data")?;
    let agents: Vec<AgentRefRow> = decode_rows(data, "Agent")?;
    Ok(resolve_agents_from_rows(access, scope, &agents).await)
}

pub(super) async fn resolve_agents_from_rows(
    access: &ConfigAccess,
    scope: &TrialScope,
    agents: &[AgentRefRow],
) -> BTreeSet<String> {
    let mut owned = scope.agent_dids.clone();
    if owned.is_empty() {
        return owned;
    }
    let mut candidates = Vec::new();
    for agent in agents {
        let Some(agent_did) = non_empty(&agent.agent_did) else {
            continue;
        };
        if owned.contains(agent_did) {
            continue;
        }
        if let Some(created) = genesis_signer(access, scope, &agent.doc_id, "Agent").await {
            candidates.push((agent_did, created));
        }
    }
    loop {
        let mut changed = false;
        for (agent_did, created) in &candidates {
            if owned.contains(created) && owned.insert((*agent_did).to_owned()) {
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    owned
}

/// Every Trigger belonging to `scope`: triggers installed for the trial,
/// triggers targeting a Task of a trial agent, or triggers whose genesis
/// commit was signed by a trial agent.
pub(in crate::runner::embedded) async fn resolve_trial_triggers(
    access: &ConfigAccess,
    scope: &TrialScope,
) -> Result<BTreeSet<String>> {
    let read = QuerySet::new()
        .plain(&agent_ref_query(&scope.node_did))
        .plain(&task_ref_query(&scope.node_did))
        .plain(&trigger_ref_query(&scope.node_did))
        .render();
    let response = access.read(&read).await?;
    let data = response
        .get("data")
        .context("trial trigger scope read omitted data")?;
    let agents: Vec<AgentRefRow> = decode_rows(data, "Agent")?;
    let tasks: Vec<TaskRefRow> = decode_rows(data, "Task")?;
    let triggers: Vec<TriggerRefRow> = decode_rows(data, "Trigger")?;
    let owned_agents = resolve_agents_from_rows(access, scope, &agents).await;
    Ok(resolve_triggers_from_rows(access, scope, &owned_agents, &tasks, &triggers).await)
}

pub(super) async fn resolve_triggers_from_rows(
    access: &ConfigAccess,
    scope: &TrialScope,
    owned_agents: &BTreeSet<String>,
    tasks: &[TaskRefRow],
    triggers: &[TriggerRefRow],
) -> BTreeSet<String> {
    let task_agents: BTreeMap<&str, &str> = tasks
        .iter()
        .filter_map(|task| Some((non_empty(&task.task_id)?, non_empty(&task.agent_did)?)))
        .collect();
    let mut owned = scope.trigger_ids.clone();
    for trigger in triggers {
        let Some(trigger_id) = non_empty(&trigger.trigger_id) else {
            continue;
        };
        if owned.contains(trigger_id) {
            continue;
        }
        let targets_trial_agent = non_empty(&trigger.task_id)
            .and_then(|task_id| task_agents.get(task_id))
            .is_some_and(|agent_did| owned_agents.contains(*agent_did));
        if targets_trial_agent {
            owned.insert(trigger_id.to_owned());
            continue;
        }
        if !owned_agents.is_empty()
            && genesis_signer(access, scope, &trigger.doc_id, "Trigger")
                .await
                .as_deref()
                .is_some_and(|did| owned_agents.contains(did))
        {
            owned.insert(trigger_id.to_owned());
        }
    }
    owned
}

/// Every `AgentRequest` causally belonging to `scope`, closed over sessions,
/// parent-request delegation (including remote physical children), retries,
/// runtime sources, trial triggers, seed documents, and trial agents.
pub(in crate::runner::embedded) async fn resolve_trial_requests(
    access: &ConfigAccess,
    scope: &TrialScope,
) -> Result<TrialRequestSet> {
    let read = QuerySet::new()
        .plain(&agent_ref_query(&scope.node_did))
        .plain(&task_ref_query(&scope.node_did))
        .plain(&trigger_ref_query(&scope.node_did))
        .plain(&session_ref_query(&scope.node_did))
        .plain(&request_row_query())
        .render();
    let response = access.read(&read).await?;
    let data = response
        .get("data")
        .context("trial request scope read omitted data")?;
    resolve_requests_from_data(access, scope, data).await
}

pub(super) async fn resolve_requests_from_data(
    access: &ConfigAccess,
    scope: &TrialScope,
    data: &Value,
) -> Result<TrialRequestSet> {
    let agents: Vec<AgentRefRow> = decode_rows(data, "Agent")?;
    let tasks: Vec<TaskRefRow> = decode_rows(data, "Task")?;
    let triggers: Vec<TriggerRefRow> = decode_rows(data, "Trigger")?;
    let sessions: Vec<SessionRefRow> = decode_rows(data, "AgentSession")?;
    let requests: Vec<RequestRow> = decode_rows(data, "AgentRequest")?;
    let owned_agents = resolve_agents_from_rows(access, scope, &agents).await;
    let owned_triggers =
        resolve_triggers_from_rows(access, scope, &owned_agents, &tasks, &triggers).await;
    let enabled_agent_dids: BTreeSet<String> = agents
        .iter()
        .filter(|agent| agent.enabled != Some(false))
        .filter_map(|agent| non_empty(&agent.agent_did).map(str::to_owned))
        .collect();
    let existing_agent_docs = agents
        .iter()
        .filter(|agent| non_empty(&agent.agent_did).is_some_and(|did| owned_agents.contains(did)))
        .count();
    let existing_trigger_docs = triggers
        .iter()
        .filter(|trigger| {
            non_empty(&trigger.trigger_id).is_some_and(|id| owned_triggers.contains(id))
        })
        .count();
    let mut set = close_request_lineage(scope, owned_agents, owned_triggers, &sessions, requests);
    set.enabled_agent_dids = enabled_agent_dids;
    set.existing_agent_docs = existing_agent_docs;
    set.existing_trigger_docs = existing_trigger_docs;
    Ok(set)
}

pub(super) fn close_request_lineage(
    scope: &TrialScope,
    owned_agents: BTreeSet<String>,
    owned_triggers: BTreeSet<String>,
    sessions: &[SessionRefRow],
    requests: Vec<RequestRow>,
) -> TrialRequestSet {
    let mut seen_docs = BTreeSet::new();
    let unique_requests: Vec<RequestRow> = requests
        .into_iter()
        .filter(|request| !request.doc_id.is_empty() && seen_docs.insert(request.doc_id.clone()))
        .collect();

    let mut owned_sessions = scope.seed_sessions();
    let mut owned_request_ids = scope.stage_request_ids.clone();
    let mut owned_request_doc_nodes: BTreeMap<String, Option<String>> = BTreeMap::new();

    loop {
        let mut changed = false;
        for session in sessions {
            let Some(session_id) = non_empty(&session.session_id) else {
                continue;
            };
            if non_empty(&session.started_by_session_id)
                .is_some_and(|parent| owned_sessions.contains(parent))
                && owned_sessions.insert(session_id.to_owned())
            {
                changed = true;
            }
        }
        for request in &unique_requests {
            if owned_request_doc_nodes.contains_key(&request.doc_id) {
                continue;
            }
            let same_node = non_empty(&request.node_did) == Some(scope.node_did.as_str());

            // Physical parent edges take precedence over logical parent IDs: a
            // contradictory physical parent must never be overridden by a
            // same-named logical ID, and physical edges may cross nodes for
            // remote delegation.
            let caused_by_parent = match non_empty(&request.caused_by_parent_request_doc_id) {
                Some(parent_doc) => owned_request_doc_nodes.contains_key(parent_doc),
                None => {
                    same_node
                        && non_empty(&request.caused_by_parent_request_id)
                            .is_some_and(|id| owned_request_ids.contains(id))
                }
            };
            let retry_of_owned = match non_empty(&request.retry_parent_request_doc_id) {
                Some(parent_doc) => owned_request_doc_nodes.contains_key(parent_doc),
                None => {
                    same_node
                        && (non_empty(&request.retry_parent_request)
                            .is_some_and(|id| owned_request_ids.contains(id))
                            || non_empty(&request.retry_root_request)
                                .is_some_and(|id| owned_request_ids.contains(id)))
                }
            };
            let root_or_local_match = same_node
                && (non_empty(&request.request_id)
                    .is_some_and(|id| owned_request_ids.contains(id))
                    || non_empty(&request.session_id)
                        .is_some_and(|id| owned_sessions.contains(id))
                    || non_empty(&request.agent_did).is_some_and(|did| owned_agents.contains(did))
                    || non_empty(&request.runtime_source_request_id)
                        .is_some_and(|id| owned_request_ids.contains(id))
                    || non_empty(&request.caused_by_trigger_id)
                        .is_some_and(|id| owned_triggers.contains(id))
                    || non_empty(&request.caused_by_source_doc_id)
                        .is_some_and(|id| scope.seed_doc_ids.contains(id)));

            if caused_by_parent || retry_of_owned || root_or_local_match {
                owned_request_doc_nodes.insert(request.doc_id.clone(), request.node_did.clone());
                if same_node {
                    if let Some(id) = non_empty(&request.request_id) {
                        owned_request_ids.insert(id.to_owned());
                    }
                    // Adopt a session only for local root/trigger/stage work
                    // (not an existing session merely contacted by a child
                    // message); new child sessions are already expanded via
                    // `AgentSession.started_by_session_id`.
                    if !caused_by_parent {
                        if let Some(session_id) = non_empty(&request.session_id) {
                            owned_sessions.insert(session_id.to_owned());
                        }
                    }
                }
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let kept_requests = unique_requests
        .into_iter()
        .filter(|request| owned_request_doc_nodes.contains_key(&request.doc_id))
        .collect();

    TrialRequestSet {
        requests: kept_requests,
        request_doc_nodes: owned_request_doc_nodes,
        request_ids: owned_request_ids,
        session_ids: owned_sessions,
        agent_dids: owned_agents,
        enabled_agent_dids: BTreeSet::new(),
        existing_agent_docs: 0,
        existing_trigger_docs: 0,
    }
}

#[cfg(test)]
mod tests;
