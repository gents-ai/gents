use super::*;
use serde_json::{json, Value};

async fn insert(node: &Arc<EmbeddedNode>, collection: &str, value: Value) -> String {
    gents_store::config_client::ConfigAccess::transact_local_write(node, None, "test.physical_cancel_fixture", |txn| {
        let value = &value;
        Box::pin(async move {
            let query = format!("mutation($input: {collection}MutationInputArg!) {{create_{collection}(input:$input){{_docID}}}}");
            let input = gents_store::test_support::filed_input_in_txn(txn, collection, value.clone()).await;
            let response = txn.execute_with_variables(&query, &json!({"input":input})).await?;
            Ok::<_, anyhow::Error>(gents_protocol::graphql::extract_mutation_doc_id(&response, collection)?)
        })
    }).await.unwrap()
}

/// A session and the interrupt marker created with it.
async fn session(node: &Arc<EmbeddedNode>, node_did: &str, session_id: &str) {
    gents_store::config_client::ConfigAccess::transact_local_write(node, None, "test.physical_cancel_session", |txn| {
        Box::pin(async move {
            let response = txn.execute_with_variables(
                "mutation($input: AgentSessionMutationInputArg!) {create_AgentSession(input:$input){_docID}}",
                &json!({"input": gents_store::test_support::filed_input_in_txn(txn, "AgentSession", serde_json::json!({"node_did": node_did, "session_id": session_id, "agent_did": "configured", "created_at": "2026-01-01T00:00:00Z"})).await}),
            ).await?;
            let doc = gents_protocol::graphql::extract_mutation_doc_id(&response, "AgentSession")?;
            txn.execute_with_variables(
                "mutation($input: AgentSessionInterruptMutationInputArg!) {create_AgentSessionInterrupt(input:$input){_docID}}",
                &json!({"input": {"_filed_underID": doc, "session_doc_id": doc, "node_did": node_did, "session_id": session_id, "generation": 0}}),
            ).await?;
            Ok::<_, anyhow::Error>(())
        })
    }).await.unwrap()
}

async fn interrupted_at(node: &Arc<EmbeddedNode>, doc: &str) -> Option<String> {
    request_interrupted_at_by_doc_id_with_access(
        &gents_store::config_client::ConfigAccess::local(node.clone()),
        doc,
    )
    .await
    .unwrap()
}

#[nuclei::test]
async fn physical_interrupt_preserves_exact_scope_and_never_reaches_caused_requests() {
    let node_db = gents_store::test_support::TestStore::start(
        "physical-interrupt-preserves-exact-scope",
        crate::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = node_db.node.clone();
    for (node_did, session_id) in [
        ("owner", "same-session"),
        ("foreign", "same-session"),
        ("owner", "child-session"),
    ] {
        session(&node, node_did, session_id).await;
    }
    let parent = insert(&node, "AgentRequest", json!({"request_id":"parent","purpose":"normal","node_did":"owner","requester_did":null,"session_id":"same-session","agent_did":"configured","lifecycle_state":"processing","interrupt_generation":0})).await;
    let foreign = insert(&node, "AgentRequest", json!({"request_id":"parent","purpose":"normal","node_did":"foreign","requester_did":null,"session_id":"same-session","agent_did":"configured","lifecycle_state":"processing","interrupt_generation":0})).await;
    let bridge = insert(&node, "AgentToolCall", json!({"request_id":"parent","request_doc_id":parent,"node_did":"owner","requester_did":null,"session_id":"same-session","tool_call_id":"spawn","tool_name":"agent","lifecycle_state":"running","await_mode":"background"})).await;
    let child = insert(&node, "AgentRequest", json!({"request_id":"child","purpose":"normal","node_did":"owner","requester_did":null,"session_id":"child-session","agent_did":"configured","lifecycle_state":"processing","interrupt_generation":0,"caused_by_parent_request_id":"parent","caused_by_parent_request_doc_id":parent,"caused_by_parent_tool_call_id":"spawn","caused_by_parent_tool_call_doc_id":bridge})).await;
    for (owner, requester) in [
        ("foreign", None),
        ("owner", Some("requester")),
        ("owner", Some("")),
    ] {
        assert!(interrupt_request_by_doc_id_with_access(
            &gents_store::config_client::ConfigAccess::local(node.clone()),
            &parent,
            owner,
            requester
        )
        .await
        .is_err());
    }
    let access = gents_store::config_client::ConfigAccess::local(node.clone());
    interrupt_request_by_doc_id_with_access(&access, &parent, "owner", None)
        .await
        .unwrap();
    let first = interrupted_at(&node, &parent).await;
    assert!(first.is_some());
    assert_eq!(interrupted_at(&node, &foreign).await, None);
    assert_eq!(interrupted_at(&node, &child).await, None);
    assert!(matches!(
        interrupt_request_by_doc_id_with_access(&access, &parent, "owner", None)
            .await
            .unwrap(),
        RequestInterrupt::Interrupted { already: true, .. }
    ));
    assert_eq!(interrupted_at(&node, &parent).await, first);
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn colliding_logical_interrupt_fetch_binds_owner_physical() {
    let node_db = gents_store::test_support::TestStore::start(
        "colliding-logical-interrupt-fetch-reject",
        crate::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = node_db.node.clone();
    session(&node, "owner", "s").await;
    session(&node, "foreign", "s").await;
    let owner = insert(
        &node,
        "AgentRequest",
        json!({"request_id":"shared","purpose":"normal","node_did":"owner","requester_did":null,"session_id":"s","agent_did":"configured","lifecycle_state":"processing","interrupt_generation":0}),
    )
    .await;
    let foreign = insert(
        &node,
        "AgentRequest",
        json!({"request_id":"shared","purpose":"normal","node_did":"foreign","requester_did":null,"session_id":"s","agent_did":"configured","lifecycle_state":"processing","interrupt_generation":0}),
    )
    .await;

    let access = gents_store::config_client::ConfigAccess::local(node.clone());
    interrupt_request_by_doc_id_with_access(&access, &foreign, "foreign", None)
        .await
        .unwrap();

    assert_eq!(interrupted_at(&node, &owner).await, None);
    assert!(interrupted_at(&node, &foreign).await.is_some());
    assert_eq!(interrupted_at(&node, "missing-doc").await, None);
    assert_eq!(
        observe_request_interrupted_at_with_access(&access, "shared", "owner", "s", None)
            .await
            .unwrap()
            .interrupted_at,
        None,
        "owner-scoped fetch must not observe the foreign principal's interrupt"
    );
    assert!(
        observe_request_interrupted_at_with_access(&access, "shared", "foreign", "s", None)
            .await
            .unwrap()
            .interrupted_at
            .is_some()
    );
    node.shutdown().await.expect("shut down test node");
}

/// A request of another session may carry the same logical ID, Node and
/// requester; it does not make the caller's own interrupt unreadable.
#[nuclei::test]
async fn a_request_of_another_session_does_not_hide_an_interrupt() {
    let node_db = gents_store::test_support::TestStore::start(
        "another-session-same-request-id",
        crate::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = node_db.node.clone();
    let mut docs = Vec::new();
    for session_id in ["own", "another"] {
        session(&node, "owner", session_id).await;
        docs.push(
            insert(
                &node,
                "AgentRequest",
                json!({"request_id":"shared","purpose":"normal","node_did":"owner","requester_did":null,"session_id":session_id,"agent_did":"configured","lifecycle_state":"processing","interrupt_generation":0}),
            )
            .await,
        );
    }
    let access = gents_store::config_client::ConfigAccess::local(node.clone());
    interrupt_request_by_doc_id_with_access(&access, &docs[0], "owner", None)
        .await
        .unwrap();
    for (session_id, doc, interrupted) in [("own", &docs[0], true), ("another", &docs[1], false)] {
        let observed = observe_request_interrupted_at_with_access(
            &access, "shared", "owner", session_id, None,
        )
        .await
        .unwrap();
        assert_eq!(observed.request_doc_id.as_ref(), Some(doc));
        assert_eq!(observed.interrupted_at.is_some(), interrupted);
    }
    node.shutdown().await.expect("shut down test node");
}

/// A session's marker is created with it, so a second marker naming the
/// session is refused by the unique `session_doc_id`
/// (`Identity.SessionInterrupt.marker_squatting_needs_the_creators_key`).
#[nuclei::test]
async fn a_second_marker_for_an_existing_session_is_refused() {
    let node_db = gents_store::test_support::TestStore::start(
        "a-second-marker-for-an-existing-session",
        crate::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = node_db.node.clone();
    session(&node, "owner", "other-session").await;
    let access = gents_store::config_client::ConfigAccess::local(node.clone());
    let session_doc = access
        .execute(r#"{AgentSession(filter:{session_id:{_eq:"other-session"}}){_docID}}"#)
        .await
        .unwrap()["data"]["AgentSession"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    let squat = gents_store::config_client::ConfigAccess::transact_local_write(
        &node,
        None,
        "test.second_marker",
        |txn| {
            let session_doc = session_doc.clone();
            Box::pin(async move {
                txn.execute_with_variables(
                    "mutation($input: AgentSessionInterruptMutationInputArg!) {create_AgentSessionInterrupt(input:$input){_docID}}",
                    &json!({"input": {"_filed_underID": session_doc, "session_doc_id": session_doc, "node_did": "other-node", "session_id": "other-session", "generation": 7}}),
                )
                .await?;
                Ok::<_, anyhow::Error>(())
            })
        },
    )
    .await;
    assert!(squat.is_err(), "{squat:?}");
    let markers = access
        .execute(&format!(
            r#"{{AgentSessionInterrupt(filter:{{session_doc_id:{{_eq:"{session_doc}"}}}}){{generation}}}}"#
        ))
        .await
        .unwrap();
    assert_eq!(
        markers["data"]["AgentSessionInterrupt"],
        json!([{"generation": 0}])
    );
    node.shutdown().await.unwrap();
}
