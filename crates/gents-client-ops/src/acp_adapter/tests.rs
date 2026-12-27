//! End-to-end ACP JSON-RPC stdio adapter tests against a booted Gents runtime.

use std::path::PathBuf;

use gents::client_test_support::ServedRuntimeHome;
use gents_documents::mailbox_write_decl::{
    canonical_mailbox_write_decl, MailboxAction, MailboxKind, MailboxNotificationPolicy,
};
use gents_documents::plugin_allowed::Resolved;
use gents_documents::{DatastoreToolSurfaceDocument, SurfaceToolDecl};
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamPlan, StreamResponse,
};
use gents_protocol::operations::pack::BindAccess;
use gents_session::plugin_approval::{self as approval, Answer, Request as ApprovalRequest};
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;
use nuclei::sync::mpsc;
use serde_json::{json, Value};

use super::wire::{
    INVALID_PARAMS, INVALID_REQUEST, METHOD_NOT_FOUND, PARSE_ERROR, PROTOCOL_VERSION,
    RESOURCE_NOT_FOUND,
};
use super::{serve_channels, AcpAdapter};

const MODEL: &str = "model";
const TURN_ONE: &str = "explain-the-harbour";
const TURN_TWO: &str = "summarize-the-tides";
const TOOL_TURN: &str = "file-harbour-note";
const CANCEL_TURN: &str = "long-running-survey";
const APPROVAL_TURN: &str = "need-local-approval";

fn plan(marker: &str, responses: Vec<StreamResponse>) -> StreamPlan {
    StreamPlan::current_authored_user(marker, responses)
}

fn backend() -> ScriptedBackend {
    ScriptedBackend::start_with_plans(
        MODEL,
        vec![
            plan(
                TURN_ONE,
                vec![StreamResponse::text("The harbour has twelve berths.")],
            ),
            plan(
                TURN_TWO,
                vec![StreamResponse::text("High tide is at noon.")],
            ),
            plan(
                TOOL_TURN,
                vec![
                    StreamResponse::tool_call(
                        "tool-note-1",
                        "mailbox",
                        json!({
                            "argv": ["flag"],
                            "options": {"title": "Harbour note", "summary": "North quay clear"},
                        })
                        .to_string(),
                    ),
                    StreamResponse::text("Filed the harbour note."),
                ],
            ),
            plan(
                CANCEL_TURN,
                vec![StreamResponse::text("Never finishes before cancel.")],
            ),
            plan(
                APPROVAL_TURN,
                vec![StreamResponse::text("Approval handled.")],
            ),
        ],
    )
    .unwrap()
}

struct AcpHarness {
    runtime: ServedRuntimeHome,
    running: gents::runtime::embedded::RunningRuntime,
    agent_did: String,
    local_home: tempfile::TempDir,
}

impl AcpHarness {
    async fn start(backend: &ScriptedBackend) -> Self {
        let runtime = ServedRuntimeHome::start().await;
        let (lead, _) = runtime
            .publish_delegating_agents(backend.endpoint(), MODEL)
            .await;
        let node_did = runtime.node_did();
        let mut declaration = canonical_mailbox_write_decl();
        declaration.notification = Some(MailboxNotificationPolicy {
            kind: MailboxKind::Flag,
            action: MailboxAction::Ack,
            ..Default::default()
        });
        runtime
            .apply_as_user(
                "test.acp_adapter.default_agent",
                vec![
                    (
                        Collection::DatastoreToolSurface,
                        serde_json::to_value(DatastoreToolSurfaceDocument {
                            surface_id: "notes".into(),
                            node_did: node_did.into(),
                            display_name: None,
                            enabled: true,
                            entries: Some(vec![SurfaceToolDecl::Create(declaration)]),
                            created_at: None,
                            tags: vec![],
                        })
                        .unwrap(),
                    ),
                    (
                        Collection::DefaultAgentSelection,
                        json!({
                            "node_did": node_did,
                            "default_agent_did": lead.agent_did,
                        }),
                    ),
                    (
                        Collection::Tools,
                        json!({
                            "node_did": node_did,
                            "tools_id": "lead-tools",
                            "datastore": {"datastore_tool_surface_ids": ["notes"]},
                        }),
                    ),
                ],
            )
            .await;
        let running = runtime.boot().await;
        Self {
            runtime,
            running,
            agent_did: lead.agent_did,
            local_home: tempfile::tempdir().unwrap(),
        }
    }

    fn connect(&self, with_local_home: bool) -> AcpClient {
        let adapter = AcpAdapter::new(
            ConfigAccess::Graphql(self.runtime.user_endpoint()),
            self.runtime.node_did().to_owned(),
            Some(self.agent_did.clone()),
            with_local_home.then(|| self.local_home.path().to_path_buf()),
        );
        let (in_tx, in_rx) = mpsc::channel(64);
        let (out_tx, out_rx) = mpsc::channel(64);
        let task = nuclei::spawn(async move {
            let _ = serve_channels(adapter, in_rx, out_tx).await;
        });
        AcpClient {
            in_tx,
            out_rx,
            _task: task,
        }
    }

    fn workspace_cwd(&self) -> PathBuf {
        self.local_home.path().to_path_buf()
    }

    async fn stop(self) {
        self.running.shutdown().await.unwrap();
        self.runtime.shutdown().await;
    }
}

struct AcpClient {
    in_tx: mpsc::Sender<String>,
    out_rx: mpsc::Receiver<String>,
    _task: nuclei::Task<()>,
}

impl AcpClient {
    async fn send(&self, value: Value) {
        self.in_tx
            .send(serde_json::to_string(&value).unwrap())
            .await
            .unwrap();
    }

    async fn send_raw(&self, raw: &str) {
        self.in_tx.send(raw.to_owned()).await.unwrap();
    }

    async fn recv(&mut self) -> Value {
        let line = self
            .out_rx
            .recv()
            .await
            .expect("ACP server closed unexpectedly");
        serde_json::from_str(&line).expect("ACP frame is valid JSON")
    }

    async fn initialize(&mut self) -> Value {
        self.send(json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "initialize",
            "params": {
                "protocolVersion": PROTOCOL_VERSION,
                "clientCapabilities": {},
                "clientInfo": {"name": "zed-test", "version": "1.0.0"}
            }
        }))
        .await;
        self.recv().await
    }

    async fn recv_until_response(&mut self, expected_id: Value) -> (Vec<Value>, Value) {
        let mut notifications = Vec::new();
        loop {
            let frame = self.recv().await;
            if frame.get("id") == Some(&expected_id)
                && (frame.get("result").is_some() || frame.get("error").is_some())
            {
                return (notifications, frame);
            }
            notifications.push(frame);
        }
    }
}

#[nuclei::test]
async fn initialize_prompt_streaming_and_session_load_replay() {
    let backend = backend();
    let harness = AcpHarness::start(&backend).await;
    let cwd = harness.workspace_cwd().display().to_string();

    let mut client = harness.connect(false);

    // Invalid JSON and batch arrays are rejected with standard JSON-RPC errors.
    client.send_raw("{not-json").await;
    assert_eq!(client.recv().await["error"]["code"], PARSE_ERROR);

    client
        .send(json!([{"jsonrpc": "2.0", "id": 1, "method": "initialize"}]))
        .await;
    assert_eq!(client.recv().await["error"]["code"], INVALID_REQUEST);

    // Requests before initialize are rejected with -32600.
    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "session/new",
            "params": {"cwd": cwd, "mcpServers": []}
        }))
        .await;
    assert_eq!(client.recv().await["error"]["code"], INVALID_REQUEST);

    // Initialize handshake succeeds and advertises loadSession + promptCapabilities.
    let init = client.initialize().await;
    assert_eq!(init["result"]["protocolVersion"], PROTOCOL_VERSION);
    assert_eq!(init["result"]["agentCapabilities"]["loadSession"], true);
    assert_eq!(
        init["result"]["agentCapabilities"]["promptCapabilities"]["image"],
        true
    );
    assert_eq!(
        init["result"]["agentCapabilities"]["promptCapabilities"]["embeddedContext"],
        true
    );
    assert_eq!(init["result"]["agentInfo"]["name"], "gents");

    // Re-initializing an initialized connection is rejected.
    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "initialize",
            "params": {"protocolVersion": PROTOCOL_VERSION}
        }))
        .await;
    assert_eq!(client.recv().await["error"]["code"], INVALID_REQUEST);

    // Unknown method returns -32601; relative cwd returns -32602; unknown session returns -32002.
    client
        .send(json!({"jsonrpc": "2.0", "id": 3, "method": "session/unknown", "params": {}}))
        .await;
    assert_eq!(client.recv().await["error"]["code"], METHOD_NOT_FOUND);

    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "session/new",
            "params": {"cwd": "relative/path", "mcpServers": []}
        }))
        .await;
    assert_eq!(client.recv().await["error"]["code"], INVALID_PARAMS);

    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "session/prompt",
            "params": {
                "sessionId": "missing-session",
                "prompt": [{"type": "text", "text": "hello"}]
            }
        }))
        .await;
    assert_eq!(client.recv().await["error"]["code"], RESOURCE_NOT_FOUND);

    // Create a session and run two prompt turns.
    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "session/new",
            "params": {"cwd": cwd, "mcpServers": []}
        }))
        .await;
    let created = client.recv().await;
    let session_id = created["result"]["sessionId"]
        .as_str()
        .expect("sessionId returned")
        .to_owned();

    // Unsupported audio block is rejected with -32602.
    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": [{"type": "audio", "data": "AA==", "mimeType": "audio/wav"}]
            }
        }))
        .await;
    assert_eq!(client.recv().await["error"]["code"], INVALID_PARAMS);

    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": [
                    {"type": "text", "text": TURN_ONE},
                    {
                        "type": "resource",
                        "resource": {
                            "uri": "file:///harbour/notes.txt",
                            "mimeType": "text/plain",
                            "text": "North quay depth: 6m"
                        }
                    }
                ]
            }
        }))
        .await;
    let (updates, response) = client.recv_until_response(json!(8)).await;
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
    let streamed: String = updates
        .iter()
        .filter(|n| n["method"] == "session/update")
        .filter(|n| n["params"]["update"]["sessionUpdate"] == "agent_message_chunk")
        .filter_map(|n| n["params"]["update"]["content"]["text"].as_str())
        .collect();
    assert_eq!(streamed, "The harbour has twelve berths.");

    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": [{"type": "text", "text": TURN_TWO}]
            }
        }))
        .await;
    let (updates_two, response_two) = client.recv_until_response(json!(9)).await;
    assert_eq!(
        response_two["result"]["stopReason"], "end_turn",
        "{response_two}"
    );
    let streamed_two: String = updates_two
        .iter()
        .filter(|n| n["params"]["update"]["sessionUpdate"] == "agent_message_chunk")
        .filter_map(|n| n["params"]["update"]["content"]["text"].as_str())
        .collect();
    assert_eq!(streamed_two, "High tide is at noon.");

    // Turn 3 executes a real tool call and streams tool_call updates.
    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": [{"type": "text", "text": TOOL_TURN}]
            }
        }))
        .await;
    let (updates_three, response_three) = client.recv_until_response(json!(10)).await;
    assert_eq!(
        response_three["result"]["stopReason"], "end_turn",
        "{response_three}"
    );
    assert!(
        updates_three
            .iter()
            .any(|n| n["params"]["update"]["sessionUpdate"] == "tool_call"
                && n["params"]["update"]["title"] == "mailbox"),
        "expected tool_call notification in {updates_three:?}"
    );
    let streamed_three: String = updates_three
        .iter()
        .filter(|n| n["params"]["update"]["sessionUpdate"] == "agent_message_chunk")
        .filter_map(|n| n["params"]["update"]["content"]["text"].as_str())
        .collect();
    assert_eq!(streamed_three, "Filed the harbour note.");

    drop(client);

    // A fresh IDE connection loads the session and replays prior turns and tool calls in order.
    let mut resumed = harness.connect(false);
    let _ = resumed.initialize().await;
    resumed
        .send(json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "session/load",
            "params": {
                "sessionId": session_id,
                "cwd": cwd,
                "mcpServers": []
            }
        }))
        .await;
    let (replayed, load_res) = resumed.recv_until_response(json!(20)).await;
    assert_eq!(load_res["result"], json!({}), "{load_res}");

    let agent_texts: Vec<&str> = replayed
        .iter()
        .filter(|n| n["params"]["update"]["sessionUpdate"] == "agent_message_chunk")
        .filter_map(|n| n["params"]["update"]["content"]["text"].as_str())
        .collect();
    assert_eq!(
        agent_texts,
        vec![
            "The harbour has twelve berths.",
            "High tide is at noon.",
            "Filed the harbour note.",
        ]
    );
    assert!(
        replayed
            .iter()
            .any(|n| n["params"]["update"]["sessionUpdate"] == "tool_call"
                && n["params"]["update"]["title"] == "mailbox"),
        "expected replayed tool_call in {replayed:?}"
    );
    let user_texts: Vec<&str> = replayed
        .iter()
        .filter(|n| n["params"]["update"]["sessionUpdate"] == "user_message_chunk")
        .filter_map(|n| n["params"]["update"]["content"]["text"].as_str())
        .collect();
    assert_eq!(user_texts.len(), 3);
    assert!(user_texts[0].contains(TURN_ONE));
    assert_eq!(user_texts[1], TURN_TWO);
    assert_eq!(user_texts[2], TOOL_TURN);

    drop(resumed);
    harness.stop().await;
}

#[nuclei::test]
async fn session_cancel_interrupts_active_turn_and_rejects_concurrent_prompt() {
    let backend = backend();
    let held = backend.hold(CANCEL_TURN);
    let harness = AcpHarness::start(&backend).await;
    let cwd = harness.workspace_cwd().display().to_string();

    let mut client = harness.connect(false);
    let _ = client.initialize().await;
    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "session/new",
            "params": {"cwd": cwd, "mcpServers": []}
        }))
        .await;
    let session_id = client.recv().await["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();

    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": [{"type": "text", "text": CANCEL_TURN}]
            }
        }))
        .await;
    held.entered().await;

    // A second prompt on the same busy session is refused with -32600.
    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": [{"type": "text", "text": TURN_ONE}]
            }
        }))
        .await;
    let (_, busy_res) = client.recv_until_response(json!(3)).await;
    assert_eq!(busy_res["error"]["code"], INVALID_REQUEST, "{busy_res}");

    // Cancelling the active session interrupts the runtime request and settles with cancelled.
    client
        .send(json!({
            "jsonrpc": "2.0",
            "method": "session/cancel",
            "params": {"sessionId": session_id}
        }))
        .await;
    let (_, prompt_res) = client.recv_until_response(json!(2)).await;
    assert_eq!(
        prompt_res["result"]["stopReason"], "cancelled",
        "{prompt_res}"
    );

    drop(client);
    harness.stop().await;
}

#[nuclei::test]
async fn local_approval_bridges_to_request_permission_and_fails_closed() {
    let backend = backend();
    let held = backend.hold(APPROVAL_TURN);
    let harness = AcpHarness::start(&backend).await;
    let cwd = harness.workspace_cwd().display().to_string();
    let home_path = harness.local_home.path().to_path_buf();

    let mut client = harness.connect(true);
    let _ = client.initialize().await;
    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "session/new",
            "params": {"cwd": cwd, "mcpServers": []}
        }))
        .await;
    let session_id = client.recv().await["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();

    // File a pending approval scoped to this session before starting the turn.
    let target_dir = tempfile::tempdir().unwrap();
    let resolved = Resolved {
        target: target_dir.path().canonicalize().unwrap().join("doc.txt"),
        is_dir: false,
    };
    let approval_req = ApprovalRequest::new(
        "team/reader",
        &resolved,
        BindAccess::Read,
        Some(session_id.clone()),
    );
    let queue_dir = approval::queue_dir(&home_path);
    std::fs::create_dir_all(&queue_dir).unwrap();
    std::fs::write(
        queue_dir.join(format!("{}.json", approval_req.id)),
        serde_json::to_vec(&approval_req).unwrap(),
    )
    .unwrap();
    let approval_id = approval_req.id.clone();

    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": [{"type": "text", "text": APPROVAL_TURN}]
            }
        }))
        .await;

    // Wait for the Agent -> Client session/request_permission frame.
    let perm_req = loop {
        let frame = client.recv().await;
        if frame.get("method").and_then(Value::as_str) == Some("session/request_permission") {
            break frame;
        }
    };
    assert_eq!(perm_req["params"]["sessionId"], session_id);
    assert!(perm_req["params"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .any(|opt| opt["optionId"] == "once" && opt["kind"] == "allow_once"));

    // Reply with `once` and verify the local approval decision is persisted.
    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": perm_req["id"],
            "result": {
                "outcome": {
                    "outcome": "selected",
                    "optionId": "once"
                }
            }
        }))
        .await;

    held.entered().await;
    held.release();

    let (_, prompt_res) = client.recv_until_response(json!(2)).await;
    assert_eq!(prompt_res["result"]["stopReason"], "end_turn");

    let decision_path = approval::Queue::Unscoped.decision_file(&home_path, &approval_id);
    let decision: approval::Decision =
        serde_json::from_slice(&std::fs::read(&decision_path).unwrap()).unwrap();
    assert!(decision.allow, "selected `once` option should allow");

    // Verify fail-closed: an unoffered or unknown option denies cleanly.
    let denied_req = ApprovalRequest::new(
        "team/reader",
        &resolved,
        BindAccess::Read,
        Some(session_id.clone()),
    );
    let denied_id = denied_req.id.clone();
    std::fs::write(
        queue_dir.join(format!("{denied_id}.json")),
        serde_json::to_vec(&denied_req).unwrap(),
    )
    .unwrap();
    let held_two = backend.hold(TURN_ONE);
    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": [{"type": "text", "text": TURN_ONE}]
            }
        }))
        .await;
    let perm_req_two = loop {
        let frame = client.recv().await;
        if frame.get("method").and_then(Value::as_str) == Some("session/request_permission") {
            break frame;
        }
    };
    // Reply with an unoffered option (`always_invocation` is not offered for filesystem approvals).
    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": perm_req_two["id"],
            "result": {
                "outcome": {
                    "outcome": "selected",
                    "optionId": "always_invocation"
                }
            }
        }))
        .await;
    held_two.entered().await;
    held_two.release();
    let (_, prompt_res_two) = client.recv_until_response(json!(3)).await;
    assert_eq!(prompt_res_two["result"]["stopReason"], "end_turn");
    let denied_decision: approval::Decision = serde_json::from_slice(
        &std::fs::read(approval::Queue::Unscoped.decision_file(&home_path, &denied_id)).unwrap(),
    )
    .unwrap();
    assert!(
        !denied_decision.allow,
        "unoffered option must fail closed to deny"
    );
    assert!(Answer::AlwaysInvocation != Answer::Deny);

    drop(client);
    harness.stop().await;
}
