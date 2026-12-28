//! The adapter over HTTP, as a remote assistant reaches it, on a booted
//! runtime.

use std::sync::Arc;

use gents::client_test_support::ServedRuntimeHome;
use gents_documents::mailbox_write_decl::{
    canonical_mailbox_write_decl, MailboxAction, MailboxKind, MailboxNotificationPolicy,
};
use gents_documents::{DatastoreToolSurfaceDocument, SurfaceToolDecl};
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamPlan, StreamResponse,
};
use gents_protocol::client_access::{ClientAccessDecision, ClientAccessState, DecideClientAccess};
use gents_protocol::mcp::{
    LEGACY_PROTOCOL_VERSION_2025_11_25, MCP_METHOD_HEADER, MCP_NAME_HEADER,
    MCP_PROTOCOL_VERSION_HEADER, META_CLIENT_CAPABILITIES_KEY, META_PROTOCOL_VERSION_KEY,
    PROTOCOL_VERSION,
};
use gents_store::client_journal::paths::DesktopPaths;
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;
use serde_json::{json, Value};

use super::{client, router, Adapter};

const MODEL: &str = "model";
const OPENING: &str = "count-the-harbour-boats";
const FOLLOW_UP: &str = "name-the-largest-boat";
const LONG: &str = "survey-the-whole-coast";
const QUEUED: &str = "then-write-the-survey-up";
const COURSE: &str = "sail-south";
const CORRECTION: &str = "turn-north-instead";
const ASKING: &str = "choose-a-mooring";
const ANSWERED: &str = "north-mooring";

struct Remote {
    runtime: ServedRuntimeHome,
    running: gents::runtime::embedded::RunningRuntime,
    url: String,
    http: net::http::Client,
    token: String,
    paths: DesktopPaths,
    request_id: String,
    agent_did: String,
    _server: nuclei::Task<()>,
    _dir: tempfile::TempDir,
}

fn plan(marker: &str, responses: Vec<StreamResponse>) -> StreamPlan {
    StreamPlan::current_authored_user(marker, responses)
}

fn backend() -> ScriptedBackend {
    let question = json!({
        "version": 2,
        "prompt": "Which mooring?",
        "options": [
            {"id": "north", "label": ANSWERED},
            {"id": "south", "label": "south-mooring"},
        ],
    });
    ScriptedBackend::start_with_plans(
        MODEL,
        vec![
            plan(OPENING, vec![StreamResponse::text("Twelve boats.")]),
            plan(FOLLOW_UP, vec![StreamResponse::text("The Aurora.")]),
            plan(LONG, vec![StreamResponse::text("Surveyed.")]),
            plan(QUEUED, vec![StreamResponse::text("Written up.")]),
            plan(COURSE, vec![StreamResponse::text("Sailing south.")]),
            plan(CORRECTION, vec![StreamResponse::text("Turned north.")]),
            plan(
                ASKING,
                vec![
                    StreamResponse::tool_call(
                        "ask-1",
                        "mailbox",
                        json!({
                            "argv": ["ask"],
                            "options": {"title": "Pick a mooring", "question": question},
                        })
                        .to_string(),
                    ),
                    StreamResponse::text("Waiting for your choice."),
                ],
            ),
            plan(ANSWERED, vec![StreamResponse::text("Moored north.")]),
        ],
    )
    .unwrap()
}

impl Remote {
    async fn start(backend: &ScriptedBackend) -> Self {
        let runtime = ServedRuntimeHome::start().await;
        let (lead, _) = runtime
            .publish_delegating_agents(backend.endpoint(), MODEL)
            .await;
        let node_did = runtime.node_did();
        let mut declaration = canonical_mailbox_write_decl();
        declaration.notification = Some(MailboxNotificationPolicy {
            kind: MailboxKind::Ask,
            action: MailboxAction::StartRequest,
            ..Default::default()
        });
        runtime
            .apply_as_user(
                "test.mcp_adapter.questions",
                vec![
                    (
                        Collection::DatastoreToolSurface,
                        serde_json::to_value(DatastoreToolSurfaceDocument {
                            surface_id: "questions".into(),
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
                            "node_did": node_did, "default_agent_did": lead.agent_did,
                        }),
                    ),
                    (
                        Collection::Tools,
                        json!({
                            "node_did": node_did, "tools_id": "lead-tools",
                            "datastore": {"datastore_tool_surface_ids": ["questions"]},
                        }),
                    ),
                ],
            )
            .await;
        let running = runtime.boot().await;

        let dir = tempfile::tempdir().unwrap();
        let paths = DesktopPaths::from_root(dir.path().join("mcp"));
        let requested = client::request(&paths, node_did, runtime.graphql())
            .await
            .unwrap();
        assert_eq!(requested.state, ClientAccessState::Pending);
        let request_id = requested.request_id;
        let token = client::issue_token(&paths).await.unwrap();
        let endpoint = client::endpoint(&paths, node_did, runtime.graphql()).unwrap();
        let adapter = Adapter::new(ConfigAccess::Graphql(endpoint), node_did.to_owned());
        let (addr, server) =
            gents_store::test_support::spawn_test_router(router(Arc::new(adapter), &paths)).await;
        Self {
            url: format!("http://{addr}/mcp"),
            http: net::http::Client::new(gents_store::test_support::test_edge()),
            token,
            paths,
            request_id,
            agent_did: lead.agent_did,
            runtime,
            running,
            _server: server,
            _dir: dir,
        }
    }

    async fn decide(&self, decision: ClientAccessDecision) {
        self.runtime
            .user_endpoint()
            .decide_runtime_access(&DecideClientAccess {
                node_did: self.runtime.node_did().into(),
                request_id: self.request_id.clone(),
                decision,
            })
            .await
            .unwrap();
    }

    async fn post(&self, token: Option<&str>, body: &Value) -> net::http::Response {
        let mut request = self
            .http
            .post(&self.url)
            .header("accept", "application/json, text/event-stream");
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        request.json(body).send().await.unwrap()
    }

    /// A tool's result as Claude's voice mode calls it, on the 2025-11-25
    /// protocol.
    async fn raw(&self, tool: &str, arguments: Value) -> Value {
        let body = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": tool, "arguments": arguments},
        });
        let response = self.post(Some(&self.token), &body).await;
        assert_eq!(response.status().as_u16(), 200);
        let text = response.text().await.unwrap();
        let message = text
            .lines()
            .find_map(|line| line.strip_prefix("data:"))
            .unwrap_or(&text);
        serde_json::from_str::<Value>(message).unwrap()["result"].clone()
    }

    async fn call(&self, tool: &str, arguments: Value) -> Value {
        let result = self.raw(tool, arguments).await;
        assert_eq!(result["isError"], false, "{tool}: {result}");
        result["structuredContent"].clone()
    }

    async fn stop(self) {
        self.running.shutdown().await.unwrap();
        self.runtime.shutdown().await;
    }
}

fn events(page: &Value) -> Vec<(&str, &str)> {
    page["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| {
            (
                event["request_id"].as_str().unwrap(),
                event["event"].as_str().unwrap(),
            )
        })
        .collect()
}

#[nuclei::test]
async fn an_approved_assistant_runs_sessions_until_it_is_revoked() {
    let backend = backend();
    let long = backend.hold(LONG);
    let remote = Remote::start(&backend).await;
    assert_eq!(remote.raw("status", json!({})).await["isError"], true);
    remote.decide(ClientAccessDecision::Approve).await;

    let status = remote.call("status", json!({})).await;
    let agents = status["agents"].as_array().unwrap();
    assert!(agents
        .iter()
        .any(|agent| agent["agent_did"] == remote.agent_did.as_str()));
    assert_eq!(status["sessions"], json!([]));

    let spawn = json!({
        "message": OPENING, "agent_did": remote.agent_did, "request_id": "opening",
    });
    let opened = remote.call("spawn", spawn.clone()).await;
    assert_eq!(remote.call("spawn", spawn).await, opened);
    let session = opened["session_id"].clone();
    let reply = remote
        .call(
            "wait_for_session",
            json!({"session_id": session, "request_id": "opening"}),
        )
        .await;
    assert_eq!(reply["ended"], true);
    assert_eq!(reply["reply"], "Twelve boats.");

    let send = json!({
        "session_id": session, "message": FOLLOW_UP, "request_id": "follow-up",
    });
    let sent = remote.call("send", send.clone()).await;
    assert_eq!(remote.call("send", send).await, sent);
    let reply = remote
        .call("wait_for_session", json!({"session_id": session}))
        .await;
    assert_eq!(reply["reply"], "The Aurora.");
    let read = remote.call("read", json!({"session_id": session})).await;
    let told: Vec<_> = read["turns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|turn| turn["reply"].as_str().unwrap())
        .collect();
    assert_eq!(told, ["Twelve boats.", "The Aurora."]);

    let page = remote
        .call("session_events", json!({"cursor": status["cursor"]}))
        .await;
    assert_eq!(page["restarted"], false);
    assert_eq!(events(&page).last(), Some(&("follow-up", "ended")));

    remote
        .call(
            "send",
            json!({"session_id": session, "message": LONG, "request_id": "long"}),
        )
        .await;
    long.entered().await;
    remote
        .call(
            "send",
            json!({"session_id": session, "message": QUEUED, "request_id": "queued"}),
        )
        .await;
    let working = remote
        .call(
            "wait_for_session",
            json!({"session_id": session, "timeout_secs": 0}),
        )
        .await;
    assert_eq!(working["ended"], false);
    assert_eq!(working["request_id"], "long");
    let next = remote
        .call("session_events", json!({"cursor": page["cursor"]}))
        .await;
    assert_eq!(events(&next), [("long", "started")]);

    let closed = remote
        .call("close", json!({"session_id": session, "archive": true}))
        .await;
    assert_eq!(closed["stopped_requests"], json!(["queued", "long"]));
    assert_eq!(closed["still_preparing"], json!([]));
    for request in ["queued", "long"] {
        let ended = remote
            .call(
                "wait_for_session",
                json!({"session_id": session, "request_id": request}),
            )
            .await;
        assert_eq!(ended["ended"], true, "{ended}");
        assert_eq!(ended["state"], "interrupted", "{ended}");
    }
    assert_eq!(backend.observed_requests(QUEUED), 0);
    let status = remote.call("status", json!({})).await;
    assert_eq!(status["sessions"], json!([]));

    remote.decide(ClientAccessDecision::Revoke).await;
    for (tool, arguments) in [
        ("status", json!({})),
        ("read", json!({"session_id": session})),
        ("send", json!({"session_id": session, "message": OPENING})),
        (
            "spawn",
            json!({"message": OPENING, "agent_did": remote.agent_did}),
        ),
        ("session_events", json!({})),
    ] {
        let refused = remote.raw(tool, arguments).await;
        assert_eq!(
            refused["isError"], true,
            "{tool} after revocation: {refused}"
        );
    }
    remote.stop().await;
}

#[nuclei::test]
async fn a_steered_message_joins_the_running_turn() {
    let backend = backend();
    let turn = backend.hold(COURSE);
    let remote = Remote::start(&backend).await;
    remote.decide(ClientAccessDecision::Approve).await;
    let opened = remote
        .call("spawn", json!({"message": COURSE, "request_id": "course"}))
        .await;
    let session = &opened["session_id"];
    turn.entered().await;
    remote
        .call(
            "send",
            json!({
                "session_id": session, "message": CORRECTION, "steer": true,
                "request_id": "correction",
            }),
        )
        .await;
    turn.release();
    for request in ["course", "correction"] {
        let ended = remote
            .call(
                "wait_for_session",
                json!({"session_id": session, "request_id": request}),
            )
            .await;
        assert_eq!(ended["ended"], true, "{ended}");
        assert_eq!(ended["request_id"], "course", "{ended}");
        assert_eq!(ended["reply"], "Turned north.", "{ended}");
    }
    remote.stop().await;
}

#[nuclei::test]
async fn a_question_is_answered_once_as_it_was_read() {
    let backend = backend();
    let remote = Remote::start(&backend).await;
    remote.decide(ClientAccessDecision::Approve).await;
    let opened = remote
        .call("spawn", json!({"message": ASKING, "request_id": "asking"}))
        .await;
    let asked = remote
        .call(
            "wait_for_session",
            json!({"session_id": opened["session_id"]}),
        )
        .await;
    let question = &asked["questions"][0];
    assert_eq!(question["question"]["prompt"], "Which mooring?", "{asked}");

    let mut answer = json!({
        "question_id": question["question_id"],
        "option_ids": ["north"],
        "request_id": "asking",
    });
    let unread = remote.raw("answer", answer.clone()).await;
    assert_eq!(unread["isError"], true, "{unread}");
    answer["question_hash"] = question["question_hash"].clone();
    let sent = remote.call("answer", answer.clone()).await;
    assert_eq!(sent["session_id"], opened["session_id"]);
    assert_ne!(sent["request_id"], opened["request_id"]);
    let ended = remote
        .call(
            "wait_for_session",
            json!({"session_id": opened["session_id"], "request_id": sent["request_id"]}),
        )
        .await;
    assert_eq!(ended["reply"], "Moored north.");
    assert_eq!(ended["questions"], json!([]));
    assert_eq!(remote.call("answer", answer).await, sent);
    remote.stop().await;
}

#[nuclei::test]
async fn only_the_current_token_reaches_the_tools_on_either_protocol() {
    let backend = backend();
    let remote = Remote::start(&backend).await;
    let list = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"});
    for token in [None, Some("wrong"), Some("")] {
        assert_eq!(remote.post(token, &list).await.status().as_u16(), 401);
    }
    let initialize = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": LEGACY_PROTOCOL_VERSION_2025_11_25,
            "capabilities": {}, "clientInfo": {"name": "claude", "version": "1"},
        },
    });
    let legacy: Value = remote
        .post(Some(&remote.token), &initialize)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        legacy["result"]["protocolVersion"],
        LEGACY_PROTOCOL_VERSION_2025_11_25
    );
    let listed: Value = remote
        .post(Some(&remote.token), &list)
        .await
        .json()
        .await
        .unwrap();
    let read_only: Vec<_> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .inspect(|tool| assert_eq!(tool["annotations"]["destructiveHint"], false))
        .filter(|tool| tool["annotations"]["readOnlyHint"] == true)
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        read_only,
        ["status", "read", "wait_for_session", "session_events"]
    );

    remote.decide(ClientAccessDecision::Approve).await;
    let meta = json!({
        META_PROTOCOL_VERSION_KEY: PROTOCOL_VERSION,
        META_CLIENT_CAPABILITIES_KEY: {},
    });
    let modern: Value = remote
        .http
        .post(&remote.url)
        .header("authorization", format!("Bearer {}", remote.token))
        .header(MCP_PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
        .header(MCP_METHOD_HEADER, "tools/call")
        .header(MCP_NAME_HEADER, "status")
        .json(&json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "status", "arguments": {}, "_meta": meta},
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(modern["result"]["isError"], false, "{modern}");

    let replaced = client::issue_token(&remote.paths).await.unwrap();
    let old = remote.post(Some(&remote.token), &list).await;
    assert_eq!(old.status().as_u16(), 401);
    let new = remote.post(Some(&replaced), &list).await;
    assert_eq!(new.status().as_u16(), 200);
    remote.stop().await;
}
