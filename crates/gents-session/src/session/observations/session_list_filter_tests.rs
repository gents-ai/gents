use super::*;
use gents_store::config_client::ConfigAccess;
use gents_store::identity::{GrantSet, NodeIdentity};
use gents_store::test_support::TestStore;
use serde_json::{json, Value};
use std::collections::BTreeSet;

const UNNAMED_SESSIONS: usize = 40;

/// The documents the joined side of an `@explain(type: execute)` plan fetched.
fn joined_fetches(plan: &Value, joined: bool) -> u64 {
    match plan {
        Value::Object(node) => node
            .iter()
            .map(|(key, value)| match value.as_u64() {
                Some(fetched) if joined && key == "docFetches" => fetched,
                _ => joined_fetches(value, joined || key == "subType"),
            })
            .sum(),
        Value::Array(nodes) => nodes.iter().map(|node| joined_fetches(node, joined)).sum(),
        _ => 0,
    }
}

/// A session filed under the Agent of the session `sibling`, with `fields`
/// for its identity.
async fn session(db: &TestStore, sibling: &str, mut fields: Value) -> String {
    let held = db
        .node
        .execute(&format!(
            r#"{{ AgentSession(docID: ["{sibling}"]) {{ _agentID }} }}"#
        ))
        .await;
    let held = json!({ "data": held.data });
    fields["_agentID"] = held["data"]["AgentSession"][0]["_agentID"].clone();
    create(db, "AgentSession", &fields).await
}

async fn create(db: &TestStore, collection: &str, fields: &Value) -> String {
    let input = gents_protocol::graphql::graphql_input_literal(fields).unwrap();
    let response = db
        .node
        .execute(&format!(
            "mutation {{ create_{collection}(input: {input}) {{ _docID }} }}"
        ))
        .await;
    assert!(!response.has_errors(), "{input}: {:?}", response.errors);
    gents_store::graphql::created_doc_id(&json!({ "data": response.data }), collection).unwrap()
}

async fn request_ids(
    access: &ConfigAccess,
    node_did: &str,
    session_ids: &[String],
) -> anyhow::Result<BTreeSet<String>> {
    let query = scoped_request_sessions_query(node_did, session_ids, None);
    let response = access
        .execute_with_variables(&query.document, &query.variables)
        .await?;
    Ok(decode_request_facts(&response)?
        .into_iter()
        .map(|fact| fact.observed.request_id)
        .collect())
}

fn ids<const N: usize>(ids: [&str; N]) -> BTreeSet<String> {
    ids.into_iter().map(str::to_owned).collect()
}

#[nuclei::test]
async fn a_session_list_read_loads_only_the_sessions_it_names() -> anyhow::Result<()> {
    let db = TestStore::start(
        "session-list-filter",
        crate::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node_did = db.node_identity.did();
    let owner = ConfigAccess::local_as(db.node.clone(), node_did.parse()?);
    let (reader, stranger) = nuclei::task::spawn_blocking(|| {
        (
            gents_store::test_support::test_identity("session-list-reader"),
            gents_store::test_support::test_identity("session-list-stranger"),
        )
    })
    .await;
    let reader_did = reader.did().parse()?;
    GrantSet::OperatorUser.grant(&owner, &reader_did).await?;
    GrantSet::OperatorUser
        .grant(&owner, &stranger.did().parse()?)
        .await?;

    for index in 0..UNNAMED_SESSIONS {
        gents_store::test_support::bare_session(&db.node, node_did, &format!("unnamed-{index}"))
            .await;
    }
    let first = gents_store::test_support::bare_session(&db.node, node_did, "first").await;
    let second = gents_store::test_support::bare_session(&db.node, node_did, "second").await;
    let unnamed = gents_store::test_support::bare_session(&db.node, node_did, "unlisted").await;
    let other_node = "did:key:zOtherNode";
    let twin = gents_store::test_support::bare_session(&db.node, other_node, "first").await;
    let foreign = gents_store::test_support::bare_session(&db.node, other_node, "foreign").await;
    let null_node = session(
        &db,
        &first,
        json!({"node_did": null, "session_id": "null-node", "agent_did": node_did}),
    )
    .await;
    let no_node = session(
        &db,
        &first,
        json!({"session_id": "no-node", "agent_did": node_did}),
    )
    .await;

    /* every row's own text names the reading node: only the session it is
    filed under tells them apart */
    for (request_id, session_id, text_node, filed_under) in [
        ("first", "first", node_did, &first),
        ("second", "second", node_did, &second),
        ("unlisted", "unlisted", node_did, &unnamed),
        ("twin", "first", node_did, &twin),
        ("foreign", "foreign", node_did, &foreign),
        ("null-node", "null-node", node_did, &null_node),
        ("no-node", "no-node", node_did, &no_node),
        ("theirs", "foreign", other_node, &foreign),
        ("borrowed", "first", other_node, &first),
    ] {
        let input = json!({
            "request_id": request_id, "purpose": "normal", "node_did": text_node,
            "session_id": session_id, "agent_did": node_did,
            "lifecycle_state": "completed", "created_at": "2026-01-01T00:00:00Z",
            "_filed_underID": filed_under,
        });
        let request = create(&db, "AgentRequest", &input).await;
        owner
            .add_actor_relationship("AgentRequest", &request, "reader", &reader_did)
            .await?;
    }
    owner
        .add_actor_relationship("AgentSession", &first, "reader", &reader_did)
        .await?;

    let named = [
        "first",
        "second",
        "foreign",
        "null-node",
        "no-node",
        "absent",
    ]
    .map(str::to_owned);
    let reader = ConfigAccess::local_as(db.node.clone(), reader_did);
    let stranger = ConfigAccess::local_as(db.node.clone(), stranger.did().parse()?);
    assert_eq!(
        request_ids(&owner, node_did, &named).await?,
        ids(["first", "second"])
    );
    assert_eq!(
        request_ids(&reader, node_did, &named).await?,
        ids(["first"])
    );
    assert_eq!(request_ids(&stranger, node_did, &named).await?, ids([]));
    assert_eq!(
        request_ids(&owner, node_did, &named[..1]).await?,
        ids(["first"])
    );
    assert_eq!(
        request_ids(&owner, other_node, &named).await?,
        ids(["theirs"]),
        "a row filed under this node's session is not the other node's"
    );
    assert_eq!(request_ids(&owner, node_did, &[]).await?, ids([]));

    /* the sessions that carry a named session_id, on any node */
    let carrying = 6;
    let read = scoped_request_sessions_query(node_did, &named, None);
    let plan = owner
        .execute_with_variables(
            &read
                .document
                .replacen(") {", ") @explain(type: execute) {", 1),
            &read.variables,
        )
        .await?;
    let fetched = joined_fetches(&plan, false);
    assert!((1..=carrying).contains(&fetched), "{fetched}: {plan}");
    db.node.shutdown().await?;
    Ok(())
}
