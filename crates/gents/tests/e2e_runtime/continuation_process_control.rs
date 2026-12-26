//! A session's processes stay under the control of every later request of that
//! session, whichever actor signed it, and of no other session's.

use gents::test_support::running_runtime::AgentRuntimeHome;
use gents_inference::test_support::scripted_backend::{ScriptedBackend, StreamResponse};
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;
use gents_store::identity::NodeIdentity;
use gents_store::test_support::rows_when;
use gents_toolcalls::test_support::held_process::HeldProcess;
use serde_json::{json, Value};

use super::background_wake_eligibility::{
    boot_bg_runtime, boot_bg_runtime_with_targets, spawn_bash_chunk,
};

const WAKE: &str = "Review the background execution results above";

fn process(call_id: &str, argv: Value) -> StreamResponse {
    StreamResponse::tool_call(call_id, "process", json!({ "argv": argv }).to_string())
}

/// What tool call `call_id` answered, once `body` carries it.
fn answered(body: &Value, call_id: &str) -> Option<Value> {
    let item = body["input"]
        .as_array()?
        .iter()
        .find(|item| item["type"] == "function_call_output" && item["call_id"] == call_id)?;
    let text = item["output"].as_str().map_or_else(
        || item["output"][0]["text"].as_str().unwrap().to_owned(),
        str::to_owned,
    );
    Some(serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

fn handle(body: &Value, spawn_call_id: &str) -> Value {
    answered(body, spawn_call_id).unwrap()["tool_call_id"].clone()
}

/// The first of `calls` that `body` has no answer to, then a reply.
fn next_call(
    body: &Value,
    calls: impl IntoIterator<Item = (&'static str, Value)>,
) -> StreamResponse {
    calls
        .into_iter()
        .find(|(call_id, _)| answered(body, call_id).is_none())
        .map_or_else(
            || StreamResponse::text("done"),
            |(call_id, argv)| process(call_id, argv),
        )
}

fn observed(backend: &ScriptedBackend, call_id: &str) -> Value {
    backend
        .observed_completion_bodies()
        .iter()
        .find_map(|body| answered(body, call_id))
        .unwrap_or_else(|| panic!("no provider input carried the answer to {call_id}"))
}

async fn home(name: &str, backend: &ScriptedBackend) -> AgentRuntimeHome {
    AgentRuntimeHome::start_with_wire_api(
        name,
        None,
        backend.endpoint(),
        2,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
        Some(gents_loop::openai_wire::OpenAiWireApi::Responses),
    )
    .await
}

/// The first request matching `filter` to end, which must have completed.
async fn completed(access: &ConfigAccess, filter: &str) -> Value {
    let query = format!(
        "{{ AgentRequest(filter: {{ purpose: {{ _eq: \"normal\" }}, {filter} }}) {{ request_id session_id execution_origin admission_kind requester_did lifecycle_state failure_reason }} }}"
    );
    let ended = |data: &Value| {
        data["AgentRequest"]
            .as_array()?
            .iter()
            .find(|row| {
                matches!(
                    row["lifecycle_state"].as_str(),
                    Some("completed" | "failed" | "interrupted" | "dead" | "superseded")
                )
            })
            .cloned()
    };
    let rows = rows_when(access, "AgentRequest", &query, |data| ended(data).is_some()).await;
    let request = ended(&rows).unwrap();
    assert_eq!(request["lifecycle_state"], "completed", "{rows}");
    request
}

async fn process_state(access: &ConfigAccess, handle: &str, state: &str) {
    let query = format!(
        r#"{{ AgentToolCall(filter: {{ tool_call_id: {{ _eq: "{}" }} }}) {{ lifecycle_state }} }}"#,
        escape_graphql_string(handle)
    );
    rows_when(access, "AgentToolCall", &query, |data| {
        data["AgentToolCall"][0]["lifecycle_state"] == state
    })
    .await;
}

/// A User's request leaves two processes running. The wake that one's end
/// causes is signed by the runtime, and reads it, waits on it and cancels the
/// other; the User's next request still manages both. Another session of the
/// same User and Agent can do none of it.
#[nuclei::test(threads = 2)]
async fn a_wake_controls_the_processes_its_users_request_started() {
    const START: &str = "start-two-processes";
    const FOREIGN: &str = "control-another-sessions-process";
    const NEXT: &str = "look-again";
    let root = tempfile::tempdir().unwrap();
    let mut held = Vec::new();
    for name in ["ends", "runs"] {
        let directory = root.path().join(name);
        std::fs::create_dir(&directory).unwrap();
        held.push(HeldProcess::new(&directory).await);
    }
    let spawns = vec![
        spawn_bash_chunk("spawn-ends", &held[0]),
        spawn_bash_chunk("spawn-runs", &held[1]),
    ];
    let backend = ScriptedBackend::builder("default")
        .respond(move |body| {
            let text = body.to_string();
            Some(if let Some((_, rest)) = text.split_once(FOREIGN) {
                let runs = rest.split_whitespace().next()?;
                let runs = runs.split(['"', '\\']).next()?;
                next_call(
                    body,
                    [
                        ("foreign-read", json!(["read", runs])),
                        ("foreign-wait", json!(["wait", runs])),
                        ("foreign-cancel", json!(["cancel", runs])),
                    ],
                )
            } else if text.contains(NEXT) {
                next_call(
                    body,
                    [
                        ("next-ends", json!(["wait", handle(body, "spawn-ends")])),
                        ("next-runs", json!(["wait", handle(body, "spawn-runs")])),
                    ],
                )
            } else if text.contains(WAKE) {
                next_call(
                    body,
                    [
                        ("wake-read", json!(["read", handle(body, "spawn-ends")])),
                        ("wake-wait", json!(["wait", handle(body, "spawn-ends")])),
                        ("wake-cancel", json!(["cancel", handle(body, "spawn-runs")])),
                    ],
                )
            } else if text.contains(START) {
                if answered(body, "spawn-runs").is_some() {
                    StreamResponse::text("both started")
                } else {
                    StreamResponse::streams(START, spawns.clone())
                }
            } else {
                return None;
            })
        })
        .start()
        .unwrap();
    let home = home("continuation-process-control", &backend).await;
    let runtime = boot_bg_runtime(&home, root.path()).await;
    let access = &home.home.user_access;
    let agent = &home.binding.agent_did;

    home.submit_request(agent, "start", "owning-session", START)
        .await;
    completed(access, r#"request_id: { _eq: "start" }"#).await;
    let ends = observed(&backend, "spawn-ends")["tool_call_id"].clone();
    let runs = observed(&backend, "spawn-runs")["tool_call_id"].clone();
    let runs = runs.as_str().unwrap();

    home.submit_request(
        agent,
        "foreign",
        "other-session",
        &format!("{FOREIGN} {runs}"),
    )
    .await;
    completed(access, r#"request_id: { _eq: "foreign" }"#).await;
    for call in ["foreign-read", "foreign-wait", "foreign-cancel"] {
        let refused = observed(&backend, call);
        assert_eq!(refused["ok"], false, "{call}: {refused}");
        assert!(refused.to_string().contains(runs), "{call}: {refused}");
    }
    process_state(access, runs, "running").await;

    held[0].release_line().await;
    let wake = completed(
        access,
        r#"session_id: { _eq: "owning-session" }, execution_origin: { _eq: "scheduled" }"#,
    )
    .await;
    assert_eq!(wake["requester_did"], home.home.user.did(), "{wake}");
    assert_ne!(wake["admission_kind"], "client", "{wake}");
    let read = observed(&backend, "wake-read");
    assert!(read.to_string().contains("settled"), "{read}");
    let waited = observed(&backend, "wake-wait");
    assert_eq!(waited["status"], "completed", "{waited}");
    assert_eq!(waited["tool_call_id"], ends, "{waited}");
    process_state(access, runs, "cancelled").await;

    home.submit_request(agent, "next", "owning-session", NEXT)
        .await;
    completed(access, r#"request_id: { _eq: "next" }"#).await;
    assert_eq!(observed(&backend, "next-ends")["status"], "completed");
    assert_eq!(observed(&backend, "next-runs")["status"], "cancelled");

    runtime.shutdown().await.unwrap();
    backend.shutdown().await;
}

/// The messages an Agent sends to a session it started carry that Agent as
/// their requester, as the session's first request did, so a later one manages
/// the process the first one started.
#[nuclei::test(threads = 2)]
async fn a_message_from_the_starting_session_controls_the_sessions_process() {
    const PARENT: &str = "delegate-and-follow-up";
    const CHILD: &str = "start-one-process";
    const MESSAGE: &str = "stop-what-you-started";
    const TARGET: &str = "itself";
    let root = tempfile::tempdir().unwrap();
    let held = HeldProcess::new(root.path()).await;
    let spawn = spawn_bash_chunk("child-spawn", &held);
    let agent_call = |call_id: &str, argv: Value, options: Value| {
        StreamResponse::tool_call(
            call_id,
            gents_protocol::tool_names::AGENT_TOOL_NAME,
            json!({ "argv": argv, "options": options }).to_string(),
        )
    };
    let backend = ScriptedBackend::builder("default")
        .respond(move |body| {
            let text = body.to_string();
            Some(if text.contains(PARENT) {
                match (answered(body, "new"), answered(body, "message")) {
                    (None, _) => {
                        agent_call("new", json!(["new", TARGET]), json!({"prompt": CHILD}))
                    }
                    (Some(new), None) => agent_call(
                        "message",
                        json!(["message", new["session_id"]]),
                        json!({"message": MESSAGE}),
                    ),
                    _ => StreamResponse::text("delegated"),
                }
            } else if text.contains(MESSAGE) {
                next_call(
                    body,
                    [
                        ("message-read", json!(["read", handle(body, "child-spawn")])),
                        (
                            "message-cancel",
                            json!(["cancel", handle(body, "child-spawn")]),
                        ),
                    ],
                )
            } else if text.contains(CHILD) {
                if answered(body, "child-spawn").is_some() {
                    StreamResponse::text("started")
                } else {
                    StreamResponse::streams(CHILD, vec![spawn.clone()])
                }
            } else {
                return None;
            })
        })
        .start()
        .unwrap();
    let home = home("message-process-control", &backend).await;
    let agent = home.binding.agent_did.clone();
    let node = home.home.node_did().to_owned();
    let runtime = boot_bg_runtime_with_targets(
        &home,
        root.path(),
        vec![crate::support::fixtures::agent_target(
            &node, TARGET, &node, &agent,
        )],
    )
    .await;
    let access = &home.home.user_access;

    home.submit_request(&agent, "parent", "parent-session", PARENT)
        .await;
    completed(access, r#"request_id: { _eq: "parent" }"#).await;
    let message = observed(&backend, "message");
    let request_id = message["request_id"].as_str().unwrap();
    let request = completed(
        access,
        &format!(
            r#"request_id: {{ _eq: "{}" }}"#,
            escape_graphql_string(request_id)
        ),
    )
    .await;
    assert_eq!(request["requester_did"], agent.as_str(), "{request}");
    assert_ne!(request["session_id"], "parent-session");
    let read = observed(&backend, "message-read");
    assert_ne!(read["ok"], false, "{read}");
    let spawned = observed(&backend, "child-spawn")["tool_call_id"].clone();
    process_state(access, spawned.as_str().unwrap(), "cancelled").await;

    runtime.shutdown().await.unwrap();
    backend.shutdown().await;
}
