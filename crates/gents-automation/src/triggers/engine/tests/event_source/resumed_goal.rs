use super::*;
use gents_documents::{WriteToolDecl, WriteToolField, WriteToolFieldFill};
use gents_loop::tool::Tool;
use gents_protocol::request_admission::{
    AgentRequestAdmissionRecord, AgentRequestCreate, RequestScope,
};
use gents_protocol::row::AgentRequestRow;
use gents_session::defra_tools::defra_write::{BoundedWriteParams, BoundedWriteTool};
use gents_store::identity::NodeIdentity;
use gents_store::test_support::fixture_root;

#[nuclei::test]
async fn resumed_goal_tool_output_reaches_correlation_keyed_event_trigger() {
    let db = configured_event_node().await;
    let node = db.node.clone();
    node.add_collection("type ResumedGoalOutput { run_id: String @index summary: String }")
        .await
        .unwrap();
    let identity = fixture_root();
    let agent = fixture_agent(FIXTURE_AGENT_NONCE);
    let access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        ::identity::Did::new(agent.did()).unwrap(),
        agent.as_ref(),
    )
    .unwrap();
    gents_session::test_support::create_agent_owned_session(
        &access,
        identity.did(),
        "resumed-event-session",
        Some(agent.did()),
    )
    .await;
    let goal = gents_observe::goal::seed_goal_from_access(
        &access,
        identity.did(),
        "resumed-event-session",
        Some("Emit the remaining correlated result"),
        Some(gents_protocol::goal_status::GoalStatus::Paused),
        Some(Some(1000)),
        None,
    )
    .await
    .unwrap();
    let mut parent = AgentRequestCreate::base(
        gents_protocol::request_admission::RequestPurpose::Normal,
        "resumed-event-parent",
        RequestScope::new(
            identity.did(),
            agent.did(),
            agent.did(),
            "resumed-event-session",
        ),
        "Original correlated work",
        "interactive",
        "2020-01-01T00:00:00Z",
        AgentRequestAdmissionRecord::local_self(agent.did()),
    );
    parent.caused_by_correlation = Some("resumed-run-correlation".into());
    gents_session::request::admission::sign_agent_request_create(agent.as_ref(), &mut parent)
        .await
        .unwrap();
    let response = access
        .write(
            "test.resumed_goal_parent",
            &gents_store::test_support::filed_rows_as(&access, &parent.graphql_mutation().unwrap())
                .await,
        )
        .await
        .unwrap();
    let parent_doc = gents_store::graphql::created_doc_id(&response, "AgentRequest").unwrap();
    access.transact_write("test.bind_resumed_goal", |txn| {
        let goal = &goal;
        let parent_doc = &parent_doc;
        Box::pin(async move {
            gents_observe::goal::bind_goal_first_request_in_txn(txn, goal, parent_doc, None).await?;
            txn.execute(&format!(r#"mutation {{ update_AgentRequest(docID: "{}", input: {{lifecycle_state: "completed"}}) {{_docID}} }}"#, escape_graphql_string(parent_doc))).await?;
            Ok::<_, anyhow::Error>(())
        })
    }).await.unwrap();
    let receipt = gents_observe::goal::resume_goal_request(
        &access,
        agent.as_ref(),
        identity.did(),
        "resumed-event-session",
        "resumed-event-parent",
    )
    .await
    .unwrap();
    assert!(receipt.created);
    let response = access
        .execute(&format!(
            "{{ AgentRequest(filter: {{request_id: {{_eq: \"{}\"}}}}) {{ {} }} }}",
            escape_graphql_string(&receipt.request_id),
            gents_protocol::request_admission::SIGNED_REQUEST_FIELDS,
        ))
        .await
        .unwrap();
    let rows: Vec<AgentRequestRow> =
        serde_json::from_value(response["data"]["AgentRequest"].clone()).unwrap();
    assert_eq!(rows.len(), 1);
    let child = gents_protocol::row::AgentRequest::try_from(rows[0].clone()).unwrap();
    assert_eq!(
        child.caused_by_correlation.as_deref(),
        Some("resumed-run-correlation")
    );

    let trigger = ResolvedEventTrigger {
        correlation_field: Some("run_id".into()),
        ..resolved_event_trigger_with_filter(
            "resumed-output-trigger",
            "ResumedGoalOutput",
            resolved_task("{{ event.correlation }}"),
            r#"{ run_id: { _eq: "resumed-run-correlation" } }"#,
        )
    };
    let snapshot = configured_event_snapshot(
        &node,
        1,
        RapidHashMap::from_iter([("resumed-output-trigger".to_owned(), trigger)]),
    )
    .await;
    let (_tx, rx) = watch::channel(snapshot.clone());
    let mut source = EventSource::new(rx, node.clone(), CancellationToken::new());
    source.reconcile_subscriptions(snapshot.as_ref()).await;
    let tool = BoundedWriteTool::new(
        gents_store::config_client::ConfigAccess::local(node.clone()),
        WriteToolDecl {
            notification: None,
            tool_name: "write_resumed_output".into(),
            collection: "ResumedGoalOutput".into(),
            description: "Publish the correlated result".into(),
            fields: vec![
                WriteToolField {
                    name: "summary".into(),
                    required: true,
                    fill: None,
                },
                WriteToolField {
                    name: "run_id".into(),
                    required: false,
                    fill: Some(WriteToolFieldFill::Correlation),
                },
            ],
            output_obligation: None,
            key_fields: None,
        },
    );
    let scope_call = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry {
        session_id: Some(child.session_id.clone()),
        correlation: child.caused_by_correlation.clone(),
        ..gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
            None,
            CancellationToken::new(),
        )
    }
    .call();
    async {
        Tool::call(
            &tool,
            BoundedWriteParams(
                serde_json::json!({"summary": "remaining work complete"})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
            &scope_call,
        )
        .await
        .unwrap();
    }
    .await;
    let response = node
        .execute("{ ResumedGoalOutput { _docID run_id summary } }")
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);
    let outputs = response.data.unwrap()["ResumedGoalOutput"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(outputs.len(), 1);
    assert_eq!(outputs[0]["run_id"], "resumed-run-correlation");
    let intent = nuclei::time::timeout(STALL_CEILING, source.next_fire())
        .await
        .expect("resumed correlated output delivery timed out")
        .expect("resumed correlated output should pass the event trigger filter");
    assert_eq!(
        intent.correlation.as_deref(),
        Some("resumed-run-correlation")
    );
    assert_eq!(intent.event_vars["source_doc_id"], outputs[0]["_docID"]);
}
