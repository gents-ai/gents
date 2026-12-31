#[cfg(feature = "embedded-node")]
use std::sync::Arc;
#[cfg(feature = "embedded-node")]
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;
use gents_protocol::request_lifecycle::RequestLifecycleState;
#[cfg(feature = "embedded-node")]
use nuclei::sync::watch;

use gents_store::graphql::escape_graphql_string;

pub mod backlog;
mod scoped;

pub const INTERRUPT_DRAIN_REASON: &str =
    "automated wake-up drained because active request was interrupted";

pub use scoped::{observe_request_interrupted_at_with_access, ScopedInterruptObservation};

use crate::session::interrupt_marker::{self, InterruptMarker};

/// Why an interrupt was refused (Lean `Identity.SessionInterrupt`: who may
/// interrupt a session is who may update it).
#[derive(Debug, thiserror::Error)]
pub enum SessionInterruptRefusal {
    #[error("this caller may not interrupt session {session_id}: only the session's working Agent and the administrators of its Agent may interrupt it. To reach it, send it a message with agent (argv: [\"message\", ...]) without interrupt")]
    NotPermitted { session_id: String },
    #[error("session {session_id} has no interrupt marker, so it cannot be interrupted; check the session with agent (argv: [\"read\", ...])")]
    NoMarker { session_id: String },
}

#[derive(Debug, thiserror::Error)]
pub enum SessionInterruptError {
    #[error(transparent)]
    Refused(#[from] SessionInterruptRefusal),
    #[error(fmt = gents_protocol::error_chain::held)]
    Store(#[from] anyhow::Error),
}

/// A committed session interrupt: the marker's new generation and when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInterrupted {
    pub generation: i64,
    pub interrupted_at: String,
}

/// What a request interrupt found and did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestInterrupt {
    /// The session's marker passes the request's claim; `already` when an
    /// earlier interrupt had passed it.
    Interrupted { at: Option<String>, already: bool },
    /// The request was pending and is interrupted before its claim, at its
    /// terminal time (`InterruptGeneration.observedInterrupted`).
    InterruptedBeforeClaim { at: String },
    /// The request had already settled.
    Settled,
}

/// Interrupts a session (Lean `InterruptGeneration`): reads the session's
/// marker by the session key it carries and then by id, writes one past its
/// generation and stages the session-halt hook. It reads no session document
/// and no request and decides on no scan, so only another interrupt of the
/// session aborts an attempt (`only_another_interrupt_aborts_an_interrupt`);
/// a caller who reads no marker is refused after reading the session, in an
/// attempt that writes nothing. The request active at its commit and the
/// automated wakes pending at its commit recorded the generation it passed;
/// pending user input runs as the next turn.
pub async fn interrupt_session_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
) -> Result<std::result::Result<SessionInterrupted, SessionInterruptRefusal>> {
    let refused = || SessionInterruptRefusal::NotPermitted {
        session_id: session_id.to_owned(),
    };
    let marker =
        match interrupt_marker::read_by_session_key_in_txn(txn, node_did, session_id).await? {
            Some(marker) => marker,
            None => {
                return Ok(Err(
                    match session_doc_id_in_txn(txn, node_did, session_id, requester_did).await? {
                        None => refused(),
                        Some(_) => SessionInterruptRefusal::NoMarker {
                            session_id: session_id.to_owned(),
                        },
                    },
                ))
            }
        };
    let Some(bumped) = bump_in_txn(txn, &marker).await? else {
        return Ok(Err(refused()));
    };
    crate::request::hooks::points::session_halt(txn, node_did, session_id).await?;
    Ok(Ok(SessionInterrupted {
        generation: bumped.generation,
        interrupted_at: bumped.interrupted_at.unwrap_or_default(),
    }))
}

/// The id of the session in the caller's scope, or `None` when the caller
/// reads no such session. External premise: DefraDB omits from its response a
/// collection the actor may not read at all (`{"data":{}}`), which is a caller
/// who may not interrupt the session, not a malformed read.
pub(crate) async fn session_doc_id_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<Option<String>> {
    let query = {
        use gents_protocol::document_query::{
            fields::agent_session::Doc, session_scope, Query, Selection,
        };
        Query::select(Selection::doc_id())
            .filter(session_scope::<Doc>(node_did, session_id, requester_did))
            .limit(2)
            .render()
    };
    let response = txn.run(&query).await?;
    let Some(rows) = response["data"].get("AgentSession") else {
        return Ok(None);
    };
    let rows = rows
        .as_array()
        .context("session lookup returned no row list")?;
    anyhow::ensure!(
        rows.len() <= 1,
        "duplicate sessions for session_id={session_id}"
    );
    Ok(rows
        .first()
        .and_then(|row| row["_docID"].as_str())
        .map(str::to_owned))
}

async fn bump_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    marker: &InterruptMarker,
) -> Result<Option<InterruptMarker>> {
    interrupt_marker::bump_in_txn(txn, marker, &Utc::now().to_rfc3339()).await
}

/// The session interrupt the stop owner runs inside its own transaction, with
/// the request its unvalidated scan saw running, which only labels the stop's
/// receipt (the generation, not the scan, decides what is interrupted). The
/// scan reads the session's requests, so a write of the running request
/// aborts this transaction; a session interrupt alone does not scan
/// ([`interrupt_session_in_txn`]). A refusal is the caller's error.
pub async fn interrupt_active_session_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
) -> Result<Option<String>> {
    interrupt_session_in_txn(txn, session_id, node_did, requester_did).await??;
    active_session_request_in_txn(txn, session_id, node_did, requester_did).await
}

/// Interrupts a request as its working Agent, signed by that Agent's managed
/// key, selecting only a request naming that Agent.
#[cfg(feature = "embedded-node")]
pub async fn interrupt_request(
    node: &Arc<EmbeddedNode>,
    agent: &dyn gents_store::identity::NodeIdentity,
    request_id: &str,
) -> Result<()> {
    let access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        identity::Did::new(agent.did())?,
        agent,
    )?;
    let logical = escape_graphql_string(request_id);
    let owner = escape_graphql_string(agent.did());
    let filter = format!("request_id:{{_eq:\"{logical}\"}},agent_did:{{_eq:\"{owner}\"}}");
    access
        .transact_signed_conflict_rebuild("interrupt.request", |txn| {
            let filter = &filter;
            Box::pin(async move { interrupt_request_matching_in_txn(txn, filter).await })
        })
        .await?
        .map(|_| ())
        .map_err(Into::into)
}

/// Interrupts the exact scoped request as its working Agent. An Agent-owned
/// request accepts only that Agent's signed update, so the caller supplies the
/// Agent's managed signer; without one the interrupt is refused rather than
/// attempted as another actor.
#[cfg(feature = "embedded-node")]
pub async fn interrupt_request_by_doc_id(
    node: &Arc<EmbeddedNode>,
    signer: Option<&gents_store::identity::ManagedAgentSigner>,
    request_doc_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
) -> Result<()> {
    let signer =
        signer.ok_or(gents_store::config_client::ConfigClientError::ManagedAgentSignerRequired)?;
    let access = gents_store::config_client::ConfigAccess::local_with_agent_signer(
        node.clone(),
        identity::Did::new(signer.did())?,
        signer.clone(),
    )?;
    interrupt_request_by_doc_id_with_access(&access, request_doc_id, node_did, requester_did)
        .await
        .map(|_| ())
        .map_err(Into::into)
}

fn exact_request_filter(
    request_doc_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
) -> Result<String> {
    anyhow::ensure!(
        !request_doc_id.trim().is_empty() && !node_did.trim().is_empty(),
        "interrupt requires physical request and node identity"
    );
    let physical = escape_graphql_string(request_doc_id);
    let owner = escape_graphql_string(node_did);
    let requester = requester_did
        .map(|did| format!("\"{}\"", escape_graphql_string(did)))
        .unwrap_or_else(|| "null".into());
    Ok(format!(
        "_docID:{{_eq:\"{physical}\"}},node_did:{{_eq:\"{owner}\"}},requester_did:{{_eq:{requester}}}"
    ))
}

/// The request `request_id` filed under the session `(node_did, session_id)`:
/// another session may hold a request of the same logical ID.
fn scoped_request_filter(
    request_id: &str,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<String> {
    anyhow::ensure!(
        !request_id.trim().is_empty()
            && !node_did.trim().is_empty()
            && !session_id.trim().is_empty(),
        "interrupt fetch requires logical request, node and session identity"
    );
    let logical = escape_graphql_string(request_id);
    let owner = escape_graphql_string(node_did);
    let requester = requester_did
        .map(|did| format!("\"{}\"", escape_graphql_string(did)))
        .unwrap_or_else(|| "null".into());
    let filed = gents_protocol::session::filed_under_filter(node_did, session_id);
    Ok(format!(
        "{filed},request_id:{{_eq:\"{logical}\"}},node_did:{{_eq:\"{owner}\"}},requester_did:{{_eq:{requester}}}"
    ))
}

/// The interrupt is transaction-only, so a confirmed conflict rebuilds it from
/// fresh rows (InterruptLatchContention.tla).
pub async fn interrupt_request_by_doc_id_with_access(
    access: &gents_store::config_client::ConfigAccess,
    request_doc_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
) -> std::result::Result<RequestInterrupt, SessionInterruptError> {
    let filter = exact_request_filter(request_doc_id, node_did, requester_did)?;
    Ok(access
        .transact_signed_conflict_rebuild("interrupt.request", |txn| {
            let filter = &filter;
            Box::pin(async move { interrupt_request_matching_in_txn(txn, filter).await })
        })
        .await??)
}

/// Interrupts the exact scoped request inside the caller's transaction, so a
/// job's terminal decision and its child interrupts share one commit.
pub async fn interrupt_request_by_doc_id_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    request_doc_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
) -> Result<()> {
    let filter = exact_request_filter(request_doc_id, node_did, requester_did)?;
    interrupt_request_matching_in_txn(txn, &filter).await??;
    Ok(())
}

/// The request is read by id, so a claim or terminal committed meanwhile
/// aborts this transaction and it is rebuilt from the new row: a pending
/// request is interrupted before its claim by a write of its own row; a
/// running one by passing the generation its claim recorded.
async fn interrupt_request_matching_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    filter: &str,
) -> Result<std::result::Result<RequestInterrupt, SessionInterruptRefusal>> {
    let lookup = txn.execute(&format!(r#"{{AgentRequest(filter: {{{filter}}}, limit: 2) {{_docID request_id session_id node_did requester_did lifecycle_state interrupt_generation}}}}"#)).await?;
    let rows = lookup["data"]["AgentRequest"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("interrupt request query omitted rows"))?;
    anyhow::ensure!(
        rows.len() == 1,
        "interrupt request is missing or ambiguous within selected scope"
    );
    let row = &rows[0];
    let request_id = row["request_id"]
        .as_str()
        .context("interrupt request missing logical identity")?;
    let physical = row["_docID"]
        .as_str()
        .context("interrupt request missing physical identity")?;
    let session_id = row["session_id"]
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .context("interrupt request missing session identity")?;
    let node_did = row["node_did"]
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .context("interrupt request missing node identity")?;
    let state = row["lifecycle_state"]
        .as_str()
        .map(RequestLifecycleState::parse)
        .transpose()?;
    match state {
        Some(state) if state.is_terminal() => Ok(Ok(RequestInterrupt::Settled)),
        Some(
            from
            @ (RequestLifecycleState::Pending | RequestLifecycleState::WorkspaceBindingPending),
        ) => {
            let at = interrupt_before_claim_in_txn(
                txn, from, physical, node_did, request_id, session_id,
            )
            .await?;
            Ok(Ok(RequestInterrupt::InterruptedBeforeClaim { at }))
        }
        _ => {
            let marker =
                match interrupt_marker::interrupt_marker_in_txn(txn, node_did, session_id).await? {
                    interrupt_marker::SessionMarker::Found(marker) => marker,
                    interrupt_marker::SessionMarker::NoSession => {
                        return Ok(Err(SessionInterruptRefusal::NotPermitted {
                            session_id: session_id.to_owned(),
                        }))
                    }
                    interrupt_marker::SessionMarker::Unreadable => {
                        return Ok(Err(SessionInterruptRefusal::NoMarker {
                            session_id: session_id.to_owned(),
                        }))
                    }
                };
            let recorded = row["interrupt_generation"].as_i64();
            if interrupt_marker::running_interrupted(recorded, marker.generation) {
                return Ok(Ok(RequestInterrupt::Interrupted {
                    at: marker.interrupted_at,
                    already: true,
                }));
            }
            let Some(bumped) = bump_in_txn(txn, &marker).await? else {
                return Ok(Err(SessionInterruptRefusal::NotPermitted {
                    session_id: session_id.to_owned(),
                }));
            };
            crate::request::hooks::points::session_halt(txn, node_did, session_id).await?;
            Ok(Ok(RequestInterrupt::Interrupted {
                at: bumped.interrupted_at,
                already: false,
            }))
        }
    }
}

/// Interrupts a request this transaction read before claim, and stages its
/// session's halt hook.
async fn interrupt_before_claim_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    from: RequestLifecycleState,
    doc_id: &str,
    node_did: &str,
    request_id: &str,
    session_id: &str,
) -> Result<String> {
    let at = interrupt_pending_in_txn(
        txn,
        from,
        doc_id,
        node_did,
        request_id,
        "interrupted before claim",
    )
    .await?
    .context("pending request read by id was not interrupted")?;
    crate::request::hooks::points::session_halt(txn, node_did, session_id).await?;
    Ok(at)
}

/// Moves a request no claim took, pending or waiting for its workspace, from
/// `from` to interrupted by a write of its own row, which a
/// concurrent claim also writes, and stages its terminal hook. Returns its
/// terminal time when the row was still pending.
pub(crate) async fn interrupt_pending_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    from: RequestLifecycleState,
    doc_id: &str,
    node_did: &str,
    request_id: &str,
    reason: &str,
) -> Result<Option<String>> {
    let transition = from.transition_to(RequestLifecycleState::Interrupted)?;
    let terminalized_at = Utc::now().to_rfc3339();
    let response = txn
        .execute_client_signed_update(
            &format!(
                r#"mutation($input: AgentRequestMutationInputArg!) {{ update_AgentRequest(filter: {{ _docID: {{ _eq: "{doc}" }}, node_did: {{ _eq: "{node}" }}, lifecycle_state: {{ _eq: "{pending}" }} }}, input: $input) {{ _docID request_id workspace_id workspace_owner_node_did }} }}"#,
                doc = escape_graphql_string(doc_id),
                node = escape_graphql_string(node_did),
                pending = transition.from().as_str(),
            ),
            &serde_json::json!({"input": {
                "lifecycle_state": transition.to().as_str(),
                "failure_reason": reason,
                "terminalized_at": terminalized_at,
                "terminal_redrive_attempts": 0,
                "terminal_output": gents_protocol::output::TerminalOutput::NoMessage,
            }}),
            gents_protocol::schemas::AGENT_REQUEST,
        )
        .await?;
    let rows = match &response["data"]["update_AgentRequest"] {
        serde_json::Value::Array(rows) => rows.clone(),
        serde_json::Value::Null => Vec::new(),
        row @ serde_json::Value::Object(_) => vec![row.clone()],
        _ => anyhow::bail!("pending interrupt mutation returned unexpected rows"),
    };
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    anyhow::ensure!(
        rows.len() == 1 && row["_docID"].as_str() == Some(doc_id),
        "pending interrupt updated another physical request"
    );
    crate::request::workspace_binding::release_terminal_writer_binding(txn, row).await?;
    crate::request::hooks::points::request_terminal(
        txn,
        node_did,
        doc_id,
        request_id,
        transition.to(),
        reason,
        &terminalized_at,
    )
    .await?;
    Ok(Some(terminalized_at))
}

/// Records on a wake this transaction published the generation of the
/// marker it read by id (`InterruptGeneration`): an interrupt committing
/// first aborts the publication, one committing later passes the record.
pub(crate) async fn record_wake_generation_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    wake_doc_id: &str,
    marker: Option<&InterruptMarker>,
) -> Result<()> {
    let Some(marker) = marker else {
        return Ok(());
    };
    let response = txn
        .execute(&format!(
            r#"mutation {{ update_AgentRequest(docID: "{}", input: {{ interrupt_generation: {} }}) {{ _docID }} }}"#,
            escape_graphql_string(wake_doc_id),
            marker.generation
        ))
        .await?;
    anyhow::ensure!(
        response["data"]["update_AgentRequest"]
            .as_array()
            .is_some_and(|rows| rows.len() == 1),
        "wake publication did not record its interrupt generation"
    );
    Ok(())
}

async fn active_session_request_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
) -> Result<Option<String>> {
    let rendered = {
        use gents_protocol::document_query::{
            fields::agent_request as fields, session_scope, Filter, Query, Selection,
        };
        Query::select(Selection::doc_id().field(fields::REQUEST_ID))
            .filter(session_scope(node_did, session_id, requester_did))
            .filter(Filter::eq(fields::PURPOSE, "normal"))
            .filter(Filter::any_of(
                fields::LIFECYCLE_STATE,
                RequestLifecycleState::unsettled_execution().map(RequestLifecycleState::as_str),
            ))
            .limit(2)
            .render()
    };
    let response = txn.run(&rendered).await?;
    let rows = response
        .pointer("/data/AgentRequest")
        .and_then(serde_json::Value::as_array)
        .context("active session request query omitted rows")?;
    anyhow::ensure!(
        rows.len() <= 1,
        "multiple active requests in exact session scope"
    );
    rows.first()
        .map(|row| {
            row["request_id"]
                .as_str()
                .map(str::to_owned)
                .context("active session request omitted request_id")
        })
        .transpose()
}

pub async fn active_session_request_with_access(
    access: &gents_store::config_client::ConfigAccess,
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
) -> Result<Option<gents_protocol::row::AgentRequestRow>> {
    let query = active_session_request_query(session_id, node_did, requester_did);
    let response = access.execute(&query).await?;
    active_session_request_rows(&response["data"])
}

fn active_session_request_query(
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
) -> String {
    let scope =
        gents_protocol::session::filed_session_scope_filter(node_did, session_id, requester_did);
    format!(
        r#"{{AgentRequest(filter:{{{scope},purpose:{{_eq:"normal"}},lifecycle_state:{{_in:{claimed_or_processing}}}}},limit:2){{_docID request_id node_did requester_did session_id lifecycle_state}}}}"#,
        claimed_or_processing = RequestLifecycleState::unsettled_execution_graphql_list()
    )
}

fn active_session_request_rows(
    data: &serde_json::Value,
) -> Result<Option<gents_protocol::row::AgentRequestRow>> {
    let mut rows: Vec<gents_protocol::row::AgentRequestRow> = serde_json::from_value(
        data.get("AgentRequest")
            .context("active request query omitted rows")?
            .clone(),
    )?;
    anyhow::ensure!(
        rows.len() <= 1,
        "multiple active physical requests in exact session scope"
    );
    Ok(rows.pop())
}

/// When the session's interrupt passed the generation the request's claim
/// recorded, or `None` while it has not.
pub async fn request_interrupted_at_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
    recorded: Option<i64>,
) -> Result<Option<String>> {
    if recorded.is_none() {
        return Ok(None);
    }
    Ok(
        interrupt_marker::read_for_session_in_txn(txn, node_did, session_id)
            .await?
            .filter(|marker| interrupt_marker::running_interrupted(recorded, marker.generation))
            .map(|marker| marker.interrupted_at.unwrap_or_default()),
    )
}

/// When a request in `state` was interrupted, as a reader reports it
/// (`InterruptGeneration.observedInterrupted`): an unsettled request once the
/// marker passes its claim; one settled as interrupted always, at the
/// marker's time when a generation passed its claim and at its terminal time
/// when it was interrupted before its claim; one settled otherwise never.
pub async fn observed_interrupted_at_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
    state: Option<RequestLifecycleState>,
    recorded: Option<i64>,
    terminalized_at: Option<&str>,
) -> Result<Option<String>> {
    use interrupt_marker::Settlement;
    let passed = || request_interrupted_at_in_txn(txn, node_did, session_id, recorded);
    Ok(match interrupt_marker::settlement(state) {
        Settlement::Otherwise => None,
        Settlement::Unsettled => passed().await?,
        Settlement::Interrupted => Some(
            passed()
                .await?
                .unwrap_or_else(|| terminalized_at.unwrap_or_default().to_owned()),
        ),
    })
}

/// Whether the session's interrupt passed the generation `row` recorded,
/// read by id so an interrupt committing meanwhile aborts the caller.
pub async fn row_interrupted_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    row: &gents_protocol::row::AgentRequestRow,
) -> Result<bool> {
    let (Some(node_did), Some(session_id)) = (row.node_did.as_deref(), row.session_id.as_deref())
    else {
        return Ok(false);
    };
    Ok(observed_interrupted_at_in_txn(
        txn,
        node_did,
        session_id,
        row.lifecycle_state,
        row.interrupt_generation,
        row.terminalized_at.as_deref(),
    )
    .await?
    .is_some())
}

/// [`row_interrupted_in_txn`] in a read-only transaction of its own.
pub async fn row_interrupted_with_access(
    access: &gents_store::config_client::ConfigAccess,
    row: &gents_protocol::row::AgentRequestRow,
) -> Result<bool> {
    access
        .transact_readonly("interrupt.observe_row", |txn| {
            Box::pin(async move { row_interrupted_in_txn(txn, row).await })
        })
        .await
}

/// [`request_interrupted_at_in_txn`] for the request `request_doc_id`.
pub async fn request_interrupted_at_by_doc_id_with_access(
    access: &gents_store::config_client::ConfigAccess,
    request_doc_id: &str,
) -> Result<Option<String>> {
    anyhow::ensure!(
        !request_doc_id.trim().is_empty(),
        "interrupt fetch requires a physical request document id"
    );
    let query = format!(
        r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}, limit: 2) {{ node_did session_id lifecycle_state interrupt_generation terminalized_at }} }}"#,
        escape_graphql_string(request_doc_id)
    );
    access
        .transact_readonly("interrupt.observe_request", |txn| {
            let query = &query;
            Box::pin(async move {
                let response = txn.execute(query).await?;
                let rows = response["data"]["AgentRequest"]
                    .as_array()
                    .context("interrupt request fetch omitted rows")?;
                anyhow::ensure!(rows.len() <= 1, "interrupt request fetch is ambiguous");
                let Some(row) = rows.first() else {
                    return Ok(None);
                };
                observed_interrupted_at_in_txn(
                    txn,
                    row["node_did"].as_str().unwrap_or_default(),
                    row["session_id"].as_str().unwrap_or_default(),
                    RequestLifecycleState::parse_opt(row["lifecycle_state"].as_str()),
                    row["interrupt_generation"].as_i64(),
                    row["terminalized_at"].as_str(),
                )
                .await
            })
        })
        .await
}

#[derive(Debug, Clone)]
pub struct InterruptIntent {
    pub at: DateTime<Utc>,
}

#[cfg(feature = "embedded-node")]
const OBSERVER_POLL_INTERVAL: Duration = Duration::from_millis(250);
#[cfg(feature = "embedded-node")]
const OBSERVER_RETRY_INTERVAL: Duration = Duration::from_millis(100);
#[cfg(feature = "embedded-node")]
const OBSERVER_SUBSCRIBED_FALLBACK_INTERVAL: Duration = Duration::from_secs(2);

/// Spawn an observer task that signals the channel once the session's
/// interrupt marker passes the generation `request`'s claim recorded. The
/// marker is re-read when it changes (local write or replicated merge) and on
/// a slower fallback tick in case the change subscription overflows or
/// closes. Exits when signaled once, the shutdown receiver changes, or the
/// handle is aborted.
#[cfg(feature = "embedded-node")]
pub fn spawn_request_interrupt_observer(
    node: Arc<EmbeddedNode>,
    access: gents_store::config_client::ConfigAccess,
    request: &gents_protocol::row::AgentRequest,
    interrupt_tx: watch::Sender<Option<InterruptIntent>>,
    mut shutdown: watch::Receiver<bool>,
) -> nuclei::Task<()> {
    let changes = gents_store::subscription_source::subscribe_collections(
        &node,
        [gents_protocol::schemas::AGENT_SESSION_INTERRUPT_NAME],
    )
    .inspect_err(|error| {
        tracing::warn!(doc_id = %request.doc_id, %error, "interrupt observer polling only");
    })
    .ok();
    let watched = WatchedRequest {
        doc_id: request.doc_id.clone(),
        node_did: request.node_did.clone(),
        session_id: request.session_id.clone(),
        recorded: request.interrupt_generation,
    };
    nuclei::spawn(async move {
        observe_request_interrupt(
            watched.recorded,
            changes,
            || watched.marker(&access),
            &interrupt_tx,
            &mut shutdown,
        )
        .await;
    })
}

#[cfg(feature = "embedded-node")]
struct WatchedRequest {
    doc_id: String,
    node_did: String,
    session_id: String,
    recorded: Option<i64>,
}

#[cfg(feature = "embedded-node")]
impl WatchedRequest {
    async fn marker(
        &self,
        access: &gents_store::config_client::ConfigAccess,
    ) -> Option<InterruptMarker> {
        let read = access
            .transact_readonly("interrupt.observer_marker", |txn| {
                Box::pin(async move {
                    interrupt_marker::read_for_session_in_txn(txn, &self.node_did, &self.session_id)
                        .await
                })
            })
            .await;
        match read {
            Ok(marker) => marker,
            Err(error) => {
                tracing::warn!(doc_id = %self.doc_id, %error, "interrupt observer cannot find the session's interrupt marker");
                None
            }
        }
    }
}

pub(crate) trait InterruptChangeFeed: Send {
    fn recv(
        &mut self,
    ) -> impl std::future::Future<Output = Option<events::DocumentChangeBatch>> + Send;
}

#[cfg(feature = "embedded-node")]
impl InterruptChangeFeed for gents_store::subscription_source::ChangeSubscription {
    fn recv(
        &mut self,
    ) -> impl std::future::Future<Output = Option<events::DocumentChangeBatch>> + Send {
        gents_store::subscription_source::ChangeSubscription::recv(self)
    }
}

#[cfg(feature = "embedded-node")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ObserverStep {
    Retry,
    Signal,
    Listen,
    Poll,
}

#[cfg(feature = "embedded-node")]
fn observer_step(readable: bool, passed: bool, subscribed: bool) -> ObserverStep {
    if !readable {
        ObserverStep::Retry
    } else if passed {
        ObserverStep::Signal
    } else if subscribed {
        ObserverStep::Listen
    } else {
        ObserverStep::Poll
    }
}

/// Subscribe before reading. Use the same scoped read to locate the marker
/// and check the generation, including the first read. An unrelated event
/// cannot restart the fallback deadline or starve shutdown.
#[cfg(feature = "embedded-node")]
async fn observe_request_interrupt<F, R, Fut>(
    recorded: Option<i64>,
    mut changes: Option<F>,
    mut read: R,
    interrupt_tx: &watch::Sender<Option<InterruptIntent>>,
    shutdown: &mut watch::Receiver<bool>,
) where
    F: InterruptChangeFeed,
    R: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<InterruptMarker>>,
{
    let mut retry = OBSERVER_RETRY_INTERVAL;
    let mut watched_doc_id = None;
    while interrupt_tx.borrow().is_none() {
        let marker = nuclei::select! {
            biased;
            _ = shutdown.changed() => return,
            value = read() => value,
        };
        if let Some(current) = &marker {
            watched_doc_id = Some(current.doc_id.clone());
        }
        let passed = marker
            .as_ref()
            .is_some_and(|m| interrupt_marker::running_interrupted(recorded, m.generation));
        let at = marker
            .as_ref()
            .filter(|_| passed)
            .and_then(|m| m.interrupted_at.as_deref())
            .and_then(|value| DateTime::parse_from_rfc3339(value).ok());
        let readable = marker.is_some() && (!passed || at.is_some());
        let delay = match observer_step(readable, passed, changes.is_some()) {
            ObserverStep::Signal => {
                let at = at
                    .expect("a readable, passed marker has a timestamp")
                    .with_timezone(&Utc);
                let _ = interrupt_tx.send(Some(InterruptIntent { at }));
                tracing::info!(interrupt_at = %at, "interrupt observer latched; signaled daemon");
                return;
            }
            ObserverStep::Retry => {
                let delay = retry;
                retry = (retry * 2).min(OBSERVER_SUBSCRIBED_FALLBACK_INTERVAL);
                delay
            }
            ObserverStep::Listen => OBSERVER_SUBSCRIBED_FALLBACK_INTERVAL,
            ObserverStep::Poll => OBSERVER_POLL_INTERVAL,
        };
        if readable {
            retry = OBSERVER_RETRY_INTERVAL;
        }
        let fallback = nuclei::time::sleep(delay);
        let mut fallback = std::pin::pin!(fallback);
        loop {
            nuclei::select! {
                biased;
                _ = shutdown.changed() => return,
                _ = &mut fallback => break,
                batch = async {
                    match changes.as_mut() {
                        Some(feed) => feed.recv().await,
                        None => std::future::pending().await,
                    }
                } => match batch {
                    Some(batch) if batch.resync_required || watched_doc_id.as_ref().is_some_and(|id|
                        batch.changes.iter().any(|change| change.doc_id == *id)) => break,
                    Some(_) => continue,
                    None => {
                        changes = None;
                        break;
                    }
                },
            }
        }
    }
}

#[cfg(test)]
mod observer_scheduling_tests;

#[cfg(test)]
mod physical_scope_tests;

#[cfg(test)]
mod queue_tests;
