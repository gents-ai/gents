//! End-to-end ACP JSON-RPC stdio adapter tests against a booted Gents runtime.

use std::io::Cursor;
use std::path::PathBuf;
use std::time::Duration;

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
use gents_protocol::operations::request::{RequestRef, RequestWaitInput};
use gents_protocol::operations::session::SessionRef;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::session::SessionScope;
use gents_session::operations::{request, session};
use gents_session::plugin_approval::{self as approval, Request as ApprovalRequest};
use gents_session::views::requests::{RequestOrder, RequestRows};
use gents_session::views::transcript::Scope;
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;
use gents_store::test_support::STALL_CEILING;
use nuclei::sync::mpsc;
use serde_json::{json, Value};

use super::wire::{
    INVALID_PARAMS, INVALID_REQUEST, METHOD_NOT_FOUND, PARSE_ERROR, PROTOCOL_VERSION,
    RESOURCE_NOT_FOUND,
};
use super::{read_bounded_line, serve_channels, serve_reader_writer, AcpAdapter, StdinLine};

const MODEL: &str = "model";
const TURN_ONE: &str = "explain-the-harbour";
const TURN_TWO: &str = "summarize-the-tides";
const TOOL_TURN: &str = "file-harbour-note";
const CANCEL_TURN: &str = "long-running-survey";
const APPROVAL_TURN: &str = "need-local-approval";
const EOF_TURN: &str = "eof-during-turn";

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
            plan(
                EOF_TURN,
                vec![StreamResponse::text("Never finishes before eof.")],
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

    fn adapter(&self, with_local_home: bool) -> AcpAdapter {
        AcpAdapter::new(
            ConfigAccess::Graphql(self.runtime.user_endpoint()),
            self.runtime.node_did().to_owned(),
            Some(self.agent_did.clone()),
            with_local_home.then(|| self.local_home.path().to_path_buf()),
        )
    }

    fn connect(&self, with_local_home: bool) -> AcpClient {
        let adapter = self.adapter(with_local_home);
        let (in_tx, in_rx) = mpsc::channel(64);
        let (out_tx, out_rx) = mpsc::channel(64);
        let task = nuclei::spawn(async move {
            let _ = serve_channels(adapter, in_rx, out_tx).await;
        });
        AcpClient {
            in_tx,
            out_rx,
            task: Some(task),
        }
    }

    fn workspace_cwd(&self) -> PathBuf {
        self.local_home.path().to_path_buf()
    }

    async fn wait_for_interrupted(&self, session_id: &str) {
        let access = ConfigAccess::Graphql(self.runtime.user_endpoint());
        let entry = session::get(
            &access,
            &SessionRef {
                node_did: self.runtime.node_did().to_owned(),
                session_id: session_id.to_owned(),
                requester_did: None,
            },
        )
        .await
        .expect("session exists");
        let view = RequestRows::new(Scope::Session(SessionScope::from(&entry.session)))
            .show_unreadable()
            .public()
            .order(RequestOrder::Newest);
        let rows = access.read_view(&view).await.unwrap();
        let newest = rows.first().expect("session has a request row");
        let mut last_state = None;
        let (final_row, _) = request::wait(
            &access,
            RequestWaitInput {
                request: RequestRef {
                    node_did: self.runtime.node_did().to_owned(),
                    requester_did: newest.requester_did.clone(),
                    request_id: newest.request_id.clone(),
                },
                timeout_secs: STALL_CEILING.as_secs(),
                poll_secs: 1,
            },
            &mut last_state,
            || std::future::ready(Ok(false)),
        )
        .await
        .unwrap();
        assert_eq!(
            final_row.lifecycle_state,
            Some(RequestLifecycleState::Interrupted),
            "expected Interrupted request state in store"
        );
    }

    async fn stop(self) {
        self.running.shutdown().await.unwrap();
        self.runtime.shutdown().await;
    }
}

struct AcpClient {
    in_tx: mpsc::Sender<String>,
    out_rx: mpsc::Receiver<String>,
    task: Option<nuclei::Task<()>>,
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
        let line = nuclei::time::timeout(STALL_CEILING, self.out_rx.recv())
            .await
            .expect("ACP server stalled before sending a frame")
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

    async fn close_stdin(mut self) {
        drop(self.in_tx);
        if let Some(task) = self.task.take() {
            nuclei::time::timeout(STALL_CEILING, task)
                .await
                .expect("ACP server stalled during EOF cleanup");
        }
    }
}

#[test]
fn bounded_reader_rejects_oversized_and_invalid_utf8_and_recovers() {
    let mut input = Vec::new();
    input.extend_from_slice(b"{\"ok\":1}\n");
    input.extend_from_slice(&[b'x'; 64]);
    input.push(b'\n');
    input.extend_from_slice(&[0xff, 0xfe, b'\n']);
    input.extend_from_slice(b"{\"ok\":2}\n");

    let mut reader = Cursor::new(input);
    let mut buf = Vec::new();
    assert!(matches!(
        read_bounded_line(&mut reader, &mut buf, 16).unwrap(),
        Some(StdinLine::Frame(ref s)) if s == "{\"ok\":1}"
    ));
    assert!(matches!(
        read_bounded_line(&mut reader, &mut buf, 16).unwrap(),
        Some(StdinLine::Oversized)
    ));
    assert!(matches!(
        read_bounded_line(&mut reader, &mut buf, 16).unwrap(),
        Some(StdinLine::InvalidUtf8)
    ));
    assert!(matches!(
        read_bounded_line(&mut reader, &mut buf, 16).unwrap(),
        Some(StdinLine::Frame(ref s)) if s == "{\"ok\":2}"
    ));
    assert!(read_bounded_line(&mut reader, &mut buf, 16)
        .unwrap()
        .is_none());
}

#[nuclei::test]
async fn stdio_framing_handles_invalid_utf8_without_stopping() {
    let backend = backend();
    let harness = AcpHarness::start(&backend).await;
    let mut raw_input = Vec::new();
    raw_input.extend_from_slice(&[0xff, 0xfe, b'\n']);
    raw_input.extend_from_slice(
        br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}"#,
    );
    raw_input.push(b'\n');

    let output = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    struct SharedWriter(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for SharedWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    serve_reader_writer(
        harness.adapter(false),
        Cursor::new(raw_input),
        SharedWriter(output.clone()),
    )
    .await
    .unwrap();

    let text = String::from_utf8(output.lock().unwrap().clone()).unwrap();
    let frames: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(frames.len(), 2, "{frames:?}");
    assert_eq!(frames[0]["error"]["code"], PARSE_ERROR);
    assert_eq!(frames[1]["id"], 1);
    assert_eq!(frames[1]["result"]["protocolVersion"], PROTOCOL_VERSION);

    harness.stop().await;
}

#[nuclei::test]
async fn initialize_prompt_streaming_and_session_load_replay() {
    let backend = backend();
    let harness = AcpHarness::start(&backend).await;
    let cwd = harness.workspace_cwd().display().to_string();

    let mut client = harness.connect(false);

    client.send_raw("{not-json").await;
    assert_eq!(client.recv().await["error"]["code"], PARSE_ERROR);

    client
        .send(json!([{"jsonrpc": "2.0", "id": 1, "method": "initialize"}]))
        .await;
    assert_eq!(client.recv().await["error"]["code"], INVALID_REQUEST);

    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": null,
            "method": "initialize",
            "params": {"protocolVersion": PROTOCOL_VERSION}
        }))
        .await;
    assert_eq!(client.recv().await["error"]["code"], INVALID_REQUEST);

    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "session/new",
            "params": {"cwd": cwd, "mcpServers": []}
        }))
        .await;
    assert_eq!(client.recv().await["error"]["code"], INVALID_REQUEST);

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

    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "initialize",
            "params": {"protocolVersion": PROTOCOL_VERSION}
        }))
        .await;
    assert_eq!(client.recv().await["error"]["code"], INVALID_REQUEST);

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
            "id": 40,
            "method": "session/new",
            "params": {"cwd": cwd, "mcpServers": [{"name": "fs"}]}
        }))
        .await;
    assert_eq!(client.recv().await["error"]["code"], INVALID_PARAMS);

    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": 41,
            "method": "session/prompt",
            "params": {"prompt": [{"type": "text", "text": "missing sessionId"}]}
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
    let missing_err = client.recv().await;
    assert_eq!(missing_err["error"]["code"], RESOURCE_NOT_FOUND);
    assert_eq!(missing_err["error"]["data"]["sessionId"], "missing-session");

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

    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": 61,
            "method": "session/load",
            "params": {"sessionId": session_id, "cwd": cwd, "mcpServers": []}
        }))
        .await;
    assert_eq!(client.recv().await["result"], json!({}));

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
            "id": 71,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": [{"type": "image", "data": "not-base64!!!", "mimeType": "image/png"}]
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
                "sessionId": format!("  {session_id}  "),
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

    // Immediate back-to-back prompt must never hit SessionBusy.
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

    client.close_stdin().await;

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
    let replayed_tool = replayed
        .iter()
        .find(|n| {
            n["params"]["update"]["sessionUpdate"] == "tool_call"
                && n["params"]["update"]["title"] == "mailbox"
        })
        .expect("replayed tool_call present");
    assert!(
        replayed_tool["params"]["update"].get("rawOutput").is_some(),
        "replayed tool_call should include rawOutput: {replayed_tool}"
    );
    let user_texts: Vec<&str> = replayed
        .iter()
        .filter(|n| n["params"]["update"]["sessionUpdate"] == "user_message_chunk")
        .filter_map(|n| n["params"]["update"]["content"]["text"].as_str())
        .collect();
    assert_eq!(user_texts.len(), 3, "{user_texts:?}");
    assert!(user_texts[0].contains(TURN_ONE));
    assert_eq!(user_texts[1], TURN_TWO);
    assert_eq!(user_texts[2], TOOL_TURN);

    resumed.close_stdin().await;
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

    // Whitespace-padded sessionId still matches active turn and returns SessionBusy.
    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/prompt",
            "params": {
                "sessionId": format!(" {session_id} "),
                "prompt": [{"type": "text", "text": TURN_ONE}]
            }
        }))
        .await;
    let (_, busy_res) = client.recv_until_response(json!(3)).await;
    assert_eq!(busy_res["error"]["code"], INVALID_REQUEST, "{busy_res}");

    // session/cancel carrying an id is refused with -32600 per Lean admitRequest.
    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "session/cancel",
            "params": {"sessionId": session_id}
        }))
        .await;
    let (_, bad_cancel) = client.recv_until_response(json!(4)).await;
    assert_eq!(bad_cancel["error"]["code"], INVALID_REQUEST);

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
    harness.wait_for_interrupted(&session_id).await;

    client.close_stdin().await;
    harness.stop().await;
}

#[nuclei::test]
async fn real_plugin_approval_ask_heartbeat_two_approvals_and_cancel() {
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
    held.entered().await;

    let target_dir = tempfile::tempdir().unwrap();
    let resolved = Resolved {
        target: target_dir.path().canonicalize().unwrap().join("doc.txt"),
        is_dir: false,
    };

    // 1st real plugin_approval::ask -> client selects `once` -> ask resolves Ok(true).
    let req_one = ApprovalRequest::new(
        "team/reader",
        &resolved,
        BindAccess::Read,
        Some(session_id.clone()),
    );
    let ask_one_home = home_path.clone();
    let ask_one = nuclei::spawn(async move {
        approval::ask(None, &ask_one_home, &req_one, Duration::from_secs(30)).await
    });

    let perm_one = loop {
        let frame = client.recv().await;
        if frame.get("method").and_then(Value::as_str) == Some("session/request_permission") {
            break frame;
        }
    };
    assert_eq!(perm_one["params"]["toolCall"]["kind"], "read");
    assert_eq!(perm_one["params"]["toolCall"]["status"], "pending");
    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": perm_one["id"],
            "result": {"outcome": {"outcome": "selected", "optionId": "once"}}
        }))
        .await;
    assert!(nuclei::time::timeout(STALL_CEILING, ask_one)
        .await
        .unwrap()
        .unwrap());

    // 2nd real plugin_approval::ask -> malformed response (both result and error)
    // settles fail-closed to Ok(false) without emitting a JSON-RPC error frame.
    let req_two = ApprovalRequest::new(
        "team/reader",
        &resolved,
        BindAccess::Read,
        Some(session_id.clone()),
    );
    let ask_two_home = home_path.clone();
    let ask_two = nuclei::spawn(async move {
        approval::ask(None, &ask_two_home, &req_two, Duration::from_secs(30)).await
    });

    let perm_two = loop {
        let frame = client.recv().await;
        if frame.get("method").and_then(Value::as_str) == Some("session/request_permission") {
            break frame;
        }
    };
    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": perm_two["id"],
            "result": {"outcome": {"outcome": "selected", "optionId": "once"}},
            "error": {"code": -32000, "message": "conflict"}
        }))
        .await;
    assert!(!nuclei::time::timeout(STALL_CEILING, ask_two)
        .await
        .unwrap()
        .unwrap());

    // 3rd real plugin_approval::ask -> session/cancel denies cleanly via wait_for.
    let req_three = ApprovalRequest::new(
        "team/reader",
        &resolved,
        BindAccess::Read,
        Some(session_id.clone()),
    );
    let ask_three_home = home_path.clone();
    let ask_three = nuclei::spawn(async move {
        approval::ask(None, &ask_three_home, &req_three, Duration::from_secs(30)).await
    });

    let _perm_three = loop {
        let frame = client.recv().await;
        if frame.get("method").and_then(Value::as_str) == Some("session/request_permission") {
            break frame;
        }
    };
    client
        .send(json!({
            "jsonrpc": "2.0",
            "method": "session/cancel",
            "params": {"sessionId": session_id}
        }))
        .await;
    assert!(!nuclei::time::timeout(STALL_CEILING, ask_three)
        .await
        .unwrap()
        .unwrap());

    let (_, prompt_res) = client.recv_until_response(json!(2)).await;
    assert_eq!(prompt_res["result"]["stopReason"], "cancelled");
    harness.wait_for_interrupted(&session_id).await;

    client.close_stdin().await;
    harness.stop().await;
}

#[nuclei::test]
async fn eof_during_active_turn_denies_pending_approval_and_interrupts_request() {
    let backend = backend();
    let held = backend.hold(EOF_TURN);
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

    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": [{"type": "text", "text": EOF_TURN}]
            }
        }))
        .await;
    held.entered().await;

    let target_dir = tempfile::tempdir().unwrap();
    let resolved = Resolved {
        target: target_dir.path().canonicalize().unwrap().join("eof.txt"),
        is_dir: false,
    };
    let req = ApprovalRequest::new(
        "team/reader",
        &resolved,
        BindAccess::Read,
        Some(session_id.clone()),
    );
    let ask_home = home_path.clone();
    let ask_task = nuclei::spawn(async move {
        approval::ask(None, &ask_home, &req, Duration::from_secs(30)).await
    });

    let _perm = loop {
        let frame = client.recv().await;
        if frame.get("method").and_then(Value::as_str) == Some("session/request_permission") {
            break frame;
        }
    };

    // Close stdin abruptly while both the turn and permission dialog are active.
    client.close_stdin().await;

    assert!(
        !nuclei::time::timeout(STALL_CEILING, ask_task)
            .await
            .unwrap()
            .unwrap(),
        "EOF must deny pending approval cleanly"
    );
    harness.wait_for_interrupted(&session_id).await;
    harness.stop().await;
}
