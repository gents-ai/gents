use std::collections::BTreeSet;
use std::sync::Arc;

use gents_protocol::goal_control::{
    GoalRevision, ObservedGoal, SessionGoalObservation, SESSION_GOAL_CONTROL_VERSION,
};
use rapidhash::{HashMapExt, RapidHashMap, RapidHashSet};

use super::*;
#[cfg(test)]
mod contract_tests;
#[cfg(test)]
mod input_binding_conformance;
use gents_protocol::session::SessionOwnerRow;
use gents_store::config_client::agent_session::AgentSessionRowRead;
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn};
use gents_store::identity::NodeIdentity;

pub const SOURCES: [&str; 3] = ["Goal", "AgentSession", "GoalObservation"];

const CHANGED_LOOKUP_CHUNK: usize = 64;

struct SessionScope<'a> {
    doc_id: &'a str,
    node_did: &'a str,
    agent_did: &'a str,
    session_id: &'a str,
    requester_did: Option<&'a str>,
}

impl<'a> SessionScope<'a> {
    fn from_owner(session: &'a SessionOwnerRow) -> Self {
        Self {
            doc_id: &session.doc_id,
            node_did: &session.session.node_did,
            agent_did: &session.session.agent_did,
            session_id: &session.session.session_id,
            requester_did: session.session.requester_did.as_deref(),
        }
    }
}

#[derive(Deserialize)]
struct SweepSessionRow {
    #[serde(rename = "_docID")]
    doc_id: Option<String>,
    node_did: Option<String>,
    agent_did: Option<String>,
    session_id: Option<String>,
    requester_did: Option<String>,
}

#[derive(Deserialize)]
struct SweepGoalRow {
    #[serde(rename = "_filed_underID")]
    session_doc_id: Option<String>,
    #[serde(flatten)]
    goal: GoalDocument,
}

async fn session_observation_is_current_in_txn(
    txn: &ConfigApplyTxn<'_>,
    verifier: &dyn NodeIdentity,
    scope: &SessionScope<'_>,
    canonical_goal: Option<&GoalDocument>,
    rows: &[ObservationRow],
) -> Result<bool> {
    let [row] = rows else {
        return Ok(false);
    };
    if row.requester_did.as_deref() != scope.requester_did {
        return Ok(false);
    }
    let Some(previous) = verified_scope(verifier, scope, row).await? else {
        return Ok(false);
    };
    match (previous.goal.as_ref(), canonical_goal) {
        (None, None) => Ok(true),
        (Some(_), None) | (None, Some(_)) => Ok(false),
        (Some(prev), Some(goal)) => {
            if prev.revision.document != goal.doc_id
                || prev.assignment_root_request_doc_id != goal.assignment_root_request_doc_id
            {
                return Ok(false);
            }
            let Some(commit) = gents_store::graphql::newest_document_composite_commit_in_txn(
                txn,
                &goal.doc_id,
                "goal.observation_check",
            )
            .await?
            else {
                return Ok(false);
            };
            Ok(prev.revision.composite == commit.cid)
        }
    }
}

async fn resolve_changed_for_agent(
    access: &ConfigAccess,
    owner_did: &str,
    agent_did: &str,
    unresolved: &mut RapidHashSet<(&'static str, String)>,
) -> Result<(BTreeSet<String>, bool)> {
    let mut by_collection: [(&'static str, Vec<String>); 3] = [
        ("Goal", Vec::new()),
        ("AgentSession", Vec::new()),
        ("GoalObservation", Vec::new()),
    ];
    for (collection, doc_id) in unresolved.iter() {
        if let Some((_, bucket)) = by_collection
            .iter_mut()
            .find(|(name, _)| name == collection)
        {
            bucket.push(doc_id.clone());
        }
    }
    let owner = escape_graphql_string(owner_did);
    let agent = escape_graphql_string(agent_did);
    let (resolved_docs, sessions, needs_full) = access
        .transact_readonly("goal.observation_sources", |txn| {
            let by_collection = &by_collection;
            let owner = &owner;
            let agent = &agent;
            Box::pin(async move {
                let mut resolved_docs = Vec::new();
                let mut sessions = BTreeSet::new();
                let mut needs_full = false;
                for (collection, doc_ids) in by_collection {
                    if doc_ids.is_empty() {
                        continue;
                    }
                    for chunk in doc_ids.chunks(CHANGED_LOOKUP_CHUNK) {
                        let ids = chunk
                            .iter()
                            .map(|id| format!("\"{}\"", escape_graphql_string(id)))
                            .collect::<Vec<_>>()
                            .join(", ");
                        let response = txn
                            .execute(&format!(
                                r#"{{ {collection}(filter: {{ _docID: {{ _in: [{ids}] }}, node_did: {{ _eq: "{owner}" }}, agent_did: {{ _eq: "{agent}" }} }}) {{ _docID session_id }} }}"#
                            ))
                            .await?;
                        let rows = response["data"][*collection]
                            .as_array()
                            .context("goal observation source omitted rows")?;
                        for row in rows {
                            if let Some(doc_id) = row["_docID"].as_str() {
                                resolved_docs.push((*collection, doc_id.to_owned()));
                            }
                            if let Some(session) = row["session_id"]
                                .as_str()
                                .filter(|session| !session.trim().is_empty())
                            {
                                sessions.insert(session.to_owned());
                            } else {
                                needs_full = true;
                            }
                        }
                    }
                }
                Ok::<_, anyhow::Error>((resolved_docs, sessions, needs_full))
            })
        })
        .await?;
    for entry in resolved_docs {
        unresolved.remove(&entry);
    }
    Ok((sessions, needs_full))
}

async fn plan_full_agent_scopes_in_txn(
    txn: &ConfigApplyTxn<'_>,
    identity: &dyn NodeIdentity,
    agent_did: &str,
) -> Result<Vec<(String, Option<String>)>> {
    use gents_protocol::document_query::{
        fields::{
            agent_session as session_fields, goal as goal_fields, goal_observation as obs_fields,
        },
        Filter, Query, Selection,
    };
    let sessions_query = Query::select(
        Selection::doc_id()
            .field(session_fields::NODE_DID)
            .field(session_fields::AGENT_DID)
            .field(session_fields::SESSION_ID)
            .field(session_fields::REQUESTER_DID),
    )
    .filter(
        Filter::eq(session_fields::NODE_DID, identity.did())
            .and(Filter::eq(session_fields::AGENT_DID, agent_did)),
    )
    .render();
    let sessions_response = txn.run(&sessions_query).await?;
    let session_rows: Vec<SweepSessionRow> = serde_json::from_value(
        sessions_response
            .pointer("/data/AgentSession")
            .cloned()
            .context("goal session sweep omitted rows")?,
    )
    .context("decoding goal session sweep rows")?;
    if session_rows.is_empty() {
        return Ok(Vec::new());
    }

    let goals_query =
        Query::select(Selection::owned(GOAL_FIELDS).field(goal_fields::FILED_UNDER_ID))
            .filter(
                Filter::eq(goal_fields::NODE_DID, identity.did())
                    .and(Filter::eq(goal_fields::AGENT_DID, agent_did)),
            )
            .render();
    let goals_response = txn.run(&goals_query).await?;
    let goal_rows: Vec<SweepGoalRow> = serde_json::from_value(
        goals_response
            .pointer("/data/Goal")
            .cloned()
            .context("goal sweep omitted rows")?,
    )
    .context("decoding goal sweep rows")?;
    let mut goals_by_session_doc: RapidHashMap<String, Vec<GoalDocument>> = RapidHashMap::new();
    for row in goal_rows {
        if let Some(session_doc_id) = row.session_doc_id {
            goals_by_session_doc
                .entry(session_doc_id)
                .or_default()
                .push(row.goal);
        }
    }
    for goals in goals_by_session_doc.values_mut() {
        sort_goals_canonical(goals);
    }

    let obs_query = Query::select(
        Selection::doc_id()
            .field(obs_fields::NODE_DID)
            .field(obs_fields::SESSION_ID)
            .field(obs_fields::FILED_UNDER_ID)
            .field(obs_fields::REQUESTER_DID)
            .field(obs_fields::OBSERVATION_JSON),
    )
    .filter(
        Filter::eq(obs_fields::NODE_DID, identity.did())
            .and(Filter::eq(obs_fields::AGENT_DID, agent_did)),
    )
    .render();
    let obs_response = txn.run(&obs_query).await?;
    let obs_rows: Vec<ObservationRow> = serde_json::from_value(
        obs_response
            .pointer("/data/GoalObservation")
            .cloned()
            .context("goal observation sweep omitted rows")?,
    )
    .context("decoding goal observation sweep rows")?;
    let mut obs_by_session_doc: RapidHashMap<String, Vec<ObservationRow>> = RapidHashMap::new();
    for row in obs_rows {
        obs_by_session_doc
            .entry(row.session_doc_id.clone())
            .or_default()
            .push(row);
    }

    let mut scopes = Vec::new();
    for row in session_rows {
        let Some(session_id) = row
            .session_id
            .as_deref()
            .filter(|session| !session.trim().is_empty())
        else {
            continue;
        };
        let (Some(doc_id), Some(node_did), Some(row_agent_did)) = (
            row.doc_id.as_deref(),
            row.node_did.as_deref(),
            row.agent_did.as_deref(),
        ) else {
            scopes.push((session_id.to_owned(), row.requester_did));
            continue;
        };
        let scope = SessionScope {
            doc_id,
            node_did,
            agent_did: row_agent_did,
            session_id,
            requester_did: row.requester_did.as_deref(),
        };
        let canonical_goal = goals_by_session_doc
            .get(doc_id)
            .and_then(|goals| goals.first());
        let observations = obs_by_session_doc
            .get(doc_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if !session_observation_is_current_in_txn(
            txn,
            identity,
            &scope,
            canonical_goal,
            observations,
        )
        .await?
        {
            scopes.push((session_id.to_owned(), row.requester_did));
        }
    }
    Ok(scopes)
}

async fn plan_scoped_agent_sessions_in_txn(
    txn: &ConfigApplyTxn<'_>,
    identity: &dyn NodeIdentity,
    agent_did: &str,
    sessions: &BTreeSet<String>,
) -> Result<Vec<(String, Option<String>)>> {
    let mut scopes = Vec::new();
    for session_id in sessions {
        let Some(session) =
            gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
                txn,
                identity.did(),
                session_id,
            )
            .await?
        else {
            continue;
        };
        if session.session.agent_did != agent_did {
            continue;
        }
        let Ok(rows) = rows_in_txn(txn, &session).await else {
            scopes.push((session.session.session_id, session.session.requester_did));
            continue;
        };
        let canonical_goal =
            load_canonical_goal_in_txn(txn, identity.did(), &session.session.session_id).await?;
        let scope = SessionScope::from_owner(&session);
        if !session_observation_is_current_in_txn(
            txn,
            identity,
            &scope,
            canonical_goal.as_ref(),
            &rows,
        )
        .await?
        {
            scopes.push((session.session.session_id, session.session.requester_did));
        }
    }
    Ok(scopes)
}

#[cfg(feature = "embedded-node")]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReconciledGoalSessions {
    pub unresolved_sessions: Vec<String>,
}

#[cfg(feature = "embedded-node")]
pub async fn reconcile_goal_observations_with_identities(
    node: &Arc<EmbeddedNode>,
    identity: &Arc<dyn NodeIdentity>,
    agent_identities: &[Arc<dyn NodeIdentity>],
    full: bool,
    changed: &[(&'static str, String)],
    retry_sessions: &[String],
) -> Result<ReconciledGoalSessions> {
    anyhow::ensure!(
        node.node_identity_did() == Some(identity.did()),
        "goal observation runtime identity differs from node"
    );
    for (collection, _) in changed {
        anyhow::ensure!(
            SOURCES.contains(collection),
            "unknown goal observation source"
        );
    }
    let mut accesses = Vec::with_capacity(agent_identities.len());
    for agent in agent_identities {
        accesses.push(ConfigAccess::local_managed_agent(
            node.clone(),
            identity::Did::new(agent.did())?,
            agent.as_ref(),
        )?);
    }

    let mut agent_full = vec![full; agent_identities.len()];
    let mut agent_sessions: Vec<BTreeSet<String>> = (0..agent_identities.len())
        .map(|_| BTreeSet::new())
        .collect();
    if !full {
        for sessions in &mut agent_sessions {
            sessions.extend(retry_sessions.iter().cloned());
        }
    }

    if !full && !changed.is_empty() {
        let mut unresolved: RapidHashSet<(&'static str, String)> =
            changed.iter().cloned().collect();
        for (idx, (agent, access)) in agent_identities.iter().zip(&accesses).enumerate() {
            if unresolved.is_empty() {
                break;
            }
            let (sessions, needs_full) =
                resolve_changed_for_agent(access, identity.did(), agent.did(), &mut unresolved)
                    .await?;
            agent_sessions[idx].extend(sessions);
            if needs_full {
                agent_full[idx] = true;
            }
        }
        // Only a deleted or unresolvable Goal/GoalObservation can invalidate an
        // existing session's projection across agents; an AgentSession doc owned
        // by another agent or already removed needs no full sweep.
        if unresolved
            .iter()
            .any(|(collection, _)| *collection != "AgentSession")
        {
            agent_full.fill(true);
        }
    }

    let mut unresolved_sessions: BTreeSet<String> = BTreeSet::new();
    for (idx, (agent, access)) in agent_identities.iter().zip(&accesses).enumerate() {
        let run_full = agent_full[idx];
        let sessions = &agent_sessions[idx];
        if !run_full && sessions.is_empty() {
            continue;
        }
        let mut scopes = access
            .transact_readonly("goal.observation_plan", |txn| {
                Box::pin(async move {
                    if run_full {
                        plan_full_agent_scopes_in_txn(txn, identity.as_ref(), agent.did()).await
                    } else {
                        plan_scoped_agent_sessions_in_txn(
                            txn,
                            identity.as_ref(),
                            agent.did(),
                            sessions,
                        )
                        .await
                    }
                })
            })
            .await?;
        scopes.sort();
        scopes.dedup();
        for (session, requester) in scopes {
            if let Err(error) =
                project_session_goal(node, identity, agent, &session, requester.as_deref()).await
            {
                unresolved_sessions.insert(session.clone());
                tracing::warn!(session_id = session, agent_did = agent.did(), %error, "session goal observation could not be projected");
            }
        }
    }
    Ok(ReconciledGoalSessions {
        unresolved_sessions: unresolved_sessions.into_iter().collect(),
    })
}

#[derive(Deserialize)]
struct ObservationRow {
    #[serde(rename = "_docID")]
    doc_id: String,
    node_did: String,
    session_id: String,
    #[serde(rename = "_filed_underID")]
    session_doc_id: String,
    requester_did: Option<String>,
    observation_json: Option<String>,
}

async fn rows_in_txn(
    txn: &ConfigApplyTxn<'_>,
    session: &SessionOwnerRow,
) -> Result<Vec<ObservationRow>> {
    use gents_protocol::document_query::{
        fields::goal_observation as fields, Filter, Query, Selection,
    };
    let rendered = Query::select(
        Selection::doc_id()
            .field(fields::NODE_DID)
            .field(fields::SESSION_ID)
            .field(fields::FILED_UNDER_ID)
            .field(fields::REQUESTER_DID)
            .field(fields::OBSERVATION_JSON),
    )
    .filter(
        Filter::eq(fields::NODE_DID, &session.session.node_did)
            .and(Filter::eq(fields::SESSION_ID, &session.session.session_id))
            .and(Filter::eq(fields::FILED_UNDER_ID, &session.doc_id)),
    )
    .render();
    let response = txn.run(&rendered).await?;
    decode_observation_rows(&response, session)
}

/// Decodes the projection query's response for `session`'s physical document.
/// As for the session row, a response without the row list fails the read.
fn decode_observation_rows(
    response: &serde_json::Value,
    session: &SessionOwnerRow,
) -> Result<Vec<ObservationRow>> {
    let rows: Vec<ObservationRow> = serde_json::from_value(
        response
            .pointer("/data/GoalObservation")
            .cloned()
            .context("goal observation query omitted rows")?,
    )?;
    let rows = rows
        .into_iter()
        .filter(|row| row.session_doc_id == session.doc_id)
        .collect::<Vec<_>>();
    anyhow::ensure!(
        rows.len() <= 1,
        "goal observation has conflicting physical documents"
    );
    Ok(rows)
}

/// Lean `SessionObservation.ProjectionRead` for a present session's rows.
async fn classify_projection(
    verifier: &dyn NodeIdentity,
    session: &SessionOwnerRow,
    rows: &[ObservationRow],
) -> Result<SessionGoalProjectionRead> {
    Ok(match rows.first() {
        Some(row) => match verified(verifier, session, row).await? {
            Some(observation) => SessionGoalProjectionRead::Verified(Box::new(observation)),
            None => SessionGoalProjectionRead::Unverified,
        },
        None => SessionGoalProjectionRead::Missing,
    })
}

async fn verified(
    identity: &dyn NodeIdentity,
    session: &SessionOwnerRow,
    row: &ObservationRow,
) -> Result<Option<SessionGoalObservation>> {
    verified_scope(identity, &SessionScope::from_owner(session), row).await
}

async fn verified_scope(
    identity: &dyn NodeIdentity,
    scope: &SessionScope<'_>,
    row: &ObservationRow,
) -> Result<Option<SessionGoalObservation>> {
    if row.node_did != scope.node_did
        || row.session_id != scope.session_id
        || row.session_doc_id != scope.doc_id
        || row.requester_did.as_deref() != scope.requester_did
    {
        return Ok(None);
    }
    let Some(observation) = row
        .observation_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<SessionGoalObservation>(raw).ok())
    else {
        return Ok(None);
    };
    if observation
        .validate_scope(
            scope.node_did,
            scope.agent_did,
            scope.session_id,
            scope.doc_id,
            scope.requester_did,
        )
        .is_err()
    {
        return Ok(None);
    }
    if !identity
        .verify(
            scope.agent_did,
            &observation.signing_payload()?,
            &observation.signature,
        )
        .await
        .unwrap_or(false)
    {
        return Ok(None);
    }
    Ok(Some(observation))
}

/// Collapses [`SessionGoalObservationState`] to the verified envelope for
/// `requester_did`, for callers that act only on one. Client views and sends
/// use the three-state read: `None` here does not mean the session has no Goal.
pub async fn load_session_goal_observation(
    access: &ConfigAccess,
    verifier: &dyn NodeIdentity,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<Option<SessionGoalObservation>> {
    Ok(
        match load_client_session_goal_observation_state(access, verifier, node_did, session_id)
            .await?
        {
            SessionGoalObservationState::Observed(observation)
                if observation.requester_did.as_deref() == requester_did =>
            {
                Some(*observation)
            }
            SessionGoalObservationState::Observed(_)
            | SessionGoalObservationState::NoReadableSession
            | SessionGoalObservationState::Unknown(_) => None,
        },
    )
}

/// Why a readable session's Goal state is not known (Lean
/// `SessionObservation.UnknownCause`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum SessionGoalUnknownCause {
    ProjectionMissing,
    ProjectionUnverified,
}

/// The next step a Goal state offers (Lean `SessionObservation.NextAction`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum SessionGoalNextAction {
    ControlGoal,
    StartGoal,
    Send,
    AwaitPublication,
}

/// One read transaction's Goal state (Lean `SessionObservation.State`). A
/// missing projection for an existing readable session is never a verified
/// absence when capturing signed request intent.
#[derive(Debug)]
pub enum SessionGoalObservationState {
    NoReadableSession,
    Unknown(SessionGoalUnknownCause),
    Observed(Box<SessionGoalObservation>),
}

impl SessionGoalObservationState {
    /// Lean `SessionObservation.next`.
    pub fn next(&self) -> SessionGoalNextAction {
        match self {
            Self::Observed(observation) if observation.goal.is_some() => {
                SessionGoalNextAction::ControlGoal
            }
            Self::Observed(_) => SessionGoalNextAction::StartGoal,
            Self::NoReadableSession => SessionGoalNextAction::Send,
            Self::Unknown(_) => SessionGoalNextAction::AwaitPublication,
        }
    }
}

/// A send or Goal change refused because its session's Goal state is unknown
/// (Lean `SessionObservation.refusal`). It names the cause its view shows; the
/// next action is to wait for the Agent's runtime to publish and act again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum GoalInputRefused {
    #[error(
        "This chat's Goal state is unknown: its Agent has not published it yet. \
         The Agent's runtime publishes it while the Agent runs; try again then."
    )]
    ProjectionMissing,
    #[error(
        "This chat's Goal state is unknown: its published state does not verify for this \
         session and Agent. The Agent's runtime republishes it while the Agent runs; try \
         again then."
    )]
    ProjectionUnverified,
}

impl GoalInputRefused {
    pub fn cause(self) -> SessionGoalUnknownCause {
        match self {
            Self::ProjectionMissing => SessionGoalUnknownCause::ProjectionMissing,
            Self::ProjectionUnverified => SessionGoalUnknownCause::ProjectionUnverified,
        }
    }
}

impl From<SessionGoalUnknownCause> for GoalInputRefused {
    fn from(cause: SessionGoalUnknownCause) -> Self {
        match cause {
            SessionGoalUnknownCause::ProjectionMissing => Self::ProjectionMissing,
            SessionGoalUnknownCause::ProjectionUnverified => Self::ProjectionUnverified,
        }
    }
}

/// The projection row read with its session (Lean
/// `SessionObservation.ProjectionRead`).
#[derive(Debug)]
pub enum SessionGoalProjectionRead {
    Missing,
    Unverified,
    Verified(Box<SessionGoalObservation>),
}

/// Lean `SessionObservation.observe`. The projection is consulted only for a
/// present session row.
pub fn observe_session_goal(
    session: &AgentSessionRowRead,
    projection: SessionGoalProjectionRead,
) -> SessionGoalObservationState {
    match (session, projection) {
        (AgentSessionRowRead::Absent, _) => SessionGoalObservationState::NoReadableSession,
        (AgentSessionRowRead::Present(_), SessionGoalProjectionRead::Missing) => {
            SessionGoalObservationState::Unknown(SessionGoalUnknownCause::ProjectionMissing)
        }
        (AgentSessionRowRead::Present(_), SessionGoalProjectionRead::Unverified) => {
            SessionGoalObservationState::Unknown(SessionGoalUnknownCause::ProjectionUnverified)
        }
        (AgentSessionRowRead::Present(_), SessionGoalProjectionRead::Verified(observation)) => {
            SessionGoalObservationState::Observed(observation)
        }
    }
}

/// Lean `SessionObservation.bind` and `refusal`.
pub fn bind_goal_input<A>(
    input: gents_protocol::request_input::RequestInput<A>,
    state: SessionGoalObservationState,
) -> std::result::Result<gents_protocol::request_input::RequestInput<A>, GoalInputRefused> {
    if input.goal_assignment.is_some() {
        return Ok(input);
    }
    let reference = match state {
        SessionGoalObservationState::NoReadableSession => None,
        SessionGoalObservationState::Unknown(cause) => return Err(cause.into()),
        SessionGoalObservationState::Observed(observation) => observation.goal.and_then(|goal| {
            goal.assignment_root_request_doc_id.map(|root| {
                gents_protocol::request_input::GoalAssignmentInput {
                    goal_id: goal.snapshot.goal_id,
                    root_request_doc_id: Some(root),
                }
            })
        }),
    };
    Ok(bind_goal_reference(input, reference))
}

fn bind_goal_reference<A>(
    mut input: gents_protocol::request_input::RequestInput<A>,
    reference: Option<gents_protocol::request_input::GoalAssignmentInput>,
) -> gents_protocol::request_input::RequestInput<A> {
    if input.goal_assignment.is_none() {
        input.goal_assignment = reference;
    }
    input
}

/// The client's send preparation: one read transaction, then the binding.
pub async fn prepare_client_goal_input<A>(
    access: &ConfigAccess,
    verifier: &dyn NodeIdentity,
    node_did: &str,
    session_id: &str,
    input: gents_protocol::request_input::RequestInput<A>,
) -> Result<gents_protocol::request_input::RequestInput<A>> {
    if input.goal_assignment.is_some() {
        return Ok(input);
    }
    let state =
        load_client_session_goal_observation_state(access, verifier, node_did, session_id).await?;
    Ok(bind_goal_input(input, state)?)
}

/// The client's read of one session's Goal state in one transaction, as the
/// actor `access` signs for. The session row is scoped by node and session id
/// only; its projection is verified for that row's own requester provenance,
/// which the client never substitutes. Whether that actor may then send into
/// the session is admission's decision, not this read's.
pub async fn load_client_session_goal_observation_state(
    access: &ConfigAccess,
    verifier: &dyn NodeIdentity,
    node_did: &str,
    session_id: &str,
) -> Result<SessionGoalObservationState> {
    access
        .transact_readonly("goal.read_client_observation", |txn| {
            Box::pin(async move {
                let session =
                    gents_store::config_client::agent_session::read_agent_session_owner_in_txn(
                        txn, node_did, session_id,
                    )
                    .await?;
                let projection = match &session {
                    AgentSessionRowRead::Present(row) => {
                        anyhow::ensure!(
                            row.session.requester_did.is_some(),
                            "existing session has no requester provenance"
                        );
                        classify_projection(verifier, row, &rows_in_txn(txn, row).await?).await?
                    }
                    AgentSessionRowRead::Absent => SessionGoalProjectionRead::Missing,
                };
                Ok(observe_session_goal(&session, projection))
            })
        })
        .await
}

/// Canonical reads require a locally owned destination. Remote destination
/// capture uses its agent-signed observation through the same transaction.
pub async fn prepare_goal_input_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
    agent_did: &str,
    requester_did: Option<&str>,
    input: gents_protocol::request_input::RequestInput,
) -> Result<gents_protocol::request_input::RequestInput> {
    if input.goal_assignment.is_some() {
        return Ok(input);
    }
    let Some(session) = gents_store::config_client::agent_session::load_agent_session_row_in_txn(
        txn,
        node_did,
        session_id,
        requester_did,
    )
    .await?
    else {
        return Ok(input);
    };
    anyhow::ensure!(
        session.session.agent_did == agent_did,
        "Goal input target Agent differs from its canonical session"
    );
    let reference = load_canonical_goal_in_txn(txn, node_did, session_id)
        .await?
        .and_then(|goal| {
            goal.assignment_root_request_doc_id.map(|root| {
                gents_protocol::request_input::GoalAssignmentInput {
                    goal_id: goal.goal_id,
                    root_request_doc_id: Some(root),
                }
            })
        });
    Ok(bind_goal_reference(input, reference))
}

/// Publishes `session_id`'s Goal projection signed by `signer`, its selected
/// Agent. The runtime's reconciler and synchronous Goal creation call this
/// owner; tests on a served runtime also call it to publish the projection a
/// client then reads.
#[cfg(feature = "embedded-node")]
pub async fn project_session_goal(
    node: &Arc<EmbeddedNode>,
    identity: &Arc<dyn NodeIdentity>,
    signer: &Arc<dyn NodeIdentity>,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<()> {
    project_session_goal_for_agent(
        node,
        identity.did(),
        signer.as_ref(),
        session_id,
        requester_did,
    )
    .await
}

#[cfg(feature = "embedded-node")]
pub(crate) async fn project_session_goal_for_agent(
    node: &Arc<EmbeddedNode>,
    node_did: &str,
    signer: &dyn NodeIdentity,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<()> {
    anyhow::ensure!(
        node.node_identity_did() == Some(node_did),
        "goal observation runtime identity differs from node"
    );
    let access =
        ConfigAccess::local_managed_agent(node.clone(), identity::Did::new(signer.did())?, signer)?;
    access.transact_idempotent(
        gents_store::config_client::IdempotentTransactionRetry::Standard,
        "goal.project_observation",
        |txn| {
            Box::pin(async move {
                let Some(session) = gents_store::config_client::agent_session::load_agent_session_row_in_txn(
                    txn, node_did, session_id, requester_did,
                ).await? else { return Ok(()); };
                anyhow::ensure!(
                    session.session.agent_did == signer.did(),
                    "goal observation signer differs from session Agent"
                );
                let goal = load_canonical_goal_in_txn(txn, node_did, session_id).await?;
                let goal = match goal {
                    Some(goal) => {
                        let commit = gents_store::graphql::newest_document_composite_commit_in_txn(
                            txn, &goal.doc_id, "goal.project_observation",
                        ).await?.context("goal has no unambiguous composite revision")?;
                        Some(ObservedGoal {
                            assignment_root_request_doc_id: goal.assignment_root_request_doc_id.clone(),
                            revision: GoalRevision { document: goal.doc_id.clone(), composite: commit.cid },
                            snapshot: snapshot(&goal, Utc::now()),
                        })
                    }
                    None => None,
                };
                let rows = rows_in_txn(txn, &session).await?;
                if let Some(row) = rows.first() {
                    anyhow::ensure!(
                        row.requester_did == session.session.requester_did,
                        "goal observation immutable scope differs from canonical session"
                    );
                    if let Some(previous) = verified(signer, &session, row).await? {
                        if previous.goal.as_ref().map(|goal| &goal.revision)
                            == goal.as_ref().map(|goal| &goal.revision)
                            && previous.goal.as_ref().and_then(|goal| goal.assignment_root_request_doc_id.as_ref())
                                == goal.as_ref().and_then(|goal| goal.assignment_root_request_doc_id.as_ref()) {
                            return Ok(());
                        }
                    }
                }
                let mut observation = SessionGoalObservation {
                    version: SESSION_GOAL_CONTROL_VERSION,
                    node_did: session.session.node_did.clone(), agent_did: session.session.agent_did.clone(), session_id: session.session.session_id.clone(),
                    session_doc_id: session.doc_id.clone(), requester_did: session.session.requester_did.clone(),
                    observed_at: Utc::now().to_rfc3339(), goal, signature: Vec::new(),
                };
                observation.signature = signer.sign(&observation.signing_payload()?).await?;
                let input = serde_json::json!({
                    "node_did": observation.node_did, "session_id": observation.session_id,
                    "_filed_underID": observation.session_doc_id,
                    "session_doc_id": observation.session_doc_id, "requester_did": observation.requester_did,
                    "agent_did": observation.agent_did,
                    "observation_json": serde_json::to_string(&observation)?,
                });
                let (document, variables, field) = match rows.first() {
                    Some(row) => (
                        "mutation($doc: [ID!], $input: GoalObservationMutationInputArg!) { update_GoalObservation(docID: $doc, input: $input) { _docID } }",
                        serde_json::json!({"doc": [row.doc_id], "input": {"observation_json": input["observation_json"]}}),
                        "update_GoalObservation",
                    ),
                    None => (
                        "mutation($input: GoalObservationMutationInputArg!) { create_GoalObservation(input: $input) { _docID } }",
                        serde_json::json!({"input": input}),
                        "create_GoalObservation",
                    ),
                };
                let response = txn.execute_with_variables(document, &variables).await?;
                let response = query::QueryResponse::success(response["data"].clone());
                let written = gents_store::graphql::single_mutation_document(&response, field)?
                    .context("goal observation write omitted its document")?;
                if rows.is_empty() {
                    let doc_id = written["_docID"].as_str().context("goal observation lacks document identity")?;
                    txn.add_resource_relationship("GoalObservation", doc_id, "parent", "sessions", &session.doc_id).await?;
                }
                Ok(())
            })
        },
    )
    .await
}
