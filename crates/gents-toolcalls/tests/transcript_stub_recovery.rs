//! A reader of another session's transcript can run the recovery call the
//! transcript stub shows and get that session's stored output, because the
//! call names the owning session. The same call without the session, as a
//! provider stub shows it, reads the reader's own session instead.

use gents_loop::tool::Tool;
use gents_protocol::tool_call::AwaitMode;
use gents_toolcalls::call::lifecycle::admission_fixture::{
    publish_accepted_on_claimed_request, started, AcceptedFixtureCall,
};
use gents_tools::native::session_history::SessionHistoryTool;
use serde_json::{json, Value};

const WORKER_SESSION: &str = "transcript-recovery-worker";
const WORKER_CALL: &str = "call-worker-large";
/// The provider call id the fixture records for the worker's first turn; the
/// transcript and the recovery call name the call by it.
const PROVIDER_CALL: &str = "fixture-provider-call-0";

async fn call(tool: &SessionHistoryTool, params: Value) -> Result<Value, String> {
    let text = Tool::call(
        tool,
        serde_json::from_value(params).unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .map_err(|error| error.to_string())?;
    Ok(serde_json::from_str(&text).unwrap())
}

/// Runs an `output` call and its `next_call` pages; returns the whole text.
async fn read_output(tool: &SessionHistoryTool, mut params: Value) -> Result<String, String> {
    let mut text = String::new();
    loop {
        let page = call(tool, params).await?;
        text.push_str(page["text"].as_str().unwrap());
        if page["complete"] == true {
            return Ok(text);
        }
        params = page["next_call"].clone();
    }
}

#[nuclei::test]
async fn transcript_stub_recovery_reads_the_owning_session() {
    let (message, _, _) = started(
        "transcript-stub-recovery",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = message.admission.node.clone();
    let node_did = message.admission.node_did.clone();
    let caller_access = message.admission.tool.access().unwrap();
    let signer = caller_access.managed_agent_signer().unwrap();
    caller_access
        .transact_write("test.transcript_recovery.worker_session", |txn| {
            let node_did = node_did.clone();
            let agent_did = signer.did().to_owned();
            Box::pin(async move {
                gents_session::session::ensure_session_in_txn(
                    txn,
                    gents_session::session::NewAgentSession {
                        session_id: WORKER_SESSION,
                        node_did: &node_did,
                        agent_did: &agent_did,
                        requester_did: Some(&agent_did),
                        title: None,
                        provenance: None,
                        created_at: "2026-11-04T00:00:00Z",
                    },
                )
                .await
            })
        })
        .await
        .unwrap();
    let mut opening = gents_protocol::request_admission::AgentRequestCreate::base(
        gents_protocol::request_admission::RequestPurpose::Normal,
        "transcript-recovery-worker-request",
        gents_protocol::request_admission::RequestScope::new(
            &node_did,
            signer.did(),
            signer.did(),
            WORKER_SESSION,
        ),
        "read the rules",
        "interactive",
        "2026-11-04T00:00:00Z",
        gents_protocol::request_admission::AgentRequestAdmissionRecord::local_self(signer.did()),
    );
    gents_session::request::admission::sign_agent_request_create(&signer, &mut opening)
        .await
        .unwrap();
    let created = caller_access
        .write(
            "test.transcript_recovery.worker_request",
            &gents_store::test_support::filed_rows_as(
                &caller_access,
                &opening.graphql_mutation().unwrap(),
            )
            .await,
        )
        .await
        .unwrap();
    let request_doc = gents_store::graphql::created_doc_id(&created, "AgentRequest").unwrap();
    let worker_request = gents_session::request::binding::load_agent_request_by_doc_id_with_access(
        &caller_access,
        &request_doc,
    )
    .await
    .unwrap()
    .unwrap();
    let mut worker = gents_session::request::lifecycle::RequestLifecycle::new_with_node_did(
        node.clone(),
        worker_request,
        60,
    );
    worker.bind_managed_agent(&signer).unwrap();
    assert_eq!(
        worker.claim().await.unwrap(),
        gents_session::request::lifecycle::ClaimOutcome::Claimed
    );
    let mut worker_call = publish_accepted_on_claimed_request(
        node.clone(),
        &mut worker,
        &node_did,
        AcceptedFixtureCall {
            turn: 0,
            tool_name: "read",
            tool_call_id: WORKER_CALL,
            arguments: json!({"path": "rules.json"}),
            await_mode: AwaitMode::Foreground,
            start_running: true,
        },
    )
    .await
    .unwrap();
    let large_output = format!("WORKER_HEADER\n{}", "worker-payload-line\n".repeat(160));
    worker_call.complete(&large_output).await.unwrap();

    // The caller reads the worker's transcript.
    let tool = SessionHistoryTool::new(
        node.clone(),
        node_did.clone(),
        message.admission.tool.actor().clone(),
    );
    let mut messages = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut options = json!({"limit": 6});
        if let Some(cursor) = cursor {
            options["cursor"] = json!(cursor);
        }
        let page = call(
            &tool,
            json!({"argv": ["transcript", WORKER_SESSION], "options": options}),
        )
        .await
        .unwrap();
        messages.extend(page["messages"].as_array().unwrap().clone());
        cursor = page["next_cursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    let stub = messages
        .iter()
        .filter(|message| message["role"] == "TOOL")
        .find(|message| {
            message["tool_results"]
                .as_array()
                .is_some_and(|items| items.iter().any(|item| item["call_id"] == PROVIDER_CALL))
        })
        .and_then(|message| message["text"].as_str())
        .expect("the worker's tool result is in its transcript")
        .to_owned();
    assert!(
        stub.starts_with(&format!("[tool: read, call_id: {PROVIDER_CALL}, "))
            && !stub.contains("WORKER_HEADER"),
        "the large output is stubbed in the transcript: {stub}"
    );

    // The stub's recovery call names the owning session and, run by the
    // caller, returns the worker's full stored output.
    let (_, shown) = stub
        .strip_suffix(']')
        .unwrap()
        .rsplit_once(" — full output: sessions ")
        .expect("the stub shows a recovery call");
    let recovery: Value = serde_json::from_str(shown).unwrap();
    assert_eq!(
        recovery,
        json!({"argv": ["output"], "options": {"session_id": WORKER_SESSION, "call_id": PROVIDER_CALL}})
    );
    assert_eq!(read_output(&tool, recovery).await.unwrap(), large_output);

    // The same call without the owning session reads the caller's own
    // session, where this call does not exist.
    let own_session = read_output(
        &tool,
        json!({"argv": ["output"], "options": {"call_id": PROVIDER_CALL}}),
    )
    .await;
    assert!(
        own_session
            .as_ref()
            .map_or(true, |text| !text.contains("WORKER_HEADER")),
        "a call without the owning session must not return the worker's output: {own_session:?}"
    );
    node.shutdown().await.expect("shut down test node");
}
