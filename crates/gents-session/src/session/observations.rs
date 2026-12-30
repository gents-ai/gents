use super::sessions::{patch_session_in_txn, touch_activity_value, touched_observation};
use super::*;
use anyhow::Context;
use gents_protocol::session::{decode_session_row, validate_agent_session, SESSION_SCOPE_FIELDS};
use gents_store::config_client::agent_session::load_agent_session_row_in_txn;
use std::collections::BTreeMap;

const REQUEST_FACT_SESSION_BATCH_SIZE: usize =
    gents_inference::rendered_request::commits::FIELD_COMMIT_ALIAS_BATCH;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRequestFact {
    pub node_did: String,
    pub session_id: String,
    /// Exact requester scope; `None` is its own scope, not a wildcard.
    pub requester_did: Option<String>,
    pub agent_did: String,
    pub created_at: String,
    /// Runtime-written terminal time (sub-second); `None` while live.
    pub terminalized_at: Option<String>,
    pub hop: u32,
    pub observed: gents_protocol::session::SessionRequestObservation,
}

/// Lean `AgentSession.newer`: `created_at` (whole seconds), then a live
/// request over a terminal one, then the later runtime terminalization, then
/// `request_id`. Same-second requests have no admission order of their own and
/// `request_id` is random, so without the middle keys a request claimed in the
/// second its predecessor finished could lose to it and never be observed.
fn request_fact_newer(a: &SessionRequestFact, b: &SessionRequestFact) -> bool {
    let (a_created, b_created) = match (
        chrono::DateTime::parse_from_rfc3339(&a.created_at),
        chrono::DateTime::parse_from_rfc3339(&b.created_at),
    ) {
        (Ok(a), Ok(b)) => (a, b),
        _ => return false,
    };
    let live = |fact: &SessionRequestFact| !fact.observed.lifecycle_state.is_terminal();
    let terminalized = |fact: &SessionRequestFact| {
        fact.terminalized_at
            .as_deref()
            .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
    };
    a_created
        .cmp(&b_created)
        .then_with(|| live(a).cmp(&live(b)))
        .then_with(|| terminalized(a).cmp(&terminalized(b)))
        .then_with(|| a.observed.request_id.cmp(&b.observed.request_id))
        .is_gt()
}

fn incoming_is_canonical_latest(
    session: &gents_protocol::session::AgentSession,
    rows: &[SessionRequestFact],
    incoming: &SessionRequestFact,
) -> Result<bool> {
    anyhow::ensure!(
        rows.len()
            == rows
                .iter()
                .map(|row| row.observed.request_id.as_str())
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
        "session observation selection found duplicate request_id roots for \
         session_id={}",
        session.session_id
    );
    anyhow::ensure!(
        rows.contains(incoming),
        "incoming request row is missing from the scoped request facts"
    );
    Ok(rows
        .iter()
        .all(|row| *row == *incoming || !request_fact_newer(row, incoming)))
}

fn request_fact_selection() -> gents_protocol::document_query::Selection<
    gents_protocol::document_query::fields::agent_request::Doc,
> {
    use gents_protocol::document_query::{fields::agent_request as fields, Selection};
    Selection::doc_id()
        .field(fields::REQUEST_ID)
        .field(fields::NODE_DID)
        .field(fields::SESSION_ID)
        .field(fields::REQUESTER_DID)
        .field(fields::AGENT_DID)
        .field(fields::CREATED_AT)
        .field(fields::LIFECYCLE_STATE)
        .field(fields::TERMINALIZED_AT)
        .field(fields::REQUEST_HOP)
}

fn scoped_request_fact_query(
    node_did: &str,
    session_id: &str,
    requester_scope: Option<Option<&str>>,
) -> gents_protocol::document_query::Rendered {
    use gents_protocol::document_query::{
        fields::agent_request as fields, filed_under_session, Filter, Query,
    };
    let mut query = Query::select(request_fact_selection())
        .filter(Filter::eq(fields::NODE_DID, node_did))
        .filter(Filter::eq(fields::SESSION_ID, session_id))
        .filter(filed_under_session(node_did, session_id))
        .filter(Filter::eq(fields::PURPOSE, "normal"));
    match requester_scope {
        None => {}
        Some(Some(requester_did)) => {
            query = query.filter(Filter::eq(fields::REQUESTER_DID, requester_did));
        }
        Some(None) => {
            query = query.filter(Filter::is_null(fields::REQUESTER_DID));
        }
    }
    query.render()
}

fn scoped_request_sessions_filter(
    node_did: &str,
    session_ids: &[String],
    requester_scope: Option<Option<&str>>,
) -> String {
    let node_did = escape_graphql_string(node_did);
    let session_ids =
        gents_store::graphql::graphql_string_list_literal(session_ids.iter().map(String::as_str));
    let requester_filter = requester_filter(requester_scope);
    format!(
        r#"filter: {{ node_did: {{ _eq: "{node_did}" }}, session_id: {{ _in: {session_ids} }}, filed_under: {{ node_did: {{ _eq: "{node_did}" }}, session_id: {{ _in: {session_ids} }} }}, purpose: {{ _eq: "normal" }}{requester_filter} }}"#
    )
}

fn requester_filter(requester_scope: Option<Option<&str>>) -> String {
    let requester_filter = if requester_scope.is_none() {
        String::new()
    } else if let Some(Some(requester_did)) = requester_scope {
        format!(
            r#", requester_did: {{ _eq: "{}" }}"#,
            escape_graphql_string(requester_did)
        )
    } else {
        r#", requester_did: { _eq: null }"#.to_string()
    };
    requester_filter
}

pub(crate) async fn load_scoped_request_facts_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    session: &gents_protocol::session::AgentSession,
    all_requesters: bool,
) -> Result<Vec<SessionRequestFact>> {
    load_request_facts_in_txn(
        txn,
        &session.node_did,
        &session.session_id,
        if all_requesters {
            None
        } else {
            Some(session.requester_did.as_deref())
        },
    )
    .await
}

async fn load_request_facts_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
    requester_scope: Option<Option<&str>>,
) -> Result<Vec<SessionRequestFact>> {
    let query = scoped_request_fact_query(node_did, session_id, requester_scope);
    let response = txn.run(&query).await?;
    decode_request_facts(&response)
}

fn request_fact_query(filter: &str) -> String {
    format!(
        r#"{{
            AgentRequest({filter}) {{
                _docID request_id node_did session_id requester_did agent_did created_at lifecycle_state
                terminalized_at request_hop
            }}
        }}"#
    )
}

fn decode_request_facts(response: &serde_json::Value) -> Result<Vec<SessionRequestFact>> {
    let rows = response
        .get("data")
        .and_then(|data| data.get("AgentRequest"))
        .context("request facts query omitted AgentRequest rows")?
        .as_array()
        .context("decoding request fact rows")?;
    rows.iter()
        .map(|row| {
            chrono::DateTime::parse_from_rfc3339(
                row.get("created_at")
                    .and_then(serde_json::Value::as_str)
                    .context("request row omitted created_at")?,
            )
            .context("invalid request created_at")?;
            Ok(SessionRequestFact {
                node_did: row
                    .get("node_did")
                    .and_then(serde_json::Value::as_str)
                    .context("request row omitted node_did")?
                    .to_string(),
                session_id: row
                    .get("session_id")
                    .and_then(serde_json::Value::as_str)
                    .context("request row omitted session_id")?
                    .to_string(),
                requester_did: row
                    .get("requester_did")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string),
                agent_did: row
                    .get("agent_did")
                    .and_then(serde_json::Value::as_str)
                    .context("request row omitted agent_did")?
                    .to_string(),
                created_at: row
                    .get("created_at")
                    .and_then(serde_json::Value::as_str)
                    .context("request row omitted created_at")?
                    .to_string(),
                terminalized_at: row
                    .get("terminalized_at")
                    .and_then(serde_json::Value::as_str)
                    .filter(|at| !at.is_empty())
                    .map(str::to_string),
                hop: row
                    .get("request_hop")
                    .and_then(serde_json::Value::as_u64)
                    .and_then(|hop| u32::try_from(hop).ok())
                    .unwrap_or(0),
                observed: gents_protocol::session::SessionRequestObservation {
                    request_doc_id: row
                        .get("_docID")
                        .and_then(serde_json::Value::as_str)
                        .context("request row omitted _docID")?
                        .to_string(),
                    request_id: row
                        .get("request_id")
                        .and_then(serde_json::Value::as_str)
                        .context("request row omitted request_id")?
                        .to_string(),
                    lifecycle_state: serde_json::from_value(
                        row.get("lifecycle_state").cloned().unwrap_or_default(),
                    )
                    .context("decoding request lifecycle_state")?,
                },
            })
        })
        .collect()
}

/// Lean `CausalHop.sessionCurrentHop`: the hop of the session's latest
/// request under the canonical order. `created_at` has whole-second
/// precision, so the requests sharing the latest second have no order between
/// them; the current hop is the highest hop among them, which errs toward
/// refusing a continuation, never toward running one below a refusal.
pub(crate) fn session_current_hop(facts: &[SessionRequestFact]) -> u32 {
    let at =
        |fact: &SessionRequestFact| chrono::DateTime::parse_from_rfc3339(&fact.created_at).ok();
    let Some(latest) = facts.iter().map(at).max() else {
        return 0;
    };
    facts
        .iter()
        .filter(|fact| at(fact) == latest)
        .map(|fact| fact.hop)
        .max()
        .unwrap_or(0)
}

pub async fn load_session_current_hop_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
) -> Result<u32> {
    Ok(session_current_hop(
        &load_request_facts_in_txn(txn, node_did, session_id, None).await?,
    ))
}

#[cfg(feature = "embedded-node")]
pub async fn load_session_current_hop(
    node: &std::sync::Arc<EmbeddedNode>,
    actor: &::identity::Did,
    node_did: &str,
    session_id: &str,
) -> Result<u32> {
    let (node_did, session_id) = (node_did.to_owned(), session_id.to_owned());
    gents_store::config_client::ConfigAccess::transact_local_readonly(
        node,
        Some(actor.clone()),
        "session.current_hop",
        |txn| {
            let (node_did, session_id) = (node_did.clone(), session_id.clone());
            Box::pin(
                async move { load_session_current_hop_in_txn(txn, &node_did, &session_id).await },
            )
        },
    )
    .await
}

pub async fn load_latest_request(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    session_id: &str,
    requester_scope: Option<Option<&str>>,
) -> Result<Option<SessionRequestFact>> {
    let query = scoped_request_fact_query(node_did, session_id, requester_scope);
    let response = access.read(&query).await?;
    latest_request_fact(decode_request_facts(&response)?)
}

/// [`load_latest_request`] among the requests whose state `counts` accepts, of any requester.
pub async fn load_latest_request_in_state(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    session_id: &str,
    counts: fn(gents_protocol::request_lifecycle::RequestLifecycleState) -> bool,
) -> Result<Option<SessionRequestFact>> {
    let query = scoped_request_fact_query(node_did, session_id, None);
    let response = access.read(&query).await?;
    let mut rows = decode_request_facts(&response)?;
    rows.retain(|row| counts(row.observed.lifecycle_state));
    latest_request_fact(rows)
}

pub async fn load_latest_request_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
    requester_scope: Option<Option<&str>>,
) -> Result<Option<SessionRequestFact>> {
    let rows = load_request_facts_in_txn(txn, node_did, session_id, requester_scope).await?;
    latest_request_fact(rows)
}

pub async fn load_latest_requests_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node_did: &str,
    session_ids: &[String],
    requester_scope: Option<Option<&str>>,
) -> Result<BTreeMap<String, SessionRequestFact>> {
    let mut latest_by_session = BTreeMap::new();
    for batch in session_ids.chunks(REQUEST_FACT_SESSION_BATCH_SIZE) {
        let query = request_fact_query(&scoped_request_sessions_filter(
            node_did,
            batch,
            requester_scope,
        ));
        #[cfg(test)]
        record_request_fact_batch_query();
        let rows = decode_request_facts(&txn.execute(&query).await?)?;
        let mut rows_by_session = BTreeMap::<String, Vec<SessionRequestFact>>::new();
        for row in rows {
            rows_by_session
                .entry(row.session_id.clone())
                .or_default()
                .push(row);
        }
        for (session_id, rows) in rows_by_session {
            if let Some(latest) = latest_request_fact(rows)? {
                latest_by_session.insert(session_id, latest);
            }
        }
    }
    Ok(latest_by_session)
}

/// Batch-loads the latest normal request per session while isolating
/// per-session selection errors so one corrupt session does not fail the batch.
pub async fn load_latest_requests_per_session(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    session_ids: &[String],
    requester_scope: Option<Option<&str>>,
) -> BTreeMap<String, Result<Option<SessionRequestFact>>> {
    let mut latest_by_session = BTreeMap::new();
    for batch in session_ids.chunks(REQUEST_FACT_SESSION_BATCH_SIZE) {
        let query = request_fact_query(&scoped_request_sessions_filter(
            node_did,
            batch,
            requester_scope,
        ));
        #[cfg(test)]
        record_request_fact_batch_query();
        let rows = match access
            .execute(&query)
            .await
            .map_err(anyhow::Error::from)
            .and_then(|response| decode_request_facts(&response))
        {
            Ok(rows) => rows,
            Err(error) => {
                let message = format!("{error:#}");
                for session_id in batch {
                    latest_by_session.insert(session_id.clone(), Err(anyhow::anyhow!("{message}")));
                }
                continue;
            }
        };
        let mut rows_by_session = BTreeMap::<String, Vec<SessionRequestFact>>::new();
        for row in rows {
            rows_by_session
                .entry(row.session_id.clone())
                .or_default()
                .push(row);
        }
        for session_id in batch {
            let outcome = match rows_by_session.remove(session_id) {
                Some(session_rows) => latest_request_fact(session_rows),
                None => Ok(None),
            };
            latest_by_session.insert(session_id.clone(), outcome);
        }
    }
    latest_by_session
}

fn latest_request_fact(rows: Vec<SessionRequestFact>) -> Result<Option<SessionRequestFact>> {
    let mut identities = std::collections::BTreeSet::new();
    let mut latest = None;
    for row in rows {
        anyhow::ensure!(
            identities.insert(row.observed.request_id.clone()),
            "request-head selection found duplicate logical request roots"
        );
        if latest
            .as_ref()
            .is_none_or(|old| request_fact_newer(&row, old))
        {
            latest = Some(row);
        }
    }
    Ok(latest)
}

#[cfg(test)]
nuclei::task_local! {
    static REQUEST_FACT_BATCH_QUERIES: std::sync::Arc<std::sync::atomic::AtomicUsize>;
}

#[cfg(test)]
fn record_request_fact_batch_query() {
    let _ = REQUEST_FACT_BATCH_QUERIES
        .try_with(|queries| queries.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
}

#[cfg(test)]
async fn count_request_fact_batch_queries<F>(future: F) -> (F::Output, usize)
where
    F: std::future::Future,
{
    let queries = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let output = REQUEST_FACT_BATCH_QUERIES
        .scope(queries.clone(), future)
        .await;
    (output, queries.load(std::sync::atomic::Ordering::Relaxed))
}

fn validate_incoming_scope(
    session: &gents_protocol::session::AgentSession,
    incoming: &SessionRequestFact,
) -> Result<()> {
    anyhow::ensure!(
        incoming.node_did == session.node_did
            && incoming.session_id == session.session_id
            && incoming.agent_did == session.agent_did
            && incoming.requester_did == session.requester_did,
        "incoming request does not match the session owner/session/requester/agent scope"
    );
    Ok(())
}

fn normalize_preview(content: &str) -> String {
    content
        .chars()
        .take(240)
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) async fn advance_session_request_observation_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    incoming: &SessionRequestFact,
    preview_content: &str,
    now: &str,
) -> Result<bool> {
    advance_observation_in_txn(
        txn,
        incoming,
        preview_content,
        now,
        ObservationBoundary::Claim,
    )
    .await
}

/// Event target for the refusal projection's skip observations. A scoped test
/// subscriber reads these back, so the target stays in
/// `test_support::CAPTURED_EVENT_TARGETS`.
pub const REFUSAL_PROJECTION_EVENT_TARGET: &str = "gents::refusal_projection";

/// Refusal-boundary variant: a row this owner cannot read — an invalid
/// scoped request fact, duplicate `request_id` roots, an incoming row missing
/// from its session scope — warns and leaves the observation untouched
/// instead of erroring, so the refusal sharing this transaction persists.
/// Write failures still propagate; they roll the refusal back with every
/// other mutation it owns.
pub(crate) async fn advance_refused_request_observation_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    incoming: &SessionRequestFact,
    preview_content: &str,
    now: &str,
) -> Result<bool> {
    advance_observation_in_txn(
        txn,
        incoming,
        preview_content,
        now,
        ObservationBoundary::Refusal,
    )
    .await
}

#[derive(Clone, Copy)]
enum ObservationBoundary {
    Claim,
    Refusal,
}

async fn advance_observation_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    incoming: &SessionRequestFact,
    preview_content: &str,
    now: &str,
    boundary: ObservationBoundary,
) -> Result<bool> {
    let read = async {
        let session = load_agent_session_row_in_txn(
            txn,
            &incoming.node_did,
            &incoming.session_id,
            incoming.requester_did.as_deref(),
        )
        .await?
        .context("advancing observation: session disappeared")?;
        validate_agent_session(&session.session)?;
        validate_incoming_scope(&session.session, incoming)?;
        let rows = load_scoped_request_facts_in_txn(txn, &session.session, false).await?;
        let canonical = incoming_is_canonical_latest(&session.session, &rows, incoming)?;
        Ok((session, canonical))
    }
    .await;
    let (session, canonical) = match read {
        Ok(read) => read,
        Err(error) if matches!(boundary, ObservationBoundary::Refusal) => {
            tracing::warn!(
                target: REFUSAL_PROJECTION_EVENT_TARGET,
                session_id = %incoming.session_id,
                request_id = %incoming.observed.request_id,
                error = %error,
                "refused request leaves its session observation untouched; the refusal itself \
                 persists in this transaction"
            );
            return Ok(false);
        }
        Err(error) => return Err(error),
    };
    if !canonical {
        return Ok(false);
    }
    let activity = touch_activity_value(&session, now);
    let observation = gents_protocol::session::SessionObservation {
        recap: session
            .session
            .observation
            .as_ref()
            .and_then(|v| v.recap.clone()),
        reply_preview: None,
        last_activity_at: activity.clone(),
        preview: Some(normalize_preview(preview_content)),
        latest_request: Some(incoming.observed.clone()),
    };
    patch_session_in_txn(
        txn,
        &session.doc_id,
        serde_json::json!({"observation": observation}),
    )
    .await?;
    tracing::debug!(
        session_id = %incoming.session_id,
        request_id = %incoming.observed.request_id,
        "advanced session request observation"
    );
    Ok(true)
}

pub struct SessionRequestRefresh<'a> {
    pub request_doc_id: &'a str,
    pub request_id: &'a str,
    /// A terminal boundary supplies `Some`, including `Some(None)` for no readable
    /// final text. Ordinary activity supplies `None` and preserves the last reply.
    pub reply_preview: Option<Option<&'a str>>,
}

pub async fn refresh_session_request_observation_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node_did: &str,
    requester_did: Option<&str>,
    session_id: &str,
    refresh: SessionRequestRefresh<'_>,
    now: &str,
) -> Result<bool> {
    let SessionRequestRefresh {
        request_doc_id,
        request_id,
        reply_preview,
    } = refresh;
    let Some(session) =
        load_agent_session_row_in_txn(txn, node_did, session_id, requester_did).await?
    else {
        return Ok(false);
    };
    validate_agent_session(&session.session)?;
    let Some(observation) = session.session.observation.as_ref() else {
        return Ok(false);
    };
    let Some(latest) = observation.latest_request.as_ref() else {
        return Ok(false);
    };
    if latest.request_doc_id != request_doc_id || latest.request_id != request_id {
        return Ok(false);
    }
    let query = {
        use gents_protocol::document_query::{
            fields::agent_request as fields, Filter, Query, Selection,
        };
        Query::select(
            Selection::doc_id()
                .field(fields::REQUEST_ID)
                .field(fields::NODE_DID)
                .field(fields::SESSION_ID)
                .field(fields::REQUESTER_DID)
                .field(fields::AGENT_DID)
                .field(fields::CREATED_AT)
                .field(fields::LIFECYCLE_STATE),
        )
        .filter(Filter::eq(fields::DOC_ID, request_doc_id))
        .filter(Filter::eq(fields::REQUEST_ID, request_id))
        .filter(Filter::eq(fields::PURPOSE, "normal"))
        .limit(2)
        .render()
    };
    let response = txn.run(&query).await?;
    let response = ::query::QueryResponse::success(
        response
            .get("data")
            .cloned()
            .unwrap_or(serde_json::Value::Null),
    );
    let rows = gents_store::graphql::rows::<serde_json::Value>(&response, "AgentRequest")?;
    anyhow::ensure!(
        rows.len() <= 1,
        "session observation refresh found duplicate authoritative request rows"
    );
    let Some(row) = rows.first() else {
        return Ok(false);
    };
    let current = gents_protocol::session::SessionRequestObservation {
        request_doc_id: row
            .get("_docID")
            .and_then(serde_json::Value::as_str)
            .context("request row omitted _docID")?
            .to_string(),
        request_id: row
            .get("request_id")
            .and_then(serde_json::Value::as_str)
            .context("request row omitted request_id")?
            .to_string(),
        lifecycle_state: serde_json::from_value(
            row.get("lifecycle_state").cloned().unwrap_or_default(),
        )
        .context("decoding request lifecycle_state")?,
    };
    let scope_ok = row.get("node_did").and_then(serde_json::Value::as_str)
        == Some(session.session.node_did.as_str())
        && row.get("session_id").and_then(serde_json::Value::as_str)
            == Some(session.session.session_id.as_str())
        && row.get("requester_did").and_then(serde_json::Value::as_str)
            == session.session.requester_did.as_deref()
        && row.get("agent_did").and_then(serde_json::Value::as_str)
            == Some(session.session.agent_did.as_str());
    if !scope_ok {
        return Ok(false);
    }
    let activity = touch_activity_value(&session, now);
    let next = gents_protocol::session::SessionObservation {
        recap: observation.recap.clone(),
        reply_preview: reply_preview.map_or_else(
            || observation.reply_preview.clone(),
            |reply| super::preview::observe_reply_preview(observation, &current, reply),
        ),
        last_activity_at: activity,
        preview: observation.preview.clone(),
        latest_request: Some(current),
    };
    txn.contend_with_request_siblings();
    patch_session_in_txn(
        txn,
        &session.doc_id,
        serde_json::json!({"observation": next}),
    )
    .await?;
    Ok(true)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecapNeed {
    Needed {
        previous: Option<gents_protocol::session::SessionRecap>,
    },
    /// The turn finished without assistant prose, so there is nothing to summarize.
    NoVisibleReply,
    /// The session no longer names the turn, or it has not completed.
    Superseded,
    SessionUnreadable,
}

/// Lean: `AgentSession.recapNeed`.
fn recap_need(
    observation: Option<&gents_protocol::session::SessionObservation>,
    request_doc_id: &str,
    request_id: &str,
) -> RecapNeed {
    let Some(observation) = observation else {
        return RecapNeed::Superseded;
    };
    let names_turn = observation.latest_request.as_ref().is_some_and(|latest| {
        latest.request_doc_id == request_doc_id
            && latest.request_id == request_id
            && latest.lifecycle_state
                == gents_protocol::request_lifecycle::RequestLifecycleState::Completed
    });
    if !names_turn {
        RecapNeed::Superseded
    } else if observation.reply_preview.is_none() {
        RecapNeed::NoVisibleReply
    } else {
        RecapNeed::Needed {
            previous: observation.recap.clone(),
        }
    }
}

/// Lean: `AgentSession.observeRecap`. A recap is kept only for the turn the
/// session still observes as its head.
fn observe_recap(
    observation: &gents_protocol::session::SessionObservation,
    request_doc_id: &str,
    recap: gents_protocol::session::SessionRecap,
) -> Option<gents_protocol::session::SessionObservation> {
    observation
        .latest_request
        .as_ref()
        .is_some_and(|latest| {
            latest.request_doc_id == request_doc_id && latest.request_id == recap.request_id
        })
        .then(|| gents_protocol::session::SessionObservation {
            recap: Some(recap),
            ..observation.clone()
        })
}

pub async fn session_recap_need(
    access: &gents_store::config_client::ConfigAccess,
    turn: &gents_protocol::row::AgentRequest,
) -> Result<RecapNeed> {
    let Some(row) = access
        .transact_readonly("session.needs_recap", |txn| {
            Box::pin(load_agent_session_row_in_txn(
                txn,
                &turn.node_did,
                &turn.session_id,
                turn.requester_did.as_deref(),
            ))
        })
        .await?
    else {
        return Ok(RecapNeed::SessionUnreadable);
    };
    validate_agent_session(&row.session)?;
    Ok(recap_need(
        row.session.observation.as_ref(),
        &turn.doc_id,
        &turn.request_id,
    ))
}

/// Stores the recap of `turn`, only while the session still observes it as its
/// latest; a session that moved on keeps what it had.
pub async fn update_session_recap_with_source(
    access: &gents_store::config_client::ConfigAccess,
    turn: &gents_protocol::row::AgentRequest,
    text: &str,
    at: &str,
) -> Result<bool> {
    let recap = gents_protocol::session::SessionRecap {
        text: text.trim().to_owned(),
        at: at.to_owned(),
        request_id: turn.request_id.clone(),
    };
    let (node_did, session_id) = (turn.node_did.as_str(), turn.session_id.as_str());
    let (requester_did, request_doc_id) = (turn.requester_did.as_deref(), turn.doc_id.as_str());
    access
        .transact_write("session.update_recap", move |txn| {
            let recap = recap.clone();
            Box::pin(async move {
                let Some(row) =
                    load_agent_session_row_in_txn(txn, node_did, session_id, requester_did).await?
                else {
                    return Ok(false);
                };
                validate_agent_session(&row.session)?;
                let Some(next) = row
                    .session
                    .observation
                    .as_ref()
                    .and_then(|observation| observe_recap(observation, request_doc_id, recap))
                else {
                    return Ok(false);
                };
                let mut check = row.session.clone();
                check.observation = Some(next.clone());
                validate_agent_session(&check)?;
                patch_session_in_txn(txn, &row.doc_id, serde_json::json!({"observation": next}))
                    .await?;
                Ok::<_, anyhow::Error>(true)
            })
        })
        .await
}

pub async fn update_session_title_with_source(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    requester_did: Option<&str>,
    session_id: &str,
    title: &str,
    source: gents_protocol::session::SessionTitleSource,
) -> Result<()> {
    let now = chrono::Utc::now().to_rfc3339();
    chrono::DateTime::parse_from_rfc3339(&now).context("invalid title update timestamp")?;
    access
        .transact_write("session.update_title", move |txn| {
            let title = title.to_string();
            let now = now.clone();
            Box::pin(async move {
                apply_title_in_txn(
                    txn,
                    node_did,
                    requester_did,
                    session_id,
                    Some(&title),
                    source,
                    &now,
                )
                .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
}

/// Rename through the held client identity, rebuilding from the current session
/// only when the transaction owner confirms that a conflicting attempt aborted.
pub async fn rename_session_on(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    requester_did: &str,
    session_id: &str,
    title: &str,
) -> Result<()> {
    let now = chrono::Utc::now().to_rfc3339();
    access
        .transact_signed_conflict_rebuild("rename_session", |txn| {
            let now = &now;
            Box::pin(async move {
                apply_title_in_txn(
                    txn,
                    node_did,
                    Some(requester_did),
                    session_id,
                    Some(title),
                    gents_protocol::session::SessionTitleSource::User,
                    now,
                )
                .await
            })
        })
        .await
}

pub async fn apply_title_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node_did: &str,
    requester_did: Option<&str>,
    session_id: &str,
    title: Option<&str>,
    source: gents_protocol::session::SessionTitleSource,
    now: &str,
) -> Result<()> {
    chrono::DateTime::parse_from_rfc3339(now).context("invalid title update timestamp")?;
    let Some(row) = load_agent_session_row_in_txn(txn, node_did, session_id, requester_did).await?
    else {
        anyhow::bail!("updating title: no AgentSession for session_id={session_id}");
    };
    let session = &row.session;
    let applies = matches!(
        (session.title.as_ref(), source),
        (_, gents_protocol::session::SessionTitleSource::User)
            | (None, _)
            | (
                Some(gents_protocol::session::SessionTitle {
                    source: gents_protocol::session::SessionTitleSource::Placeholder,
                    ..
                }),
                gents_protocol::session::SessionTitleSource::Generated,
            )
    );
    if !applies {
        return Ok(());
    }
    let title = title
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(|text| gents_protocol::session::SessionTitle {
            text: text.to_string(),
            source,
        });
    patch_session_in_txn(
        txn,
        &row.doc_id,
        serde_json::json!({
            "title": title,
            "observation": touched_observation(&row, now),
        }),
    )
    .await?;
    Ok(())
}

pub async fn load_recent_titles_for_agent(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    exclude_session_id: &str,
    limit: usize,
) -> Result<Vec<String>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let fetch_limit = limit.saturating_mul(4).clamp(20, 100);
    let escaped_node_did = gents_store::graphql::escape_graphql_string(node_did);
    let query = format!(
        r#"{{ AgentSession(filter: {{ node_did: {{ _eq: "{escaped_node_did}" }}, created_at: {{ _ne: null }} }}, order: [{{ created_at: DESC }}, {{ session_id: DESC }}], limit: {fetch_limit}) {{ {SESSION_SCOPE_FIELDS} }} }}"#
    );

    let resp = access.execute(&query).await?;
    let rows = resp["data"]["AgentSession"]
        .as_array()
        .context("recent title query omitted AgentSession rows")?;
    let mut sessions: Vec<gents_protocol::session::AgentSession> = rows
        .iter()
        .map(|row| {
            decode_session_row(row)
                .map(|row| row.session)
                .map_err(anyhow::Error::from)
        })
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .filter(|session| session.session_id != exclude_session_id)
        .collect();
    sessions.sort_by(|a, b| {
        let key = |session: &gents_protocol::session::AgentSession| {
            let time = session
                .observation
                .as_ref()
                .map(|observation| observation.last_activity_at.as_str())
                .unwrap_or(session.created_at.as_str());
            chrono::DateTime::parse_from_rfc3339(time).expect("session decoder validated timestamp")
        };
        key(b)
            .cmp(&key(a))
            .then_with(|| b.session_id.cmp(&a.session_id))
    });
    Ok(sessions
        .into_iter()
        .filter(|session| {
            !matches!(
                session.title.as_ref().map(|title| title.source),
                Some(gents_protocol::session::SessionTitleSource::Placeholder)
            )
        })
        .filter_map(|session| {
            let trimmed = session
                .title
                .as_ref()
                .map(|title| title.text.trim().to_string())
                .unwrap_or_default();
            (!trimmed.is_empty()).then_some(trimmed)
        })
        .take(limit)
        .collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneratedTitleNeed {
    Needed,
    AlreadyTitled,
    SessionUnreadable,
}

pub async fn session_needs_generated_title(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    requester_did: Option<&str>,
    session_id: &str,
) -> Result<GeneratedTitleNeed> {
    let Some(row) = access
        .transact_readonly("session.needs_generated_title", |txn| {
            Box::pin(load_agent_session_row_in_txn(
                txn,
                node_did,
                session_id,
                requester_did,
            ))
        })
        .await?
    else {
        return Ok(GeneratedTitleNeed::SessionUnreadable);
    };
    let session = row.session;
    validate_agent_session(&session)?;

    Ok(match session.title.as_ref() {
        None => GeneratedTitleNeed::Needed,
        Some(title) => {
            if title.source == gents_protocol::session::SessionTitleSource::Placeholder
                || title.text.trim().is_empty()
            {
                GeneratedTitleNeed::Needed
            } else {
                GeneratedTitleNeed::AlreadyTitled
            }
        }
    })
}

pub fn derive_session_preview(content: &str) -> String {
    truncate_chars(&normalize_conversation_text(content), 240)
}

fn normalize_conversation_text(content: &str) -> String {
    content.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

#[cfg(test)]
mod observation_conformance_tests;

#[cfg(test)]
mod observation_refresh_tests;

#[cfg(test)]
mod recap_conformance_tests;

#[cfg(test)]
mod session_hop_tests;
