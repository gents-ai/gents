use super::*;
use crate::request::lifecycle::RequestLifecycle;
use crate::test_support::{fixture, fixture_access, fixture_query, fixture_with_ids, FixtureGuard};
use std::{sync::Arc, time::Duration};

async fn fixture_insert_child(
    access: &gents_store::config_client::ConfigAccess,
    lifecycle: &RequestLifecycle,
    document: &str,
    variables: &serde_json::Value,
    collection: &str,
) -> serde_json::Value {
    let session = gents_store::graphql::escape_graphql_string(&lifecycle.request().session_id);
    let rows = access.execute(&format!(r#"{{ AgentSession(filter: {{session_id: {{_eq: "{session}"}}}}, limit: 1) {{ _docID }} }}"#)).await.unwrap();
    let session_doc = rows["data"]["AgentSession"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    access
        .transact_write("test.canonical_stream.insert_child", |txn| {
            let session_doc = &session_doc;
            Box::pin(async move {
                let mut variables = variables.clone();
                variables["input"]["_filed_underID"] = session_doc.as_str().into();
                let response = txn.execute_with_variables(document, &variables).await?;
                let doc = gents_store::graphql::created_doc_id(&response, collection)?;
                txn.add_resource_relationship(collection, &doc, "parent", "sessions", session_doc)
                    .await?;
                Ok::<_, anyhow::Error>(response)
            })
        })
        .await
        .unwrap()
}

#[nuclei::test]
async fn authored_publication_replays_and_reconstructs_exact_message() {
    use gents_store::identity::NodeIdentity;

    let signed_home = gents_documents::test_support::SignedHome::start(
        "canonical-authored",
        crate::test_support::no_lifecycle_plugins(),
    )
    .await;
    let binding = gents_inference::test_support::default_agent(&signed_home).await;
    let claimed = crate::test_support::ClaimedRequest::client_signed(&signed_home, &binding)
        .ids("request-authored", "session-authored")
        .drive(crate::test_support::Stage::Executing)
        .await;
    let message = gents_protocol::message::Message::user("continue ✓");
    let first = claimed
        .writer()
        .publish_authored_message(&claimed.lifecycle, "reminder:0", &message)
        .await
        .unwrap();
    let replay = claimed
        .writer()
        .publish_authored_message(&claimed.lifecycle, "reminder:0", &message)
        .await
        .unwrap();
    assert_eq!(first, replay);
    let (_, reconstructed) = crate::session::load_canonical_message(
        &claimed.agent_access,
        &first,
        signed_home.node_did(),
        Some(signed_home.user.did()),
    )
    .await
    .unwrap();
    assert_eq!(reconstructed, message);
    signed_home
        .store
        .node
        .shutdown()
        .await
        .expect("shut down test node");
}

#[nuclei::test]
async fn selected_history_missing_later_payload_never_returns_a_shortened_prefix() {
    use gents_protocol::output::rows::{
        transcript_message_create_variables, CREATE_AGENT_MESSAGE_MUTATION,
    };
    use gents_protocol::output::{
        MessageBlock, MessagePublication, MessageRole, OutputOutcome, PayloadPresentation,
        PayloadRef, PresentedPayload, TranscriptMessage,
    };
    let (node, _db, lifecycle, writer) = fixture_with_ids(
        "incomplete-history",
        "incomplete-request",
        "incomplete-session",
    )
    .await;
    let access = fixture_access(&node, &lifecycle);
    writer
        .publish_authored_message(
            &lifecycle,
            "prompt",
            &gents_protocol::message::Message::user("first complete input"),
        )
        .await
        .unwrap();
    assert_eq!(
        crate::session::load_history_with_access(
            &access,
            "incomplete-session",
            &lifecycle.request().node_did,
            lifecycle.request().requester_did.as_deref()
        )
        .await
        .unwrap()
        .len(),
        1
    );
    let header = TranscriptMessage {
        native_request_id: None,
        message_key: "later-input".into(),
        session_id: "incomplete-session".into(),
        node_did: lifecycle.request().node_did.clone(),
        requester_did: lifecycle.request().requester_did.clone(),
        request_doc_id: Some(lifecycle.request().doc_id.clone()),
        publication: MessagePublication::RequestExecution {
            execution_generation: "later-generation".into(),
        },
        outcome: OutputOutcome::Complete,
        sequence: 100,
        role: MessageRole::User,
        native_id: None,
        blocks: vec![MessageBlock::Text {
            text: PresentedPayload {
                output: PayloadRef {
                    close_doc_id: "not-yet-replicated-close".into(),
                    stream: 0,
                },
                presentation: PayloadPresentation::Full,
            },
        }],
        created_at: chrono::Utc::now().to_rfc3339(),
    };
    fixture_insert_child(
        &access,
        &lifecycle,
        CREATE_AGENT_MESSAGE_MUTATION,
        &transcript_message_create_variables(&header).unwrap(),
        "AgentMessage",
    )
    .await;
    let error = crate::session::load_history_with_access(
        &access,
        "incomplete-session",
        &lifecycle.request().node_did,
        lifecycle.request().requester_did.as_deref(),
    )
    .await
    .expect_err("missing later payload must fail the complete selection");
    assert!(
        format!("{error:#}").contains("not-yet-replicated-close"),
        "{error:#}"
    );
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn pending_batch_deadline_is_fixed_and_idle_has_no_timer() {
    let (_node, _path, lifecycle, mut writer) = fixture("batch-deadline").await;
    writer.batch_interval = Duration::from_secs(30);
    let request = lifecycle.request().doc_id.as_str();
    assert_eq!(writer.next_flush_deadline(request).await, None);
    assert!(writer.write_tokens(request, "first").await.unwrap());
    assert_eq!(writer.next_flush_deadline(request).await, None);
    assert!(!writer.write_tokens(request, " buffered").await.unwrap());
    let due = writer.next_flush_deadline(request).await.unwrap();
    assert!(!writer.write_tokens(request, " more").await.unwrap());
    assert_eq!(writer.next_flush_deadline(request).await, Some(due));
    assert!(writer.flush_pending(request).await.unwrap());
    assert_eq!(writer.next_flush_deadline(request).await, None);
}

fn provider_segment_for_message(
    lifecycle: &RequestLifecycle,
    message: &gents_protocol::message::Message,
    created_at: String,
) -> (
    gents_protocol::output::OutputSegment,
    Arc<super::native_encoding::EncodedNativeMessage>,
) {
    use gents_protocol::output::{OutputSegment, OutputSource, OutputWriter, SegmentRun};
    let encoded = Arc::new(super::native_encoding::encode_native_message(message).unwrap());
    let mut payload = String::new();
    let runs = encoded
        .streams
        .iter()
        .enumerate()
        .map(|(stream, encoded)| {
            payload.push_str(&encoded.payload);
            SegmentRun {
                stream: u32::try_from(stream).unwrap(),
                bytes: u32::try_from(encoded.payload.len()).unwrap(),
                declaration: Some(encoded.declaration.clone()),
            }
        })
        .collect::<Vec<_>>();
    let request = lifecycle.request();
    (
        OutputSegment {
            node_did: request.node_did.clone(),
            requester_did: request.requester_did.clone(),
            session_id: request.session_id.clone(),
            request_doc_id: request.doc_id.clone(),
            source: OutputSource::ProviderTurn {
                scope: "inference.1".parse().unwrap(),
                turn_index: 0,
                attempt: 0,
            },
            writer: OutputWriter::RequestExecution {
                execution_generation: lifecycle.execution_generation().unwrap().to_owned(),
            },
            ordinal: (!runs.is_empty()).then_some(0),
            runs,
            stream_bytes_after: None,
            payload,
            close: None,
            created_at,
        },
        encoded,
    )
}

#[nuclei::test]
async fn first_publication_rejects_native_message_that_differs_from_reconstruction() {
    let (node, path, lifecycle, _writer) = fixture("first-native-mismatch").await;
    let actual = gents_protocol::message::Message::assistant("persisted bytes");
    let (segment, encoded) =
        provider_segment_for_message(&lifecycle, &actual, chrono::Utc::now().to_rfc3339());
    let expected = gents_protocol::message::Message::assistant("different native message");
    let error = super::canonical::publish_provider_turn_with_signer(
        &node,
        lifecycle.actor_did().unwrap(),
        lifecycle.managed_agent_signer(),
        lifecycle.execution_generation().unwrap(),
        super::canonical::ProviderPublicationPlan {
            final_flush: Some(segment),
            message_key: "provider:first-native-mismatch".into(),
            encoded,
            expected: Arc::new(expected),
            tool_deadline_at: lifecycle.claimed_deadline_at().unwrap().to_rfc3339(),
            background_calls: Vec::new(),
            consumes_folded: None,
        },
    )
    .await
    .expect_err("first publication must compare reconstructed and native messages");
    assert!(format!("{error:#}").contains("first publication native message changed"));
    let rows = fixture_query(&fixture_access(&node, &lifecycle), &format!(
            r#"{{ AgentMessage(filter: {{ request_doc_id: {{ _eq: "{}" }} }}) {{ _docID }} AgentOutputSegment(filter: {{ request_doc_id: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
            gents_store::graphql::escape_graphql_string(&lifecycle.request().doc_id),
            gents_store::graphql::escape_graphql_string(&lifecycle.request().doc_id),
        ))
        .await;
    assert!(rows.data.as_ref().unwrap()["AgentMessage"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(rows.data.as_ref().unwrap()["AgentOutputSegment"]
        .as_array()
        .unwrap()
        .is_empty());
    node.shutdown().await.expect("shut down test node");
    drop(path);
}

async fn publish_tool_turn_for_rollback_test(
    node: &Arc<EmbeddedNode>,
    lifecycle: &RequestLifecycle,
    message: &gents_protocol::message::Message,
) -> anyhow::Result<super::canonical::PublishedProviderTurn> {
    let (segment, encoded) =
        provider_segment_for_message(lifecycle, message, chrono::Utc::now().to_rfc3339());
    let plan = super::canonical::ProviderPublicationPlan {
        final_flush: Some(segment),
        message_key: "provider:mutation-rollback".into(),
        encoded,
        expected: Arc::new(message.clone()),
        tool_deadline_at: lifecycle.claimed_deadline_at().unwrap().to_rfc3339(),
        background_calls: Vec::new(),
        consumes_folded: None,
    };
    super::canonical::publish_provider_turn_with_signer(
        node,
        lifecycle.actor_did().unwrap(),
        lifecycle.managed_agent_signer(),
        lifecycle.execution_generation().unwrap(),
        plan,
    )
    .await
}

#[nuclei::test]
async fn publication_and_replay_read_only_the_selected_source() {
    let (node, path, lifecycle, writer) = fixture("publication-single-scan").await;
    for index in 0..3 {
        writer
            .publish_authored_message(
                &lifecycle,
                &format!("authored-{index}"),
                &gents_protocol::message::Message::user(format!("earlier-{index}")),
            )
            .await
            .unwrap();
    }
    let message = gents_protocol::message::Message::assistant("selected source");
    let ((published, scans), source_queries) =
        crate::session::count_source_output_queries(crate::session::count_request_output_scans(
            publish_tool_turn_for_rollback_test(&node, &lifecycle, &message),
        ))
        .await;
    let published = published.unwrap();
    assert_eq!(scans, 0);
    assert_eq!(source_queries, 1);
    let ((replayed, scans), source_queries) =
        crate::session::count_source_output_queries(crate::session::count_request_output_scans(
            publish_tool_turn_for_rollback_test(&node, &lifecycle, &message),
        ))
        .await;
    assert_eq!(scans, 0);
    assert_eq!(source_queries, 1);
    assert_eq!(published.message_doc_id, replayed.unwrap().message_doc_id);
    let query = gents_protocol::output::rows::source_output_segments_query(
        gents_protocol::output::rows::RequestOutputScope {
            node_did: &lifecycle.request().node_did,
            session_id: &lifecycle.request().session_id,
            request_doc_id: &lifecycle.request().doc_id,
        },
        &gents_protocol::output::OutputSource::ProviderTurn {
            scope: "inference.1".parse().unwrap(),
            turn_index: 0,
            attempt: 0,
        },
    )
    .unwrap();
    let explained = fixture_access(&node, &lifecycle)
        .execute(&format!("query @explain(type: execute) {query}"))
        .await
        .unwrap();
    fn document_fetches(value: &serde_json::Value) -> u64 {
        match value {
            serde_json::Value::Object(fields) => fields
                .iter()
                .map(|(key, value)| {
                    if key == "docFetches" {
                        value.as_u64().unwrap()
                    } else {
                        document_fetches(value)
                    }
                })
                .sum(),
            serde_json::Value::Array(values) => values.iter().map(document_fetches).sum(),
            _ => 0,
        }
    }
    assert_eq!(
        document_fetches(&explained["data"]["explain"]),
        2,
        "the selected source and the session it is filed under"
    );
    let history = crate::session::load_history_with_access(
        &fixture_access(&node, &lifecycle),
        &lifecycle.request().session_id,
        &lifecycle.request().node_did,
        lifecycle.request().requester_did.as_deref(),
    )
    .await
    .unwrap();
    assert_eq!(history.len(), 4);
    assert_eq!(history.last(), Some(&message));
    node.shutdown().await.expect("shut down test node");
    drop(path);
}

/// Observes the request's published children with their session-parent markers.
async fn published_children(
    node: &Arc<EmbeddedNode>,
    lifecycle: &RequestLifecycle,
) -> serde_json::Value {
    let request_doc_id = gents_store::graphql::escape_graphql_string(&lifecycle.request().doc_id);
    let response = fixture_query(&fixture_access(node, lifecycle), &format!(
        r#"{{
            AgentOutputSegment(filter: {{ request_doc_id: {{ _eq: "{request_doc_id}" }} }}) {{ _docID parent_linked }}
            AgentToolCall(filter: {{ request_doc_id: {{ _eq: "{request_doc_id}" }} }}) {{ _docID parent_linked }}
            AgentMessage(filter: {{ request_doc_id: {{ _eq: "{request_doc_id}" }} }}) {{ _docID parent_linked }}
            AgentRequest(filter: {{ _docID: {{ _eq: "{request_doc_id}" }} }}, limit: 1) {{
                {}
            }}
        }}"#,
        gents_protocol::row::AGENT_REQUEST_FIELDS,
    )).await;
    assert!(!response.has_errors(), "{:?}", response.errors);
    response.data.unwrap()
}

fn child_ids(children: &serde_json::Value) -> Vec<String> {
    ["AgentOutputSegment", "AgentToolCall", "AgentMessage"]
        .iter()
        .flat_map(|collection| children[*collection].as_array().unwrap().iter())
        .map(|row| row["_docID"].as_str().unwrap().to_owned())
        .collect()
}

fn child_links(children: &serde_json::Value) -> Vec<bool> {
    ["AgentOutputSegment", "AgentToolCall", "AgentMessage"]
        .iter()
        .flat_map(|collection| children[*collection].as_array().unwrap().iter())
        .map(|row| row["parent_linked"].as_bool().unwrap())
        .collect()
}

/// The publication transaction commits its rows and inline session-parent
/// relationships together in one write transaction. A failure at any mutation
/// rolls back completely; when a legacy/unrepaired child commits with
/// `parent_linked: false`, the next unfaulted replay links it exactly once
/// (`Identity.SessionChild.recoverSessionChild`).
#[nuclei::test]
async fn every_successful_publication_mutation_rolls_back_if_the_transaction_fails() {
    use gents_protocol::message::{AssistantContent, Message, ToolCall, ToolFunction};

    let message = Message::Assistant {
        request_id: None,
        id: Some("provider-message".into()),
        content: vec![AssistantContent::ToolCall(ToolCall {
            raw_arguments: None,
            id: "tool-1".into(),
            call_id: Some("provider-call".into()),
            function: ToolFunction::new("read".into(), serde_json::json!({"path":"note.txt"})),
            signature: None,
            additional_params: None,
        })],
    };
    let current = fixture("mutation-rollback-0").await;
    let mut index = 1;
    let total_mutations = loop {
        let (node, _, lifecycle, _) = &current;
        let before = published_children(node, lifecycle).await;
        let (result, observed) =
            gents_store::config_client::ConfigApplyTxn::with_successful_mutation_failure_at(
                Some(index),
                publish_tool_turn_for_rollback_test(node, lifecycle, &message),
            )
            .await;
        let after = published_children(node, lifecycle).await;
        let error = match result {
            Ok(published) => {
                assert_eq!(
                    observed,
                    index - 1,
                    "a committed attempt must not pass the injected position"
                );
                let links = child_links(&after);
                assert_eq!(
                    links.len(),
                    3,
                    "the publication must commit all three session children together"
                );
                assert!(
                    links.iter().all(|linked| *linked),
                    "inline publication must mark every session child parent-linked in the creation transaction"
                );
                assert_eq!(
                    after["AgentMessage"][0]["_docID"],
                    published.message_doc_id.as_str()
                );
                let access = fixture_access(node, lifecycle);
                for (collection, doc_id) in [
                    (
                        "AgentOutputSegment",
                        after["AgentOutputSegment"][0]["_docID"].as_str().unwrap(),
                    ),
                    (
                        "AgentToolCall",
                        after["AgentToolCall"][0]["_docID"].as_str().unwrap(),
                    ),
                    (
                        "AgentMessage",
                        after["AgentMessage"][0]["_docID"].as_str().unwrap(),
                    ),
                ] {
                    let relationships = access
                        .list_document_relationships(collection, doc_id)
                        .await
                        .unwrap();
                    assert!(
                        relationships
                            .iter()
                            .any(|rel| rel.relation == "parent" && rel.subject.starts_with("sessions:")),
                        "inline publication must grant parent relationship on {collection}/{doc_id}"
                    );
                }
                break observed;
            }
            Err(error) => error,
        };
        let detail = format!("{error:?}");
        assert!(
            detail.contains(&format!(
                "injected failure after successful transaction mutation {index}"
            )) || detail.contains(&format!("InjectedMutationFailure {{ count: {index} }}")),
            "unexpected failure at mutation {index}: {detail}"
        );
        assert_eq!(observed, index, "injection must fire exactly once");
        assert_eq!(
            after, before,
            "mutation {index}: failure inside inline publication must roll back completely"
        );
        index += 1;
    };
    assert!(
        total_mutations >= 3,
        "tool-bearing publication must execute multiple writes"
    );
    let (node, path, _, _) = current;
    node.shutdown().await.expect("shut down test node");
    drop(path);

    // Verify detached replay recovery still links legacy `parent_linked: false` children.
    let (node, path, lifecycle, _) = fixture("mutation-rollback-detached-replay").await;
    let first = gents_store::config_client::session_children::without_child_relationship_repair(
        publish_tool_turn_for_rollback_test(&node, &lifecycle, &message),
    )
    .await
    .unwrap();
    let after_detached = published_children(&node, &lifecycle).await;
    let detached_links = child_links(&after_detached);
    assert_eq!(detached_links.len(), 3);
    assert!(
        detached_links.iter().all(|linked| !linked),
        "without_child_relationship_repair must defer parent linking"
    );
    let replayed = publish_tool_turn_for_rollback_test(&node, &lifecycle, &message)
        .await
        .unwrap();
    let recovered = published_children(&node, &lifecycle).await;
    assert!(child_links(&recovered).iter().all(|linked| *linked));
    assert_eq!(child_ids(&recovered), child_ids(&after_detached));
    assert_eq!(recovered["AgentRequest"], after_detached["AgentRequest"]);
    assert_eq!(replayed.message_doc_id, first.message_doc_id);
    node.shutdown().await.expect("shut down test node");
    drop(path);
}

#[nuclei::test]
async fn inline_relationship_failure_rolls_back_created_children() {
    use gents_protocol::message::{AssistantContent, Message, ToolCall, ToolFunction};
    use gents_store::config_client::{ConfigApplyTxn, RelationshipMatch};

    let message = Message::Assistant {
        request_id: None,
        id: Some("provider-message".into()),
        content: vec![AssistantContent::ToolCall(ToolCall {
            raw_arguments: None,
            id: "tool-1".into(),
            call_id: Some("provider-call".into()),
            function: ToolFunction::new("read".into(), serde_json::json!({"path":"note.txt"})),
            signature: None,
            additional_params: None,
        })],
    };
    let (node, path, lifecycle, _) = fixture("inline-rel-failure-rollback").await;
    let before = published_children(&node, &lifecycle).await;

    let (result, trace) = ConfigApplyTxn::with_relationship_change_failure(
        Some(RelationshipMatch::first("AgentMessage", "parent")),
        publish_tool_turn_for_rollback_test(&node, &lifecycle, &message),
    )
    .await;
    let error = result.expect_err("injected AgentMessage parent grant failure must abort publish");
    assert!(
        format!("{error:?}").contains("InjectedRelationshipFailure")
            || format!("{error:?}").contains("injected"),
        "unexpected error: {error:?}"
    );
    assert!(
        trace
            .iter()
            .any(|change| change.collection == "AgentMessage" && change.relation == "parent"),
        "expected inline AgentMessage parent relationship attempt in trace: {trace:?}"
    );

    let after_failure = published_children(&node, &lifecycle).await;
    assert_eq!(
        after_failure, before,
        "failed inline relationship grant must roll back all created children and never commit parent_linked: true"
    );

    let published = publish_tool_turn_for_rollback_test(&node, &lifecycle, &message)
        .await
        .unwrap();
    let after_retry = published_children(&node, &lifecycle).await;
    assert_eq!(child_links(&after_retry), vec![true, true, true]);
    assert_eq!(
        after_retry["AgentMessage"][0]["_docID"],
        published.message_doc_id.as_str()
    );
    node.shutdown().await.expect("shut down test node");
    drop(path);
}

async fn recovery_receipt_fixture(
    name: &str,
) -> (
    Arc<EmbeddedNode>,
    FixtureGuard,
    RequestLifecycle,
    DefraStreamWriter,
    gents_protocol::row::AgentRequestRow,
    String,
) {
    let (node, path, lifecycle, writer) = fixture(name).await;
    let request = lifecycle.request();
    let session = gents_store::graphql::escape_graphql_string(&request.session_id);
    let observed_session = fixture_query(&fixture_access(&node, &lifecycle), &format!(
        r#"{{ AgentSession(filter: {{session_id: {{_eq: "{session}"}}}}, limit: 1) {{ observation }} }}"#
    )).await;
    let observation = &observed_session.data.as_ref().unwrap()["AgentSession"][0]["observation"];
    assert_eq!(
        observation["latest_request"]["request_doc_id"],
        request.doc_id
    );
    let doc_id = &lifecycle.request().doc_id;
    writer
        .start_provider_attempt(doc_id, 0, 0, "inference.1".parse().unwrap())
        .await;
    writer
        .flush_native_partial(
            &lifecycle,
            &gents_protocol::message::Message::assistant("retained recovery prefix"),
        )
        .await
        .unwrap();
    let escaped = gents_store::graphql::escape_graphql_string(doc_id);
    let expiry = (chrono::Utc::now() - chrono::Duration::seconds(1)).to_rfc3339();
    let expire = fixture_access(&node, &lifecycle).write(
        "test.expire_recovery_receipt_fixture",
        &format!(
            r#"mutation {{ update_AgentRequest(filter: {{ _docID: {{ _eq: "{escaped}" }} }}, input: {{ execution_lease_expires_at: "{}" }}) {{ _docID }} }}"#,
            gents_store::graphql::escape_graphql_string(&expiry),
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        expire["data"]["update_AgentRequest"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let query = format!(
        r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{escaped}" }} }}) {{ {} }} }}"#,
        gents_protocol::row::AGENT_REQUEST_FIELDS,
    );
    let response = fixture_query(&fixture_access(&node, &lifecycle), &query).await;
    let observed = gents_store::graphql::first_row(&response, "AgentRequest")
        .unwrap()
        .unwrap();
    (node, path, lifecycle, writer, observed, expiry)
}

async fn recovery_snapshot(
    node: &Arc<EmbeddedNode>,
    lifecycle: &RequestLifecycle,
    doc_id: &str,
) -> serde_json::Value {
    let escaped = gents_store::graphql::escape_graphql_string(doc_id);
    let response = fixture_query(&fixture_access(node, lifecycle), &format!(
        r#"{{
            AgentOutputSegment(filter: {{ request_doc_id: {{ _eq: "{escaped}" }} }}) {{ _docID parent_linked }}
            AgentMessage(filter: {{ request_doc_id: {{ _eq: "{escaped}" }} }}) {{ _docID parent_linked }}
            AgentToolCall(filter: {{ request_doc_id: {{ _eq: "{escaped}" }} }}) {{ _docID parent_linked }}
            AgentSession {{ _docID observation }}
            AgentRequest(filter: {{ _docID: {{ _eq: "{escaped}" }} }}) {{ {} }}
        }}"#,
        gents_protocol::row::AGENT_REQUEST_FIELDS,
    )).await;
    assert!(!response.has_errors(), "{:?}", response.errors);
    response.data.unwrap()
}

/// Recovery commits close, publication, generation swap and session refresh in
/// one transaction; the published children's parent grants follow as the
/// detached, creator-recovered relationship phase. A failure inside the
/// transaction leaves nothing; a failure after it is converged by the caller's
/// replay, which adds no transactional mutation.
#[nuclei::test]
async fn recovery_mutations_are_atomic_and_caller_replay_has_no_transactional_mutations() {
    use crate::request::lifecycle::{
        recover_expired_generation_with_access_for_test, RecoveryResult,
    };
    use gents_store::config_client::ConfigApplyTxn;

    async fn recover(
        node: &Arc<EmbeddedNode>,
        lifecycle: &RequestLifecycle,
        observed: &gents_protocol::row::AgentRequestRow,
        expiry: &str,
        now: chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<RecoveryResult> {
        recover_expired_generation_with_access_for_test(
            &fixture_access(node, lifecycle),
            observed,
            observed.execution_generation.as_deref().unwrap(),
            expiry,
            crate::request::lifecycle::RecoveryFacts {
                fresh_generation: "recovery-atomicity-generation".into(),
                observed_now: now,
                selection_choice: None,
                expected_outcome: None,
            },
        )
        .await
    }

    let mut current = recovery_receipt_fixture("recovery-mutation-rollback-0").await;
    let mut transactional = None;
    let mut index = 1;
    loop {
        let (node, _, lifecycle, _, observed, expiry) = &current;
        // Each fixture expires its own lease; recovery observes time after it.
        let now = chrono::Utc::now();
        let doc_id = observed.doc_id.as_deref().unwrap();
        let before = recovery_snapshot(node, lifecycle, doc_id).await;
        let (result, count) = ConfigApplyTxn::with_successful_mutation_failure_at(
            Some(index),
            recover(node, lifecycle, observed, expiry, now),
        )
        .await;
        let after = recovery_snapshot(node, lifecycle, doc_id).await;
        let error = match result {
            Ok(recovered) => {
                assert_eq!(
                    count,
                    index - 1,
                    "a committed attempt must not pass the injected position"
                );
                assert_eq!(recovered, RecoveryResult::Won { published: 1 });
                assert!(child_links(&after).iter().all(|linked| *linked));
                assert_ne!(
                    after["AgentSession"], before["AgentSession"],
                    "successful recovery must update the session observation"
                );
                let (replay, writes) = ConfigApplyTxn::with_successful_mutation_failure_at(
                    None,
                    recover(node, lifecycle, observed, expiry, now),
                )
                .await;
                assert_eq!(replay.unwrap(), RecoveryResult::Won { published: 1 });
                assert_eq!(writes, 0);
                assert_eq!(recovery_snapshot(node, lifecycle, doc_id).await, after);
                break;
            }
            Err(error) => error,
        };
        let detail = format!("{error:?}");
        assert!(
            detail.contains(&format!(
                "injected failure after successful transaction mutation {index}"
            )) || detail.contains(&format!("InjectedMutationFailure {{ count: {index} }}")),
            "unexpected failure at mutation {index}: {detail}"
        );
        assert_eq!(count, index, "injection must fire exactly once");
        if after == before {
            assert!(
                transactional.is_none(),
                "mutation {index} rolled back after the recovery transaction committed"
            );
        } else {
            let committed = *transactional.get_or_insert(index - 1);
            assert!(
                committed >= 4,
                "recovery must close, publish, swap generation and refresh the session"
            );
            assert_ne!(after["AgentSession"], before["AgentSession"]);
            assert!(
                child_links(&after).iter().any(|linked| !linked),
                "mutation {index}: a failed relationship phase must leave a recoverable child"
            );
            let (replay, writes) = ConfigApplyTxn::with_successful_mutation_failure_at(
                None,
                recover(node, lifecycle, observed, expiry, now),
            )
            .await;
            assert_eq!(replay.unwrap(), RecoveryResult::Won { published: 1 });
            assert!(
                writes > 0,
                "mutation {index}: replay must link the pending children"
            );
            let recovered = recovery_snapshot(node, lifecycle, doc_id).await;
            assert!(child_links(&recovered).iter().all(|linked| *linked));
            assert_eq!(
                child_ids(&recovered),
                child_ids(&after),
                "mutation {index}: replay adds no child"
            );
            assert_eq!(recovered["AgentRequest"], after["AgentRequest"]);
            assert_eq!(recovered["AgentSession"], after["AgentSession"]);
            let (node, path, ..) = std::mem::replace(
                &mut current,
                recovery_receipt_fixture(&format!("recovery-mutation-rollback-{index}")).await,
            );
            node.shutdown().await.expect("shut down test node");
            drop(path);
        }
        index += 1;
    }
    assert!(
        transactional.is_some(),
        "recovery must publish its children's session parent relationships"
    );
    let (node, path, ..) = current;
    node.shutdown().await.expect("shut down test node");
    drop(path);
}

#[nuclei::test]
async fn post_commit_receipt_loss_replays_exact_recovered_generation_and_selection() {
    use crate::request::lifecycle::{
        recover_expired_generation_with_access_for_test, RecoveryResult,
    };
    use gents_protocol::output::{MessagePublication, TerminalOutput};
    use gents_store::config_client::ConfigApplyTxn;

    let (node, path, lifecycle, _writer, observed, expiry) =
        recovery_receipt_fixture("recovery-receipt-loss").await;
    let access = fixture_access(&node, &lifecycle);
    let request_doc_id = observed.doc_id.as_deref().unwrap();
    let old_generation = observed.execution_generation.as_deref().unwrap();
    let fresh_generation = "recovery-receipt-loss-generation";
    assert_ne!(old_generation, fresh_generation);
    let observed_now = chrono::Utc::now();
    let request = gents_store::graphql::escape_graphql_string(request_doc_id);
    let query = format!(
        r#"{{
            AgentOutputSegment(filter: {{ request_doc_id: {{ _eq: "{request}" }} }}, order: {{ ordinal: ASC }}) {{ _docID ordinal source writer runs payload close created_at }}
            AgentMessage(filter: {{ request_doc_id: {{ _eq: "{request}" }} }}) {{ _docID message_key sequence publication outcome role blocks created_at }}
            AgentToolCall(filter: {{ request_doc_id: {{ _eq: "{request}" }} }}) {{ _docID lifecycle_state }}
            AgentRequest(filter: {{ _docID: {{ _eq: "{request}" }} }}) {{ {} lifecycle_state terminal_output failure_reason terminalized_at }}
            AgentSession {{ _docID observation }}
        }}"#,
        gents_protocol::row::AGENT_REQUEST_FIELDS,
    );
    let snapshot = || async {
        fixture_query(&fixture_access(&node, &lifecycle), &query)
            .await
            .data
            .expect("recovery query data")
    };
    let before = snapshot().await;
    assert!(before["AgentMessage"].as_array().unwrap().is_empty());
    let original_segments = before["AgentOutputSegment"].as_array().unwrap();
    assert_eq!(original_segments.len(), 1);
    let original = &original_segments[0];
    assert!(original["close"].is_null());
    let recover = || {
        recover_expired_generation_with_access_for_test(
            &access,
            &observed,
            old_generation,
            &expiry,
            crate::request::lifecycle::RecoveryFacts {
                fresh_generation: fresh_generation.into(),
                observed_now,
                selection_choice: None,
                expected_outcome: None,
            },
        )
    };
    let (first, fault_fired) = ConfigApplyTxn::with_post_commit_receipt_loss(recover()).await;
    assert!(
        fault_fired,
        "the committed recovery receipt must be lost once"
    );
    assert_eq!(first.unwrap(), RecoveryResult::Won { published: 1 });

    let committed = snapshot().await;
    let headers = committed["AgentMessage"].as_array().unwrap();
    assert_eq!(
        headers.len(),
        1,
        "nonempty prefix must publish one recovery header"
    );
    assert!(
        !headers[0]["blocks"].as_array().unwrap().is_empty(),
        "recovery header must retain the flushed provider prefix"
    );
    let committed_segments = committed["AgentOutputSegment"].as_array().unwrap();
    assert_eq!(
        committed_segments.len(),
        before["AgentOutputSegment"].as_array().unwrap().len() + 1,
        "recovery must close the unclosed provider prefix"
    );
    assert!(
        committed_segments.contains(original),
        "recovery must retain the exact original flush"
    );
    let closing = committed_segments
        .iter()
        .find(|row| row["_docID"] != original["_docID"])
        .expect("recovery creates one new closing segment");
    assert!(!closing["close"].is_null());
    assert_eq!(closing["source"], original["source"]);
    assert_eq!(closing["writer"], original["writer"]);
    let header_doc_id = headers[0]["_docID"].as_str().unwrap();
    let publication: MessagePublication =
        serde_json::from_value(headers[0]["publication"].clone()).unwrap();
    assert!(matches!(
        publication,
        MessagePublication::RequestRecovery { execution_generation }
            if execution_generation == fresh_generation
    ));
    assert_eq!(headers[0]["outcome"], "partial");
    let request = &committed["AgentRequest"][0];
    assert_eq!(request["lifecycle_state"], "failed");
    assert_eq!(request["execution_generation"], fresh_generation);
    let selection: TerminalOutput =
        serde_json::from_value(request["terminal_output"].clone()).expect("recovery selection");
    assert_eq!(
        selection,
        TerminalOutput::Message {
            message_doc_id: header_doc_id.to_owned(),
        }
    );
    assert_ne!(
        committed["AgentSession"], before["AgentSession"],
        "recovery must refresh the durable session observation"
    );

    let (replay, writes) =
        ConfigApplyTxn::with_successful_mutation_failure_at(None, recover()).await;
    assert_eq!(replay.unwrap(), RecoveryResult::Won { published: 1 });
    assert_eq!(writes, 0, "same-generation replay must not mutate");
    assert_eq!(
        snapshot().await,
        committed,
        "external replay must preserve all physical IDs, request facts and session observation"
    );
    node.shutdown().await.expect("shut down test node");
    drop(path);
}

#[nuclei::test]
async fn multiple_flushes_close_and_reconstruct_exact_final_message() {
    let (node, path, lifecycle, writer) = fixture("multi-flush").await;
    let lease_query = format!(
        r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ _docID lifecycle_state execution_generation execution_lease_expires_at }} }}"#,
        gents_store::graphql::escape_graphql_string(&lifecycle.request().doc_id)
    );
    let before_flushes = fixture_query(&fixture_access(&node, &lifecycle), &lease_query).await;
    assert!(!before_flushes.has_errors(), "{:?}", before_flushes.errors);
    writer
        .start_provider_attempt(
            &lifecycle.request().doc_id,
            0,
            0,
            "inference.1".parse().unwrap(),
        )
        .await;
    assert!(writer
        .flush_native_partial(
            &lifecycle,
            &gents_protocol::message::Message::assistant("hello ")
        )
        .await
        .unwrap());
    assert!(writer
        .flush_native_partial(
            &lifecycle,
            &gents_protocol::message::Message::assistant("hello 世界")
        )
        .await
        .unwrap());
    let expected = gents_protocol::message::Message::assistant("hello 世界");
    let after_flushes = fixture_query(&fixture_access(&node, &lifecycle), &lease_query).await;
    assert!(!after_flushes.has_errors(), "{:?}", after_flushes.errors);
    assert_eq!(
        after_flushes.data, before_flushes.data,
        "immutable output replaces progress counters; only explicit renewal may extend the lease"
    );
    let published = writer
        .publish_native_turn(&lifecycle, 0, 0, &expected)
        .await
        .unwrap();
    let (_, reconstructed) = crate::session::load_canonical_message(
        &fixture_access(&node, &lifecycle),
        &published.message_doc_id,
        &lifecycle.request().node_did,
        lifecycle.request().requester_did.as_deref(),
    )
    .await
    .unwrap();
    assert_eq!(reconstructed, expected);
    let rows = fixture_query(&fixture_access(&node, &lifecycle), &format!(r#"{{ AgentOutputSegment(filter: {{ request_doc_id: {{ _eq: "{}" }} }}) {{ ordinal close }} }}"#, gents_store::graphql::escape_graphql_string(&lifecycle.request().doc_id))).await;
    let rows = rows.data.as_ref().unwrap()["AgentOutputSegment"]
        .as_array()
        .unwrap();
    assert_eq!(
        rows.len(),
        3,
        "two immutable flushes plus terminal-only closure"
    );
    node.shutdown().await.expect("shut down test node");
    drop(path);
}

#[nuclei::test]
async fn published_turn_stays_nonterminal_until_request_selection_commits() {
    use crate::request::lifecycle::{RequestTerminalOutcome, TerminalizeResult};
    use crate::session::{observe_request_output, CanonicalRequestOutput};
    use gents_protocol::output::TerminalOutput;

    let (node, path, mut lifecycle, writer) = fixture("published-not-terminal").await;
    writer
        .start_provider_attempt(
            &lifecycle.request().doc_id,
            0,
            0,
            "inference.1".parse().unwrap(),
        )
        .await;
    let expected = gents_protocol::message::Message::assistant("published answer");
    let query = format!(
        r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ {} lifecycle_state terminal_output }} }}"#,
        gents_store::graphql::escape_graphql_string(&lifecycle.request().doc_id),
        gents_protocol::row::AGENT_REQUEST_FIELDS,
    );
    let access = fixture_access(&node, &lifecycle);
    writer
        .flush_native_partial(&lifecycle, &expected)
        .await
        .unwrap();
    let live_request = gents_store::graphql::first_row(
        &fixture_query(&fixture_access(&node, &lifecycle), &query).await,
        "AgentRequest",
    )
    .unwrap()
    .unwrap();
    let CanonicalRequestOutput::Live(live) = observe_request_output(&access, &live_request)
        .await
        .unwrap()
    else {
        panic!("unclosed provider output must be live");
    };
    let live_source = live
        .selected_source
        .expect("live output retains selected source");
    let published = writer
        .publish_native_turn(&lifecycle, 0, 0, &expected)
        .await
        .unwrap();
    for terminal in [false, true] {
        if terminal {
            assert_eq!(
                lifecycle
                    .terminalize_owned(
                        RequestTerminalOutcome::Completed,
                        TerminalOutput::Message {
                            message_doc_id: published.message_doc_id.clone(),
                        },
                        None,
                    )
                    .await
                    .unwrap(),
                TerminalizeResult::Won,
            );
        }
        let row: gents_protocol::row::AgentRequestRow = gents_store::graphql::first_row(
            &fixture_query(&fixture_access(&node, &lifecycle), &query).await,
            "AgentRequest",
        )
        .unwrap()
        .unwrap();
        assert_eq!(row.is_terminal(), terminal);
        match (
            terminal,
            observe_request_output(&access, &row).await.unwrap(),
        ) {
            (
                false,
                CanonicalRequestOutput::Published {
                    message,
                    presentation,
                    ..
                },
            ) => {
                assert_eq!(message, expected);
                assert_eq!(presentation.selected_source.as_ref(), Some(&live_source));
            }
            (
                true,
                CanonicalRequestOutput::TerminalMessage {
                    message,
                    presentation,
                    ..
                },
            ) => {
                assert_eq!(message, expected);
                assert!(presentation.selected_source.is_none());
            }
            (_, observation) => panic!("terminal={terminal}: unexpected {observation:?}"),
        }
    }
    node.shutdown().await.expect("shut down test node");
    drop(path);
}

#[nuclei::test]
async fn final_delta_shares_its_closing_record_and_replay_adds_nothing() {
    for prior_flush in [false, true] {
        let name = if prior_flush {
            "combined-after-flush"
        } else {
            "combined-first"
        };
        let (node, path, lifecycle, writer) = fixture(name).await;
        writer
            .start_provider_attempt(
                &lifecycle.request().doc_id,
                0,
                0,
                "inference.1".parse().unwrap(),
            )
            .await;
        if prior_flush {
            writer
                .flush_native_partial(
                    &lifecycle,
                    &gents_protocol::message::Message::assistant("hello "),
                )
                .await
                .unwrap();
        }
        let expected = gents_protocol::message::Message::assistant("hello 世界");
        let published = writer
            .publish_native_turn(&lifecycle, 0, 0, &expected)
            .await
            .unwrap();
        let query = format!(
            r#"{{ AgentOutputSegment(filter: {{ request_doc_id: {{ _eq: "{}" }} }}, order: {{ ordinal: ASC }}) {{ _docID ordinal payload close }} }}"#,
            gents_store::graphql::escape_graphql_string(&lifecycle.request().doc_id),
        );
        let before = fixture_query(&fixture_access(&node, &lifecycle), &query).await;
        assert!(!before.has_errors(), "{:?}", before.errors);
        let rows = before.data.as_ref().unwrap()["AgentOutputSegment"]
            .as_array()
            .unwrap();
        assert_eq!(rows.len(), 1 + usize::from(prior_flush));
        let closed = rows
            .iter()
            .filter(|row| !row["close"].is_null())
            .collect::<Vec<_>>();
        assert_eq!(closed.len(), 1);
        assert_eq!(closed[0]["ordinal"].as_u64(), Some(u64::from(prior_flush)));
        assert_eq!(
            closed[0]["payload"].as_str(),
            Some(if prior_flush {
                "世界"
            } else {
                "hello 世界"
            })
        );
        let (_, reconstructed) = crate::session::load_canonical_message(
            &fixture_access(&node, &lifecycle),
            &published.message_doc_id,
            &lifecycle.request().node_did,
            lifecycle.request().requester_did.as_deref(),
        )
        .await
        .unwrap();
        assert_eq!(reconstructed, expected);
        let replay = writer
            .publish_native_turn(&lifecycle, 0, 0, &expected)
            .await
            .unwrap();
        assert_eq!(replay.message_doc_id, published.message_doc_id);
        assert_eq!(replay.sequence, published.sequence);
        let after = fixture_query(&fixture_access(&node, &lifecycle), &query).await;
        assert!(!after.has_errors(), "{:?}", after.errors);
        assert_eq!(
            after.data, before.data,
            "lost-ack replay must not append a closing record"
        );
        node.shutdown().await.expect("shut down test node");
        drop(path);
    }
}

#[nuclei::test]
async fn publication_timestamp_follows_a_flush_that_already_owns_the_tail() {
    use gents_protocol::output::{OutputSegment, OutputSource, OutputWriter};

    let (node, path, lifecycle, writer) = fixture("publish-after-held-flush").await;
    let request = lifecycle.request();
    let scope = "inference.1".parse().unwrap();
    writer
        .start_provider_attempt(&request.doc_id, 0, 0, scope)
        .await;
    let message = gents_protocol::message::Message::assistant("committed while publication waits");
    let encoded = native_encoding::encode_native_message(&message).unwrap();

    let mut tails = writer.provider_tails.lock().await;
    let mut publication = Box::pin(writer.publish_native_turn(&lifecycle, 0, 0, &message));
    assert!(futures::poll!(publication.as_mut()).is_pending());
    nuclei::task::yield_now().await;
    let tail = tails.get_mut(&request.doc_id).unwrap();
    let delta = provider_flush_delta(&tail.streams, &encoded).unwrap();
    let segment = OutputSegment {
        node_did: request.node_did.clone(),
        requester_did: request.requester_did.clone(),
        session_id: request.session_id.clone(),
        request_doc_id: request.doc_id.clone(),
        source: OutputSource::ProviderTurn {
            scope,
            turn_index: 0,
            attempt: 0,
        },
        writer: OutputWriter::RequestExecution {
            execution_generation: lifecycle.execution_generation().unwrap().into(),
        },
        ordinal: Some(0),
        runs: delta.runs,
        stream_bytes_after: None,
        payload: delta.payload,
        close: None,
        created_at: chrono::Utc::now().to_rfc3339(),
    };
    canonical::append_provider_segment_with_signer(
        &node,
        lifecycle.actor_did().unwrap(),
        lifecycle.managed_agent_signer(),
        lifecycle.execution_generation().unwrap(),
        &segment,
    )
    .await
    .unwrap();
    tail.streams = encoded.streams;
    tail.next_ordinal = 1;
    drop(tails);

    let published = publication
        .await
        .expect("publication must timestamp after the earlier flusher");
    let (_, observed) = crate::session::load_canonical_message(
        &fixture_access(&node, &lifecycle),
        &published.message_doc_id,
        &request.node_did,
        request.requester_did.as_deref(),
    )
    .await
    .unwrap();
    assert_eq!(observed, message);
    node.shutdown().await.expect("shut down test node");
    drop(path);
}

#[nuclei::test]
async fn failed_attempt_closes_the_acknowledged_prefix_as_partial() {
    let (node, path, lifecycle, writer) = fixture("partial").await;
    writer
        .start_provider_attempt(
            &lifecycle.request().doc_id,
            0,
            0,
            "inference.1".parse().unwrap(),
        )
        .await;
    writer
        .flush_native_partial(
            &lifecycle,
            &gents_protocol::message::Message::assistant("kept prefix"),
        )
        .await
        .unwrap();
    writer
        .close_provider_attempt(
            &lifecycle,
            0,
            0,
            super::canonical::ProviderAttemptClose::Partial,
        )
        .await
        .unwrap();
    let response = fixture_query(
        &fixture_access(&node, &lifecycle),
        &format!(
            r#"{{ AgentOutputSegment(filter: {{ request_doc_id: {{ _eq: "{}" }} }}) {{ {} }} }}"#,
            gents_store::graphql::escape_graphql_string(&lifecycle.request().doc_id),
            gents_protocol::output::rows::AGENT_OUTPUT_SEGMENT_FIELDS
        ),
    )
    .await;
    let rows = response.data.as_ref().unwrap()["AgentOutputSegment"]
        .as_array()
        .unwrap()
        .iter()
        .map(gents_protocol::output::rows::decode_output_segment_row)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let close = rows.iter().find(|row| row.segment.close.is_some()).unwrap();
    assert!(
        matches!(close.segment.close, Some(gents_protocol::output::SourceClose::Closed { outcome: gents_protocol::output::OutputOutcome::Partial, segments: 1, ref stream_bytes }) if stream_bytes == &[11])
    );
    let observed = rows
        .iter()
        .map(
            |row| gents_protocol::output::reconstruction::ObservedSegment {
                doc_id: &row.doc_id,
                segment: &row.segment,
            },
        )
        .collect::<Vec<_>>();
    let stream = gents_protocol::output::reconstruction::reconstruct_stream(
        &observed,
        &[],
        &[],
        &gents_protocol::output::PayloadRef {
            close_doc_id: close.doc_id.clone(),
            stream: 0,
        },
    )
    .unwrap();
    assert_eq!(stream.text, "kept prefix");
    let gents_protocol::output::TerminalOutput::Message { message_doc_id } =
        writer.terminal_output(&lifecycle.request().doc_id).await
    else {
        panic!("a retained text prefix must publish a selectable partial header")
    };
    let (header, reconstructed) = crate::session::load_canonical_message(
        &fixture_access(&node, &lifecycle),
        &message_doc_id,
        &lifecycle.request().node_did,
        lifecycle.request().requester_did.as_deref(),
    )
    .await
    .unwrap();
    assert_eq!(
        header.outcome,
        gents_protocol::output::OutputOutcome::Partial
    );
    assert_eq!(
        reconstructed,
        gents_protocol::message::Message::assistant("kept prefix")
    );
    let mut late = rows
        .iter()
        .find(|row| row.segment.ordinal.is_some())
        .expect("partial payload segment")
        .segment
        .clone();
    late.ordinal = Some(1);
    late.payload = "late".to_string();
    late.runs[0].bytes = 4;
    late.runs[0].declaration = None;
    fixture_insert_child(
        &fixture_access(&node, &lifecycle),
        &lifecycle,
        gents_protocol::output::rows::CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
        &gents_protocol::output::rows::output_segment_create_variables(&late).unwrap(),
        "AgentOutputSegment",
    )
    .await;
    writer
        .start_provider_attempt(
            &lifecycle.request().doc_id,
            0,
            0,
            "inference.1".parse().unwrap(),
        )
        .await;
    writer
        .close_provider_attempt(
            &lifecycle,
            0,
            0,
            super::canonical::ProviderAttemptClose::Partial,
        )
        .await
        .unwrap();
    assert_eq!(
        writer.terminal_output(&lifecycle.request().doc_id).await,
        gents_protocol::output::TerminalOutput::Message {
            message_doc_id: message_doc_id.clone()
        },
        "lost-ack replay must resolve the same partial header"
    );
    let replay = fixture_query(&fixture_access(&node, &lifecycle), &format!(
            r#"{{ AgentMessage(filter: {{ request_doc_id: {{ _eq: "{}" }} }}) {{ _docID sequence }} }}"#,
            gents_store::graphql::escape_graphql_string(&lifecycle.request().doc_id)
        ))
        .await;
    assert!(!replay.has_errors(), "{:?}", replay.errors);
    assert_eq!(
        replay.data.as_ref().unwrap()["AgentMessage"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "partial close replay must not allocate another header or sequence"
    );
    let escaped_message = gents_store::graphql::escape_graphql_string(&message_doc_id);
    gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(&lifecycle.request().node_did).unwrap(),
    )
    .grant_node_permission(
        &lifecycle.actor_did().unwrap(),
        gents_store::config_client::NodePermission::DocumentDelete,
    )
    .await
    .unwrap();
    // The Agent created the header, so its own signed access removes it.
    let deleted = fixture_access(&node, &lifecycle)
    .write("test.remove_imported_header", &format!(
            r#"mutation {{ delete_AgentMessage(filter: {{ _docID: {{ _eq: "{escaped_message}" }} }}) {{ _docID }} }}"#
        ))
        .await.unwrap();
    assert_eq!(
        deleted["data"]["delete_AgentMessage"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let escaped_request = gents_store::graphql::escape_graphql_string(&lifecycle.request().doc_id);
    let expired = fixture_access(&node, &lifecycle).write("test.expire_imported_partial", &format!(
        r#"mutation {{ update_AgentRequest(filter: {{ _docID: {{ _eq: "{escaped_request}" }} }}, input: {{ execution_lease_expires_at: "2020-01-01T00:00:00Z" }}) {{ _docID }} }}"#
    )).await.unwrap();
    assert_eq!(
        expired["data"]["update_AgentRequest"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    writer
        .start_provider_attempt(
            &lifecycle.request().doc_id,
            0,
            0,
            "inference.1".parse().unwrap(),
        )
        .await;
    let missing = writer
        .close_provider_attempt(
            &lifecycle,
            0,
            0,
            super::canonical::ProviderAttemptClose::Partial,
        )
        .await;
    assert!(
        missing.is_err(),
        "an imported text closure without its header must not publish during replay"
    );
    let after_missing = fixture_query(&fixture_access(&node, &lifecycle), &format!(
            r#"{{ AgentMessage(filter: {{ request_doc_id: {{ _eq: "{escaped_request}" }} }}) {{ _docID }} }}"#
        ))
        .await;
    assert!(
        after_missing.data.as_ref().unwrap()["AgentMessage"]
            .as_array()
            .unwrap()
            .is_empty(),
        "headerless replay must remain read-only"
    );
    node.shutdown().await.expect("shut down test node");
    drop(path);
}

#[nuclei::test]
async fn partial_recovery_keeps_stopped_reasoning_but_not_the_following_open_block() {
    use gents_protocol::message::{AssistantContent, Message, Reasoning, ReasoningContent};
    let (node, path, lifecycle, writer) = fixture("partial-stopped-reasoning").await;
    let request = lifecycle.request();
    writer
        .start_provider_attempt(&request.doc_id, 0, 0, "inference.1".parse().unwrap())
        .await;
    let first = AssistantContent::Reasoning(Reasoning {
        id: None,
        content: vec![ReasoningContent::Text {
            text: "complete".into(),
            signature: Some("sig".into()),
        }],
    });
    let snapshot = |content| Message::Assistant {
        request_id: None,
        id: None,
        content,
    };
    writer
        .flush_owned_partial_with_stop(
            request,
            lifecycle.execution_generation().unwrap(),
            &snapshot(vec![first.clone()]),
            Some(0),
        )
        .await
        .unwrap();
    writer
        .flush_native_partial(
            &lifecycle,
            &snapshot(vec![
                first.clone(),
                AssistantContent::Reasoning(Reasoning {
                    id: None,
                    content: vec![ReasoningContent::Text {
                        text: "unfinished".into(),
                        signature: None,
                    }],
                }),
            ]),
        )
        .await
        .unwrap();
    writer
        .close_provider_attempt(&lifecycle, 0, 0, canonical::ProviderAttemptClose::Partial)
        .await
        .unwrap();
    let gents_protocol::output::TerminalOutput::Message { message_doc_id } =
        writer.terminal_output(&request.doc_id).await
    else {
        panic!("recovery header missing")
    };
    let (_, recovered) = crate::session::load_canonical_message(
        &fixture_access(&node, &lifecycle),
        &message_doc_id,
        &request.node_did,
        request.requester_did.as_deref(),
    )
    .await
    .unwrap();
    assert_eq!(recovered, snapshot(vec![first]));
    node.shutdown().await.expect("shut down test node");
    drop(path);
}

#[nuclei::test]
async fn partial_close_replay_with_stopped_reasoning_rejects_missing_header() {
    use gents_protocol::message::{AssistantContent, Message, Reasoning, ReasoningContent};
    use gents_protocol::output::rows::CREATE_AGENT_OUTPUT_SEGMENT_MUTATION;
    use gents_protocol::output::{
        OutputOutcome, OutputSegment, OutputSource, OutputWriter, SourceClose,
    };
    use gents_store::config_client::session_children::output_segment_bound_variables;

    let (node, path, lifecycle, writer) = fixture("partial-stopped-missing-header").await;
    let request = lifecycle.request();
    let scope: gents_protocol::rendered_request::CaptureScope = "inference.1".parse().unwrap();
    writer
        .start_provider_attempt(&request.doc_id, 0, 0, scope)
        .await;
    let first = AssistantContent::Reasoning(Reasoning {
        id: None,
        content: vec![ReasoningContent::Text {
            text: "complete".into(),
            signature: Some("sig".into()),
        }],
    });
    let generation = lifecycle.execution_generation().unwrap().to_owned();
    writer
        .flush_owned_partial_with_stop(
            request,
            &generation,
            &Message::Assistant {
                request_id: None,
                id: None,
                content: vec![first],
            },
            Some(0),
        )
        .await
        .unwrap();
    let closing = OutputSegment {
        node_did: request.node_did.clone(),
        requester_did: request.requester_did.clone(),
        session_id: request.session_id.clone(),
        request_doc_id: request.doc_id.clone(),
        source: OutputSource::ProviderTurn {
            scope,
            turn_index: 0,
            attempt: 0,
        },
        writer: OutputWriter::RequestExecution {
            execution_generation: generation.clone(),
        },
        ordinal: None,
        runs: Vec::new(),
        stream_bytes_after: None,
        payload: String::new(),
        close: Some(SourceClose::Closed {
            outcome: OutputOutcome::Partial,
            segments: 1,
            stream_bytes: vec![8, 3, 0],
        }),
        created_at: chrono::Utc::now().to_rfc3339(),
    };
    let access = fixture_access(&node, &lifecycle);
    access
        .transact_write("test.insert_headerless_stopped_close", |txn| {
            let closing = closing.clone();
            Box::pin(async move {
                let vars = output_segment_bound_variables(txn, &closing).await?;
                txn.execute_with_variables(CREATE_AGENT_OUTPUT_SEGMENT_MUTATION, &vars)
                    .await?;
                Ok::<(), anyhow::Error>(())
            })
        })
        .await
        .unwrap();
    let error = canonical::close_provider_attempt_at_with_access(
        &access,
        &generation,
        &closing,
        canonical::ProviderAttemptClose::Partial,
        None,
        chrono::Utc::now(),
    )
    .await
    .expect_err("replaying a partial close with stopped reasoning and no header must fail");
    assert!(
        error
            .to_string()
            .contains("missing its committed publication header"),
        "unexpected error: {error:#}"
    );
    node.shutdown().await.expect("shut down test node");
    drop(path);
}

#[nuclei::test]
async fn accepted_tool_publication_replay_returns_exact_physical_bindings() {
    use gents_protocol::message::{AssistantContent, Message, ToolCall, ToolFunction};
    let (node, path, lifecycle, writer) = fixture("tool-replay").await;
    writer
        .start_provider_attempt(
            &lifecycle.request().doc_id,
            0,
            0,
            "inference.1".parse().unwrap(),
        )
        .await;
    let message = Message::Assistant {
        request_id: None,
        id: Some("provider-message".into()),
        content: vec![
            AssistantContent::ToolCall(ToolCall {
                raw_arguments: None,
                id: "native-tool".into(),
                call_id: Some("provider-call".into()),
                function: ToolFunction::new("read".into(), serde_json::json!({"path":"文.txt"})),
                signature: Some("sig".into()),
                additional_params: None,
            }),
            AssistantContent::ToolCall(ToolCall {
                raw_arguments: None,
                id: "native-tool-2".into(),
                call_id: Some("provider-call-2".into()),
                function: ToolFunction::new(
                    "write".into(),
                    serde_json::json!({"path":"other.txt"}),
                ),
                signature: None,
                additional_params: None,
            }),
        ],
    };
    let first = writer
        .publish_native_turn(&lifecycle, 0, 0, &message)
        .await
        .unwrap();
    let replay = writer
        .publish_native_turn(&lifecycle, 0, 0, &message)
        .await
        .unwrap();
    assert_eq!(first.message_doc_id, replay.message_doc_id);
    assert_eq!(first.sequence, replay.sequence);
    assert_eq!(first.accepted_tools.len(), 2);
    assert_eq!(replay.accepted_tools.len(), 2);
    let tool_rows = fixture_query(&fixture_access(&node, &lifecycle), &format!(
            r#"{{ AgentToolCall(filter: {{ request_doc_id: {{ _eq: "{}" }} }}) {{ _docID tool_call_id }} }}"#,
            gents_store::graphql::escape_graphql_string(&lifecycle.request().doc_id),
        ))
        .await;
    assert!(!tool_rows.has_errors(), "{:?}", tool_rows.errors);
    let rows = tool_rows.data.unwrap()["AgentToolCall"]
        .as_array()
        .unwrap()
        .clone();
    let doc_id_for = |tool_call_id: &str| {
        rows.iter()
            .find(|row| row["tool_call_id"] == tool_call_id)
            .unwrap()["_docID"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    for (index, (tool_id, call_id)) in [
        ("native-tool", Some("provider-call")),
        ("native-tool-2", Some("provider-call-2")),
    ]
    .into_iter()
    .enumerate()
    {
        let a = &first.accepted_tools[index];
        let b = &replay.accepted_tools[index];
        assert_eq!(a.id, tool_id);
        assert_eq!(a.call_id.as_deref(), call_id);
        assert_eq!(a.tool_call_doc_id, doc_id_for(tool_id));
        assert_eq!(a.tool_call_doc_id, b.tool_call_doc_id);
        assert_eq!(a.accepted_header_doc_id, b.accepted_header_doc_id);
        assert_eq!(a.arguments, b.arguments);
    }
    node.shutdown().await.expect("shut down test node");
    drop(path);
}

#[nuclei::test]
async fn modeled_inputs_survive_publication_replay_and_forks() {
    gents_lean_vocab::snapshot().await;
    use gents_protocol::request_input::RequestInput;
    const SESSION: &str = "captured-documents";
    let (node, path, mut lifecycle, writer) = fixture_with_ids(
        "canonical-captured-documents",
        "captured-documents",
        SESSION,
    )
    .await;
    let access = fixture_access(&node, &lifecycle);
    let session = gents_store::config_client::agent_session::load_agent_session_owner(
        &path.owner,
        &lifecycle.request().node_did,
        SESSION,
    )
    .await
    .unwrap()
    .unwrap();
    let mut expected = Vec::new();
    for (index, case) in
        gents_lean_vocab::families::request_input_contracts_published_capture::cases()
            .into_iter()
            .enumerate()
    {
        let name = &case.input.name;
        let input: RequestInput = gents_lean_vocab::production_request_input(&case.input.input);
        let files = input
            .attachments
            .iter()
            .zip(&case.input.attachment_data)
            .map(|(reference, data)| reference.clone().open(data.clone()).freeze().unwrap())
            .collect::<Vec<_>>();
        assert!(files
            .iter()
            .map(|file| file.reference())
            .eq(&input.attachments));
        crate::test_support::store_files(&path.owner, &session.doc_id, &files).await;
        let message = input.authored_message(&case.input.authored_text).unwrap();
        let key = format!("capture:{index}");
        let first = writer
            .publish_authored_message(&lifecycle, &key, &message)
            .await
            .unwrap();
        let replay = writer
            .publish_authored_message(&lifecycle, &key, &message)
            .await
            .unwrap();
        assert_eq!(first, replay, "{name}: publication replay");
        let (_, reconstructed) = crate::session::load_canonical_message(
            &access,
            &first,
            &lifecycle.request().node_did,
            lifecycle.request().requester_did.as_deref(),
        )
        .await
        .unwrap();
        assert_eq!(
            gents_protocol::request_input::CapturedContext::from_message(&reconstructed).unwrap(),
            input.captured_context,
            "{name}: sealed captures"
        );
        case.check(
            gents_lean_vocab::families::request_input_contracts_published_capture::Publication {
                native_input: gents_lean_vocab::family::Json(
                    serde_json::to_value(&reconstructed).unwrap(),
                ),
            },
        );
        expected.push(message);
    }
    assert!(!expected.is_empty());
    lifecycle
        .terminalize_owned(
            crate::request::lifecycle::RequestTerminalOutcome::Failed,
            gents_protocol::output::TerminalOutput::NoMessage,
            Some("fixture finished"),
        )
        .await
        .unwrap();
    let before = crate::session::load_history_with_access(
        &path.owner,
        SESSION,
        &lifecycle.request().node_did,
        lifecycle.request().requester_did.as_deref(),
    )
    .await
    .unwrap();
    assert_eq!(before, expected);
    let child = crate::session::fork_on(
        &path.owner,
        crate::session::ForkParams {
            source_session_id: SESSION,
            boundary: crate::session::ForkBoundary::UserTurn(
                u32::try_from(expected.len()).unwrap(),
            ),
            caller_node_did: &lifecycle.request().node_did,
            caller_requester_did: lifecycle.request().requester_did.as_deref(),
            target_agent_did: None,
        },
    )
    .await
    .unwrap();
    let forked = crate::session::load_history_with_access(
        &path.owner,
        &child.session_id,
        &lifecycle.request().node_did,
        lifecycle.request().requester_did.as_deref(),
    )
    .await
    .unwrap();
    assert_eq!(
        forked, before,
        "fork retains the original payload and capture metadata"
    );
    assert_eq!(
        crate::session::load_history_with_access(
            &path.owner,
            SESSION,
            &lifecycle.request().node_did,
            lifecycle.request().requester_did.as_deref()
        )
        .await
        .unwrap(),
        before
    );
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn cancelled_flush_replays_before_inference_close_or_publication() {
    use gents_protocol::message::Message;
    use gents_protocol::output::rows::AGENT_OUTPUT_SEGMENT_FIELDS;
    use gents_protocol::output::TerminalOutput;
    use gents_store::config_client::ConfigApplyTxn;

    for publish in [false, true] {
        let name = if publish {
            "cancelled-flush-publication"
        } else {
            "cancelled-flush-close"
        };
        let (node, path, lifecycle, writer) = fixture(name).await;
        let request = lifecycle.request();
        writer
            .start_provider_attempt(&request.doc_id, 0, 0, "inference.1".parse().unwrap())
            .await;
        let prefix = Message::assistant("received 世界");
        let committed = Arc::new(nuclei::sync::Notify::new());
        let mut flush = Box::pin(ConfigApplyTxn::with_embedded_commit_ack_pause(
            committed.clone(),
            writer.flush_native_partial(&lifecycle, &prefix),
        ));
        nuclei::time::timeout(Duration::from_secs(5), async {
            nuclei::select! {
                () = committed.notified() => {},
                result = &mut flush => panic!("flush skipped the commit boundary: {result:?}"),
            }
        })
        .await
        .expect("inference flush commits before acknowledgement");
        drop(flush);
        let access = fixture_access(&node, &lifecycle);
        let query = format!(
            "{{AgentOutputSegment(filter: {{request_doc_id: {{_eq: \"{}\"}}}}) {{{AGENT_OUTPUT_SEGMENT_FIELDS}}}}}",
            gents_store::graphql::escape_graphql_string(&request.doc_id),
        );
        let before = access.execute(&query).await.unwrap();
        let originals = before["data"]["AgentOutputSegment"].as_array().unwrap();
        assert_eq!(originals.len(), 1);
        assert!(originals[0]["close"].is_null());

        let expected = if publish {
            Message::assistant("received 世界 and final output")
        } else {
            prefix
        };
        let message_doc_id = if publish {
            writer
                .publish_native_turn(&lifecycle, 0, 0, &expected)
                .await
                .expect("acceptance replays the pending prefix before appending its final delta")
                .message_doc_id
        } else {
            writer
                .close_provider_attempt(&lifecycle, 0, 0, canonical::ProviderAttemptClose::Partial)
                .await
                .expect("partial closure acknowledges all received output");
            let TerminalOutput::Message { message_doc_id } =
                writer.terminal_output(&request.doc_id).await
            else {
                panic!("partial inference close must retain its message");
            };
            message_doc_id
        };
        let (_, reconstructed) = crate::session::load_canonical_message(
            &access,
            &message_doc_id,
            &request.node_did,
            request.requester_did.as_deref(),
        )
        .await
        .unwrap();
        assert_eq!(reconstructed, expected);
        let after = access.execute(&query).await.unwrap();
        let rows = after["data"]["AgentOutputSegment"].as_array().unwrap();
        assert_eq!(rows.len(), 2, "original flush and one closing record");
        assert!(
            rows.contains(&originals[0]),
            "exact original flush is retained"
        );
        if publish {
            let replay = writer
                .publish_native_turn(&lifecycle, 0, 0, &expected)
                .await
                .unwrap();
            assert_eq!(replay.message_doc_id, message_doc_id);
            assert_eq!(access.execute(&query).await.unwrap(), after);
        }
        node.shutdown().await.expect("shut down test node");
        drop(path);
    }
}

#[nuclei::test]
async fn dirty_native_flush_completes_before_the_turn_barrier_or_is_recovered_after_stop() {
    use futures::StreamExt;
    use gents_protocol::message::Message;
    use gents_store::config_client::ConfigApplyTxn;
    use std::sync::atomic::{AtomicBool, Ordering};

    for after_commit in [false, true] {
        let (node, path, lifecycle, mut writer) = fixture(if after_commit {
            "handoff-flush-after-commit"
        } else {
            "handoff-flush-before-commit"
        })
        .await;
        writer.batch_interval = Duration::from_secs(60);
        let doc = lifecycle.request().doc_id.clone();
        writer
            .start_provider_attempt(&doc, 0, 0, "inference.1".parse().unwrap())
            .await;
        assert!(writer.write_tokens(&doc, "first").await.unwrap());
        assert!(!writer.write_tokens(&doc, " buffered").await.unwrap());
        assert!(writer.next_flush_deadline(&doc).await.is_some());
        let message = Message::assistant("first buffered");
        let reached = Arc::new(nuclei::sync::Notify::new());
        let release = Arc::new(nuclei::sync::Notify::new());
        let hook_started = Arc::new(AtomicBool::new(false));
        let marked = hook_started.clone();
        let mut progress = Box::pin(async_stream::stream! {
            yield gents_loop::loop_stream::LoopStreamItem::ProviderTurnReady {
                turn: 0, attempt: 0, message: Message::assistant("first buffered"), message_time_reply: None,
            };
            marked.store(true, Ordering::SeqCst);
            yield gents_loop::loop_stream::LoopStreamItem::Final { text: "done".into(), stop_reason: None };
        });
        let flush = async {
            if after_commit {
                ConfigApplyTxn::with_embedded_commit_ack_pause(
                    reached.clone(),
                    writer.flush_native_partial(&lifecycle, &message),
                )
                .await
            } else {
                ConfigApplyTxn::with_successful_mutation_pause_at(
                    1,
                    reached.clone(),
                    release.clone(),
                    writer.flush_native_partial(&lifecycle, &message),
                )
                .await
                .0
            }
        };
        let mut combined = Box::pin(gents_protocol::flush_while_polling::flush_while_polling(
            flush,
            progress.next(),
        ));
        nuclei::time::timeout(Duration::from_secs(5), async {
            nuclei::select! {
                () = reached.notified() => {},
                _ = &mut combined => panic!("flush skipped its selected boundary"),
            }
        })
        .await
        .expect("flush reaches the selected transaction boundary");
        assert!(
            !hook_started.load(Ordering::SeqCst),
            "the next call stays behind the held flush"
        );
        if after_commit {
            drop(combined);
            drop(progress);
            assert!(!hook_started.load(Ordering::SeqCst));
            writer
                .flush_native_partial(&lifecycle, &message)
                .await
                .expect("reconcile the exact pending flush after its unconfirmed acknowledgement");
            let rows = fixture_access(&node, &lifecycle).execute(&format!(
                r#"{{ AgentOutputSegment(filter: {{request_doc_id: {{_eq: "{}"}}}}) {{_docID ordinal}} }}"#,
                gents_store::graphql::escape_graphql_string(&doc),
            )).await.unwrap();
            assert_eq!(
                rows["data"]["AgentOutputSegment"].as_array().unwrap().len(),
                1
            );
        } else {
            release.notify_one();
            let (result, item) = combined.await;
            result.expect("flush commits");
            assert!(matches!(
                item,
                Some(Some(
                    gents_loop::loop_stream::LoopStreamItem::ProviderTurnReady { .. }
                ))
            ));
            writer
                .publish_native_turn(&lifecycle, 0, 0, &message)
                .await
                .expect("publish accepted turn");
            writer.flush_pending(&doc).await.unwrap();
            assert!(writer.next_flush_deadline(&doc).await.is_none());
            let _ = progress.next().await;
            assert!(hook_started.load(Ordering::SeqCst));
        }
        node.shutdown().await.expect("node shutdown");
        drop(path);
    }
}

#[nuclei::test]
async fn provider_flush_preserves_output_and_replay_identity() {
    use gents_protocol::output::{
        OutputSegment, OutputSource, OutputWriter, SegmentRun, StreamDeclaration, StreamPayload,
    };
    const CHUNK: &str = "0123456789abcdef";
    let (node, path, lifecycle, _writer) = fixture("provider-flush-bounded").await;
    let access = fixture_access(&node, &lifecycle);
    let generation = lifecycle.execution_generation().unwrap().to_owned();
    let started = chrono::Utc::now();
    let flush = |ordinal: u32| {
        let request = lifecycle.request();
        OutputSegment {
            node_did: request.node_did.clone(),
            requester_did: request.requester_did.clone(),
            session_id: request.session_id.clone(),
            request_doc_id: request.doc_id.clone(),
            source: OutputSource::ProviderTurn {
                scope: "inference.1".parse().unwrap(),
                turn_index: 0,
                attempt: 0,
            },
            writer: OutputWriter::RequestExecution {
                execution_generation: generation.clone(),
            },
            ordinal: Some(ordinal),
            runs: vec![SegmentRun {
                stream: 0,
                bytes: u32::try_from(CHUNK.len()).unwrap(),
                declaration: (ordinal == 0).then_some(StreamDeclaration {
                    block_index: 0,
                    part_index: 0,
                    payload: StreamPayload::Text,
                }),
            }],
            stream_bytes_after: None,
            payload: CHUNK.to_owned(),
            close: None,
            created_at: (started + chrono::Duration::milliseconds(i64::from(ordinal)))
                .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
        }
    };

    let mut last_doc_id = String::new();
    for ordinal in 0..80u32 {
        let prepared = flush(ordinal);
        let appended = super::canonical::append_provider_segment_at_with_access(
            &access,
            &generation,
            &prepared,
            chrono::Utc::now(),
        )
        .await;
        last_doc_id = appended.unwrap();
    }

    let replayed = super::canonical::append_provider_segment_at_with_access(
        &access,
        &generation,
        &flush(79),
        chrono::Utc::now(),
    )
    .await
    .unwrap();
    assert_eq!(
        replayed, last_doc_id,
        "an immutable flush replayed returns its recorded identity"
    );
    let source = gents_protocol::output::OutputSource::ProviderTurn {
        scope: "inference.1".parse().unwrap(),
        turn_index: 0,
        attempt: 0,
    };
    let rows = fixture_query(
        &access,
        &gents_protocol::output::rows::source_output_segments_query(
            gents_protocol::output::rows::RequestOutputScope {
                node_did: &lifecycle.request().node_did,
                session_id: &lifecycle.request().session_id,
                request_doc_id: &lifecycle.request().doc_id,
            },
            &source,
        )
        .unwrap(),
    )
    .await;
    assert_eq!(
        rows.data.as_ref().unwrap()["AgentOutputSegment"]
            .as_array()
            .map(Vec::len),
        Some(80),
        "a replayed flush writes no second row"
    );

    node.shutdown().await.expect("shut down test node");
    drop(path);
}

#[nuclei::test]
async fn generated_message_key_retry_decisions_match_lean_owner() {
    use gents_lean_vocab::families::immutable_compaction_message_key_retry as family;
    use gents_protocol::output::rows::{
        transcript_message_create_variables, CREATE_AGENT_MESSAGE_MUTATION,
    };
    use gents_protocol::output::{
        MessageBlock, MessagePublication, MessageRole, OutputOutcome, OutputSource,
        PayloadPresentation, PayloadRef, PresentedPayload, TranscriptMessage,
    };

    gents_lean_vocab::snapshot().await;
    let cases = family::cases();
    assert!(!cases.is_empty());

    let message_for = |payload_id: u64| {
        gents_protocol::message::Message::assistant(format!("canonical-payload-{payload_id}"))
    };
    let source_for = |source_id: u64| OutputSource::ProviderTurn {
        scope: "inference.1".parse().unwrap(),
        turn_index: u32::try_from(source_id).unwrap(),
        attempt: 0,
    };

    for case in cases {
        let name = case.input.name.clone();
        let (node, path, lifecycle, _writer) = fixture(&format!("msg-key-retry-{name}")).await;
        let access = fixture_access(&node, &lifecycle);
        let key = format!("provider:conformance:{name}");

        let publish = |source_id: u64, payload_id: u64| {
            let node = node.clone();
            let lifecycle = &lifecycle;
            let key = key.clone();
            async move {
                let message = message_for(payload_id);
                let (mut segment, encoded) = provider_segment_for_message(
                    lifecycle,
                    &message,
                    chrono::Utc::now().to_rfc3339(),
                );
                segment.source = source_for(source_id);
                super::canonical::publish_provider_turn_with_signer(
                    &node,
                    lifecycle.actor_did().unwrap(),
                    lifecycle.managed_agent_signer(),
                    lifecycle.execution_generation().unwrap(),
                    super::canonical::ProviderPublicationPlan {
                        final_flush: Some(segment),
                        message_key: key,
                        encoded,
                        expected: Arc::new(message),
                        tool_deadline_at: lifecycle.claimed_deadline_at().unwrap().to_rfc3339(),
                        background_calls: Vec::new(),
                        consumes_folded: None,
                    },
                )
                .await
            }
        };

        let mut seeded_docs = Vec::new();
        for (index, existing) in case.input.existing.iter().enumerate() {
            if index == 0 {
                let published = publish(existing.source_id, existing.payload_digest)
                    .await
                    .expect("first seed publication must succeed");
                seeded_docs.push(published.message_doc_id);
            } else {
                let request = lifecycle.request();
                let duplicate = TranscriptMessage {
                    native_request_id: None,
                    message_key: key.clone(),
                    session_id: request.session_id.clone(),
                    node_did: request.node_did.clone(),
                    requester_did: request.requester_did.clone(),
                    request_doc_id: Some(request.doc_id.clone()),
                    publication: MessagePublication::RequestExecution {
                        execution_generation: lifecycle.execution_generation().unwrap().to_owned(),
                    },
                    outcome: OutputOutcome::Complete,
                    sequence: u32::try_from(index + 1).unwrap(),
                    role: MessageRole::Assistant,
                    native_id: None,
                    blocks: vec![MessageBlock::Text {
                        text: PresentedPayload {
                            output: PayloadRef {
                                close_doc_id: seeded_docs[0].clone(),
                                stream: 0,
                            },
                            presentation: PayloadPresentation::Full,
                        },
                    }],
                    created_at: chrono::Utc::now().to_rfc3339(),
                };
                let vars = transcript_message_create_variables(&duplicate).unwrap();
                let resp = fixture_insert_child(
                    &access,
                    &lifecycle,
                    CREATE_AGENT_MESSAGE_MUTATION,
                    &vars,
                    "AgentMessage",
                )
                .await;
                let doc = gents_store::graphql::created_doc_id(&resp, "AgentMessage").unwrap();
                seeded_docs.push(doc);
            }
        }

        let before_rows = fixture_query(
            &access,
            &format!(
                r#"{{ AgentMessage(filter: {{ message_key: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
                gents_store::graphql::escape_graphql_string(&key),
            ),
        )
        .await;
        let before_count = before_rows.data.as_ref().unwrap()["AgentMessage"]
            .as_array()
            .unwrap()
            .len();

        let result = publish(
            case.input.candidate.source_id,
            case.input.candidate.payload_digest,
        )
        .await;

        let after_rows = fixture_query(
            &access,
            &format!(
                r#"{{ AgentMessage(filter: {{ message_key: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
                gents_store::graphql::escape_graphql_string(&key),
            ),
        )
        .await;
        let after_count = after_rows.data.as_ref().unwrap()["AgentMessage"]
            .as_array()
            .unwrap()
            .len();

        let outcome = match result {
            Ok(published) => {
                if after_count > before_count {
                    "create"
                } else {
                    assert_eq!(published.message_doc_id, seeded_docs[0]);
                    "idempotent_replay"
                }
            }
            Err(error) if super::canonical::MessageKeyConflict::occurs_in(error.as_ref()) => {
                assert_eq!(after_count, before_count);
                "integrity_conflict"
            }
            Err(error) => panic!("{name}: unexpected message-key retry error: {error:#}"),
        };
        case.check(family::MessageKeyRetryOutput {
            outcome: outcome.to_owned(),
        });

        node.shutdown().await.expect("shut down test node");
        drop(path);
    }
}
