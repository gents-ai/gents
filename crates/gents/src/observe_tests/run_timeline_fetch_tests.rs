use std::collections::BTreeMap;

use gents_inference::llm::message::{Message, Text, ToolResultContent, UserContent};
use gents_inference::llm::ToolCallHookAction;
use gents_observe::observe::run_timeline::rows::{
    TimelineRenderedRequestRow, TimelineRequestRow, TimelineToolCallRow,
};
use gents_observe::observe::run_timeline_fetch::event_loaders::{
    self, resolve_timeline_messages_for_session,
};
use gents_observe::observe::run_timeline_fetch::validation::{
    request_scoped_row_is_in_timeline, validate_child_tool_bridges,
    validate_optional_request_binding, validate_request_scoped_rows,
    validate_required_request_binding,
};
use gents_observe::observe::run_timeline_fetch::{
    load_accepted_tool_arguments, load_accepted_tool_calls, load_run_timeline_rows,
    load_session_tool_calls,
};
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;
use gents_toolcalls::call::hook::fixtures::*;
use gents_toolcalls::call::hook::*;
use serde_json::Value;

fn bindings() -> BTreeMap<String, String> {
    BTreeMap::from([
        ("doc-root".to_string(), "req-root".to_string()),
        ("doc-child".to_string(), "req-child".to_string()),
    ])
}

#[nuclei::test]
async fn timeline_resolves_fork_origin_payloads_without_cross_request_membership() {
    use gents_store::identity::NodeIdentity;
    let signed_home = gents_documents::test_support::SignedHome::start(
        "timeline-fork",
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let binding = gents_inference::test_support::default_agent(&signed_home).await;
    let (db, user, access) = signed_home.into_parts();
    let node_did = db.node_identity.did();
    let messages = (1..=3)
        .map(|sequence| format!("message {sequence}"))
        .collect::<Vec<_>>();
    gents_session::session::publish_signed_history(
        &db,
        &user,
        &access,
        &binding,
        "timeline-fork-source",
        &messages,
    )
    .await;
    let outcome = gents_session::session::fork_on(
        &access,
        gents_session::session::ForkParams {
            source_session_id: "timeline-fork-source",
            boundary: gents_session::session::ForkBoundary::UserTurn(3),
            caller_node_did: node_did,
            caller_requester_did: Some(user.did()),
            target_agent_did: None,
        },
    )
    .await
    .unwrap();
    let (messages, scans) = gents_session::session::count_request_output_scans(
        event_loaders::resolve_timeline_messages_for_session(
            &access,
            node_did,
            &outcome.session_id,
            Some(user.did()),
        ),
    )
    .await;
    let messages = messages.unwrap();
    assert_eq!(messages.len(), 3);
    assert!(messages.iter().all(|row| row.request_doc_id.is_none()));
    assert_eq!(
        messages.iter().map(|row| row.sequence).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert_eq!(
        scans, 0,
        "fork headers resolve payloads from their destination-owned copies, not origin requests"
    );
    db.node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn timeline_batches_request_local_events_and_restores_request_sequence_order() {
    use gents_store::identity::NodeIdentity;
    let signed_home = gents_documents::test_support::SignedHome::start(
        "timeline-batch",
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let binding = gents_inference::test_support::default_agent(&signed_home).await;
    let (db, user, access) = signed_home.into_parts();
    let agent =
        gents_store::identity::resolve_agent_identity(db.node_identity.as_ref(), &binding).unwrap();
    let agent_access = ConfigAccess::local_managed_agent(
        db.node.clone(),
        identity::Did::new(agent.did()).unwrap(),
        agent.as_ref(),
    )
    .unwrap();
    let session_id = "timeline-batch-session";
    gents_session::session::publish_signed_history(
        &db,
        &user,
        &access,
        &binding,
        session_id,
        &["a".into(), "b".into()],
    )
    .await;
    let session_response = agent_access.execute(r#"{AgentSession(filter: {session_id: {_eq: "timeline-batch-session"}}, limit: 2) {_docID}}"#).await.unwrap();
    let [session] = session_response["data"]["AgentSession"]
        .as_array()
        .unwrap()
        .as_slice()
    else {
        panic!("fixture session must be unique")
    };
    let session_doc = session["_docID"].as_str().unwrap().to_owned();
    let mut request_doc_ids = Vec::new();
    for index in 0..2 {
        let id = format!("{session_id}-request-{index}");
        let response = agent_access
            .execute(&format!(
                r#"{{AgentRequest(filter: {{request_id: {{_eq: "{}"}}}}, limit: 2) {{_docID}}}}"#,
                escape_graphql_string(&id)
            ))
            .await
            .unwrap();
        let [row] = response["data"]["AgentRequest"]
            .as_array()
            .unwrap()
            .as_slice()
        else {
            panic!("fixture request must be unique")
        };
        request_doc_ids.push(row["_docID"].as_str().unwrap().to_owned());
    }
    for (slot, seq, label) in [(1, 2, "b"), (1, 1, "b"), (0, 1, "a")] {
        let request_id = format!("{session_id}-request-{slot}");
        let call = serde_json::json!({
            "call_id": format!("call-{label}-{seq}"), "request_id": request_id,
            "request_doc_id": request_doc_ids[slot], "session_id": session_id,
            "node_did": db.node_identity.did(), "agent_did": binding.agent_did,
            "call_seq": seq, "attempt": 0, "call_state": "completed", "call_kind": "chat",
        });
        let reduction = serde_json::json!({
            "reduction_key": format!("reduction-{label}-{seq}"), "request_id": request_id,
            "request_doc_id": request_doc_ids[slot], "session_id": session_id,
            "session_doc_id": session_doc, "node_did": db.node_identity.did(),
            "requester_did": user.did(), "agent_did": binding.agent_did,
            "reduction_index": seq, "turn_index": 1,
            "messages_compacted": 0, "original_tokens": 0, "compacted_tokens": 0,
        });
        agent_access.transact_write("test.timeline.batch_rows", |txn| {
            let call = &call; let reduction = &reduction; let session_doc = &session_doc;
            Box::pin(async move {
                for (collection, mutation, input) in [
                    ("InferenceCall", "mutation($input: InferenceCallMutationInputArg!) { create_InferenceCall(input: $input) { _docID } }", call),
                    ("ProviderContextReduction", "mutation($input: ProviderContextReductionMutationInputArg!) { create_ProviderContextReduction(input: $input) { _docID } }", reduction),
                ] {
                    let response = txn.execute_with_variables(mutation, &gents_store::test_support::filed_under(input, session_doc)).await?;
                    let doc = gents_store::graphql::created_doc_id(&response, collection)?;
                    txn.add_resource_relationship(collection, &doc, "parent", "sessions", session_doc).await?;
                }
                Ok::<_, anyhow::Error>(())
            })
        }).await.unwrap();
    }
    let inference_calls =
        event_loaders::load_timeline_inference_calls_for_requests(&access, &request_doc_ids)
            .await
            .unwrap();
    assert_eq!(
        inference_calls
            .iter()
            .map(|row| row.call_id.as_str())
            .collect::<Vec<_>>(),
        vec!["call-a-1", "call-b-1", "call-b-2"]
    );
    let reductions = event_loaders::load_timeline_provider_context_reductions_for_requests(
        &access,
        &request_doc_ids,
    )
    .await
    .unwrap();
    assert_eq!(
        reductions
            .iter()
            .map(|row| row.reduction_key.as_str())
            .collect::<Vec<_>>(),
        vec!["reduction-a-1", "reduction-b-1", "reduction-b-2"]
    );
    db.node.shutdown().await.expect("node shutdown");
}

#[test]
fn physical_request_edge_rejects_forged_logical_join() {
    let error = validate_required_request_binding(
        &bindings(),
        "ProviderContextReduction",
        "reduction-1",
        "req-root",
        Some("doc-child"),
    )
    .expect_err("mismatched physical edge must fail closed");
    assert!(error.to_string().contains("belongs to req-child"));
}

#[test]
fn genuinely_unbound_context_row_is_permitted_but_half_binding_is_not() {
    validate_optional_request_binding(&bindings(), "AgentMessage", "message-context", None, None)
        .expect("unbound context message");
    let error = validate_optional_request_binding(
        &bindings(),
        "AgentMessage",
        "message-forged",
        Some("req-root"),
        None,
    )
    .expect_err("partial binding must fail closed");
    assert!(error.to_string().contains("incomplete request lineage"));
}

#[test]
fn rendered_request_requires_the_same_physical_binding_as_other_timeline_rows() {
    let rendered = TimelineRenderedRequestRow {
        doc_id: Some("rendered-1".to_string()),
        capture_key: "capture-1".to_string(),
        request_id: Some("req-root".to_string()),
        request_doc_id: Some("doc-child".to_string()),
        ..Default::default()
    };
    let error = validate_request_scoped_rows(&bindings(), &[], &[], &[], &[], &[], &[rendered])
        .expect_err("rendered request must not forge a logical/physical request pair");
    assert!(error.to_string().contains("RenderedRequest rendered-1"));
}

#[test]
fn session_rows_for_nested_requests_are_out_of_scope_without_hiding_forged_root_edges() {
    let bindings = bindings();
    assert!(!request_scoped_row_is_in_timeline(
        &bindings,
        Some("req-grandchild"),
        Some("doc-grandchild")
    ));
    assert!(request_scoped_row_is_in_timeline(
        &bindings,
        Some("req-root"),
        Some("doc-grandchild")
    ));
    assert!(!request_scoped_row_is_in_timeline(
        &bindings,
        Some("req-root"),
        None
    ));
    assert!(request_scoped_row_is_in_timeline(
        &bindings,
        None,
        Some("doc-root")
    ));
    assert!(!request_scoped_row_is_in_timeline(
        &bindings,
        Some("req-grandchild"),
        None
    ));
    assert!(request_scoped_row_is_in_timeline(&bindings, None, None));
}

#[test]
fn child_bridge_requires_the_exact_parent_tool_document() {
    let root = TimelineRequestRow {
        doc_id: Some("doc-root".to_string()),
        request_id: "req-root".to_string(),
        ..Default::default()
    };
    let child = TimelineRequestRow {
        doc_id: Some("doc-child".to_string()),
        request_id: "req-child".to_string(),
        caused_by_parent_request_id: Some("req-root".to_string()),
        caused_by_parent_request_doc_id: Some("doc-root".to_string()),
        caused_by_parent_tool_call_id: Some("call-parent".to_string()),
        caused_by_parent_tool_call_doc_id: Some("doc-forged-tool".to_string()),
        ..Default::default()
    };
    let tool = TimelineToolCallRow {
        doc_id: Some("doc-real-tool".to_string()),
        request_id: Some("req-root".to_string()),
        request_doc_id: Some("doc-root".to_string()),
        tool_call_id: "call-parent".to_string(),
        child_request_id: Some("req-child".to_string()),
        ..Default::default()
    };

    let error = validate_child_tool_bridges(&root, &[root.clone(), child], &[tool])
        .expect_err("forged tool document edge must fail closed");
    assert!(error.to_string().contains("missing AgentToolCall"));
}

#[nuclei::test]
async fn accepted_pending_tool_uses_authoritative_lifecycle_state_when_status_is_null() {
    use gents_protocol::message::{AssistantContent, Message, ToolCall, ToolFunction};
    use gents_session::request::lifecycle::{ClaimOutcome, RequestLifecycle};
    use gents_session::request::streaming::DefraStreamWriter;
    use gents_store::identity::NodeIdentity;
    use std::time::Duration;

    let signed_home = gents_documents::test_support::SignedHome::start(
        "timeline-pending-tool",
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let binding = gents_inference::test_support::default_agent(&signed_home).await;
    let (db, user, access) = signed_home.into_parts();
    let node = db.node.clone();
    let node_did = db.node_identity.did().to_owned();
    let agent =
        gents_store::identity::resolve_agent_identity(db.node_identity.as_ref(), &binding).unwrap();
    let create = gents_session::request::lifecycle::build_signed_client_request(
        &access,
        gents_session::request::lifecycle::RequestSpec::new(
            gents_protocol::request_admission::RequestPurpose::Normal,
            gents_session::request::lifecycle::RequestIdentity {
                request_id: "pending-tool-request".into(),
                node_did: node_did.clone(),
                requester_did: Some(user.did().to_owned()),
                agent_did: binding.agent_did.clone(),
                session_id: "pending-tool-session".into(),
                content: "publish an accepted tool".into(),
                execution_origin: gents_session::request::lifecycle::ExecutionOrigin::Interactive,
                created_at: "2026-09-22T00:00:00Z".into(),
            },
            gents_protocol::request_admission::AgentRequestAdmissionRecord::client(user.did()),
        ),
        gents_session::request::lifecycle::RequestSigner::Identity(&user),
    )
    .await
    .unwrap();
    gents_session::request::lifecycle::submit_client_request(&access, &create)
        .await
        .unwrap();
    let agent_access = ConfigAccess::local_managed_agent(
        node.clone(),
        identity::Did::new(agent.did()).unwrap(),
        agent.as_ref(),
    )
    .unwrap();
    let request_response = agent_access
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "pending-tool-request" }} }}) {{ {} }} }}"#,
            gents_protocol::row::AGENT_REQUEST_FIELDS
        ))
        .await
        .unwrap();
    let request: gents_protocol::row::AgentRequestRow =
        serde_json::from_value(request_response["data"]["AgentRequest"][0].clone()).unwrap();
    let request = request.try_into().unwrap();
    let authority = gents_store::test_support::no_enrollment_authority();
    let verifier = gents_session::request::admission::AgentRequestAdmissionVerifier::new(
        node.clone(),
        db.node_identity.clone(),
        authority,
    );
    let (request, admission) = verifier
        .verify_fresh_for_claim_with_identity(&request, agent.as_ref())
        .await
        .unwrap();
    assert!(
        admission.is_some(),
        "client claim must retain its verified admission"
    );
    let mut lifecycle = RequestLifecycle::new_with_node_did(node.clone(), request, 60);
    lifecycle.bind_managed_agent(agent.as_ref()).unwrap();
    lifecycle.set_client_claim_admission(admission);
    assert_eq!(
        lifecycle.claim_with_identity().await.unwrap(),
        ClaimOutcome::Claimed
    );
    let writer =
        DefraStreamWriter::new_for_lifecycle(node.clone(), &lifecycle, Duration::ZERO).unwrap();
    lifecycle.begin_owned_execution(&writer).await.unwrap();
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
        id: Some("pending-tool-provider-message".to_owned()),
        content: vec![AssistantContent::ToolCall(ToolCall {
            raw_arguments: None,
            id: "pending-tool-native-id".to_owned(),
            call_id: Some("pending-tool-runtime-id".to_owned()),
            function: ToolFunction::new(
                "read".to_owned(),
                serde_json::json!({"path":"/tmp/pending-tool"}),
            ),
            signature: None,
            additional_params: None,
        })],
    };
    let earlier_tools = event_loaders::load_timeline_tool_observations_for_session(
        &access,
        &node_did,
        "pending-tool-session",
        Some(user.did()),
    )
    .await
    .unwrap();
    assert!(earlier_tools.is_empty());
    let published = writer
        .publish_native_turn(&lifecycle, 0, 0, &message)
        .await
        .expect("canonical accepted tool publication");
    assert_eq!(published.accepted_tools.len(), 1);

    let later_messages = resolve_timeline_messages_for_session(
        &access,
        &node_did,
        "pending-tool-session",
        Some(user.did()),
    )
    .await
    .unwrap();
    assert_eq!(later_messages.len(), 1);
    assert!(event_loaders::resolve_timeline_tool_observations(
        &access,
        &node_did,
        "pending-tool-session",
        Some(user.did()),
        earlier_tools,
        &later_messages,
    )
    .await
    .unwrap()
    .is_empty());

    let rows = load_run_timeline_rows(&access, "pending-tool-request")
        .await
        .expect("accepted pending call must remain timeline-readable");
    let tool = rows.tool_calls.first().expect("one accepted tool");
    assert_eq!(tool.tool_call_id, "pending-tool-native-id");
    assert_eq!(tool.lifecycle_state.as_deref(), Some("pending"));
    assert_eq!(tool.status, "pending");
    assert_eq!(tool.args, r#"{"path":"/tmp/pending-tool"}"#);
    assert!(tool.result.is_none());

    node.shutdown().await.expect("node shutdown");
}

#[test]
fn direct_child_without_tool_lineage_is_valid_but_half_bridge_is_rejected() {
    let root = TimelineRequestRow {
        doc_id: Some("doc-root".to_string()),
        request_id: "req-root".to_string(),
        ..Default::default()
    };
    let direct_child = TimelineRequestRow {
        doc_id: Some("doc-direct".to_string()),
        request_id: "req-direct".to_string(),
        caused_by_parent_request_id: Some("req-root".to_string()),
        caused_by_parent_request_doc_id: Some("doc-root".to_string()),
        ..Default::default()
    };
    validate_child_tool_bridges(&root, &[root.clone(), direct_child], &[])
        .expect("direct parent lineage does not fabricate a tool delegation");

    let half_bridge = TimelineRequestRow {
        doc_id: Some("doc-half".to_string()),
        request_id: "req-half".to_string(),
        caused_by_parent_request_id: Some("req-root".to_string()),
        caused_by_parent_request_doc_id: Some("doc-root".to_string()),
        caused_by_parent_tool_call_id: Some("call-only".to_string()),
        ..Default::default()
    };
    let error = validate_child_tool_bridges(&root, &[root.clone(), half_bridge], &[])
        .expect_err("half tool bridge must fail closed");
    assert!(error.to_string().contains("incomplete parent tool lineage"));
}

#[nuclei::test]
async fn accepted_tool_arguments_read_only_the_accepted_message() {
    use gents_protocol::output::{
        MessageBlock, MessagePublication, MessageRole, OutputOutcome, PayloadRef, TranscriptMessage,
    };
    use gents_protocol::tool_call::AwaitMode;
    use gents_toolcalls::call::lifecycle::admission_fixture::{
        publish_accepted_on_claimed_request, published_admission_with_owner, AcceptedFixtureCall,
        PublishedAdmissionOptions,
    };

    let (admitted, mut owner) = published_admission_with_owner(PublishedAdmissionOptions {
        name: "accepted-arguments-exact".into(),
        real_identity: true,
        await_mode: AwaitMode::Background,
        tool_name: Some(gents_protocol::tool_names::AGENT_TOOL_NAME.into()),
        composition: gents_observe::lifecycle_hooks::composition(),
        ..Default::default()
    })
    .await
    .expect("publish first accepted spawn");
    let node = admitted.node.clone();
    let second_arguments =
        serde_json::json!({"argv": ["new", "child"], "options": {"prompt": "second"}});
    let second = publish_accepted_on_claimed_request(
        node.clone(),
        &mut owner,
        &admitted.node_did,
        AcceptedFixtureCall {
            turn: 1,
            tool_name: gents_protocol::tool_names::AGENT_TOOL_NAME,
            tool_call_id: "bridge-second",
            arguments: second_arguments.clone(),
            await_mode: AwaitMode::Background,
            start_running: true,
        },
    )
    .await
    .expect("publish second accepted spawn");

    let first_doc = admitted.tool.doc_id().expect("first bridge").to_owned();
    let second_doc = second.doc_id().expect("second bridge").to_owned();
    let bridge = admitted.client
        .execute(&format!(
            r#"{{ AgentToolCall(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ node_did session_id requester_did request_doc_id }} }}"#,
            escape_graphql_string(&second_doc)
        ))
        .await
        .unwrap();
    let bridge = &bridge["data"]["AgentToolCall"][0];
    let text = |field: &str| bridge[field].as_str().map(str::to_owned);
    let (node_did, session_id) = (text("node_did").unwrap(), text("session_id").unwrap());
    let requester_did = text("requester_did");

    let unresolvable = TranscriptMessage {
        native_request_id: None,
        message_key: "unrelated-unresolvable".into(),
        session_id: session_id.clone(),
        node_did: node_did.clone(),
        requester_did: requester_did.clone(),
        request_doc_id: text("request_doc_id"),
        publication: MessagePublication::RequestExecution {
            execution_generation: "unrelated".into(),
        },
        outcome: OutputOutcome::Complete,
        sequence: 10_000,
        role: MessageRole::Assistant,
        native_id: None,
        created_at: "2026-09-25T00:00:00Z".into(),
        blocks: vec![MessageBlock::ToolCall {
            tool_call_doc_id: "unrelated-tool".into(),
            id: "unrelated-call".into(),
            call_id: None,
            name: "bash".into(),
            arguments: PayloadRef {
                close_doc_id: "missing-close".into(),
                stream: 0,
            },
            signature: None,
            additional_params: None,
        }],
    };
    let signer = owner.managed_agent_signer().expect("claimed Agent signer");
    let agent_access = ConfigAccess::local_with_agent_signer(
        node.clone(),
        identity::Did::new(&owner.request().agent_did).unwrap(),
        signer,
    )
    .unwrap();
    agent_access
        .transact_write("test.unrelated_message", |txn| {
            let unresolvable = &unresolvable;
            Box::pin(async move {
                let variables = gents_store::config_client::session_children::transcript_message_bound_variables(
                    txn,
                    unresolvable,
                )
                .await?;
                let session_doc = variables["input"]["session_doc_id"].as_str().unwrap();
                let response = txn
                    .execute_with_variables(
                        gents_protocol::output::rows::CREATE_AGENT_MESSAGE_MUTATION,
                        &variables,
                    )
                    .await?;
                let doc = gents_store::graphql::created_doc_id(&response, "AgentMessage")?;
                txn.add_resource_relationship(
                    "AgentMessage",
                    &doc,
                    "parent",
                    "sessions",
                    session_doc,
                )
                .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .expect("persist unrelated message");

    let access = &admitted.client;
    assert!(
        load_session_tool_calls(access, &node_did, &session_id, requester_did.as_deref())
            .await
            .is_err(),
        "premise: the session-wide reader resolves every message in the session"
    );
    let accepted = load_accepted_tool_calls(
        access,
        &node_did,
        &session_id,
        requester_did.as_deref(),
        &[first_doc.clone(), second_doc.clone()],
    )
    .await
    .expect("selected bindings read only their accepted messages");
    assert_eq!(accepted.len(), 2);
    let accepted = accepted
        .into_iter()
        .map(|call| (call.doc_id.unwrap(), call.args))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        serde_json::from_str::<Value>(&accepted[&first_doc]).unwrap(),
        serde_json::json!({"argv": ["new", owner.request().agent_did], "options": {"prompt": "work"}})
    );
    assert_eq!(
        serde_json::from_str::<Value>(&accepted[&second_doc]).unwrap(),
        second_arguments
    );

    let mut plugin_child = second
        .admit_plugin_effect(1, "file_digest", r#"{"totalCases":6}"#)
        .await
        .expect("admit plugin child");
    plugin_child.start_running().await.unwrap();
    plugin_child.complete("persisted digest").await.unwrap();
    let child_doc = plugin_child.doc_id().expect("plugin child doc").to_owned();
    let mixed = load_accepted_tool_calls(
        access,
        &node_did,
        &session_id,
        requester_did.as_deref(),
        &[first_doc.clone(), child_doc.clone()],
    )
    .await
    .expect("mixed direct and plugin-child bindings resolve without reading unrelated messages");
    assert_eq!(mixed.len(), 2);
    let mixed = mixed
        .into_iter()
        .map(|call| (call.doc_id.clone().unwrap(), call))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        serde_json::from_str::<Value>(&mixed[&child_doc].args).unwrap(),
        serde_json::json!({"totalCases": 6})
    );
    assert_eq!(
        mixed[&child_doc].result.as_deref(),
        Some("persisted digest")
    );
    assert!(load_accepted_tool_arguments(
        access,
        &node_did,
        "another-session",
        requester_did.as_deref(),
        &second_doc,
    )
    .await
    .expect("an out-of-scope document is absent, not an error")
    .is_empty());

    drop(owner);
    node.shutdown().await.expect("node shutdown");
    std::fs::remove_dir_all(admitted.path).unwrap();
}

#[nuclei::test]
async fn list_processes_skip_publishes_canonical_tool_result() {
    let node_db = gents_store::test_support::TestStore::start(
        "list-processes-skip-publishes-canonical-",
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let node = node_db.node.clone();
    let hook = signed_hook(&node, FailurePolicy::default()).await;
    hook.on_completion_call(&user_text_message("list processes"), &[])
        .await;
    let session_id = hook.session_id().await.unwrap();
    bind_interruptible_request(&hook, "request-control-result", &session_id).await;
    accept_hook_tool_call(&hook, "list-call", "process", r#"{"argv":["list"]}"#, None).await;

    assert!(matches!(
        hook.on_tool_call(
            "process",
            None,
            "list-call",
            r#"{"argv":["list"]}"#,
            &gents_loop::tool::ToolCallEnvelope::default()
        )
        .await,
        ToolCallHookAction::Skip { .. }
    ));

    let timeline = gents_observe::observe::run_timeline_fetch::load_run_timeline_rows(
        &hook.actor_access().unwrap(),
        "request-control-result",
    )
    .await
    .unwrap();
    let results = timeline
        .messages
        .iter()
        .flat_map(|row| match &row.message {
            Message::User { content } => content.as_slice(),
            _ => &[],
        })
        .filter_map(|content| match content {
            UserContent::ToolResult(result) => Some(result),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(results.len(), 1, "timeline={timeline:#?}");
    assert_eq!(results[0].id, "list-call");
}

#[nuclei::test]
async fn wait_and_cancel_process_skip_publish_canonical_tool_results() {
    let node_db = gents_store::test_support::TestStore::start(
        "wait-and-cancel-process-skip-publish-can",
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let node = node_db.node.clone();
    let hook = signed_hook(&node, FailurePolicy::default()).await;
    hook.on_completion_call(&user_text_message("control processes"), &[])
        .await;
    let session_id = hook.session_id().await.unwrap();
    bind_interruptible_request(&hook, "request-control-results", &session_id).await;

    let long_handle = "x".repeat(60 * 1024);
    let long_disallowed_tool = "y".repeat(60 * 1024);
    let cases = [
        (
            "wait-call",
            "process",
            r#"{"argv":["wait","missing-background-handle"]}"#.to_string(),
        ),
        (
            "cancel-call",
            "process",
            r#"{"argv":["cancel","missing-background-handle"]}"#.to_string(),
        ),
        (
            "wait-long-call",
            "process",
            serde_json::json!({ "argv": ["wait", long_handle] }).to_string(),
        ),
        (
            "spawn-long-call",
            "process",
            serde_json::json!({ "argv": ["spawn", long_disallowed_tool], "options": { "arguments": {} } })
                .to_string(),
        ),
    ];
    let mut skipped = Vec::new();
    for (id, name, args) in &cases {
        accept_hook_tool_call(&hook, id, name, args, None).await;
        let action = hook
            .on_tool_call(
                name,
                None,
                id,
                args,
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await;
        let ToolCallHookAction::Skip { reason } = action else {
            panic!("{name} should return its durable result to the provider; got {action:?}")
        };
        skipped.push((*id, reason));
    }

    let timeline = gents_observe::observe::run_timeline_fetch::load_run_timeline_rows(
        &hook.actor_access().unwrap(),
        "request-control-results",
    )
    .await
    .unwrap();
    let results = timeline
        .messages
        .iter()
        .flat_map(|row| match &row.message {
            Message::User { content } => content.as_slice(),
            _ => &[],
        })
        .filter_map(|content| match content {
            UserContent::ToolResult(result) => {
                result.content.iter().find_map(|content| match content {
                    ToolResultContent::Text(Text { text }) => {
                        Some((result.id.as_str(), text.as_str()))
                    }
                    _ => None,
                })
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(results.len(), cases.len(), "timeline={timeline:#?}");
    for ((expected_id, provider_text), (actual_id, replayed_text)) in skipped.iter().zip(&results) {
        assert_eq!(actual_id, expected_id);
        assert_eq!(
            replayed_text, provider_text,
            "provider replay must be exact"
        );
    }
    let long_row = fetch_tool_call_row(&hook, &session_id, "wait-long-call").await;
    let full = long_row["result"].as_str().expect("full raw long result");
    let bounded = skipped
        .iter()
        .find(|(id, _)| *id == "wait-long-call")
        .unwrap()
        .1
        .as_str();
    assert!(
        full.len() > bounded.len(),
        "full raw output must be retained"
    );
    assert!(bounded.contains("[Showing lines"));
    let long_spawn_row = fetch_tool_call_row(&hook, &session_id, "spawn-long-call").await;
    let full_spawn = long_spawn_row["result"]
        .as_str()
        .expect("full raw spawn failure");
    let bounded_spawn = skipped
        .iter()
        .find(|(id, _)| *id == "spawn-long-call")
        .unwrap()
        .1
        .as_str();
    assert!(
        full_spawn.len() > bounded_spawn.len(),
        "full raw spawn failure must be retained"
    );
    assert!(bounded_spawn.contains("[Showing lines"));
}

#[nuclei::test]
async fn timeline_fetch_filters_out_of_scope_session_rows_and_preserves_fork_origin_headers() {
    use gents_protocol::output::{
        MessageBlock, MessagePublication, MessageRole, OutputOutcome, PayloadRef, TranscriptMessage,
    };
    use gents_store::identity::NodeIdentity;

    let signed_home = gents_documents::test_support::SignedHome::start(
        "timeline-filter-scope",
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let binding = gents_inference::test_support::default_agent(&signed_home).await;
    let (db, user, access) = signed_home.into_parts();
    let node_did = db.node_identity.did().to_owned();
    let agent =
        gents_store::identity::resolve_agent_identity(db.node_identity.as_ref(), &binding).unwrap();
    let agent_access = ConfigAccess::local_managed_agent(
        db.node.clone(),
        identity::Did::new(agent.did()).unwrap(),
        agent.as_ref(),
    )
    .unwrap();

    gents_session::session::publish_signed_history(
        &db,
        &user,
        &access,
        &binding,
        "fork-source-session",
        &["origin one".into(), "origin two".into()],
    )
    .await;
    let forked = gents_session::session::fork_on(
        &access,
        gents_session::session::ForkParams {
            source_session_id: "fork-source-session",
            boundary: gents_session::session::ForkBoundary::UserTurn(2),
            caller_node_did: &node_did,
            caller_requester_did: Some(user.did()),
            target_agent_did: None,
        },
    )
    .await
    .unwrap();
    let target_session = forked.session_id;

    let agent_resp = agent_access
        .execute(&format!(
            r#"{{ Agent(filter: {{ agent_did: {{ _eq: "{}" }} }}, limit: 2) {{ _docID }} }}"#,
            escape_graphql_string(&binding.agent_did)
        ))
        .await
        .unwrap();
    let agent_doc = agent_resp["data"]["Agent"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    let session_resp = agent_access
        .execute(&format!(
            r#"{{ AgentSession(filter: {{ session_id: {{ _eq: "{}" }} }}, limit: 2) {{ _docID }} }}"#,
            escape_graphql_string(&target_session)
        ))
        .await
        .unwrap();
    let session_doc = session_resp["data"]["AgentSession"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();

    let mut request_docs = BTreeMap::new();
    for (req_id, req_session) in [
        ("req-other", "other-session"),
        ("req-target", target_session.as_str()),
    ] {
        let req_input = serde_json::json!({
            "request_id": req_id,
            "purpose": "normal",
            "node_did": node_did,
            "requester_did": user.did(),
            "agent_did": binding.agent_did,
            "session_id": req_session,
            "content": req_id,
            "lifecycle_state": "completed",
            "created_at": "2026-11-28T00:00:00Z",
        });
        let doc = agent_access
            .transact_write("test.timeline.seed_req", |txn| {
                let req_input = &req_input;
                let agent_doc = &agent_doc;
                let session_doc = &session_doc;
                Box::pin(async move {
                    let resp = txn
                        .execute_with_variables(
                            "mutation($input: AgentRequestMutationInputArg!) { create_AgentRequest(input: $input) { _docID } }",
                            &serde_json::json!({"input": gents_store::test_support::filed_input_in_txn(txn, "AgentRequest", serde_json::json!(req_input)).await}),
                        )
                        .await?;
                    let doc = gents_store::graphql::created_doc_id(&resp, "AgentRequest")?;
                    txn.add_resource_relationship(
                        "AgentRequest",
                        &doc,
                        "parent",
                        "agents",
                        agent_doc,
                    )
                    .await?;
                    txn.add_resource_relationship(
                        "AgentRequest",
                        &doc,
                        "session",
                        "sessions",
                        session_doc,
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(doc)
                })
            })
            .await
            .unwrap();
        request_docs.insert(req_id.to_owned(), doc);
    }

    let other_req_doc = request_docs["req-other"].clone();
    let unresolvable = TranscriptMessage {
        native_request_id: None,
        message_key: "out-of-scope-unresolvable".into(),
        session_id: target_session.clone(),
        node_did: node_did.clone(),
        requester_did: Some(user.did().to_owned()),
        request_doc_id: Some(other_req_doc.clone()),
        publication: MessagePublication::RequestExecution {
            execution_generation: "other".into(),
        },
        outcome: OutputOutcome::Complete,
        sequence: 99,
        role: MessageRole::Assistant,
        native_id: None,
        created_at: "2026-11-28T00:01:00Z".into(),
        blocks: vec![MessageBlock::ToolCall {
            tool_call_doc_id: "other-tool-doc".into(),
            id: "other-call".into(),
            call_id: None,
            name: "bash".into(),
            arguments: PayloadRef {
                close_doc_id: "missing-close-doc".into(),
                stream: 0,
            },
            signature: None,
            additional_params: None,
        }],
    };
    let other_tool = serde_json::json!({
        "tool_call_key": "other-tool-key",
        "request_id": "req-other",
        "request_doc_id": other_req_doc,
        "session_id": target_session,
        "session_doc_id": session_doc,
        "node_did": node_did,
        "requester_did": user.did(),
        "agent_did": binding.agent_did,
        "tool_name": "bash",
        "tool_call_id": "other-call",
        "status": "completed",
        "lifecycle_state": "completed",
        "spawned_by_tool_call_doc_id": "missing-parent-tool-doc",
    });
    let other_compaction = serde_json::json!({
        "compaction_key": "other-compaction",
        "request_id": "req-other",
        "request_doc_id": other_req_doc,
        "session_id": target_session,
        "node_did": node_did,
        "requester_did": user.did(),
        "sequence": 1,
        "summary": "other summary",
        "messages_compacted": 2,
        "compacted_through_sequence": 2,
        "original_tokens": 100,
        "compacted_tokens": 20,
        "created_at": "2026-11-28T00:01:00Z",
    });
    let other_rendered = serde_json::json!({
        "capture_key": "other-rendered",
        "request_id": "req-other",
        "request_doc_id": other_req_doc,
        "request_commit_cid": "cid-other",
        "session_id": target_session,
        "session_doc_id": session_doc,
        "node_did": node_did,
        "requester_did": user.did(),
        "agent_did": binding.agent_did,
        "capture_scope": "inference.0",
        "turn_index": 0,
        "attempt": 0,
        "capture_version": 1,
        "model_name": "model",
        "source": "anthropic",
        "request_json": "{}",
        "provenance_json": "{}",
        "created_at": "2026-11-28T00:01:00Z",
    });
    agent_access
        .transact_write("test.timeline.out_of_scope_rows", |txn| {
            let unresolvable = &unresolvable;
            let other_tool = &other_tool;
            let other_compaction = &other_compaction;
            let other_rendered = &other_rendered;
            let session_doc = &session_doc;
            Box::pin(async move {
                let msg_vars = gents_store::config_client::session_children::transcript_message_bound_variables(
                    txn,
                    unresolvable,
                )
                .await?;
                let msg_resp = txn
                    .execute_with_variables(
                        gents_protocol::output::rows::CREATE_AGENT_MESSAGE_MUTATION,
                        &msg_vars,
                    )
                    .await?;
                let msg_doc = gents_store::graphql::created_doc_id(&msg_resp, "AgentMessage")?;
                txn.add_resource_relationship("AgentMessage", &msg_doc, "parent", "sessions", session_doc)
                    .await?;
                for (col, mut_str, input) in [
                    ("AgentToolCall", "mutation($input: AgentToolCallMutationInputArg!) { create_AgentToolCall(input: $input) { _docID } }", other_tool),
                    ("CompactionEntry", "mutation($input: CompactionEntryMutationInputArg!) { create_CompactionEntry(input: $input) { _docID } }", other_compaction),
                    ("RenderedRequest", "mutation($input: RenderedRequestMutationInputArg!) { create_RenderedRequest(input: $input) { _docID } }", other_rendered),
                ] {
                    let resp = txn
                        .execute_with_variables(mut_str, &gents_store::test_support::filed_under(input, session_doc))
                        .await?;
                    let doc = gents_store::graphql::created_doc_id(&resp, col)?;
                    txn.add_resource_relationship(col, &doc, "parent", "sessions", session_doc)
                        .await?;
                }
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();

    let rows = load_run_timeline_rows(&access, "req-target")
        .await
        .expect("out-of-scope session rows must be filtered at query time without reconstructing unresolvable messages");
    assert_eq!(
        rows.messages.len(),
        2,
        "fork-origin unbound headers remain visible"
    );
    assert!(rows.messages.iter().all(|row| row.request_doc_id.is_none()));
    assert!(rows.tool_calls.is_empty());
    assert!(rows.compactions.is_empty());
    assert!(rows.rendered_requests.is_empty());

    db.node.shutdown().await.expect("node shutdown");
}
