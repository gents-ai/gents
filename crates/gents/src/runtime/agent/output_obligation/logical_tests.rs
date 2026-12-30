use super::*;
use gents_protocol::request_admission::{
    AgentRequestAdmissionRecord, AgentRequestCreate, RequestScope,
};
use gents_protocol::row::AgentRequestRow;
use gents_protocol::tool_call::AwaitMode;
use gents_session::request::lifecycle::{
    ClaimOutcome, RequestLifecycle, RequestTerminalOutcome, TerminalizeResult,
};
use gents_session::request::streaming::DefraStreamWriter;
use gents_store::identity::{KeyIdentity, NodeIdentity};
use gents_toolcalls::call::lifecycle::ToolCallLifecycle;
use serde_json::json;
use std::{sync::Arc, time::Duration};

/// A started Node and its runtime root, which is the Node's identity. Agents
/// derived from the root are the Node's own Agents.
async fn rooted_node() -> (gents_store::test_support::TestStore, KeyIdentity) {
    let db = gents_store::test_support::TestStore::start(
        "output-obligation",
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let root = gents_store::test_support::held_runtime_identity(db.node_identity.did());
    (db, root)
}

/// The Node's live Agent, created by its enrolled User; its DID derives from
/// the runtime root and a creation nonce.
async fn live_agent(
    db: gents_store::test_support::TestStore,
    root: &KeyIdentity,
) -> (gents_store::test_support::TestStore, Arc<dyn NodeIdentity>) {
    let signed_home =
        gents_documents::test_support::SignedHome::enroll(db, "output-obligation").await;
    let binding = gents_inference::test_support::default_agent(&signed_home).await;
    let (db, _user, _access) = signed_home.into_parts();
    let agent = gents_store::identity::resolve_agent_identity(root, &binding).unwrap();
    (db, agent)
}

async fn persist_request(
    node: &Arc<EmbeddedNode>,
    agent: &dyn NodeIdentity,
    create: &AgentRequestCreate,
) -> AgentRequestRow {
    let actor = identity::Did::new(&create.agent_did).unwrap();
    let access = gents_store::config_client::ConfigAccess::local_with_optional_agent_signer(
        node.clone(),
        actor.clone(),
        agent.managed_agent_signer(),
    )
    .unwrap();
    let session = escape_graphql_string(&create.session_id);
    let node_did = escape_graphql_string(&create.node_did);
    let existing = access.execute(&format!(
        r#"{{ AgentSession(filter: {{ node_did: {{ _eq: "{node_did}" }}, session_id: {{ _eq: "{session}" }} }}) {{ _docID }} }}"#,
    )).await.unwrap();
    let rows = existing["data"]["AgentSession"].as_array().unwrap();
    let session_doc = if rows.is_empty() {
        let created = access.write("test.output_obligation.session", &gents_store::test_support::filed_rows_as(&access, &format!(
            r#"mutation {{ create_AgentSession(input: {{ node_did: "{node_did}", session_id: "{session}", requester_did: "{}", agent_did: "{}", created_at: "2026-09-05T00:00:00Z" }}) {{ _docID }} }}"#,
            escape_graphql_string(&create.requester_did), escape_graphql_string(&create.agent_did),
        )).await).await.unwrap();
        let doc = gents_store::graphql::created_doc_id(&created, "AgentSession").unwrap();
        gents_store::test_support::relationships::actor_in_txn(
            &access,
            "AgentSession",
            &doc,
            "working_agent",
            &actor,
            false,
        )
        .await
        .unwrap();
        access
            .transact_write("test.output_obligation.session_marker", |txn| {
                let (doc, node_did, session) = (&doc, &create.node_did, &create.session_id);
                Box::pin(async move {
                    gents_session::session::interrupt_marker::create_in_txn(
                        txn, doc, node_did, session,
                    )
                    .await
                })
            })
            .await
            .unwrap();
        doc
    } else {
        assert_eq!(rows.len(), 1);
        rows[0]["_docID"].as_str().unwrap().to_owned()
    };
    let created = access
        .write(
            "test.output_obligation.request",
            &gents_store::test_support::filed_rows_as(&access, &create.graphql_mutation().unwrap())
                .await,
        )
        .await
        .unwrap();
    let request_doc = gents_store::graphql::created_doc_id(&created, "AgentRequest").unwrap();
    gents_store::test_support::relationships::actor_in_txn(
        &access,
        "AgentRequest",
        &request_doc,
        "working_agent",
        &actor,
        false,
    )
    .await
    .unwrap();
    gents_store::test_support::relationships::resource_in_txn(
        &access,
        "AgentRequest",
        &request_doc,
        "session",
        "sessions",
        &session_doc,
        false,
    )
    .await
    .unwrap();
    let data = access
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ {} }} }}"#,
            escape_graphql_string(&request_doc),
            gents_protocol::request_admission::SIGNED_REQUEST_FIELDS,
        ))
        .await
        .unwrap();
    serde_json::from_value(data["data"]["AgentRequest"][0].clone()).unwrap()
}

async fn claimed(
    node: &Arc<EmbeddedNode>,
    agent: &dyn NodeIdentity,
    request: &AgentRequestRow,
    previous: Option<(RequestLifecycle, Option<String>)>,
) -> RequestLifecycle {
    if let Some((mut previous, message_doc_id)) = previous {
        let selection = match message_doc_id {
            Some(message_doc_id) => {
                gents_protocol::output::TerminalOutput::Message { message_doc_id }
            }
            None => gents_protocol::output::TerminalOutput::NoMessage,
        };
        previous
            .terminalize_owned(
                RequestTerminalOutcome::Failed,
                selection,
                Some("fixture request terminal before the next same-session claim"),
            )
            .await
            .unwrap();
    }
    let mut lifecycle =
        RequestLifecycle::new_with_node_did(node.clone(), request.clone().try_into().unwrap(), 60);
    if agent.managed_agent_signer().is_some() {
        lifecycle.bind_managed_agent(agent).unwrap();
    }
    assert_eq!(lifecycle.claim().await.unwrap(), ClaimOutcome::Claimed);
    lifecycle
}

async fn begin_writer(
    lifecycle: &mut RequestLifecycle,
    node: &Arc<EmbeddedNode>,
) -> DefraStreamWriter {
    // The writer carries the lifecycle's managed Agent signer, as production does.
    let writer =
        DefraStreamWriter::new_for_lifecycle(node.clone(), &*lifecycle, Duration::from_millis(1))
            .unwrap();
    lifecycle.begin_owned_execution(&writer).await.unwrap();
    writer
}

async fn publish_accepted_turn(
    writer: &DefraStreamWriter,
    lifecycle: &mut RequestLifecycle,
    turn: usize,
    attempt: u32,
    tool_call_id: &str,
    tool_name: &str,
    arguments: &serde_json::Value,
) -> (gents_session::request::streaming::AcceptedToolCall, String) {
    writer
        .start_provider_attempt(
            &lifecycle.request().doc_id,
            turn,
            attempt,
            "inference.1".parse().unwrap(),
        )
        .await;
    let message = gents_protocol::message::Message::Assistant {
        request_id: None,
        id: Some("provider-message".into()),
        content: vec![gents_protocol::message::AssistantContent::ToolCall(
            gents_protocol::message::ToolCall {
                raw_arguments: None,
                id: tool_call_id.into(),
                call_id: None,
                function: gents_protocol::message::ToolFunction::new(
                    tool_name.into(),
                    arguments.clone(),
                ),
                signature: None,
                additional_params: None,
            },
        )],
    };
    let mut published = writer
        .publish_native_turn(lifecycle, turn, attempt, &message)
        .await
        .unwrap();
    assert_eq!(
        published.accepted_tools.len(),
        1,
        "canonical publication must accept exactly one tool call"
    );
    let accepted = published.accepted_tools.pop().unwrap();
    (accepted, published.message_doc_id)
}

async fn terminalize_accepted_tool(
    node: &Arc<EmbeddedNode>,
    lifecycle: &mut RequestLifecycle,
    accepted: gents_session::request::streaming::AcceptedToolCall,
    completed: bool,
) -> ToolCallLifecycle {
    let deadline = lifecycle
        .claimed_deadline_at()
        .expect("claimed request deadline");
    let mut tool = ToolCallLifecycle::from_accepted(
        node.clone(),
        lifecycle.request().node_did.clone(),
        lifecycle.request().requester_did.clone(),
        accepted,
        deadline,
        AwaitMode::Foreground,
    )
    .unwrap();
    tool.start_running().await.unwrap();
    if completed {
        assert!(tool.complete_owned("persisted output", None).await.unwrap());
    } else {
        assert!(tool
            .fail_owned(
                "write failed",
                gents_loop::tool_call_lifecycle::FailureClass::External,
                None
            )
            .await
            .unwrap());
    }
    tool
}

#[nuclei::test]
async fn non_deadline_request_terminalization_does_not_timeout_running_wait() {
    for interrupted in [true, false] {
        let (db, identity) = rooted_node().await;
        let node = db.node.clone();
        let now = chrono::Utc::now();
        let created_at = now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let valid_until =
            (now + chrono::Duration::minutes(5)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let request_id = if interrupted {
            "running-wait-interrupted"
        } else {
            "running-wait-predeadline-failed"
        };
        let mut create = AgentRequestCreate::base(
            gents_protocol::request_admission::RequestPurpose::Normal,
            request_id,
            RequestScope::new(identity.did(), identity.did(), identity.did(), request_id),
            "Wait for the background process",
            "interactive",
            &created_at,
            AgentRequestAdmissionRecord::local_self(identity.did()),
        );
        create.valid_until = Some(valid_until);
        gents_session::request::admission::sign_agent_request_create(&identity, &mut create)
            .await
            .unwrap();
        let row = persist_request(&node, &identity, &create).await;
        let mut lifecycle = claimed(&node, &identity, &row, None).await;
        let writer = begin_writer(&mut lifecycle, &node).await;
        let (accepted, message_doc_id) = publish_accepted_turn(
            &writer,
            &mut lifecycle,
            0,
            0,
            "native-running-wait",
            "process",
            &json!({"argv": ["wait", "process-1"]}),
        )
        .await;
        let tool_call_doc_id = accepted.tool_call_doc_id.clone();
        let mut tool = ToolCallLifecycle::from_accepted(
            node.clone(),
            lifecycle.request().node_did.clone(),
            lifecycle.request().requester_did.clone(),
            accepted,
            lifecycle.claimed_deadline_at().expect("claimed deadline"),
            AwaitMode::Foreground,
        )
        .unwrap();
        tool.start_running().await.unwrap();

        if interrupted {
            gents_session::request::interrupt::interrupt_request_by_doc_id_with_access(
                &gents_store::config_client::ConfigAccess::local_as(
                    node.clone(),
                    identity::Did::new(identity.did()).unwrap(),
                ),
                &lifecycle.request().doc_id,
                &lifecycle.request().node_did,
                lifecycle.request().requester_did.as_deref(),
            )
            .await
            .unwrap();
        }
        assert_eq!(
            lifecycle
                .terminalize_owned(
                    RequestTerminalOutcome::Failed,
                    gents_protocol::output::TerminalOutput::Message { message_doc_id },
                    Some(if interrupted {
                        "operator interrupted request"
                    } else {
                        "provider failed before request deadline"
                    }),
                )
                .await
                .unwrap(),
            TerminalizeResult::Won
        );

        let response = gents_store::config_client::ConfigAccess::local_as(
            node.clone(), identity::Did::new(identity.did()).unwrap(),
        ).execute(
            &format!(
                r#"{{ AgentToolCall(filter: {{ _docID: {{ _eq: "{}" }} }}, limit: 1) {{ lifecycle_state cancel_cause tool_failure_class stuck_since }} }}"#,
                escape_graphql_string(&tool_call_doc_id),
            ),
        )
        .await.unwrap();
        let observed = &response["data"]["AgentToolCall"][0];
        assert_eq!(observed["lifecycle_state"], "running");
        assert!(observed["cancel_cause"].is_null());
        assert!(observed["tool_failure_class"].is_null());
        assert!(observed["stuck_since"].is_string());
    }
}

#[nuclei::test]
async fn generated_logical_output_obligation_cases_drive_signed_requests_and_durable_writes() {
    for case in
        gents_lean_vocab::families::logical_output_obligation_contracts_gate::cases::<String>()
    {
        let input = &case.input;
        let (db, identity) = rooted_node().await;
        let (db, agent) = live_agent(db, &identity).await;
        let node = db.node.clone();
        assert_ne!(identity.did(), agent.did());
        let automated = input.automated_root;
        let mut root = AgentRequestCreate::base(
            gents_protocol::request_admission::RequestPurpose::Normal,
            "output-root",
            RequestScope::new(identity.did(), agent.did(), agent.did(), "output-session"),
            "Write the result",
            if automated {
                "scheduled"
            } else {
                "interactive"
            },
            "2026-09-05T00:00:00Z",
            if automated {
                AgentRequestAdmissionRecord::runtime_automated_trigger(
                    agent.did(),
                    "output-trigger",
                )
            } else {
                AgentRequestAdmissionRecord::local_self(agent.did())
            },
        );
        if automated {
            root.caused_by_trigger_kind = Some("event".into());
            root.caused_by_trigger_id = Some("output-trigger".into());
            root.caused_by_trigger_doc_id = Some("original-trigger-doc".into());
            root.caused_by_source_doc_id = Some("original-area-doc".into());
            root.caused_by_trigger_context =
                Some(json!({"source_fields":{"area_id":"area-a","expected_total":2}}).to_string());
        }
        gents_session::request::admission::sign_agent_request_create(agent.as_ref(), &mut root)
            .await
            .unwrap();
        let root_row = persist_request(&node, agent.as_ref(), &root).await;
        let root_request = gents_protocol::row::AgentRequest::try_from(root_row.clone()).unwrap();
        let mut child = gents_observe::goal::continuation::prepare_goal_continuation(
            &root_request,
            agent.did().into(),
            "output-goal",
            "Finish missing writes",
            gents_protocol::request_input::GoalContinuationInput {
                sequence: 1,
                wrapup: false,
            },
            "2026-09-05T00:00:01Z",
            root_request.request_hop,
        )
        .unwrap();
        if !input.authenticated_child {
            child.caused_by_parent_request_doc_id = Some("wrong-physical-parent".into());
        }
        gents_session::request::admission::sign_agent_request_create(agent.as_ref(), &mut child)
            .await
            .unwrap();
        let child_row = persist_request(&node, agent.as_ref(), &child).await;
        assert_eq!(
            child_row.caused_by_trigger_context,
            root_row.caused_by_trigger_context
        );
        assert_eq!(
            child_row.caused_by_source_doc_id,
            root_row.caused_by_source_doc_id
        );
        let request = gents_protocol::row::AgentRequest::try_from(child_row.clone()).unwrap();
        let mut outsider = AgentRequestCreate::base(
            gents_protocol::request_admission::RequestPurpose::Normal,
            "output-outsider",
            RequestScope::new(identity.did(), agent.did(), agent.did(), "output-session"),
            "Independent request",
            "interactive",
            "2026-09-05T00:00:02Z",
            AgentRequestAdmissionRecord::local_self(agent.did()),
        );
        gents_session::request::admission::sign_agent_request_create(agent.as_ref(), &mut outsider)
            .await
            .unwrap();
        let outsider_row = persist_request(&node, agent.as_ref(), &outsider).await;
        let mut stored = rapidhash::RapidHashSet::default();
        let mut previous: Option<(RequestLifecycle, Option<String>)> = None;
        let mut writes_by_request: std::collections::BTreeMap<
            u64,
            Vec<&gents_lean_vocab::families::logical_output_obligation_contracts_gate::Write>,
        > = Default::default();
        for write in &input.writes {
            let call = write.call_doc;
            if !stored.insert(call) {
                continue;
            }
            writes_by_request
                .entry(write.request_doc)
                .or_default()
                .push(write);
        }
        for request_doc in [10_u64, 20, 30] {
            let row: &AgentRequestRow = match request_doc {
                10 => &root_row,
                20 => &child_row,
                30 => &outsider_row,
                other => panic!("unmapped request {other}"),
            };
            let writes = writes_by_request.remove(&request_doc).unwrap_or_default();
            let mut lifecycle = claimed(&node, agent.as_ref(), row, previous.take()).await;
            if writes.is_empty() {
                previous = Some((lifecycle, None));
                continue;
            }
            let writer = begin_writer(&mut lifecycle, &node).await;
            let mut last_message_doc_id: Option<String> = None;
            for (turn, write) in writes.iter().enumerate() {
                let call = write.call_doc;
                let expected = if !input.count_valid {
                    if call == 100 {
                        2
                    } else {
                        3
                    }
                } else {
                    input.expected_count.unwrap_or(2)
                };
                let (accepted, message_doc_id) = publish_accepted_turn(
                    &writer,
                    &mut lifecycle,
                    turn,
                    0,
                    &format!("native-write-{call}"),
                    if write.tool == 1 {
                        "write_result"
                    } else {
                        "other_tool"
                    },
                    &json!({"expected_total": expected}),
                )
                .await;
                terminalize_accepted_tool(&node, &mut lifecycle, accepted, write.completed).await;
                last_message_doc_id = Some(message_doc_id);
            }
            let doc_id = last_message_doc_id
                .expect("each fixture request publishes at least one owned assistant header");
            previous = Some((lifecycle, Some(doc_id)));
        }
        assert!(writes_by_request.is_empty());
        let configured = vec![(
            "write_result".into(),
            gents_documents::WriteToolOutputObligation {
                scope: if input.request_scope {
                    gents_documents::WriteToolOutputObligationScope::Request
                } else {
                    gents_documents::WriteToolOutputObligationScope::Trigger
                },
                minimum_writes: input.minimum as usize,
                expected_count_field: (input.expected_count.is_some() || !input.count_valid)
                    .then(|| "expected_total".into()),
            },
        )];
        let observed =
            match OutputObligationGate::for_request(node.clone(), &request, &configured).await {
                Err(error) => {
                    assert!(
                        !input.authenticated_child,
                        "{}: unexpected ancestry error {error:#}",
                        input.name
                    );
                    assert!(error.to_string().contains("parent is absent"), "{error:#}");
                    "reject"
                }
                Ok(None) => "complete",
                Ok(Some(gate)) => {
                    assert_eq!(gate.access.actor_did().as_deref(), Some(agent.did()));
                    match gate.unmet().await {
                        Err(error) => {
                            assert!(
                                !input.count_valid,
                                "{}: unexpected gate error {error:#}",
                                input.name
                            );
                            assert!(error.to_string().contains("disagree"), "{error:#}");
                            "reject"
                        }
                        Ok(unmet) if unmet.is_empty() => "complete",
                        Ok(_) => "continue",
                    }
                }
            };
        node.shutdown().await.expect("node shutdown");
        case.check(observed.to_string());
    }
}

#[nuclei::test]
async fn dynamic_count_failures_are_observed_not_defaulted() {
    for (arguments, reason) in [
        (
            json!({"other_field": 1}),
            "the write is missing the expected_count_field",
        ),
        (
            json!({"expected_total": "03"}),
            "a leading-zero count is not canonical",
        ),
        (
            json!({"expected_total": 0}),
            "zero is not a canonical positive count",
        ),
        (
            json!({"expected_total": -2}),
            "a negative count is not a canonical positive integer",
        ),
    ] {
        let (db, identity) = rooted_node().await;
        let node = db.node.clone();
        let mut create = AgentRequestCreate::base(
            gents_protocol::request_admission::RequestPurpose::Normal,
            "request-count-fail-closed",
            RequestScope::new(
                identity.did(),
                identity.did(),
                identity.did(),
                "session-count-fail-closed",
            ),
            "Count write",
            "interactive",
            "2026-09-05T00:00:00Z",
            AgentRequestAdmissionRecord::local_self(identity.did()),
        );
        gents_session::request::admission::sign_agent_request_create(&identity, &mut create)
            .await
            .unwrap();
        let row = persist_request(&node, &identity, &create).await;
        let gate = OutputObligationGate::new(
            node.clone(),
            identity::Did::new(identity.did()).unwrap(),
            gents_protocol::output::rows::RequestOutputScope {
                node_did: row.node_did.as_deref().unwrap(),
                session_id: row.session_id.as_deref().unwrap(),
                request_doc_id: row
                    .doc_id
                    .as_deref()
                    .expect("persisted physical request ID"),
            },
            vec![ActiveOutputObligation {
                tool_name: "write_result".to_string(),
                contract: gents_documents::WriteToolOutputObligation {
                    scope: gents_documents::WriteToolOutputObligationScope::Trigger,
                    minimum_writes: 1,
                    expected_count_field: Some("expected_total".to_string()),
                },
            }],
        );
        let mut lifecycle = claimed(&node, &identity, &row, None).await;
        let writer = begin_writer(&mut lifecycle, &node).await;
        let (accepted, _) = publish_accepted_turn(
            &writer,
            &mut lifecycle,
            0,
            0,
            "native-count-write",
            "write_result",
            &arguments,
        )
        .await;
        terminalize_accepted_tool(&node, &mut lifecycle, accepted, true).await;

        let error = gate
            .unmet()
            .await
            .expect_err("a malformed durable count must fail the gate closed");
        assert!(
            error.to_string().contains("expected_count_field"),
            "{reason}: unexpected error {error:#}"
        );
        node.shutdown().await.expect("node shutdown");
    }
}

#[nuclei::test]
async fn same_tool_calls_with_conflicting_declared_counts_reject_the_gate() {
    let (db, identity) = rooted_node().await;
    let node = db.node.clone();
    let mut create = AgentRequestCreate::base(
        gents_protocol::request_admission::RequestPurpose::Normal,
        "request-count-conflict",
        RequestScope::new(
            identity.did(),
            identity.did(),
            identity.did(),
            "session-count-conflict",
        ),
        "Conflicting count writes",
        "interactive",
        "2026-09-05T00:00:00Z",
        AgentRequestAdmissionRecord::local_self(identity.did()),
    );
    gents_session::request::admission::sign_agent_request_create(&identity, &mut create)
        .await
        .unwrap();
    let row = persist_request(&node, &identity, &create).await;
    let mut lifecycle = claimed(&node, &identity, &row, None).await;
    let writer = begin_writer(&mut lifecycle, &node).await;
    writer
        .start_provider_attempt(
            &lifecycle.request().doc_id,
            0,
            0,
            "inference.1".parse().unwrap(),
        )
        .await;
    let message = gents_protocol::message::Message::Assistant {
        request_id: None,
        id: Some("provider-message".into()),
        content: vec![
            gents_protocol::message::AssistantContent::ToolCall(
                gents_protocol::message::ToolCall {
                    raw_arguments: None,
                    id: "native-write-a".into(),
                    call_id: None,
                    function: gents_protocol::message::ToolFunction::new(
                        "write_result".into(),
                        json!({"expected_total": 2}),
                    ),
                    signature: None,
                    additional_params: None,
                },
            ),
            gents_protocol::message::AssistantContent::ToolCall(
                gents_protocol::message::ToolCall {
                    raw_arguments: None,
                    id: "native-write-b".into(),
                    call_id: None,
                    function: gents_protocol::message::ToolFunction::new(
                        "write_result".into(),
                        json!({"expected_total": 3}),
                    ),
                    signature: None,
                    additional_params: None,
                },
            ),
        ],
    };
    let mut published = writer
        .publish_native_turn(&lifecycle, 0, 0, &message)
        .await
        .unwrap();
    assert_eq!(
        published.accepted_tools.len(),
        2,
        "one canonical header must accept both physical tool calls"
    );
    let deadline = lifecycle.claimed_deadline_at().unwrap();
    for accepted in published.accepted_tools.drain(..) {
        let mut tool = ToolCallLifecycle::from_accepted(
            node.clone(),
            lifecycle.request().node_did.clone(),
            lifecycle.request().requester_did.clone(),
            accepted,
            deadline,
            AwaitMode::Foreground,
        )
        .unwrap();
        tool.start_running().await.unwrap();
        tool.complete("persisted output").await.unwrap();
    }

    let gate = OutputObligationGate::new(
        node.clone(),
        identity::Did::new(identity.did()).unwrap(),
        request_scope(lifecycle.request()),
        vec![ActiveOutputObligation {
            tool_name: "write_result".to_string(),
            contract: gents_documents::WriteToolOutputObligation {
                scope: gents_documents::WriteToolOutputObligationScope::Trigger,
                minimum_writes: 1,
                expected_count_field: Some("expected_total".to_string()),
            },
        }],
    );
    let error = gate
        .unmet()
        .await
        .expect_err("conflicting declared counts must fail the gate closed");
    assert!(
        error.to_string().contains("disagree"),
        "the per-tool count conflict must be detected as a disagreement: {error:#}"
    );
    assert!(
        !error.to_string().contains("unique physical tool binding"),
        "two same-tool writes must resolve individually, not surface as name ambiguity: {error:#}"
    );
    node.shutdown().await.expect("node shutdown");
}

async fn start_running_tool_call(
    node: &Arc<EmbeddedNode>,
    identity: &KeyIdentity,
    request_id: &str,
    session_id: &str,
    tool_call_id: &str,
    tool_name: &str,
    arguments: &serde_json::Value,
) -> (RequestLifecycle, ToolCallLifecycle) {
    let mut create = AgentRequestCreate::base(
        gents_protocol::request_admission::RequestPurpose::Normal,
        request_id,
        RequestScope::new(identity.did(), identity.did(), identity.did(), session_id),
        "Derived write obligation test",
        "interactive",
        "2026-09-05T00:00:00Z",
        AgentRequestAdmissionRecord::local_self(identity.did()),
    );
    gents_session::request::admission::sign_agent_request_create(identity, &mut create)
        .await
        .unwrap();
    let row = persist_request(node, identity, &create).await;
    let mut lifecycle = claimed(node, identity, &row, None).await;
    let writer = begin_writer(&mut lifecycle, node).await;
    let (accepted, _) = publish_accepted_turn(
        &writer,
        &mut lifecycle,
        0,
        0,
        tool_call_id,
        tool_name,
        arguments,
    )
    .await;
    let deadline = lifecycle.claimed_deadline_at().unwrap();
    let mut tool = ToolCallLifecycle::from_accepted(
        node.clone(),
        lifecycle.request().node_did.clone(),
        lifecycle.request().requester_did.clone(),
        accepted,
        deadline,
        AwaitMode::Foreground,
    )
    .unwrap();
    tool.start_running().await.unwrap();
    (lifecycle, tool)
}

fn request_scope(
    request: &gents_protocol::row::AgentRequest,
) -> gents_protocol::output::rows::RequestOutputScope<'_> {
    gents_protocol::output::rows::RequestOutputScope {
        node_did: &request.node_did,
        session_id: &request.session_id,
        request_doc_id: &request.doc_id,
    }
}

fn digest_gate(
    node: &Arc<EmbeddedNode>,
    identity: &KeyIdentity,
    request: gents_protocol::output::rows::RequestOutputScope<'_>,
    expected_count_field: Option<&str>,
) -> OutputObligationGate {
    OutputObligationGate::new(
        node.clone(),
        identity::Did::new(identity.did()).unwrap(),
        request,
        vec![ActiveOutputObligation {
            tool_name: "file_digest".to_string(),
            contract: gents_documents::WriteToolOutputObligation {
                scope: gents_documents::WriteToolOutputObligationScope::Trigger,
                minimum_writes: 1,
                expected_count_field: expected_count_field.map(str::to_owned),
            },
        }],
    )
}

#[nuclei::test]
async fn plugin_child_write_satisfies_output_obligation() {
    let (db, identity) = rooted_node().await;
    let node = db.node.clone();
    let (lifecycle, mut script) = start_running_tool_call(
        &node,
        &identity,
        "request-plugin-child-obligation",
        "session-plugin-child-obligation",
        "native-script-call",
        "script",
        &json!({"script": "await tools.file_digest({expected_total: 2, totalCases: 6})"}),
    )
    .await;

    let mut first = script
        .admit_plugin_effect(1, "file_digest", r#"{"expected_total":2,"totalCases":6}"#)
        .await
        .unwrap();
    first.start_running().await.unwrap();
    first.complete("persisted digest 1").await.unwrap();

    let gate = digest_gate(
        &node,
        &identity,
        request_scope(lifecycle.request()),
        Some("expected_total"),
    );

    let unmet = gate
        .unmet()
        .await
        .expect("plugin-child write must resolve through its accepted parent chain");
    assert_eq!(
        unmet,
        vec![UnmetOutputObligation {
            tool_name: "file_digest".to_string(),
            minimum_writes: 1,
            completed_writes: 1,
            expected_writes: Some(2),
            expected_count_field: Some("expected_total".to_string()),
        }]
    );

    let mut second = script
        .admit_plugin_effect(2, "file_digest", r#"{"expected_total":2,"totalCases":6}"#)
        .await
        .unwrap();
    second.start_running().await.unwrap();
    second.complete("persisted digest 2").await.unwrap();
    script.complete("script done").await.unwrap();

    let unmet = gate
        .unmet()
        .await
        .expect("completed plugin-child writes must satisfy the output obligation");
    assert!(unmet.is_empty(), "expected satisfied gate, got {unmet:?}");

    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn forged_plugin_child_write_fails_output_obligation_gate_closed() {
    let (db, identity) = rooted_node().await;
    let node = db.node.clone();
    let (lifecycle, script) = start_running_tool_call(
        &node,
        &identity,
        "request-forged-plugin-child",
        "session-forged-plugin-child",
        "native-script-forged-parent",
        "script",
        &json!({"script": "noop"}),
    )
    .await;

    let access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(identity.did()).unwrap(),
    );
    access
        .write(
            "test.forged_plugin_child_obligation",
            &gents_store::test_support::filed_rows_as(
                &access,
                &format!(
                    r#"mutation {{ create_AgentToolCall(input: {{
                    tool_call_key: "forged-effect", tool_call_id: "forged-effect",
                    tool_name: "file_digest", request_id: "{}", request_doc_id: "{}",
                    session_id: "{}", node_did: "{}", requester_did: "{}",
                    message_sequence: {}, status: "completed", lifecycle_state: "completed",
                    plugin_parent_tool_call_doc_id: "{}", plugin_effect_ordinal: 1,
                    await_mode: "foreground", deadline_at: "{}"
                }}) {{ _docID }} }}"#,
                    escape_graphql_string(&lifecycle.request().request_id),
                    escape_graphql_string(&lifecycle.request().doc_id),
                    escape_graphql_string(&lifecycle.request().session_id),
                    escape_graphql_string(&lifecycle.request().node_did),
                    escape_graphql_string(lifecycle.request().requester_did.as_deref().unwrap()),
                    script.message_sequence,
                    escape_graphql_string(script.doc_id().unwrap()),
                    escape_graphql_string(&script.deadline_at.to_rfc3339()),
                ),
            )
            .await,
        )
        .await
        .unwrap();

    let gate = digest_gate(&node, &identity, request_scope(lifecycle.request()), None);
    let error = gate
        .unmet()
        .await
        .expect_err("a forged plugin-child write must fail the obligation gate closed");
    assert!(
        format!("{error:#}").contains("invalid plugin effect provenance"),
        "expected provenance rejection, got: {error:#}"
    );
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn spawned_write_satisfies_output_obligation_and_rejects_forged_duplicate() {
    let (db, identity) = rooted_node().await;
    let node = db.node.clone();
    let (lifecycle, mut process_call) = start_running_tool_call(
        &node,
        &identity,
        "request-spawned-obligation",
        "session-spawned-obligation",
        "native-process-spawn",
        gents_protocol::tool_names::PROCESS_TOOL_NAME,
        &json!({
            "argv": ["spawn", "file_digest"],
            "options": {"arguments": {"expected_total": 1, "totalCases": 6}}
        }),
    )
    .await;
    let parent_doc_id = process_call.doc_id().unwrap().to_owned();
    let parent_sequence = process_call.message_sequence;
    let deadline = process_call.deadline_at;

    let mut spawned = process_call
        .admit_spawned_background(
            gents_toolcalls::call::lifecycle::SpawnedBackgroundToolAdmission {
                tool_name: "file_digest".to_string(),
                deadline_at: deadline,
                selected_tool_identity: None,
            },
            "spawned background receipt",
        )
        .await
        .unwrap();
    spawned.start_running().await.unwrap();
    spawned.complete("persisted spawned digest").await.unwrap();

    let gate = digest_gate(
        &node,
        &identity,
        request_scope(lifecycle.request()),
        Some("expected_total"),
    );
    let unmet = gate
        .unmet()
        .await
        .expect("spawned write must satisfy the output obligation");
    assert!(unmet.is_empty(), "expected satisfied gate, got {unmet:?}");

    let access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(identity.did()).unwrap(),
    );
    access
        .write(
            "test.forged_duplicate_spawned_write",
            &gents_store::test_support::filed_rows_as(
                &access,
                &format!(
                    r#"mutation {{ create_AgentToolCall(input: {{
                    tool_call_key: "forged-spawned-key", tool_call_id: "forged-spawned-id",
                    tool_name: "file_digest", request_id: "{}", request_doc_id: "{}",
                    session_id: "{}", node_did: "{}", requester_did: "{}",
                    message_sequence: {}, status: "completed", lifecycle_state: "completed",
                    spawned_by_tool_call_doc_id: "{}",
                    await_mode: "background", deadline_at: "{}"
                }}) {{ _docID }} }}"#,
                    escape_graphql_string(&lifecycle.request().request_id),
                    escape_graphql_string(&lifecycle.request().doc_id),
                    escape_graphql_string(&lifecycle.request().session_id),
                    escape_graphql_string(&lifecycle.request().node_did),
                    escape_graphql_string(lifecycle.request().requester_did.as_deref().unwrap()),
                    parent_sequence,
                    escape_graphql_string(&parent_doc_id),
                    escape_graphql_string(&deadline.to_rfc3339()),
                ),
            )
            .await,
        )
        .await
        .unwrap();

    let error = gate
        .unmet()
        .await
        .expect_err("a forged duplicate spawned write must fail the gate closed");
    assert!(
        format!("{error:#}").contains("spawned tool lacks its process spawn owner"),
        "expected spawned owner rejection, got: {error:#}"
    );
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn nested_plugin_effect_bounds_and_orphan_ordinal_enforce_output_obligation_gate() {
    let (db, identity) = rooted_node().await;
    let node = db.node.clone();
    let (lifecycle, mut script) = start_running_tool_call(
        &node,
        &identity,
        "request-nested-plugin-effect-valid",
        "session-nested-plugin-effect-valid",
        "native-script-nested-valid",
        "script",
        &json!({"script": "nested"}),
    )
    .await;
    let mut pack_plugin = script
        .admit_plugin_effect(1, "pack_plugin", r#"{"argv":["run"]}"#)
        .await
        .unwrap();
    pack_plugin.start_running().await.unwrap();
    let mut nested_digest = pack_plugin
        .admit_plugin_effect(1, "file_digest", r#"{"path":"out.json"}"#)
        .await
        .unwrap();
    nested_digest.start_running().await.unwrap();
    nested_digest
        .complete("persisted nested digest")
        .await
        .unwrap();
    pack_plugin.complete("pack ok").await.unwrap();
    script.complete("script ok").await.unwrap();

    let gate = digest_gate(&node, &identity, request_scope(lifecycle.request()), None);
    let unmet = gate
        .unmet()
        .await
        .expect("bounded nested plugin effect must satisfy the obligation gate");
    assert!(unmet.is_empty(), "expected satisfied gate, got {unmet:?}");
    node.shutdown().await.expect("node shutdown");

    let (db, identity) = rooted_node().await;
    let node = db.node.clone();
    let (lifecycle, script) = start_running_tool_call(
        &node,
        &identity,
        "request-nested-plugin-effect-missing-args",
        "session-nested-plugin-effect-missing-args",
        "native-script-nested-missing-args",
        "script",
        &json!({"script": "nested"}),
    )
    .await;
    let mut effect = script
        .admit_plugin_effect(1, "db", r#"{"argv":["query","count"]}"#)
        .await
        .unwrap();
    effect.start_running().await.unwrap();
    effect.complete("ok").await.unwrap();
    let effect_doc = effect.doc_id().unwrap().to_owned();
    let nested_id = gents_session::session::plugin_effect_rows::PluginEffectBinding::internal_id(
        &effect_doc,
        1,
    );

    let access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(identity.did()).unwrap(),
    );
    access
        .write(
            "test.forged_nested_plugin_effect_missing_args",
            &gents_store::test_support::filed_rows_as(
                &access,
                &format!(
                    r#"mutation {{ create_AgentToolCall(input: {{
                    tool_call_key: "{}", tool_call_id: "{}",
                    tool_name: "file_digest", request_id: "{}", request_doc_id: "{}",
                    session_id: "{}", node_did: "{}", requester_did: "{}",
                    message_sequence: {}, status: "completed", lifecycle_state: "completed",
                    plugin_parent_tool_call_doc_id: "{}", plugin_effect_ordinal: 1,
                    await_mode: "foreground", deadline_at: "{}"
                }}) {{ _docID }} }}"#,
                    escape_graphql_string(&nested_id),
                    escape_graphql_string(&nested_id),
                    escape_graphql_string(&lifecycle.request().request_id),
                    escape_graphql_string(&lifecycle.request().doc_id),
                    escape_graphql_string(&lifecycle.request().session_id),
                    escape_graphql_string(&lifecycle.request().node_did),
                    escape_graphql_string(lifecycle.request().requester_did.as_deref().unwrap()),
                    script.message_sequence,
                    escape_graphql_string(&effect_doc),
                    escape_graphql_string(&script.deadline_at.to_rfc3339()),
                ),
            )
            .await,
        )
        .await
        .unwrap();

    let gate = digest_gate(&node, &identity, request_scope(lifecycle.request()), None);
    let error = gate
        .unmet()
        .await
        .expect_err("a forged nested plugin effect without arguments must fail the gate closed");
    assert!(
        format!("{error:#}").contains("plugin effect requires one immutable arguments source"),
        "expected missing arguments rejection, got: {error:#}"
    );
    node.shutdown().await.expect("node shutdown");

    let (db, identity) = rooted_node().await;
    let node = db.node.clone();
    let (lifecycle, script) = start_running_tool_call(
        &node,
        &identity,
        "request-nested-plugin-effect-over-cap",
        "session-nested-plugin-effect-over-cap",
        "native-script-nested-over-cap",
        "script",
        &json!({"script": "nested"}),
    )
    .await;
    let mut current = script;
    for depth in 0..gents_protocol::plugin_tool_call_limits::MAX_COMPOSITION_DEPTH {
        let mut child = current
            .admit_plugin_effect(1, "pack_plugin", &format!(r#"{{"depth":{depth}}}"#))
            .await
            .unwrap();
        child.start_running().await.unwrap();
        current = child;
    }
    let cap_doc = current.doc_id().unwrap().to_owned();
    let over_cap_id =
        gents_session::session::plugin_effect_rows::PluginEffectBinding::internal_id(&cap_doc, 1);

    let access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(identity.did()).unwrap(),
    );
    access
        .write(
            "test.forged_over_cap_plugin_effect",
            &gents_store::test_support::filed_rows_as(
                &access,
                &format!(
                    r#"mutation {{ create_AgentToolCall(input: {{
                    tool_call_key: "{}", tool_call_id: "{}",
                    tool_name: "file_digest", request_id: "{}", request_doc_id: "{}",
                    session_id: "{}", node_did: "{}", requester_did: "{}",
                    message_sequence: {}, status: "completed", lifecycle_state: "completed",
                    plugin_parent_tool_call_doc_id: "{}", plugin_effect_ordinal: 1,
                    await_mode: "foreground", deadline_at: "{}"
                }}) {{ _docID }} }}"#,
                    escape_graphql_string(&over_cap_id),
                    escape_graphql_string(&over_cap_id),
                    escape_graphql_string(&lifecycle.request().request_id),
                    escape_graphql_string(&lifecycle.request().doc_id),
                    escape_graphql_string(&lifecycle.request().session_id),
                    escape_graphql_string(&lifecycle.request().node_did),
                    escape_graphql_string(lifecycle.request().requester_did.as_deref().unwrap()),
                    current.message_sequence,
                    escape_graphql_string(&cap_doc),
                    escape_graphql_string(&current.deadline_at.to_rfc3339()),
                ),
            )
            .await,
        )
        .await
        .unwrap();

    let gate = digest_gate(&node, &identity, request_scope(lifecycle.request()), None);
    let error = gate
        .unmet()
        .await
        .expect_err("a plugin effect beyond MAX_COMPOSITION_DEPTH must fail the gate closed");
    assert!(
        format!("{error:#}").contains("plugin effect lacks exact accepted provenance"),
        "expected depth-cap provenance rejection, got: {error:#}"
    );
    node.shutdown().await.expect("node shutdown");

    let (db, identity) = rooted_node().await;
    let node = db.node.clone();
    let (lifecycle, script) = start_running_tool_call(
        &node,
        &identity,
        "request-plugin-spawned-child-effect",
        "session-plugin-spawned-child-effect",
        "native-script-spawned-child-effect",
        "script",
        &json!({"script": "spawn"}),
    )
    .await;
    let spawn_args = json!({
        "argv": ["spawn", "script"],
        "options": {"arguments": {"script": "child"}}
    })
    .to_string();
    let mut plugin_spawn = script
        .admit_plugin_effect(
            1,
            gents_protocol::tool_names::PROCESS_TOOL_NAME,
            &spawn_args,
        )
        .await
        .unwrap();
    plugin_spawn.start_running().await.unwrap();
    let spawned_deadline = plugin_spawn.deadline_at;
    let mut spawned = plugin_spawn
        .admit_spawned_background(
            gents_toolcalls::call::lifecycle::SpawnedBackgroundToolAdmission {
                tool_name: "script".to_string(),
                deadline_at: spawned_deadline,
                selected_tool_identity: None,
            },
            "spawned background receipt",
        )
        .await
        .unwrap();
    spawned.start_running().await.unwrap();
    let spawned_doc = spawned.doc_id().unwrap().to_owned();
    let spawned_effect_id =
        gents_session::session::plugin_effect_rows::PluginEffectBinding::internal_id(
            &spawned_doc,
            1,
        );

    let access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(identity.did()).unwrap(),
    );
    access
        .write(
            "test.forged_effect_under_plugin_spawned_background",
            &gents_store::test_support::filed_rows_as(
                &access,
                &format!(
                    r#"mutation {{ create_AgentToolCall(input: {{
                    tool_call_key: "{}", tool_call_id: "{}",
                    tool_name: "file_digest", request_id: "{}", request_doc_id: "{}",
                    session_id: "{}", node_did: "{}", requester_did: "{}",
                    message_sequence: {}, status: "completed", lifecycle_state: "completed",
                    plugin_parent_tool_call_doc_id: "{}", plugin_effect_ordinal: 1,
                    await_mode: "foreground", deadline_at: "{}"
                }}) {{ _docID }} }}"#,
                    escape_graphql_string(&spawned_effect_id),
                    escape_graphql_string(&spawned_effect_id),
                    escape_graphql_string(&lifecycle.request().request_id),
                    escape_graphql_string(&lifecycle.request().doc_id),
                    escape_graphql_string(&lifecycle.request().session_id),
                    escape_graphql_string(&lifecycle.request().node_did),
                    escape_graphql_string(lifecycle.request().requester_did.as_deref().unwrap()),
                    script.message_sequence,
                    escape_graphql_string(&spawned_doc),
                    escape_graphql_string(&spawned_deadline.to_rfc3339()),
                ),
            )
            .await,
        )
        .await
        .unwrap();

    let gate = digest_gate(&node, &identity, request_scope(lifecycle.request()), None);
    let error = gate.unmet().await.expect_err(
        "a plugin effect under a plugin-spawned background call must fail the gate closed",
    );
    assert!(
        format!("{error:#}").contains("plugin effect lacks exact accepted provenance"),
        "expected plugin-spawned provenance rejection, got: {error:#}"
    );
    node.shutdown().await.expect("node shutdown");

    let (db, identity) = rooted_node().await;
    let node = db.node.clone();
    let (lifecycle, script) = start_running_tool_call(
        &node,
        &identity,
        "request-orphan-ordinal",
        "session-orphan-ordinal",
        "native-script-orphan",
        "script",
        &json!({"script": "orphan"}),
    )
    .await;
    let access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(identity.did()).unwrap(),
    );
    access
        .write(
            "test.forged_orphan_ordinal",
            &gents_store::test_support::filed_rows_as(
                &access,
                &format!(
                    r#"mutation {{ create_AgentToolCall(input: {{
                    tool_call_key: "orphan-ordinal", tool_call_id: "orphan-ordinal",
                    tool_name: "file_digest", request_id: "{}", request_doc_id: "{}",
                    session_id: "{}", node_did: "{}", requester_did: "{}",
                    message_sequence: {}, status: "completed", lifecycle_state: "completed",
                    plugin_effect_ordinal: 1,
                    await_mode: "foreground", deadline_at: "{}"
                }}) {{ _docID }} }}"#,
                    escape_graphql_string(&lifecycle.request().request_id),
                    escape_graphql_string(&lifecycle.request().doc_id),
                    escape_graphql_string(&lifecycle.request().session_id),
                    escape_graphql_string(&lifecycle.request().node_did),
                    escape_graphql_string(lifecycle.request().requester_did.as_deref().unwrap()),
                    script.message_sequence,
                    escape_graphql_string(&script.deadline_at.to_rfc3339()),
                ),
            )
            .await,
        )
        .await
        .unwrap();

    let gate = digest_gate(&node, &identity, request_scope(lifecycle.request()), None);
    let error = gate
        .unmet()
        .await
        .expect_err("an orphan plugin_effect_ordinal must fail the obligation gate closed");
    assert!(
        format!("{error:#}").contains("plugin effect provenance"),
        "expected incomplete plugin provenance rejection, got: {error:#}"
    );
    node.shutdown().await.expect("node shutdown");
}
