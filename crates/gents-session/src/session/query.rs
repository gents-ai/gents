use super::*;
use anyhow::Context;
use gents_protocol::session::{decode_session_row, AGENT_SESSION_FIELDS};

pub async fn session_stopped_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<bool> {
    use gents_protocol::document_query::{
        fields::agent_session as session, session_scope, Query, Selection,
    };
    let rendered = Query::select(Selection::new().field(session::STOPPED_AT))
        .filter(session_scope(node_did, session_id, requester_did))
        .limit(2)
        .render();
    let response = txn.run(&rendered).await?;
    let rows = response
        .pointer("/data/AgentSession")
        .and_then(serde_json::Value::as_array)
        .context("session stop-latch query omitted rows")?;
    anyhow::ensure!(rows.len() <= 1, "session stop-latch scope is ambiguous");
    let Some(row) = rows.first() else {
        return Ok(false);
    };
    match row
        .get("stopped_at")
        .context("session stop-latch query omitted stopped_at")?
    {
        serde_json::Value::Null => Ok(false),
        serde_json::Value::String(value) if !value.trim().is_empty() => Ok(true),
        _ => anyhow::bail!("session stopped_at is malformed"),
    }
}

#[cfg(feature = "embedded-node")]
pub async fn session_is_stopped(
    node: &std::sync::Arc<EmbeddedNode>,
    actor: &::identity::Did,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<bool> {
    gents_store::config_client::ensure_runtime_path_actor(
        node,
        node_did,
        gents_store::config_client::RuntimePath::SessionSelection,
        Some(actor.as_str()),
    )?;
    gents_store::config_client::ConfigAccess::transact_local_readonly(
        node,
        Some(actor.clone()),
        "session.stop_latch",
        |txn| {
            Box::pin(session_stopped_in_txn(
                txn,
                node_did,
                session_id,
                requester_did,
            ))
        },
    )
    .await
}

pub fn public_request_filter(scope: &str) -> String {
    let purpose = format!(
        r#"purpose: {{ _eq: "{}" }}"#,
        gents_protocol::request_admission::RequestPurpose::PUBLIC.as_str()
    );
    if scope.is_empty() {
        purpose
    } else {
        format!("{scope}, {purpose}")
    }
}

#[cfg(all(feature = "embedded-node", any(test, feature = "test-fixtures")))]
pub(super) async fn load_agent_session_row(
    node: &EmbeddedNode,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<Option<gents_protocol::session::SessionOwnerRow>> {
    load_agent_session_rows(node, node_did, session_id, requester_did)
        .await
        .and_then(|mut rows| {
            anyhow::ensure!(rows.len() <= 1, "duplicate AgentSession rows for one label");
            Ok(rows.pop())
        })
}

#[cfg(all(feature = "embedded-node", any(test, feature = "test-fixtures")))]
pub(super) async fn load_agent_session_rows(
    node: &EmbeddedNode,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<Vec<gents_protocol::session::SessionOwnerRow>> {
    use gents_protocol::document_query::{
        fields::agent_session as fields, session_scope, Query, Selection,
    };
    let rendered = Query::<fields::Doc>::select(Selection::owned(AGENT_SESSION_FIELDS))
        .filter(session_scope(node_did, session_id, requester_did))
        .render();

    let resp =
        gents_store::graphql::read_rendered(node, &rendered, "load_agent_session_rows").await?;

    let rows = gents_store::graphql::rows::<serde_json::Value>(&resp, "AgentSession")?;
    rows.iter()
        .map(|row| decode_session_row(row).map_err(anyhow::Error::from))
        .collect()
}

#[cfg(all(feature = "embedded-node", any(test, feature = "test-fixtures")))]
pub async fn load_agent_session(
    node: &EmbeddedNode,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<Option<gents_protocol::session::AgentSession>> {
    Ok(
        load_agent_session_row(node, node_did, session_id, requester_did)
            .await?
            .map(|row| row.session),
    )
}

/// The requester that owns the existing session `(node_did, session_id)`, or
/// `None` when no session exists yet. Runtime deliveries into an existing
/// session adopt it (Lean `Enrollment.runtimeRequesterScope`).
#[cfg(feature = "embedded-node")]
pub async fn load_session_requester_scope(
    node: &std::sync::Arc<EmbeddedNode>,
    node_did: &str,
    session_id: &str,
    agent_did: &str,
) -> Result<Option<String>> {
    gents_store::config_client::ensure_runtime_path_actor(
        node,
        node_did,
        gents_store::config_client::RuntimePath::SessionSelection,
        Some(agent_did),
    )?;
    use gents_protocol::document_query::{
        fields::agent_session as session, Filter, Query, Selection,
    };
    let rendered = Query::select(Selection::owned(AGENT_SESSION_FIELDS))
        .filter(
            Filter::eq(session::NODE_DID, node_did)
                .and(Filter::eq(session::SESSION_ID, session_id))
                .and(Filter::eq(session::AGENT_DID, agent_did)),
        )
        .render();
    let response = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        ::identity::Did::new(agent_did)?,
    )
    .read(&rendered)
    .await?;
    let rows = response
        .pointer("/data/AgentSession")
        .and_then(serde_json::Value::as_array)
        .context("session requester scope query omitted rows")?;
    anyhow::ensure!(rows.len() <= 1, "duplicate AgentSession rows for one label");
    Ok(match rows.first() {
        Some(row) => decode_session_row(row)?.session.requester_did,
        None => None,
    })
}

#[cfg(feature = "embedded-node")]
pub async fn require_session(
    node: &std::sync::Arc<EmbeddedNode>,
    actor: Option<::identity::Did>,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<()> {
    gents_store::config_client::ensure_runtime_path_actor(
        node,
        node_did,
        gents_store::config_client::RuntimePath::SessionResume,
        actor.as_ref().map(::identity::Did::as_str),
    )?;
    let row = gents_store::config_client::ConfigAccess::transact_local_readonly(
        node,
        actor,
        "session.require_for_completion",
        |txn| {
            Box::pin(
                gents_store::config_client::agent_session::load_agent_session_row_in_txn(
                    txn,
                    node_did,
                    session_id,
                    requester_did,
                ),
            )
        },
    )
    .await?;
    anyhow::ensure!(
        row.is_some(),
        "loading session for completion: no AgentSession for session_id={session_id}"
    );
    Ok(())
}

#[cfg(feature = "embedded-node")]
pub async fn load_session_agent_selection(
    node: &std::sync::Arc<EmbeddedNode>,
    actor: &::identity::Did,
    node_did: &str,
    session_id: &str,
    requester: Option<Option<&str>>,
) -> Result<Option<String>> {
    gents_store::config_client::ensure_runtime_path_actor(
        node,
        node_did,
        gents_store::config_client::RuntimePath::SessionSelection,
        Some(actor.as_str()),
    )?;
    Ok(
        gents_store::config_client::ConfigAccess::transact_local_readonly(
            node,
            Some(actor.clone()),
            "session.agent_selection",
            |txn| {
                Box::pin(async move {
                    match requester {
                    Some(requester_did) => {
                        gents_store::config_client::agent_session::load_agent_session_row_in_txn(
                            txn, node_did, session_id, requester_did,
                        ).await
                    }
                    None => {
                        gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
                            txn, node_did, session_id,
                        ).await
                    }
                }
                })
            },
        )
        .await?
        .map(|row| row.session.agent_did),
    )
}

#[cfg(all(feature = "embedded-node", any(test, feature = "test-fixtures")))]
pub async fn load_session_agent_did(
    node: &std::sync::Arc<EmbeddedNode>,
    node_did: &str,
    session_id: &str,
) -> Result<::identity::Did> {
    let row = gents_store::config_client::ConfigAccess::transact_local_readonly(
        node,
        None,
        "session.resolve_agent_actor",
        |txn| {
            Box::pin(
                gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
                    txn, node_did, session_id,
                ),
            )
        },
    )
    .await?
    .context("cannot select an agent for a missing session")?;
    Ok(::identity::Did::new(row.session.agent_did)?)
}

pub async fn client_requester_scope(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    session_id: &str,
    actor_did: &str,
) -> Result<String> {
    Ok(
        client_session_scope(access, node_did, session_id, actor_did)
            .await?
            .requester_did,
    )
}

/// What a client request in a session is scoped by: whom it is for (the
/// session's requester, or the actor for a session not yet made) and the
/// Agent the session is bound to, if it exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientSessionScope {
    pub requester_did: String,
    pub agent_did: Option<String>,
}

/// [`ClientSessionScope`] from one plain read of the session row. Nothing is
/// decided on it here that a later transaction does not check again: the
/// submission re-reads the session in its own transaction.
pub async fn client_session_scope(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    session_id: &str,
    actor_did: &str,
) -> Result<ClientSessionScope> {
    let row = gents_store::config_client::agent_session::load_agent_session_owner(
        access, node_did, session_id,
    )
    .await?;
    Ok(match row {
        Some(row) => ClientSessionScope {
            requester_did: row
                .session
                .requester_did
                .context("existing session has no requester provenance")?,
            agent_did: Some(row.session.agent_did),
        },
        None => ClientSessionScope {
            requester_did: actor_did.to_owned(),
            agent_did: None,
        },
    })
}

#[cfg(test)]
#[nuclei::test]
async fn stop_latch_reads_as_the_selected_actor() {
    use gents_store::identity::NodeIdentity as _;
    let home = tempfile::tempdir().unwrap();
    let user =
        gents_store::identity::KeyIdentity::load_or_create(home.path().join("user.key"), None)
            .unwrap();
    let signed_home = gents_documents::test_support::SignedHome::start(
        "stop-latch-reads-as-the-selected-actor",
        crate::test_support::no_lifecycle_plugins(),
    )
    .await;
    let binding = gents_inference::test_support::default_agent(&signed_home).await;
    let (node_db, _owner, owner_access) = signed_home.into_parts();
    let node = node_db.node.clone();
    let runtime = gents_store::test_support::held_runtime_identity(node_db.node_identity.did());
    let agent = gents_store::identity::resolve_agent_identity(&runtime, &binding).unwrap();
    let sibling = gents_store::identity::provision_agent_identity(&runtime).unwrap();
    gents_inference::test_support::install_test_agent_binding_with_access(
        runtime.did(),
        "Sibling",
        &sibling,
        &owner_access,
    )
    .await;
    let other = gents_store::identity::resolve_agent_identity(&runtime, &sibling).unwrap();
    // Embedded writes need the node identity or a managed Agent; the requester
    // user is recorded as data on the session, not used as the writer.
    let access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        ::identity::Did::new(runtime.did()).unwrap(),
    );
    let doc = access.transact_write("test.session.stop_latch", |txn| {
        Box::pin(async {
            let response = txn.execute_with_variables(
                "mutation($input: AgentSessionMutationInputArg!) { create_AgentSession(input: $input) { _docID } }",
                &serde_json::json!({"input": {"node_did": runtime.did(), "session_id": "stopped", "agent_did": agent.did(), "requester_did":user.did(), "stopped_at":"2026-11-04T00:00:00Z"}}),
            ).await?;
            let doc = gents_store::graphql::created_doc_id(&response, "AgentSession")?;
            Ok::<_, anyhow::Error>(doc)
        })
    }).await.unwrap();
    access
        .add_actor_relationship(
            "AgentSession",
            &doc,
            "working_agent",
            &::identity::Did::new(agent.did()).unwrap(),
        )
        .await
        .unwrap();
    assert!(session_is_stopped(
        &node,
        &::identity::Did::new(agent.did()).unwrap(),
        runtime.did(),
        "stopped",
        Some(user.did())
    )
    .await
    .unwrap());
    assert!(!session_is_stopped(
        &node,
        &::identity::Did::new(other.did()).unwrap(),
        runtime.did(),
        "stopped",
        Some(user.did())
    )
    .await
    .unwrap());
    node.shutdown().await.expect("shut down test node");
}
