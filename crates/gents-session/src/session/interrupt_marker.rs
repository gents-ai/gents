//! A session's interrupt marker (Lean `SessionQueue.InterruptGeneration`,
//! policy `Identity.SessionInterrupt`).

use anyhow::{Context, Result};
use gents_protocol::document_query::{
    fields::agent_session_interrupt as fields, Filter, Query, Selection,
};
use gents_store::config_client::ConfigApplyTxn;
use gents_store::graphql::escape_graphql_string;

const COLLECTION: &str = gents_protocol::schemas::AGENT_SESSION_INTERRUPT_NAME;

/// The marker as a reader saw it by id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterruptMarker {
    pub doc_id: String,
    pub generation: i64,
    pub interrupted_at: Option<String>,
}

/// The interrupt's only write: one past the generation it read
/// (`InterruptGeneration.bump`).
pub fn bump(current: i64) -> i64 {
    current + 1
}

/// A running request is interrupted once the marker passes the generation its
/// claim recorded (`InterruptGeneration.runningInterrupted`). Every claim
/// records one (`claim_record`); only a pending wake has recorded nothing.
pub fn running_interrupted(recorded: Option<i64>, current: i64) -> bool {
    recorded.is_some_and(|recorded| recorded < current)
}

/// How a request in `state` has settled (`InterruptGeneration.Settlement`).
pub(crate) fn settlement(
    state: Option<gents_protocol::request_lifecycle::RequestLifecycleState>,
) -> Settlement {
    use gents_protocol::request_lifecycle::RequestLifecycleState;
    match state {
        Some(RequestLifecycleState::Interrupted) => Settlement::Interrupted,
        Some(state) if state.is_terminal() => Settlement::Otherwise,
        _ => Settlement::Unsettled,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Settlement {
    Unsettled,
    Interrupted,
    Otherwise,
}

/// A wake whose publication recorded an older generation than the marker
/// holds when it is claimed was pending at an interrupt's commit
/// (`InterruptGeneration.wakeAtClaim`).
pub fn wake_drained_at_claim(recorded: Option<i64>, current: i64) -> bool {
    running_interrupted(recorded, current)
}

/// Creates the marker of a session this transaction has just created, as the
/// session's creator, at generation 0, and stages its `parent` relationship to
/// the session in the same transaction, so whoever reads or updates the
/// session reads or updates its marker (`Identity.SessionInterrupt`).
pub async fn create_in_txn(
    txn: &ConfigApplyTxn<'_>,
    session_doc_id: &str,
    node_did: &str,
    session_id: &str,
) -> Result<String> {
    let created = txn
        .execute_client_signed_create(
            "mutation($input: AgentSessionInterruptMutationInputArg!) { create_AgentSessionInterrupt(input: $input) { _docID } }",
            &serde_json::json!({"input": {
                "_filed_underID": session_doc_id,
                "session_doc_id": session_doc_id, "node_did": node_did,
                "session_id": session_id, "generation": 0,
            }}),
            gents_protocol::schemas::AGENT_SESSION_INTERRUPT,
        )
        .await?;
    let doc_id = gents_store::graphql::created_doc_id(&created, COLLECTION)?;
    txn.add_resource_relationship(COLLECTION, &doc_id, "parent", "sessions", session_doc_id)
        .await?;
    Ok(doc_id)
}

/// Reads the session's marker by id. The marker is found by its session,
/// whose id it never changes, and then read by its own id, so the read is
/// validated at commit (`TransactionFence.pointRead`): a transaction that saw
/// a generation an interrupt has since bumped conflicts and runs again.
/// `None` when the actor reads no marker of the session, or a closed one.
pub async fn read_in_txn(
    txn: &ConfigApplyTxn<'_>,
    session_doc_id: &str,
) -> Result<Option<InterruptMarker>> {
    Ok(read_stored_in_txn(txn, session_doc_id)
        .await?
        .filter(is_open))
}

async fn read_stored_in_txn(
    txn: &ConfigApplyTxn<'_>,
    session_doc_id: &str,
) -> Result<Option<InterruptMarker>> {
    let locate = Query::select(Selection::doc_id())
        .filter(Filter::eq(fields::FILED_UNDER_ID, session_doc_id))
        .limit(2)
        .render();
    let Some(row) = locate_and_read(txn, &locate).await? else {
        return Ok(None);
    };
    anyhow::ensure!(
        row["session_doc_id"].as_str() == Some(session_doc_id),
        "interrupt marker names another session"
    );
    marker_of(&row).map(Some)
}

#[derive(Debug, thiserror::Error)]
#[error("session {session_id} takes no new messages: it is being removed, or this caller cannot read its interrupt marker; start a new session")]
pub struct SessionTakesNoRequests {
    pub session_id: String,
}

/// Removing a session starts by closing its marker. Reading it by id here
/// makes a removal and a new request that run at once exclude each other.
pub async fn require_in_txn(
    txn: &ConfigApplyTxn<'_>,
    session_doc_id: &str,
    session_id: &str,
) -> Result<()> {
    if read_in_txn(txn, session_doc_id).await?.is_none() {
        return Err(SessionTakesNoRequests {
            session_id: session_id.to_owned(),
        }
        .into());
    }
    Ok(())
}

fn is_open(marker: &InterruptMarker) -> bool {
    marker.generation >= 0
}

/// Every closing has its own negative number, and a later one replaces it
/// (`InterruptGeneration.close`).
fn close(stored: i64) -> i64 {
    if stored >= 0 {
        -1 - stored
    } else {
        stored - 1
    }
}

fn reopen(stored: i64, closing: i64) -> Option<i64> {
    (stored == closing && stored < 0).then_some(-stored)
}

/// Closes a session before its removal and returns the number of this closing.
/// `None`: the actor can close no marker.
pub async fn close_in_txn(txn: &ConfigApplyTxn<'_>, session_doc_id: &str) -> Result<Option<i64>> {
    let Some(marker) = read_stored_in_txn(txn, session_doc_id).await? else {
        return Ok(None);
    };
    let closing = close(marker.generation);
    let written = write_in_txn(txn, &marker, serde_json::json!({ "generation": closing })).await?;
    Ok(written.then_some(closing))
}

/// Opens a session again that this closing closed.
pub async fn reopen_in_txn(
    txn: &ConfigApplyTxn<'_>,
    session_doc_id: &str,
    closing: i64,
) -> Result<bool> {
    let Some((marker, generation)) = read_stored_in_txn(txn, session_doc_id)
        .await?
        .and_then(|marker| reopen(marker.generation, closing).map(|g| (marker, g)))
    else {
        return Ok(false);
    };
    write_in_txn(
        txn,
        &marker,
        serde_json::json!({ "generation": generation }),
    )
    .await
}

/// Whether a run may remove the session: its closing stands, or the marker is
/// already gone. Ask as a reader of the session, who reads its marker too
/// (`SessionInterrupt.the_marker_is_read_by_the_session_readers`).
pub async fn may_remove_in_txn(
    txn: &ConfigApplyTxn<'_>,
    session_doc_id: &str,
    closing: Option<i64>,
) -> Result<bool> {
    Ok(match read_stored_in_txn(txn, session_doc_id).await? {
        None => true,
        Some(marker) => !is_open(&marker) && closing == Some(marker.generation),
    })
}

/// Reads the marker filed under the session `(node_did, session_id)`, by its
/// own id. The key and the document it names never change, so the session is
/// found outside the transaction and no write of it aborts the transaction
/// (`InterruptGeneration.interruptFootprint`); only a session this transaction
/// created is found inside it. `None` when the actor reads no such session or
/// marker.
pub async fn read_by_session_key_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
) -> Result<Option<InterruptMarker>> {
    use gents_protocol::document_query::fields::agent_session;
    let find = Query::select(Selection::doc_id())
        .filter(
            Filter::eq(agent_session::NODE_DID, node_did)
                .and(Filter::eq(agent_session::SESSION_ID, session_id)),
        )
        .render();
    let session_doc_id = |response: &serde_json::Value| {
        response
            .pointer("/data/AgentSession/0/_docID")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    let committed = session_doc_id(&txn.run_committed(&find).await?);
    let session = match committed {
        Some(session) => Some(session),
        None => session_doc_id(&txn.run(&find).await?),
    };
    match session {
        Some(session_doc_id) => read_in_txn(txn, &session_doc_id).await,
        None => Ok(None),
    }
}

/// External premise: DefraDB omits from its response a collection the actor
/// may not read at all (`{"data":{}}`), which is a caller who reads no marker.
async fn locate_and_read(
    txn: &ConfigApplyTxn<'_>,
    locate: &gents_protocol::document_query::Rendered,
) -> Result<Option<serde_json::Value>> {
    let located = txn.run(locate).await?;
    let Some(rows) = located.pointer(&format!("/data/{COLLECTION}")) else {
        return Ok(None);
    };
    let rows = rows
        .as_array()
        .context("interrupt marker lookup returned no row list")?;
    anyhow::ensure!(
        rows.len() <= 1,
        "session has more than one interrupt marker"
    );
    let Some(doc_id) = rows.first().and_then(|row| row["_docID"].as_str()) else {
        return Ok(None);
    };
    let read = txn
        .execute(&format!(
            r#"{{ {COLLECTION}(docID: "{}") {{ _docID session_doc_id node_did session_id generation interrupted_at }} }}"#,
            escape_graphql_string(doc_id)
        ))
        .await?;
    read.pointer(&format!("/data/{COLLECTION}/0"))
        .cloned()
        .context("interrupt marker disappeared between its lookup and its read")
        .map(Some)
}

fn marker_of(row: &serde_json::Value) -> Result<InterruptMarker> {
    Ok(InterruptMarker {
        doc_id: row["_docID"]
            .as_str()
            .context("interrupt marker has no id")?
            .to_owned(),
        generation: row["generation"]
            .as_i64()
            .context("interrupt marker has no generation")?,
        interrupted_at: row["interrupted_at"].as_str().map(str::to_owned),
    })
}

/// What a reader of a session's marker finds (`InterruptGeneration.MarkerRead`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionMarker {
    Found(InterruptMarker),
    NoSession,
    Unreadable,
}

/// A session the caller reads whose marker it cannot read. The marker is
/// created with its session and related to it in that transaction, so this is
/// a broken session: nothing in it can be interrupted, and nothing runs in it.
#[derive(Debug, thiserror::Error)]
#[error("session {session_id} has no interrupt marker this caller can read, so no interrupt could reach its requests and none of them runs; check the session with agent (argv: [\"read\", ...])")]
pub struct UnreadableMarker {
    pub session_id: String,
}

/// Reads the marker of the session `(node_did, session_id)` (unique), whoever
/// requested it: every request of the session, an Agent's auxiliary request in
/// a User's session included, records and compares that session's generation.
/// Locates the marker by `(node_did, session_id)` first so no write of
/// `AgentSession` aborts callers on the common path (`InterruptGeneration.markerReadFootprint`);
/// only when no marker is readable is `AgentSession` read by its key to distinguish a
/// missing session from one whose marker this reader cannot read.
pub async fn session_marker_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
) -> Result<SessionMarker> {
    if let Some(marker) = read_by_session_key_in_txn(txn, node_did, session_id).await? {
        return Ok(SessionMarker::Found(marker));
    }
    let Some(session) = gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
        txn, node_did, session_id,
    )
    .await?
    else {
        return Ok(SessionMarker::NoSession);
    };
    Ok(match read_in_txn(txn, &session.doc_id).await? {
        Some(marker) => SessionMarker::Found(marker),
        None => SessionMarker::Unreadable,
    })
}

/// [`session_marker_in_txn`] for a reader that has nothing to do without a
/// session: `None` when no session is readable, [`UnreadableMarker`] when the
/// session is and its marker is not.
pub async fn read_for_session_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
) -> Result<Option<InterruptMarker>> {
    match session_marker_in_txn(txn, node_did, session_id).await? {
        SessionMarker::Found(marker) => Ok(Some(marker)),
        SessionMarker::NoSession => Ok(None),
        SessionMarker::Unreadable => Err(UnreadableMarker {
            session_id: session_id.to_owned(),
        }
        .into()),
    }
}

/// The marker an interrupt bumps: found by the session key alone, so no write
/// of the session document aborts the interrupt; only when no marker is readable is
/// the session read, to tell a caller who reads no session from a session
/// whose marker its reader cannot read. That refusal writes nothing.
pub async fn interrupt_marker_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
) -> Result<SessionMarker> {
    if let Some(marker) = read_by_session_key_in_txn(txn, node_did, session_id).await? {
        return Ok(SessionMarker::Found(marker));
    }
    let session = gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
        txn, node_did, session_id,
    )
    .await?;
    Ok(if session.is_some() {
        SessionMarker::Unreadable
    } else {
        SessionMarker::NoSession
    })
}

/// The generation a claim records, or `None` when it refuses the request
/// (`InterruptGeneration.claimRecord`).
pub fn claim_record(read: &SessionMarker, creates_session: bool) -> Option<i64> {
    match read {
        SessionMarker::Found(marker) => Some(marker.generation),
        SessionMarker::NoSession => creates_session.then_some(0),
        SessionMarker::Unreadable => None,
    }
}

/// `false` when the actor's update wrote nothing: document ACP refused it.
async fn write_in_txn(
    txn: &ConfigApplyTxn<'_>,
    marker: &InterruptMarker,
    input: serde_json::Value,
) -> Result<bool> {
    let response = txn
        .execute_client_signed_update(
            &format!(
                r#"mutation($input: AgentSessionInterruptMutationInputArg!) {{ update_AgentSessionInterrupt(docID: "{}", input: $input) {{ _docID }} }}"#,
                escape_graphql_string(&marker.doc_id)
            ),
            &serde_json::json!({ "input": input }),
            gents_protocol::schemas::AGENT_SESSION_INTERRUPT,
        )
        .await?;
    let rows = response["data"]["update_AgentSessionInterrupt"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if rows.is_empty() {
        return Ok(false);
    }
    anyhow::ensure!(
        rows.len() == 1 && rows[0]["_docID"] == marker.doc_id.as_str(),
        "interrupt marker update wrote another document"
    );
    Ok(true)
}

/// Writes one past `marker.generation`; the marker is the only document the
/// interrupt writes. `None` when the actor's update wrote nothing: document
/// ACP refused it.
pub async fn bump_in_txn(
    txn: &ConfigApplyTxn<'_>,
    marker: &InterruptMarker,
    at: &str,
) -> Result<Option<InterruptMarker>> {
    let generation = bump(marker.generation);
    let input = serde_json::json!({"generation": generation, "interrupted_at": at});
    if !write_in_txn(txn, marker, input).await? {
        return Ok(None);
    }
    Ok(Some(InterruptMarker {
        doc_id: marker.doc_id.clone(),
        generation,
        interrupted_at: Some(at.to_owned()),
    }))
}

pub(crate) async fn parent_owed(
    txn: &ConfigApplyTxn<'_>,
    node: &defra_node::Node,
    session: &str,
) -> Result<bool> {
    if gents_store::local::document_acp::node_delegation_audience(node).is_none() {
        return Ok(false);
    }
    let owners = txn
        .document_owners("AgentSession", &[session.to_owned()])
        .await?;
    let Some(owner) = owners
        .iter()
        .find(|row| row.visible && row.doc_id == session)
        .and_then(|row| row.owner.as_ref())
    else {
        return Ok(false);
    };
    Ok(
        gents_store::config_client::owed::interrupt_parent_owed(node, owner.as_str(), session)
            .await?,
    )
}

#[cfg(test)]
mod tests {
    use super::{claim_record, InterruptMarker, SessionMarker};

    #[nuclei::test(threads = 2)]
    async fn a_closed_marker_refuses_requests_until_it_is_reopened() {
        use crate::test_support::{AgentHome, ClaimedRequest, Stage};

        let home = AgentHome::start("closed-interrupt-marker").await;
        let first = ClaimedRequest::client_signed(&home, &home.binding)
            .ids("request-before", "session-closed")
            .drive(Stage::Submitted)
            .await;
        let sessions = home
            .user_access
            .execute(
                r#"{ AgentSession(filter: { session_id: { _eq: "session-closed" } }) { _docID } }"#,
            )
            .await
            .unwrap();
        let session = sessions["data"]["AgentSession"][0]["_docID"]
            .as_str()
            .unwrap();
        let closed = || {
            home.user_access
                .transact_signed_conflict_rebuild("test.marker.close", move |txn| {
                    Box::pin(super::close_in_txn(txn, session))
                })
        };
        let reopened = |closing: i64| {
            home.user_access
                .transact_signed_conflict_rebuild("test.marker.reopen", move |txn| {
                    Box::pin(super::reopen_in_txn(txn, session, closing))
                })
        };
        let required = || {
            home.user_access
                .transact_signed_conflict_rebuild("test.marker.require", move |txn| {
                    Box::pin(super::require_in_txn(txn, session, "session-closed"))
                })
        };

        required().await.unwrap();
        for _ in 0..2 {
            let first = closed().await.unwrap().expect("closed");
            let closing = closed().await.unwrap().expect("closed again");
            assert!(closing < first);
            let refused = required().await.unwrap_err().to_string();
            assert!(refused.contains("takes no new messages"), "{refused}");
            let refused = crate::operations::request::send(
                &home.user_access,
                &home.user,
                gents_protocol::operations::request::MessageSendInput {
                    node_did: home.node_did().to_owned(),
                    session_id: Some("session-closed".to_owned()),
                    agent_did: Some(home.binding.agent_did.clone()),
                    content: "blocked".to_owned(),
                    ..Default::default()
                },
            )
            .await
            .expect_err("a closed session refuses a message");
            let refused = format!("{:#}", anyhow::Error::from(refused));
            assert!(refused.contains("takes no new messages"), "{refused}");
            assert!(!reopened(first).await.unwrap());
            assert!(reopened(closing).await.unwrap());
            assert!(!reopened(closing).await.unwrap());
            required().await.unwrap();
        }
        let second = ClaimedRequest::client_signed(&home, &home.binding)
            .ids("request-after", "session-closed")
            .drive(Stage::Submitted)
            .await;
        assert_ne!(first.doc_id, second.doc_id);
    }

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Read {
        Found,
        NoSession,
        Unreadable,
    }

    #[test]
    fn closing_and_opening_match_lean() {
        use gents_lean_vocab::families::interrupt_generation_claim_closing as family;
        family::replay(|input| {
            let marker = InterruptMarker {
                doc_id: "marker".into(),
                generation: input.stored,
                interrupted_at: None,
            };
            let read = if super::is_open(&marker) {
                SessionMarker::Found(marker)
            } else {
                SessionMarker::Unreadable
            };
            family::ClosingOutput {
                closed: super::close(input.stored),
                reopened: super::reopen(input.stored, input.closing),
                recorded: claim_record(&read, false)
                    .map(|generation| u64::try_from(generation).expect("generations count up")),
            }
        });
    }

    #[test]
    fn a_claim_records_the_generation_lean_decides() {
        use gents_lean_vocab::families::interrupt_generation_claim_claim as family;
        family::replay::<Read>(|input| {
            let read = match input.read {
                Read::Found => SessionMarker::Found(InterruptMarker {
                    doc_id: "marker".into(),
                    generation: i64::try_from(input.generation).expect("small generation"),
                    interrupted_at: None,
                }),
                Read::NoSession => SessionMarker::NoSession,
                Read::Unreadable => SessionMarker::Unreadable,
            };
            family::Output {
                recorded: claim_record(&read, input.creates_session)
                    .map(|generation| u64::try_from(generation).expect("generations count up")),
            }
        });
    }
}
