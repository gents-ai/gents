use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use rapidhash::{RapidHashMap, RapidHashSet};
use serde::Deserialize;

use crate::config_client::{ConfigAccess, ConfigApplyTxn};
use crate::graphql::escape_graphql_string;

const CHILD_COLLECTIONS: [&str; 5] = [
    "AgentMessage",
    "AgentOutputSegment",
    "AgentToolCall",
    "Goal",
    "GoalCreationClaim",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SessionChildCollection {
    AgentMessage,
    AgentOutputSegment,
    AgentToolCall,
    Goal,
    GoalCreationClaim,
}

/// Matches `defradb.rs` `acp::external::drain::MAX_CHANGES_PER_REQUEST` so each
/// recovery write transaction fits within a single Vera `batchCalls` tx.
const MAX_RECOVERY_RELATIONSHIPS_PER_TXN: usize = 16;

impl SessionChildCollection {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AgentMessage => "AgentMessage",
            Self::AgentOutputSegment => "AgentOutputSegment",
            Self::AgentToolCall => "AgentToolCall",
            Self::Goal => "Goal",
            Self::GoalCreationClaim => "GoalCreationClaim",
        }
    }

    fn from_str(name: &str) -> Option<Self> {
        match name {
            "AgentMessage" => Some(Self::AgentMessage),
            "AgentOutputSegment" => Some(Self::AgentOutputSegment),
            "AgentToolCall" => Some(Self::AgentToolCall),
            "Goal" => Some(Self::Goal),
            "GoalCreationClaim" => Some(Self::GoalCreationClaim),
            _ => None,
        }
    }

    const fn relationship_weight(self) -> usize {
        match self {
            Self::Goal | Self::GoalCreationClaim => 2,
            Self::AgentMessage | Self::AgentOutputSegment | Self::AgentToolCall => 1,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SessionChildTarget {
    pub collection: SessionChildCollection,
    pub doc_id: String,
}

impl SessionChildTarget {
    pub fn new(collection: SessionChildCollection, doc_id: impl Into<String>) -> Self {
        Self {
            collection,
            doc_id: doc_id.into(),
        }
    }

    pub fn message(doc_id: impl Into<String>) -> Self {
        Self::new(SessionChildCollection::AgentMessage, doc_id)
    }

    pub fn output_segment(doc_id: impl Into<String>) -> Self {
        Self::new(SessionChildCollection::AgentOutputSegment, doc_id)
    }

    pub fn tool_call(doc_id: impl Into<String>) -> Self {
        Self::new(SessionChildCollection::AgentToolCall, doc_id)
    }

    pub fn goal(doc_id: impl Into<String>) -> Self {
        Self::new(SessionChildCollection::Goal, doc_id)
    }

    pub fn goal_creation_claim(doc_id: impl Into<String>) -> Self {
        Self::new(SessionChildCollection::GoalCreationClaim, doc_id)
    }
}

#[derive(Debug, Deserialize)]
struct Child {
    #[serde(rename = "_docID")]
    doc_id: String,
    session_doc_id: String,
    node_did: String,
    session_id: String,
    requester_did: Option<String>,
    agent_did: String,
    creator_did: String,
    #[serde(default)]
    parent_linked: Option<bool>,
    #[serde(default)]
    request_doc_id: Option<String>,
    #[serde(default)]
    source: Option<gents_protocol::output::OutputSource>,
}

#[derive(Debug, Deserialize)]
struct Session {
    #[serde(rename = "_docID")]
    doc_id: String,
    node_did: String,
    session_id: String,
    requester_did: Option<String>,
    agent_did: String,
}

struct PendingChild {
    collection: &'static str,
    doc_id: String,
    session_doc_id: String,
}

struct Target<'a> {
    collection: &'static str,
    doc_id: &'a str,
    session_doc_id: Option<&'a str>,
}

/// Whether session child creations should inline their `parent` relationship
/// staging and `parent_linked: true` in the creation transaction itself.
/// Returns `false` inside `without_child_relationship_repair` test scopes.
pub fn inline_child_publication_enabled() -> bool {
    #[cfg(any(test, feature = "test-fixtures"))]
    {
        SKIP_CHILD_REPAIR.try_with(|()| ()).is_err()
    }
    #[cfg(not(any(test, feature = "test-fixtures")))]
    {
        true
    }
}

/// Stages the native `parent` relationship for an agent-owned session child
/// document (`AgentMessage`, `AgentOutputSegment`, `AgentToolCall`) just
/// created inside `txn`, matching `Identity.SessionChild.commitAgentChild`.
///
/// Rejects `Goal` and `GoalCreationClaim`, which also require an explicit
/// `working_agent` grant to the session's selected agent (which may differ
/// from a user creator).
pub async fn stage_created_session_child_in_txn(
    txn: &ConfigApplyTxn<'_>,
    collection: SessionChildCollection,
    doc_id: &str,
    session_doc_id: &str,
) -> Result<()> {
    anyhow::ensure!(
        !doc_id.is_empty() && !session_doc_id.is_empty(),
        "inline session child staging requires physical document IDs"
    );
    anyhow::ensure!(
        !matches!(
            collection,
            SessionChildCollection::Goal | SessionChildCollection::GoalCreationClaim
        ),
        "inline session child staging without an explicit working_agent does not support Goal or GoalCreationClaim"
    );
    let _actor = txn
        .actor_did()
        .context("inline session child staging requires an actor")?;
    txn.add_resource_relationship(
        collection.as_str(),
        doc_id,
        "parent",
        "sessions",
        session_doc_id,
    )
    .await?;
    Ok(())
}

/// Stages an inline child relationship when `inline_linked` is `true`, or
/// returns a deferred [`SessionChildTarget`] when `inline_linked` is `false`
/// (e.g., under `without_child_relationship_repair`).
pub async fn stage_inline_session_child_in_txn(
    txn: &ConfigApplyTxn<'_>,
    collection: SessionChildCollection,
    doc_id: &str,
    session_doc_id: &str,
    inline_linked: bool,
) -> Result<Option<SessionChildTarget>> {
    if inline_linked {
        stage_created_session_child_in_txn(txn, collection, doc_id, session_doc_id).await?;
        Ok(None)
    } else {
        Ok(Some(SessionChildTarget::new(collection, doc_id)))
    }
}

/// The child is created before its relationships; each pending grant and its
/// marker commit together, so completed publication cannot restore a revocation.
pub async fn recover_agent_session_child_relationships_with_access(
    access: &ConfigAccess,
    node_did: &str,
    agent: &identity::Did,
) -> Result<usize> {
    recover_agent_children(access, node_did, agent, None).await
}

/// Publishes the parent relationships of the caller's known `targets` in one
/// write transaction, reading only those document IDs and deduplicated
/// `AgentSession` parents.
pub async fn publish_session_children_with_access(
    access: &ConfigAccess,
    node_did: &str,
    agent: &identity::Did,
    session_id: &str,
    targets: &[SessionChildTarget],
) -> Result<usize> {
    #[cfg(any(test, feature = "test-fixtures"))]
    if SKIP_CHILD_REPAIR.try_with(|()| ()).is_ok() {
        return Ok(0);
    }
    anyhow::ensure!(
        access.actor_did().as_deref() == Some(agent.as_str()),
        "child repair actor differs from access actor"
    );
    let mut seen = RapidHashSet::default();
    let mut by_collection: BTreeMap<SessionChildCollection, Vec<String>> = BTreeMap::new();
    for target in targets {
        anyhow::ensure!(
            !target.doc_id.is_empty(),
            "session child publication target is missing its document ID"
        );
        if seen.insert((target.collection, target.doc_id.clone())) {
            by_collection
                .entry(target.collection)
                .or_default()
                .push(target.doc_id.clone());
        }
    }
    if by_collection.is_empty() {
        return Ok(0);
    }
    access
        .transact_write("session.publish_child_relationships", |txn| {
            let by_collection = &by_collection;
            Box::pin(async move {
                publish_targets_in_txn(txn, node_did, agent, Some(session_id), by_collection, None)
                    .await
            })
        })
        .await
}

async fn publish_targets_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    agent: &identity::Did,
    session_id: Option<&str>,
    by_collection: &BTreeMap<SessionChildCollection, Vec<String>>,
    expected_sessions: Option<&RapidHashMap<(SessionChildCollection, String), String>>,
) -> Result<usize> {
    let mut candidates = Vec::new();
    for (&collection, doc_ids) in by_collection {
        let collection_name = collection.as_str();
        let fields = if collection == SessionChildCollection::AgentOutputSegment {
            "_docID session_doc_id node_did session_id requester_did agent_did creator_did parent_linked request_doc_id source"
        } else {
            "_docID session_doc_id node_did session_id requester_did agent_did creator_did parent_linked"
        };
        for chunk in doc_ids.chunks(64) {
            let escaped = chunk
                .iter()
                .map(|id| format!(r#""{}""#, escape_graphql_string(id)))
                .collect::<Vec<_>>()
                .join(", ");
            let response = txn
                .execute(&format!(
                    "{{ {collection_name}(docIDs: [{escaped}]) {{ {fields} }} }}"
                ))
                .await?;
            let rows = response
                .get("data")
                .and_then(|data| data.get(collection_name))
                .and_then(serde_json::Value::as_array)
                .with_context(|| {
                    format!("{collection_name} targeted publication omitted its rows")
                })?;
            let mut decoded = Vec::new();
            for row in rows {
                match serde_json::from_value::<Child>(row.clone()) {
                    Ok(child)
                        if child.parent_linked == Some(false)
                            && child.node_did == node_did
                            && child.agent_did == agent.as_str()
                            && child.creator_did == agent.as_str()
                            && session_id.is_none_or(|expected| child.session_id == expected)
                            && expected_sessions.is_none_or(|map| {
                                map.get(&(collection, child.doc_id.clone()))
                                    .is_none_or(|expected| expected == &child.session_doc_id)
                            }) =>
                    {
                        decoded.push(child);
                    }
                    Ok(_) => {}
                    Err(error) => {
                        tracing::warn!(
                            collection = collection_name,
                            %error,
                            "invalid session child publication metadata"
                        );
                    }
                }
            }
            if decoded.is_empty() {
                continue;
            }
            let ids = decoded
                .iter()
                .map(|child| child.doc_id.clone())
                .collect::<Vec<_>>();
            let owners = txn.document_owners(collection_name, &ids).await?;
            anyhow::ensure!(
                owners.len() == decoded.len(),
                "child ownership observation is incomplete"
            );
            let mut owner_by_id = RapidHashMap::default();
            for owner in owners {
                anyhow::ensure!(
                    owner_by_id.insert(owner.doc_id.clone(), owner).is_none(),
                    "duplicate child ownership observation"
                );
            }
            for child in decoded {
                let Some(owner) = owner_by_id.get(&child.doc_id) else {
                    continue;
                };
                if owner.visible
                    && owner
                        .owner
                        .as_ref()
                        .is_some_and(|did| did.as_str() == agent.as_str())
                {
                    candidates.push((collection, child));
                }
            }
        }
    }
    if candidates.is_empty() {
        return Ok(0);
    }
    let session_doc_ids = candidates
        .iter()
        .map(|(_, child)| child.session_doc_id.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let mut sessions: RapidHashMap<String, Session> = RapidHashMap::default();
    for chunk in session_doc_ids.chunks(64) {
        let escaped = chunk
            .iter()
            .map(|id| format!(r#""{}""#, escape_graphql_string(id)))
            .collect::<Vec<_>>()
            .join(", ");
        let response = txn
            .execute(&format!(
                "{{ AgentSession(docIDs: [{escaped}]) {{ _docID node_did session_id requester_did agent_did }} }}"
            ))
            .await?;
        let parents = response["data"]["AgentSession"]
            .as_array()
            .context("child parent query omitted rows")?;
        for row in parents {
            let session: Session = serde_json::from_value(row.clone())?;
            sessions.insert(session.doc_id.clone(), session);
        }
    }
    let mut published = 0usize;
    for (collection, child) in candidates {
        let Some(session) = sessions.get(&child.session_doc_id) else {
            continue;
        };
        if session.doc_id != child.session_doc_id
            || session.node_did != child.node_did
            || session.session_id != child.session_id
            || session.agent_did != child.agent_did
        {
            continue;
        }
        if !child_binding_matches(txn, collection.as_str(), &child, session, agent.as_str()).await {
            continue;
        }
        publish_validated_child(
            txn,
            collection.as_str(),
            &child.doc_id,
            &child.session_doc_id,
            agent,
        )
        .await?;
        published += 1;
    }
    Ok(published)
}

#[cfg(any(test, feature = "test-fixtures"))]
nuclei::task_local! {
    static SKIP_CHILD_REPAIR: ();
}

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn without_child_relationship_repair<F>(future: F) -> F::Output
where
    F: std::future::Future,
{
    SKIP_CHILD_REPAIR.scope((), future).await
}

async fn recover_agent_children(
    access: &ConfigAccess,
    node_did: &str,
    agent: &identity::Did,
    session_id: Option<&str>,
) -> Result<usize> {
    #[cfg(any(test, feature = "test-fixtures"))]
    if SKIP_CHILD_REPAIR.try_with(|()| ()).is_ok() {
        return Ok(0);
    }
    anyhow::ensure!(
        access.actor_did().as_deref() == Some(agent.as_str()),
        "child repair actor differs from access actor"
    );
    let expected_agent = agent.to_string();
    let node_did = node_did.to_owned();
    let session_id = session_id.map(str::to_owned);
    let pending = access
        .transact_readonly("session.recover_child_relationships", |txn| {
            let expected_agent = expected_agent.clone();
            let node_did = node_did.clone();
            let session_id = session_id.clone();
            Box::pin(async move {
                load_pending(txn, &node_did, &expected_agent, session_id.as_deref(), None).await
            })
        })
        .await?;
    // Pack pending children into write transactions sized to fit within a
    // single Vera `batchCalls` tx (`MAX_RECOVERY_RELATIONSHIPS_PER_TXN`), so
    // recovery takes `ceil(N / 16)` Vera commits instead of `N`.
    let mut batches: Vec<Vec<PendingChild>> = Vec::new();
    let mut current_batch: Vec<PendingChild> = Vec::new();
    let mut current_weight = 0usize;
    for child in pending {
        let weight = SessionChildCollection::from_str(child.collection)
            .map_or(1, SessionChildCollection::relationship_weight);
        if !current_batch.is_empty() && current_weight + weight > MAX_RECOVERY_RELATIONSHIPS_PER_TXN
        {
            batches.push(std::mem::take(&mut current_batch));
            current_weight = 0;
        }
        current_weight += weight;
        current_batch.push(child);
    }
    if !current_batch.is_empty() {
        batches.push(current_batch);
    }

    let mut repaired = 0;
    for batch in batches {
        if batch.len() == 1 {
            let child = &batch[0];
            let target = Target {
                collection: child.collection,
                doc_id: &child.doc_id,
                session_doc_id: Some(&child.session_doc_id),
            };
            let published =
                publish_child(access, &node_did, agent, session_id.as_deref(), &target).await?;
            repaired += usize::from(published);
            continue;
        }
        let mut by_collection: BTreeMap<SessionChildCollection, Vec<String>> = BTreeMap::new();
        let mut expected_sessions: RapidHashMap<(SessionChildCollection, String), String> =
            RapidHashMap::default();
        for child in &batch {
            let Some(collection) = SessionChildCollection::from_str(child.collection) else {
                continue;
            };
            by_collection
                .entry(collection)
                .or_default()
                .push(child.doc_id.clone());
            expected_sessions.insert(
                (collection, child.doc_id.clone()),
                child.session_doc_id.clone(),
            );
        }
        let batch_result = access
            .transact_write("session.publish_child_relationships", |txn| {
                let by_collection = &by_collection;
                let expected_sessions = &expected_sessions;
                let node_did = &node_did;
                let session_id = session_id.as_deref();
                Box::pin(async move {
                    publish_targets_in_txn(
                        txn,
                        node_did,
                        agent,
                        session_id,
                        by_collection,
                        Some(expected_sessions),
                    )
                    .await
                })
            })
            .await;
        match batch_result {
            Ok(published) => repaired += published,
            Err(error) => {
                tracing::warn!(
                    count = batch.len(),
                    %error,
                    "batched session child recovery failed; retrying individually"
                );
                for child in &batch {
                    let target = Target {
                        collection: child.collection,
                        doc_id: &child.doc_id,
                        session_doc_id: Some(&child.session_doc_id),
                    };
                    let published =
                        publish_child(access, &node_did, agent, session_id.as_deref(), &target)
                            .await?;
                    repaired += usize::from(published);
                }
            }
        }
    }

    Ok(repaired)
}

async fn publish_validated_child(
    txn: &ConfigApplyTxn<'_>,
    collection: &str,
    doc_id: &str,
    session_doc_id: &str,
    agent: &identity::Did,
) -> Result<()> {
    txn.add_resource_relationship(collection, doc_id, "parent", "sessions", session_doc_id)
        .await?;
    if matches!(collection, "Goal" | "GoalCreationClaim") {
        txn.add_actor_relationship(collection, doc_id, "working_agent", agent)
            .await?;
    }
    let doc = escape_graphql_string(doc_id);
    let creator = escape_graphql_string(agent.as_str());
    let session = escape_graphql_string(session_doc_id);
    let response = txn.execute(&format!(
        r#"mutation {{ update_{collection}(docID: "{doc}", filter: {{ creator_did: {{ _eq: "{creator}" }}, session_doc_id: {{ _eq: "{session}" }}, parent_linked: {{ _eq: false }} }}, input: {{ parent_linked: true }}) {{ _docID }} }}"#
    )).await?;
    let updated = crate::graphql::mutation_documents(&response, &format!("update_{collection}"))?
        .context("child relationship marker omitted mutation result")?;
    anyhow::ensure!(
        updated.len() == 1 && updated[0]["_docID"].as_str() == Some(doc_id),
        "child relationship marker lost its owner-bound compare-and-set"
    );
    Ok(())
}

async fn child_binding_matches(
    txn: &ConfigApplyTxn<'_>,
    collection: &str,
    child: &Child,
    session: &Session,
    agent: &str,
) -> bool {
    let auxiliary = match (&child.source, collection) {
        (
            Some(gents_protocol::output::OutputSource::ProviderTurn { scope, .. }),
            "AgentOutputSegment",
        ) => scope.kind.request_purpose().is_auxiliary(),
        (None, "AgentOutputSegment") => return false,
        _ => false,
    };
    if auxiliary {
        let (Some(request_doc), Some(source)) = (&child.request_doc_id, &child.source) else {
            return false;
        };
        let binding = super::session_child_binding_for_request_in_txn(
            txn,
            &child.node_did,
            &child.session_id,
            child.requester_did.as_deref(),
            request_doc,
            super::SessionChildSource::Output(source),
        )
        .await;
        matches!(binding, Ok((ref physical, ref selected)) if physical == &child.session_doc_id && selected == agent)
    } else {
        session.requester_did == child.requester_did
    }
}

async fn publish_child(
    access: &ConfigAccess,
    node_did: &str,
    agent: &identity::Did,
    session_id: Option<&str>,
    target: &Target<'_>,
) -> Result<bool> {
    access
        .transact_write("session.publish_child_relationships", |txn| {
            Box::pin(async move {
                let current =
                    load_pending(txn, node_did, agent.as_str(), session_id, Some(target)).await?;
                let [child] = current.as_slice() else {
                    anyhow::ensure!(current.is_empty(), "ambiguous child relationship recovery");
                    return Ok::<bool, anyhow::Error>(false);
                };
                publish_validated_child(
                    txn,
                    child.collection,
                    &child.doc_id,
                    &child.session_doc_id,
                    agent,
                )
                .await?;
                Ok(true)
            })
        })
        .await
}

/// The pending children of `collection` matching `filter`, a page of 64 at a
/// time in `_docID` order by plain queries that leave out the rows already
/// read (`_docID _nin`). External premise: a cursor query skips the planner's
/// index estimates (its seek key is bound to one index) and takes the first
/// declared index, `node_did`, which every document on the node shares, so it
/// walks the whole collection; a plain query is estimated and takes the
/// selective index. `_docID` filters take equality and membership only.
async fn keyset_rows(
    txn: &ConfigApplyTxn<'_>,
    collection: &str,
    fields: &str,
    filter: &str,
) -> Result<Vec<serde_json::Value>> {
    const PAGE: usize = 64;
    let mut rows: Vec<serde_json::Value> = Vec::new();
    loop {
        let read = rows
            .iter()
            .filter_map(|row| row.get("_docID").and_then(serde_json::Value::as_str))
            .map(|id| format!(r#""{}""#, escape_graphql_string(id)))
            .collect::<Vec<_>>();
        let seek = if read.is_empty() {
            String::new()
        } else {
            format!(r#", _docID: {{ _nin: [{}] }}"#, read.join(", "))
        };
        let response = txn
            .execute(&format!(
                r#"{{ {collection}(filter: {{ {filter}{seek} }}, order: [{{ _docID: ASC }}], limit: {limit}) {{ {fields} }} }}"#,
                limit = PAGE + 1
            ))
            .await?;
        let mut page = response
            .get("data")
            .and_then(|data| data.get(collection))
            .and_then(serde_json::Value::as_array)
            .cloned()
            .with_context(|| format!("{collection} recovery page omitted its rows"))?;
        let more = page.len() > PAGE;
        page.truncate(PAGE);
        let advanced = page
            .last()
            .and_then(|row| row.get("_docID"))
            .is_some_and(serde_json::Value::is_string);
        rows.extend(page);
        if !more || !advanced {
            return Ok(rows);
        }
    }
}

async fn load_pending(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    agent: &str,
    session_id: Option<&str>,
    only_child: Option<&Target<'_>>,
) -> Result<Vec<PendingChild>> {
    // Filter on `parent_linked: false` alone (plus optional `session_id`) so
    // the query planner uses the selective `parent_linked` index instead of
    // scanning every row on `node_did` or `creator_did`; exact scope and
    // ownership are verified on every returned row below.
    let mut filter = String::from("parent_linked: { _eq: false }");
    if let Some(session_id) = session_id {
        filter.push_str(&format!(
            r#", session_id: {{ _eq: "{}" }}"#,
            escape_graphql_string(session_id)
        ));
    }
    let mut pending = Vec::new();
    let mut session_cache: RapidHashMap<String, Option<Session>> = RapidHashMap::default();
    for collection in CHILD_COLLECTIONS {
        if only_child.is_some_and(|child| child.collection != collection) {
            continue;
        }
        let fields = if collection == "AgentOutputSegment" {
            "_docID session_doc_id node_did session_id requester_did agent_did creator_did parent_linked request_doc_id source"
        } else {
            "_docID session_doc_id node_did session_id requester_did agent_did creator_did parent_linked"
        };
        let rows = if let Some(child) = only_child {
            let response = txn
                .execute(&format!(
                    r#"{{ {collection}(docIDs: ["{}"]) {{ {fields} }} }}"#,
                    escape_graphql_string(child.doc_id)
                ))
                .await?;
            response
                .get("data")
                .and_then(|data| data.get(collection))
                .and_then(serde_json::Value::as_array)
                .cloned()
                .with_context(|| format!("{collection} targeted recovery omitted its rows"))?
        } else {
            keyset_rows(txn, collection, fields, &filter).await?
        };
        for chunk in rows.chunks(64) {
            let children = chunk.iter().filter_map(|row| match serde_json::from_value::<Child>(row.clone()) {
                Ok(child)
                    if child.parent_linked == Some(false)
                        && child.creator_did == agent
                        && child.agent_did == agent
                        && child.node_did == node_did
                        && session_id.is_none_or(|expected| child.session_id == expected) =>
                {
                    Some(child)
                }
                Ok(_) => None,
                Err(error) => {
                    tracing::warn!(collection, %error, "invalid session child recovery metadata");
                    None
                }
            }).collect::<Vec<_>>();
            if children.is_empty() {
                continue;
            }
            let ids = children
                .iter()
                .map(|row| row.doc_id.clone())
                .collect::<Vec<_>>();
            let owners = txn.document_owners(collection, &ids).await?;
            anyhow::ensure!(
                owners.len() == children.len(),
                "child ownership observation is incomplete"
            );
            let mut owner_by_id = BTreeMap::new();
            for owner in owners {
                anyhow::ensure!(
                    owner_by_id.insert(owner.doc_id.clone(), owner).is_none(),
                    "duplicate child ownership observation"
                );
            }
            for child in children {
                let Some(owner) = owner_by_id.get(&child.doc_id) else {
                    continue;
                };
                if !owner.visible
                    || owner.owner.as_ref().is_none_or(|did| did.as_str() != agent)
                    || child.creator_did != agent
                    || child.agent_did != agent
                    || child.node_did != node_did
                {
                    continue;
                }
                if !session_cache.contains_key(&child.session_doc_id) {
                    let parent = escape_graphql_string(&child.session_doc_id);
                    let response = txn.execute(&format!(r#"{{ AgentSession(filter: {{ _docID: {{ _eq: "{parent}" }} }}, limit: 2) {{ _docID node_did session_id requester_did agent_did }} }}"#)).await?;
                    let parents = response["data"]["AgentSession"]
                        .as_array()
                        .context("child parent query omitted rows")?;
                    let loaded = if parents.len() == 1 {
                        Some(serde_json::from_value::<Session>(parents[0].clone())?)
                    } else {
                        None
                    };
                    session_cache.insert(child.session_doc_id.clone(), loaded);
                }
                let Some(session) = session_cache
                    .get(&child.session_doc_id)
                    .and_then(Option::as_ref)
                else {
                    continue;
                };
                if only_child
                    .and_then(|expected| expected.session_doc_id)
                    .is_some_and(|expected| expected != child.session_doc_id)
                    || session.doc_id != child.session_doc_id
                    || session.node_did != child.node_did
                    || session.session_id != child.session_id
                    || session.agent_did != child.agent_did
                {
                    continue;
                }
                if !child_binding_matches(txn, collection, &child, session, agent).await {
                    continue;
                }
                pending.push(PendingChild {
                    collection,
                    doc_id: child.doc_id,
                    session_doc_id: child.session_doc_id,
                });
            }
        }
    }
    Ok(pending)
}

#[cfg(test)]
mod tests;
