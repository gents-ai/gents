//! The adapter over HTTP, as a remote assistant reaches it, on a booted
//! runtime.

use std::sync::Arc;

use gents::client_test_support::ServedRuntimeHome;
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
                        "ask",
                        json!({"title": "Pick a mooring", "question": question}).to_string(),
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
        runtime
            .apply_as_user(
                "test.mcp_adapter.default_agent",
                vec![(
                    Collection::DefaultAgentSelection,
                    json!({
                        "node_did": node_did, "default_agent_did": lead.agent_did,
                    }),
                )],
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
    let texts = |page: &Value| -> Vec<String> {
        page["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|message| message["text"].as_str().unwrap().to_owned())
            .filter(|text| !text.starts_with("<context>"))
            .collect()
    };
    let read = remote
        .call("read_history", json!({"session_id": session}))
        .await;
    assert_eq!(
        texts(&read),
        [OPENING, "Twelve boats.", FOLLOW_UP, "The Aurora."]
    );
    let newest = remote
        .call(
            "read_history",
            json!({"session_id": session, "tail": true, "limit": 1}),
        )
        .await;
    assert_eq!(texts(&newest), ["The Aurora."]);
    let older = remote
        .call(
            "read_history",
            json!({
                "session_id": session, "tail": true, "limit": 1,
                "to_sequence": newest["older_to_sequence"],
            }),
        )
        .await;
    assert_eq!(texts(&older), [FOLLOW_UP]);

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
        ("read_history", json!({"session_id": session})),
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
async fn a_history_read_across_a_running_turn_has_no_gap_or_repeat() {
    async fn read(remote: &Remote, selection: Value) -> (Vec<(u64, String)>, Value) {
        let mut selection = selection;
        let mut seen = Vec::new();
        let mut first_cursor = Value::Null;
        loop {
            let page = remote.call("read_history", selection.clone()).await;
            for message in page["messages"].as_array().unwrap() {
                seen.push((
                    message["sequence"].as_u64().unwrap(),
                    message["text"].as_str().unwrap().to_owned(),
                ));
            }
            if first_cursor.is_null() {
                first_cursor = page["next_cursor"].clone();
            }
            if page["next_cursor"].is_null() {
                return (seen, first_cursor);
            }
            selection["cursor"] = page["next_cursor"].clone();
        }
    }

    let backend = backend();
    let turn = backend.hold(LONG);
    let remote = Remote::start(&backend).await;
    remote.decide(ClientAccessDecision::Approve).await;
    let opened = remote
        .call(
            "spawn",
            json!({"message": OPENING, "request_id": "opening"}),
        )
        .await;
    let session = &opened["session_id"];
    remote
        .call(
            "wait_for_session",
            json!({"session_id": session, "request_id": "opening"}),
        )
        .await;
    remote
        .call(
            "send",
            json!({"session_id": session, "message": LONG, "request_id": "long"}),
        )
        .await;
    turn.entered().await;

    let (mut followed, cursor) = read(&remote, json!({"session_id": session, "limit": 1})).await;
    let first = followed[0].clone();
    let said = |seen: &[(u64, String)], text: &str| seen.iter().any(|(_, said)| said == text);
    assert!(said(&followed, LONG), "{followed:?}");
    assert!(!said(&followed, "Surveyed."), "{followed:?}");
    assert!(cursor.is_string());

    turn.release();
    let ended = remote
        .call(
            "wait_for_session",
            json!({"session_id": session, "request_id": "long"}),
        )
        .await;
    assert_eq!(ended["reply"], "Surveyed.");

    let after = followed.last().unwrap().0 + 1;
    let (rest, _) = read(
        &remote,
        json!({"session_id": session, "limit": 1, "from_sequence": after}),
    )
    .await;
    followed.extend(rest);
    let (whole, _) = read(&remote, json!({"session_id": session})).await;
    assert!(said(&whole, "Surveyed."), "{whole:?}");
    assert!(whole.windows(2).all(|pair| pair[0].0 < pair[1].0));
    assert_eq!(followed, whole);

    let (mut resumed, _) = read(
        &remote,
        json!({"session_id": session, "limit": 1, "cursor": cursor}),
    )
    .await;
    resumed.insert(0, first);
    assert_eq!(resumed, whole);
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
    assert_eq!(question["title"], "Pick a mooring", "{asked}");
    assert_eq!(question["session_id"], opened["session_id"], "{asked}");
    let listed = remote.call("status", json!({})).await;
    assert_eq!(listed["questions"], json!([question]), "{listed}");
    let history = remote
        .call(
            "read_history",
            json!({"session_id": opened["session_id"], "limit": 50}),
        )
        .await;
    let returned: Vec<_> = history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| !message["tool_results"].is_null())
        .map(|message| (&message["text"], &message["tool_results"]))
        .collect();
    assert_eq!(
        returned,
        [(
            &json!(""),
            &json!([{"call_id": "ask-1", "tool": "ask", "status": "completed"}])
        )],
        "{history}"
    );

    let mut answer = json!({
        "question_id": question["question_id"],
        "option_ids": ["north"],
        "request_id": "asking",
    });
    for unread in [json!(null), json!("another-hash")] {
        answer["question_hash"] = unread;
        let refused = remote.raw("answer", answer.clone()).await;
        assert_eq!(refused["isError"], true, "{refused}");
    }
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
    assert_eq!(remote.call("answer", answer.clone()).await, sent);
    let mut bad_hash = answer.clone();
    bad_hash["question_hash"] = json!("wrong-hash");
    assert_eq!(
        remote.raw("answer", bad_hash).await["isError"],
        true,
        "retry with mismatched question_hash must be refused instead of recovering"
    );
    let mut bad_option = answer;
    bad_option["option_ids"] = json!(["nonexistent"]);
    assert_eq!(
        remote.raw("answer", bad_option).await["isError"],
        true,
        "retry with malformed response must be refused instead of recovering"
    );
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
        [
            "status",
            "read_history",
            "wait_for_session",
            "session_events"
        ]
    );
    let answer_tool = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "answer")
        .expect("answer tool schema");
    assert_eq!(
        answer_tool["inputSchema"]["required"],
        json!(["question_id", "question_hash"])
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
