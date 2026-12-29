use super::*;
use crate::identity::{KeyIdentity, NodeIdentity};
use serde_json::json;
use std::sync::Arc;

#[nuclei::test]
async fn publication_matches_atomic_session_child_model() {
    for case in gents_lean_vocab::families::session_child_recovery_cases::cases() {
        let name = case.input.name.as_str();
        let home = tempfile::tempdir().unwrap();
        let runtime = KeyIdentity::load_or_create(home.path().join("node"), None).unwrap();
        let binding = crate::identity::provision_agent_identity(&runtime).unwrap();
        let agent = crate::identity::resolve_agent_identity(&runtime, &binding).unwrap();
        let reader = KeyIdentity::load_or_create(home.path().join("reader"), None).unwrap();
        let node = Arc::new(
            defra_node::Node::builder()
                .with_node_identity_did(runtime.did())
                .build()
                .await
                .unwrap(),
        );
        crate::schema::ensure_runtime_schemas(&node).await.unwrap();
        let actor = identity::Did::new(agent.did()).unwrap();
        let access =
            ConfigAccess::local_managed_agent(node.clone(), actor.clone(), agent.as_ref()).unwrap();
        let reader_access =
            ConfigAccess::local_as(node.clone(), identity::Did::new(reader.did()).unwrap());
        let session = access.write("test.child.session", &crate::test_support::filed_rows_as(&access, &format!(
            r#"mutation {{ create_AgentSession(input: {{node_did: "{}", session_id: "child-test", agent_did: "{}", created_at: "2026-11-04T00:00:00Z"}}) {{_docID}} }}"#, runtime.did(), agent.did())).await).await.unwrap();
        let session_doc = crate::graphql::created_doc_id(&session, "AgentSession").unwrap();
        access
            .add_actor_relationship(
                "AgentSession",
                &session_doc,
                "reader",
                &identity::Did::new(reader.did()).unwrap(),
            )
            .await
            .unwrap();
        let creator = if name == "wrong_owner" {
            reader.did()
        } else {
            agent.did()
        };
        let runtime_did = runtime.did().to_owned();
        let agent_did = agent.did().to_owned();
        let message = access.transact_write("test.child.create", |txn| {
            let session_doc = &session_doc;
            let runtime_did = &runtime_did;
            let agent_did = &agent_did;
            Box::pin(async move {
                let response = txn.execute_with_variables(
                    "mutation($input: AgentMessageMutationInputArg!) { create_AgentMessage(input: $input) { _docID } }",
                    &json!({"input": {"node_did": runtime_did, "session_id": "child-test", "_filed_underID": session_doc, "session_doc_id": session_doc,
                        "agent_did": agent_did, "creator_did": creator, "parent_linked": case.input.parent_linked,
                        "message_key": "child-test", "sequence": 1, "role": "assistant", "created_at": "2026-11-04T00:00:00Z"}}),
                ).await?;
                Ok::<_, anyhow::Error>(crate::graphql::created_doc_id(&response, "AgentMessage")?)
            })
        }).await.unwrap();
        if name == "grant_failed" {
            let result = reader_access
                .transact_write("test.child.denied_grant", |txn| {
                    let message = &message;
                    let session_doc = &session_doc;
                    Box::pin(async move {
                        txn.add_resource_relationship(
                            "AgentMessage",
                            message,
                            "parent",
                            "sessions",
                            session_doc,
                        )
                        .await?;
                        Ok::<_, anyhow::Error>(())
                    })
                })
                .await;
            assert!(result.is_err());
        } else if name == "complete" {
            let reached = Arc::new(nuclei::sync::Notify::new());
            let release = Arc::new(nuclei::sync::Notify::new());
            let target = SessionChildTarget::message(&message);
            let paused = ConfigApplyTxn::with_successful_mutation_pause_at(
                1,
                reached.clone(),
                release.clone(),
                publish_session_children_with_access(
                    &access,
                    runtime.did(),
                    &actor,
                    "child-test",
                    std::slice::from_ref(&target),
                ),
            );
            let mut paused = std::pin::pin!(paused);
            nuclei::select! {
                _ = reached.notified() => {},
                _ = &mut paused => panic!("foreground publication did not reach its marker"),
            }
            recover_agent_session_child_relationships_with_access(&access, runtime.did(), &actor)
                .await
                .unwrap();
            release.notify_one();
            let (result, hit) = paused.await;
            assert!(hit);
            result.unwrap();
        } else {
            if name == "completed_revoked" {
                access
                    .delete_resource_relationship(
                        "AgentMessage",
                        &message,
                        "parent",
                        "sessions",
                        &session_doc,
                    )
                    .await
                    .unwrap();
            }
            let target = SessionChildTarget::message(&message);
            let future = publish_session_children_with_access(
                &access,
                runtime.did(),
                &actor,
                "child-test",
                std::slice::from_ref(&target),
            );
            if name == "mark_failed" {
                let (result, count) =
                    ConfigApplyTxn::with_successful_mutation_failure_at(Some(1), future).await;
                assert!(result.is_err());
                assert_eq!(count, 1);
            } else {
                future.await.unwrap();
            }
        }
        let query = format!(
            r#"{{ AgentMessage(filter: {{_docID: {{_eq: "{}"}}}}) {{_docID parent_linked}} }}"#,
            escape_graphql_string(&message)
        );
        let actual = access.execute(&query).await.unwrap();
        let linked = actual["data"]["AgentMessage"][0]["parent_linked"]
            .as_bool()
            .unwrap();
        let visible = reader_access.execute(&query).await.unwrap()["data"]["AgentMessage"]
            .as_array()
            .unwrap()
            .len()
            == 1;
        case.check(
            gents_lean_vocab::families::session_child_recovery_cases::RecoveryOutput {
                granted: visible,
                linked,
            },
        );
        node.shutdown().await.unwrap();
    }
}

/// Recovery reads its pending children a page at a time: every child of a
/// session with more than two pages pending is linked, none twice.
#[nuclei::test]
async fn recovery_links_every_pending_child_across_pages() {
    const CHILDREN: usize = 130;
    let home = tempfile::tempdir().unwrap();
    let runtime = KeyIdentity::load_or_create(home.path().join("node"), None).unwrap();
    let binding = crate::identity::provision_agent_identity(&runtime).unwrap();
    let agent = crate::identity::resolve_agent_identity(&runtime, &binding).unwrap();
    let node = Arc::new(
        defra_node::Node::builder()
            .with_node_identity_did(runtime.did())
            .build()
            .await
            .unwrap(),
    );
    crate::schema::ensure_runtime_schemas(&node).await.unwrap();
    let actor = identity::Did::new(agent.did()).unwrap();
    let access =
        ConfigAccess::local_managed_agent(node.clone(), actor.clone(), agent.as_ref()).unwrap();
    let session = access
        .write_with_variables(
            "test.child.session",
            "mutation($input: AgentSessionMutationInputArg!) { create_AgentSession(input: $input) { _docID } }",
            &json!({"input": crate::test_support::filed_input_as(&access, "AgentSession", json!({"node_did": runtime.did(), "session_id": "paged", "agent_did": agent.did(),
                "created_at": "2026-11-04T00:00:00Z"})).await}),
        )
        .await
        .unwrap();
    let session_doc = crate::graphql::created_doc_id(&session, "AgentSession").unwrap();
    let (runtime_did, agent_did) = (runtime.did().to_owned(), agent.did().to_owned());
    access
        .transact_write("test.child.create", |txn| {
            let (session_doc, runtime_did, agent_did) = (&session_doc, &runtime_did, &agent_did);
            Box::pin(async move {
                for sequence in 0..CHILDREN {
                    txn.execute_with_variables(
                        "mutation($input: AgentMessageMutationInputArg!) { create_AgentMessage(input: $input) { _docID } }",
                        &json!({"input": {"node_did": runtime_did, "session_id": "paged",
                            "_filed_underID": session_doc, "session_doc_id": session_doc, "agent_did": agent_did, "creator_did": agent_did,
                            "parent_linked": false, "message_key": format!("paged-{sequence}"),
                            "sequence": sequence, "role": "assistant", "created_at": "2026-11-04T00:00:00Z"}}),
                    )
                    .await?;
                }
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();

    let recovered =
        recover_agent_session_child_relationships_with_access(&access, runtime.did(), &actor)
            .await
            .unwrap();
    assert_eq!(recovered, CHILDREN);
    let rows = access
        .execute(r#"{ AgentMessage(filter: {session_id: {_eq: "paged"}}) { parent_linked } }"#)
        .await
        .unwrap();
    let rows = rows["data"]["AgentMessage"].as_array().unwrap();
    assert_eq!(rows.len(), CHILDREN);
    assert!(rows.iter().all(|row| row["parent_linked"] == json!(true)));
    node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn targeted_publication_links_multiple_collections_and_ignores_untargeted_siblings() {
    let home = tempfile::tempdir().unwrap();
    let runtime = KeyIdentity::load_or_create(home.path().join("node"), None).unwrap();
    let binding = crate::identity::provision_agent_identity(&runtime).unwrap();
    let agent = crate::identity::resolve_agent_identity(&runtime, &binding).unwrap();
    let reader = KeyIdentity::load_or_create(home.path().join("reader"), None).unwrap();
    let node = Arc::new(
        defra_node::Node::builder()
            .with_node_identity_did(runtime.did())
            .build()
            .await
            .unwrap(),
    );
    crate::schema::ensure_runtime_schemas(&node).await.unwrap();
    let actor = identity::Did::new(agent.did()).unwrap();
    let access =
        ConfigAccess::local_managed_agent(node.clone(), actor.clone(), agent.as_ref()).unwrap();
    let reader_access =
        ConfigAccess::local_as(node.clone(), identity::Did::new(reader.did()).unwrap());
    let session = access
        .write_with_variables(
            "test.targeted.session",
            "mutation($input: AgentSessionMutationInputArg!) { create_AgentSession(input: $input) { _docID } }",
            &json!({"input": crate::test_support::filed_input_as(&access, "AgentSession", json!({"node_did": runtime.did(), "session_id": "targeted", "agent_did": agent.did(),
                "created_at": "2026-11-04T00:00:00Z"})).await}),
        )
        .await
        .unwrap();
    let session_doc = crate::graphql::created_doc_id(&session, "AgentSession").unwrap();
    access
        .add_actor_relationship(
            "AgentSession",
            &session_doc,
            "reader",
            &identity::Did::new(reader.did()).unwrap(),
        )
        .await
        .unwrap();

    let (runtime_did, agent_did) = (runtime.did().to_owned(), agent.did().to_owned());
    let (targeted_msg, sibling_msg, segment, tool_call, goal) = access
        .transact_write("test.targeted.create_children", |txn| {
            let (session_doc, runtime_did, agent_did) = (&session_doc, &runtime_did, &agent_did);
            Box::pin(async move {
                let m1 = txn.execute_with_variables(
                    "mutation($input: AgentMessageMutationInputArg!) { create_AgentMessage(input: $input) { _docID } }",
                    &json!({"input": {"node_did": runtime_did, "session_id": "targeted", "_filed_underID": session_doc, "session_doc_id": session_doc,
                        "agent_did": agent_did, "creator_did": agent_did, "parent_linked": false,
                        "message_key": "targeted-1", "sequence": 1, "role": "assistant", "created_at": "2026-11-04T00:00:00Z"}}),
                ).await?;
                let m2 = txn.execute_with_variables(
                    "mutation($input: AgentMessageMutationInputArg!) { create_AgentMessage(input: $input) { _docID } }",
                    &json!({"input": {"node_did": runtime_did, "session_id": "targeted", "_filed_underID": session_doc, "session_doc_id": session_doc,
                        "agent_did": agent_did, "creator_did": agent_did, "parent_linked": false,
                        "message_key": "untargeted-sibling", "sequence": 2, "role": "assistant", "created_at": "2026-11-04T00:00:00Z"}}),
                ).await?;
                let seg = txn.execute_with_variables(
                    "mutation($input: AgentOutputSegmentMutationInputArg!) { create_AgentOutputSegment(input: $input) { _docID } }",
                    &json!({"input": {"node_did": runtime_did, "session_id": "targeted", "_filed_underID": session_doc, "session_doc_id": session_doc,
                        "agent_did": agent_did, "creator_did": agent_did, "parent_linked": false,
                        "request_doc_id": "req-1", "source": {"kind": "authored", "key": "targeted-seg"},
                        "writer": {"kind": "tool_execution", "tool_call_doc_id": "tool-1"}, "ordinal": 0, "payload": "ok",
                        "created_at": "2026-11-04T00:00:00Z"}}),
                ).await?;
                let tool = txn.execute_with_variables(
                    "mutation($input: AgentToolCallMutationInputArg!) { create_AgentToolCall(input: $input) { _docID } }",
                    &json!({"input": {"node_did": runtime_did, "session_id": "targeted", "_filed_underID": session_doc, "session_doc_id": session_doc,
                        "agent_did": agent_did, "creator_did": agent_did, "parent_linked": false,
                        "tool_call_key": "targeted-tool-1", "request_id": "req-1", "request_doc_id": "req-1",
                        "tool_name": "echo", "tool_call_id": "call-1", "lifecycle_state": "pending", "await_mode": "foreground"}}),
                ).await?;
                let goal = txn.execute_with_variables(
                    "mutation($input: GoalMutationInputArg!) { create_Goal(input: $input) { _docID } }",
                    &json!({"input": {"goal_id": "targeted-goal-1", "node_did": runtime_did, "session_id": "targeted",
                        "_filed_underID": session_doc, "session_doc_id": session_doc, "agent_did": agent_did, "creator_did": agent_did, "parent_linked": false,
                        "objective": "Verify targeted link", "status": "active",
                        "created_at": "2026-11-04T00:00:00Z", "updated_at": "2026-11-04T00:00:00Z"}}),
                ).await?;
                Ok::<_, anyhow::Error>((
                    crate::graphql::created_doc_id(&m1, "AgentMessage")?,
                    crate::graphql::created_doc_id(&m2, "AgentMessage")?,
                    crate::graphql::created_doc_id(&seg, "AgentOutputSegment")?,
                    crate::graphql::created_doc_id(&tool, "AgentToolCall")?,
                    crate::graphql::created_doc_id(&goal, "Goal")?,
                ))
            })
        })
        .await
        .unwrap();

    assert_eq!(
        publish_session_children_with_access(&access, runtime.did(), &actor, "targeted", &[])
            .await
            .unwrap(),
        0
    );

    let targets = vec![
        SessionChildTarget::message(&targeted_msg),
        SessionChildTarget::message(&targeted_msg),
        SessionChildTarget::output_segment(&segment),
        SessionChildTarget::tool_call(&tool_call),
        SessionChildTarget::goal(&goal),
    ];
    use crate::subscription_source::{access_changed, current_auth_rev, subscribe_collections};
    let mut messages = subscribe_collections(&node, ["AgentMessage"]).unwrap();
    let mut interrupts = subscribe_collections(&node, ["AgentSessionInterrupt"]).unwrap();
    let rev = current_auth_rev(&node);
    let published =
        publish_session_children_with_access(&access, runtime.did(), &actor, "targeted", &targets)
            .await
            .unwrap();
    assert_eq!(published, 4);
    assert_eq!(current_auth_rev(&node), rev + 1);
    assert!(access_changed(&messages.try_recv().unwrap()));
    assert!(
        interrupts.try_recv().is_err(),
        "linking session children woke a watcher of another collection"
    );

    assert_eq!(
        publish_session_children_with_access(&access, runtime.did(), &actor, "targeted", &targets,)
            .await
            .unwrap(),
        0
    );

    let reader_msgs = reader_access
        .execute(r#"{ AgentMessage(filter: { session_id: { _eq: "targeted" } }) { _docID } }"#)
        .await
        .unwrap()["data"]["AgentMessage"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(
        reader_msgs, 2,
        "a message is readable from the session it is filed under"
    );

    let sibling_row = access
        .execute(&format!(
            r#"{{ AgentMessage(docID: "{}") {{ parent_linked }} }}"#,
            escape_graphql_string(&sibling_msg)
        ))
        .await
        .unwrap();
    assert_eq!(
        sibling_row["data"]["AgentMessage"][0]["parent_linked"],
        json!(false)
    );

    assert_eq!(
        recover_agent_session_child_relationships_with_access(&access, runtime.did(), &actor)
            .await
            .unwrap(),
        1
    );
    let sibling_after = access
        .execute(&format!(
            r#"{{ AgentMessage(docID: "{}") {{ parent_linked }} }}"#,
            escape_graphql_string(&sibling_msg)
        ))
        .await
        .unwrap();
    assert_eq!(
        sibling_after["data"]["AgentMessage"][0]["parent_linked"],
        json!(true)
    );

    node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn recovery_batches_pending_children_and_falls_back_on_mixed_batch_error() {
    assert!(inline_child_publication_enabled());
    assert!(!without_child_relationship_repair(async { inline_child_publication_enabled() }).await);

    let home = tempfile::tempdir().unwrap();
    let runtime = KeyIdentity::load_or_create(home.path().join("node"), None).unwrap();
    let binding = crate::identity::provision_agent_identity(&runtime).unwrap();
    let agent = crate::identity::resolve_agent_identity(&runtime, &binding).unwrap();
    let reader = KeyIdentity::load_or_create(home.path().join("reader"), None).unwrap();
    let node = Arc::new(
        defra_node::Node::builder()
            .with_node_identity_did(runtime.did())
            .build()
            .await
            .unwrap(),
    );
    crate::schema::ensure_runtime_schemas(&node).await.unwrap();
    let actor = identity::Did::new(agent.did()).unwrap();
    let access =
        ConfigAccess::local_managed_agent(node.clone(), actor.clone(), agent.as_ref()).unwrap();
    let reader_access =
        ConfigAccess::local_as(node.clone(), identity::Did::new(reader.did()).unwrap());
    let session = access
        .write_with_variables(
            "test.batch.session",
            "mutation($input: AgentSessionMutationInputArg!) { create_AgentSession(input: $input) { _docID } }",
            &json!({"input": crate::test_support::filed_input_as(&access, "AgentSession", json!({"node_did": runtime.did(), "session_id": "batched", "agent_did": agent.did(),
                "created_at": "2026-11-04T00:00:00Z"})).await}),
        )
        .await
        .unwrap();
    let session_doc = crate::graphql::created_doc_id(&session, "AgentSession").unwrap();
    access
        .add_actor_relationship(
            "AgentSession",
            &session_doc,
            "reader",
            &identity::Did::new(reader.did()).unwrap(),
        )
        .await
        .unwrap();

    let (runtime_did, agent_did, reader_did) = (
        runtime.did().to_owned(),
        agent.did().to_owned(),
        reader.did().to_owned(),
    );
    let bad_doc = access
        .transact_write("test.batch.create", |txn| {
            let (session_doc, runtime_did, agent_did, reader_did) =
                (&session_doc, &runtime_did, &agent_did, &reader_did);
            Box::pin(async move {
                for sequence in 0..18 {
                    txn.execute_with_variables(
                        "mutation($input: AgentMessageMutationInputArg!) { create_AgentMessage(input: $input) { _docID } }",
                        &json!({"input": {"node_did": runtime_did, "session_id": "batched",
                            "_filed_underID": session_doc, "session_doc_id": session_doc, "agent_did": agent_did, "creator_did": agent_did,
                            "parent_linked": false, "message_key": format!("batch-ok-{sequence}"),
                            "sequence": sequence, "role": "assistant", "created_at": "2026-11-04T00:00:00Z"}}),
                    )
                    .await?;
                }
                let bad = txn
                    .execute_with_variables(
                        "mutation($input: AgentMessageMutationInputArg!) { create_AgentMessage(input: $input) { _docID } }",
                        &json!({"input": {"node_did": runtime_did, "session_id": "batched",
                            "_filed_underID": session_doc, "session_doc_id": session_doc, "agent_did": agent_did, "creator_did": reader_did,
                            "parent_linked": false, "message_key": "batch-bad-owner",
                            "sequence": 99, "role": "assistant", "created_at": "2026-11-04T00:00:00Z"}}),
                    )
                    .await?;
                Ok::<_, anyhow::Error>(crate::graphql::created_doc_id(&bad, "AgentMessage")?)
            })
        })
        .await
        .unwrap();

    let (recovered, rel_trace) = ConfigApplyTxn::with_relationship_change_failure(
        Some(crate::config_client::RelationshipMatch {
            collection: Some("AgentMessage"),
            relation: Some("parent"),
            kind: Some(crate::config_client::RelationshipChangeKind::Add),
            nth: 3,
        }),
        recover_agent_session_child_relationships_with_access(&access, runtime.did(), &actor),
    )
    .await;
    let recovered = recovered.unwrap();
    assert_eq!(recovered, 18);
    assert_eq!(
        rel_trace.len(),
        21,
        "expected batch-1 abort at #3, 16 fallback retries, and 2 in batch 2; got {rel_trace:?}"
    );

    let goal_reject = access
        .transact_write("test.batch.reject_goal_inline", |txn| {
            let session_doc = &session_doc;
            Box::pin(async move {
                stage_created_session_child_in_txn(
                    txn,
                    SessionChildCollection::Goal,
                    "bae-fake-goal",
                    session_doc,
                )
                .await
            })
        })
        .await;
    assert!(
        goal_reject.is_err(),
        "stage_created_session_child_in_txn must reject Goal without explicit working_agent"
    );

    let reader_rows = reader_access
        .execute(r#"{ AgentMessage(filter: { session_id: { _eq: "batched" } }) { _docID } }"#)
        .await
        .unwrap()["data"]["AgentMessage"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(
        reader_rows, 19,
        "every message is readable from the session it is filed under"
    );

    let bad_row = access
        .execute(&format!(
            r#"{{ AgentMessage(docID: "{}") {{ parent_linked }} }}"#,
            escape_graphql_string(&bad_doc)
        ))
        .await
        .unwrap();
    assert_eq!(
        bad_row["data"]["AgentMessage"][0]["parent_linked"],
        json!(false)
    );

    node.shutdown().await.unwrap();
}
