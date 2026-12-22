use gents::runtime::agent::DocumentRuntimeOptions;
use gents::test_support::running_runtime::{AgentRuntimeHome, BootedRuntime};
use gents_inference::inference_observation::InferenceKey;
use gents_inference::llm::message::Message;
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamPlan, StreamResponse, StreamScript,
};
use gents_protocol::document_query::{
    fields::{
        agent_output_segment as segment_fields, agent_request as request_fields,
        agent_request_backend_wait as wait_fields, agent_tool_call as tool_fields,
    },
    Filter, Query, Selection,
};
use gents_protocol::output::rows::decode_output_segment_row;
use gents_protocol::output::{OutputOutcome, OutputSource, SourceClose};
use gents_store::config_client::ConfigAccess;
use gents_store::identity::NodeIdentity;
use gents_store::test_support::{read_when_changed, STALL_CEILING};

async fn read_request_row(access: &ConfigAccess, doc_id: &str) -> serde_json::Value {
    let query = Query::select(
        Selection::doc_id()
            .field(request_fields::LIFECYCLE_STATE)
            .field(request_fields::EXECUTION_GENERATION)
            .field(request_fields::EXECUTION_LEASE_EXPIRES_AT)
            .field(request_fields::DEADLINE)
            .field(request_fields::FAILURE_REASON),
    )
    .filter(Filter::eq(request_fields::DOC_ID, doc_id))
    .limit(1)
    .render();
    let response = access.read(&query).await.unwrap();
    response["data"]["AgentRequest"]
        .as_array()
        .and_then(|rows| rows.first())
        .cloned()
        .unwrap_or(serde_json::Value::Null)
}

async fn read_wait_kind(access: &ConfigAccess, doc_id: &str) -> serde_json::Value {
    let query = Query::select(Selection::new().field(wait_fields::WAIT_KIND))
        .filter(Filter::eq(wait_fields::REQUEST_DOC_ID, doc_id))
        .limit(1)
        .render();
    let response = access.read(&query).await.unwrap();
    response["data"]["AgentRequestBackendWait"][0]["wait_kind"].clone()
}

async fn wait_for_request_state(
    home: &AgentRuntimeHome,
    doc_id: &str,
    expected_state: &str,
) -> serde_json::Value {
    read_when_changed(
        &home.home.user_access,
        "AgentRequest",
        &format!("request {doc_id} reaches {expected_state}"),
        async || {
            let row = read_request_row(&home.home.user_access, doc_id).await;
            if row["lifecycle_state"].as_str() == Some(expected_state) {
                Ok(row)
            } else {
                Err(row.to_string())
            }
        },
    )
    .await
}

#[nuclei::test]
async fn graceful_restart_during_held_inference_stream_parks_preserves_partial_and_resumes() {
    const REQUEST: &str = "graceful-restart-partial-request";
    const SESSION: &str = "graceful-restart-partial-session";
    const PARTIAL: &str = "partial output before restart ";
    const FINAL: &str = "completed cleanly after restart";

    let backend = ScriptedBackend::start_with_plans(
        "default",
        vec![StreamPlan::new(
            "restart-stream-body",
            vec![
                StreamResponse::Stream(StreamScript::paused("restart-stream-body", [PARTIAL])),
                StreamResponse::text(FINAL),
            ],
        )],
    )
    .unwrap();
    let first_poll = backend.hold("restart-start-attempt");
    let home = AgentRuntimeHome::start(
        "graceful-restart-partial",
        None,
        backend.endpoint(),
        1,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
    )
    .await;

    let runtime = BootedRuntime::boot(&home, Default::default()).await;
    let doc_id = home
        .submit_request(
            &home.binding.agent_did,
            REQUEST,
            SESSION,
            "restart-start-attempt restart-stream-body",
        )
        .await;
    first_poll.entered().await;

    let processing_row = read_request_row(&home.home.user_access, &doc_id).await;
    assert_eq!(processing_row["lifecycle_state"], "processing");
    let old_generation = processing_row["execution_generation"]
        .as_str()
        .expect("processing request holds an execution generation")
        .to_owned();
    let original_deadline = processing_row["deadline"].clone();

    let key = InferenceKey {
        node: runtime.node_did().into(),
        session: SESSION.into(),
        request: REQUEST.into(),
        generation: old_generation.clone(),
    };
    let mut receipts = runtime
        .observations
        .received_text_chunks(&key)
        .expect("active provider attempt is observed");
    first_poll.release();
    nuclei::time::timeout(STALL_CEILING, receipts.wait_for(|count| *count >= 1))
        .await
        .expect("partial chunk receipt stalled")
        .unwrap();

    runtime.shutdown().await.unwrap();

    let agent_access = home.agent_access();
    let parked = read_request_row(&agent_access, &doc_id).await;
    assert_eq!(
        parked["lifecycle_state"], "waitingForBackend",
        "graceful shutdown mid-stream must park the request instead of failing or leaving it processing: {parked}"
    );
    assert!(
        parked["execution_lease_expires_at"].is_null(),
        "parked request must release its execution lease: {parked}"
    );
    assert!(
        parked["failure_reason"].as_str().is_none_or(str::is_empty),
        "parked request must have no failure_reason: {parked}"
    );
    assert_eq!(parked["deadline"], original_deadline);
    assert_eq!(read_wait_kind(&agent_access, &doc_id).await, "shutdown");

    let segment_query = Query::select(
        Selection::doc_id()
            .field(segment_fields::NODE_DID)
            .field(segment_fields::REQUESTER_DID)
            .field(segment_fields::SESSION_ID)
            .field(segment_fields::REQUEST_DOC_ID)
            .field(segment_fields::SOURCE)
            .field(segment_fields::ORDINAL)
            .field(segment_fields::WRITER)
            .field(segment_fields::RUNS)
            .field(segment_fields::STREAM_BYTES_AFTER)
            .field(segment_fields::PAYLOAD)
            .field(segment_fields::CLOSE)
            .field(segment_fields::CREATED_AT),
    )
    .filter(Filter::eq(segment_fields::REQUEST_DOC_ID, doc_id.as_str()))
    .render();
    let segment_data = agent_access.read(&segment_query).await.unwrap();
    let provider_segments: Vec<_> = segment_data["data"]["AgentOutputSegment"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| decode_output_segment_row(row).unwrap().segment)
        .filter(|segment| matches!(segment.source, OutputSource::ProviderTurn { .. }))
        .collect();
    assert_eq!(
        provider_segments
            .iter()
            .filter(|segment| matches!(
                segment.close,
                Some(SourceClose::Closed {
                    outcome: OutputOutcome::Partial,
                    ..
                })
            ))
            .count(),
        1,
        "shutdown drain must durably close the partial provider turn once"
    );
    let persisted_partial: String = provider_segments
        .iter()
        .map(|segment| segment.payload.as_str())
        .collect();
    assert!(
        persisted_partial.contains(PARTIAL),
        "partial output received before shutdown must be durably persisted: {persisted_partial:?}"
    );

    let restarted = BootedRuntime::boot(&home, Default::default()).await;
    let completed = wait_for_request_state(&home, &doc_id, "completed").await;
    assert!(
        completed["failure_reason"]
            .as_str()
            .is_none_or(str::is_empty),
        "resumed request must complete without failure (never lease expired): {completed}"
    );
    assert_ne!(
        completed["execution_generation"].as_str(),
        Some(old_generation.as_str()),
        "resumed execution must run under a fresh generation: {completed}"
    );
    assert_eq!(completed["deadline"], original_deadline);

    let bodies = backend.observed_completion_bodies();
    assert_eq!(
        bodies.len(),
        2,
        "expected initial held call and one resumed call after restart, saw {}",
        bodies.len()
    );
    assert!(
        bodies[1].to_string().contains(PARTIAL),
        "resumed provider input must retain the partial output persisted before shutdown: {}",
        bodies[1]
    );

    let history = gents_session::session::load_history_with_access(
        &agent_access,
        SESSION,
        home.home.node_did(),
        Some(home.home.user.did()),
    )
    .await
    .unwrap();
    assert_eq!(
        history
            .iter()
            .filter(|message| matches!(message, Message::User { .. })
                && !gents_loop::loop_stream::is_request_context_message(message))
            .count(),
        1,
        "resumed request must not duplicate its authored user prompt"
    );
    let assistant_text: String = history
        .iter()
        .filter_map(|message| match message {
            Message::Assistant { content, .. } => Some(format!("{content:?}")),
            _ => None,
        })
        .collect();
    assert!(
        assistant_text.contains(PARTIAL) && assistant_text.contains(FINAL),
        "session history must retain both partial and resumed output: {assistant_text}"
    );

    restarted.shutdown().await.unwrap();
    backend.shutdown().await;
    home.home.node.shutdown().await.unwrap();
}

async fn enable_memory_tool(home: &AgentRuntimeHome) {
    let node_did = home.home.node_did().to_owned();
    let agent_did = home.binding.agent_did.clone();
    home.home
        .user_access
        .transact_write("test.graceful_restart_enable_memory_tool", move |txn| {
            let node_did = node_did.clone();
            let agent_did = agent_did.clone();
            Box::pin(async move {
                let mut tools =
                    gents_documents::load_agent_tools_in_txn(txn, &node_did, &agent_did)
                        .await?
                        .expect("agent selects a Tools document");
                tools
                    .built_ins
                    .get_or_insert_with(Default::default)
                    .enable_memory_tool = Some(true);
                let value = serde_json::to_value(&tools)?;
                let plan = gents_documents::DesiredStateApplyPlan::new(vec![
                    gents_documents::DesiredStateApplyDocument {
                        collection: gents_store::collection::Collection::Tools,
                        add: value.clone(),
                        update: value,
                    },
                ])?;
                gents_documents::apply_desired_state_plan(
                    txn,
                    &plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .unwrap();
}

#[nuclei::test]
async fn graceful_restart_after_tool_turn_resumes_without_replaying_completed_tool() {
    const REQUEST: &str = "graceful-restart-tool-request";
    const SESSION: &str = "graceful-restart-tool-session";
    const CALL_ID: &str = "call-restart-tool-1";
    const FINAL: &str = "completed after tool turn restart";

    let backend = ScriptedBackend::start_with_plans(
        "default",
        vec![StreamPlan::new(
            REQUEST,
            vec![
                StreamResponse::tool_call(
                    CALL_ID,
                    gents_protocol::tool_names::MEMORY_TOOL_NAME,
                    r#"{"action":"problems"}"#,
                ),
                StreamResponse::text("held before restart"),
                StreamResponse::text(FINAL),
            ],
        )],
    )
    .unwrap();
    let turn_one_hold = backend.hold(CALL_ID);
    let home = AgentRuntimeHome::start(
        "graceful-restart-tool",
        None,
        backend.endpoint(),
        1,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
    )
    .await;
    enable_memory_tool(&home).await;

    let options = DocumentRuntimeOptions::default();
    let runtime = BootedRuntime::boot(&home, options.clone()).await;
    let doc_id = home
        .submit_request(&home.binding.agent_did, REQUEST, SESSION, REQUEST)
        .await;
    turn_one_hold.entered().await;

    runtime.shutdown().await.unwrap();
    turn_one_hold.release();

    let agent_access = home.agent_access();
    let parked = read_request_row(&agent_access, &doc_id).await;
    assert_eq!(parked["lifecycle_state"], "waitingForBackend", "{parked}");
    assert!(parked["execution_lease_expires_at"].is_null(), "{parked}");
    assert!(
        parked["failure_reason"].as_str().is_none_or(str::is_empty),
        "{parked}"
    );
    assert_eq!(read_wait_kind(&agent_access, &doc_id).await, "shutdown");

    let restarted = BootedRuntime::boot(&home, options).await;
    let completed = wait_for_request_state(&home, &doc_id, "completed").await;
    assert!(
        completed["failure_reason"]
            .as_str()
            .is_none_or(str::is_empty),
        "resumed request must complete without failure: {completed}"
    );

    let tool_query = Query::select(
        Selection::new()
            .field(tool_fields::TOOL_CALL_ID)
            .field(tool_fields::LIFECYCLE_STATE),
    )
    .filter(Filter::eq(tool_fields::REQUEST_DOC_ID, doc_id.as_str()))
    .render();
    let tool_calls = agent_access.read(&tool_query).await.unwrap();
    let rows = tool_calls["data"]["AgentToolCall"].as_array().unwrap();
    assert_eq!(
        rows.len(),
        1,
        "completed Turn 0 tool call must not be replayed after restart: {rows:?}"
    );
    assert_eq!(rows[0]["tool_call_id"], CALL_ID);
    assert_eq!(rows[0]["lifecycle_state"], "completed");

    let bodies = backend.observed_completion_bodies();
    assert_eq!(
        bodies.len(),
        3,
        "expected Turn 0, held Turn 1 before shutdown, and resumed Turn 1 after restart; saw {}",
        bodies.len()
    );
    let resumed_messages = bodies[2]["messages"]
        .as_array()
        .expect("resumed completion carries chat messages");
    let assistant_tool_calls = resumed_messages
        .iter()
        .filter(|message| message["role"] == "assistant" && message.to_string().contains(CALL_ID))
        .count();
    let tool_results = resumed_messages
        .iter()
        .filter(|message| message["role"] == "tool" && message["tool_call_id"] == CALL_ID)
        .count();
    assert_eq!(
        assistant_tool_calls, 1,
        "resumed provider input must contain exactly one assistant tool invocation for {CALL_ID}: {}",
        bodies[2]
    );
    assert_eq!(
        tool_results, 1,
        "resumed provider input must contain exactly one committed tool result for {CALL_ID}: {}",
        bodies[2]
    );

    restarted.shutdown().await.unwrap();
    backend.shutdown().await;
    home.home.node.shutdown().await.unwrap();
}
