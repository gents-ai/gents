use std::collections::BTreeMap;

use gents::test_support::running_runtime::{AgentRuntimeHome, BootedRuntime};
use gents::DocumentRuntimeOptions;
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamPlan, StreamResponse, StreamScript,
};
use gents_loop::tool::{ToolCallEnvelope, ToolDyn};
use gents_loop::tool_call_lifecycle::runtime::{
    CurrentToolRuntimeContext, ToolRequestIdentity, ToolScopeEntry,
};
use gents_protocol::node_readiness::{AgentReadinessState, NodeReadinessProcessState};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::support::interrupt::wait_for_request_terminal_state;

const MODEL: &str = "default";
const FIRST_SESSION: &str = "session-memory-recall-first";
const SECOND_SESSION: &str = "session-memory-recall-second";
const ROOT_CAUSE: &str = "the startup read races the migration";

fn runtime_for(agent_did: &str, request_id: &str) -> CurrentToolRuntimeContext {
    let entry = ToolScopeEntry {
        identity: Some(ToolRequestIdentity::new(
            None,
            None,
            Some(agent_did.to_owned()),
            Some(request_id.to_owned()),
        )),
        deadline_at: None,
        cancellation_token: CancellationToken::new(),
        workspace_cwd: None,
        live_output: None,
        session_id: Some(FIRST_SESSION.to_owned()),
        correlation: Some("memory-recall-runtime-call".to_owned()),
        source_fields: BTreeMap::new(),
        background: false,
    };
    CurrentToolRuntimeContext::entered(None, entry)
}

async fn call(tool: &dyn ToolDyn, args: Value, runtime: CurrentToolRuntimeContext) -> Value {
    let envelope = ToolCallEnvelope::new(Some(runtime));
    let text = tool
        .call(args.to_string(), &envelope)
        .await
        .expect("the memory tool succeeds");
    serde_json::from_str(&text).expect("the memory tool returns JSON")
}

async fn set_memory_tool(home: &AgentRuntimeHome, agent_did: &str, enabled: bool) {
    let node_did = home.home.node_did().to_owned();
    let agent_did = agent_did.to_owned();
    home.home
        .user_access
        .transact_write("test.set_memory_tool", move |txn| {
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
                    .enable_memory_tool = Some(enabled);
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
        .expect("updating memory setting on the agent succeeds");
}

#[tokio::test]
async fn memory_disabled_agent_does_not_inject_or_expose_memory() {
    let backend = ScriptedBackend::start(
        MODEL,
        vec![
            StreamScript::completes("memory-disabled-first", ["noted"]),
            StreamScript::completes("memory-disabled-second", ["again"]),
        ],
    )
    .expect("mock backend");
    let home = AgentRuntimeHome::start(
        "memory-disabled-explicit",
        None,
        backend.endpoint(),
        2,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
    )
    .await;
    let agent_did = home.agent.did().to_owned();
    set_memory_tool(&home, &agent_did, false).await;
    let runtime = BootedRuntime::boot(&home, DocumentRuntimeOptions::default()).await;
    runtime
        .readiness_when("the fixture agent holds a ready executor", |snapshot| {
            snapshot.process_state == NodeReadinessProcessState::Ready
                && snapshot.agents.iter().any(|entry| {
                    entry.agent_did == agent_did && entry.state == AgentReadinessState::Ready
                })
        })
        .await;

    let first = home
        .submit_request(
            &agent_did,
            "request-memory-disabled-first",
            FIRST_SESSION,
            "memory-disabled-first",
        )
        .await;
    assert_eq!(
        wait_for_request_terminal_state(&home.home.user_access, &first).await,
        RequestLifecycleState::Completed
    );

    // Even if memory rows exist in the store, an agent with memory disabled
    // must not inject memory/experience or expose the memory tool.
    let tool = gents_tools::memory::build_memory_tool(
        home.home.node.clone(),
        home.home.node_did().to_owned(),
        agent_did.clone(),
        home.agent.as_ref(),
    )
    .await
    .expect("build the memory tool");
    let context = runtime_for(&agent_did, "request-memory-disabled-first");
    let problem = call(
        tool.as_ref(),
        json!({"action": "problem", "name": ROOT_CAUSE}),
        context.clone(),
    )
    .await;
    let problem_key = problem["problem_key"]
        .as_str()
        .expect("problem key")
        .to_owned();
    call(
        tool.as_ref(),
        json!({
            "action": "attempt",
            "problem_key": problem_key,
            "what": "wait for the migration before the first read",
            "predicted": ["the failure is gone"]
        }),
        context,
    )
    .await;

    let second = home
        .submit_request(
            &agent_did,
            "request-memory-disabled-second",
            SECOND_SESSION,
            &format!("{ROOT_CAUSE} memory-disabled-second"),
        )
        .await;
    assert_eq!(
        wait_for_request_terminal_state(&home.home.user_access, &second).await,
        RequestLifecycleState::Completed
    );
    backend.wait_for_request("memory-disabled-second").await;

    for body in backend.observed_turn_completion_bodies() {
        let serialized = serde_json::to_string(&body).expect("the body serializes");
        assert!(
            !serialized.contains("<experience>") && !serialized.contains("<memory>"),
            "memory-disabled agent must not inject memory or experience: {serialized}"
        );
        let tool_names: Vec<&str> = body
            .get("tools")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|tool| {
                tool.pointer("/function/name")
                    .or_else(|| tool.get("name"))
                    .and_then(Value::as_str)
            })
            .collect();
        assert!(
            !tool_names.contains(&gents_protocol::tool_names::MEMORY_TOOL_NAME),
            "memory-disabled agent must not expose memory tool: {tool_names:?}"
        );
    }

    runtime.shutdown().await.expect("the runtime shuts down");
}

#[tokio::test]
async fn memory_is_explicit_tool_pull_and_not_auto_injected() {
    let backend = ScriptedBackend::start_with_plans(
        MODEL,
        vec![
            StreamPlan::new(
                "memory-recall-first",
                vec![StreamResponse::completes("memory-recall-first", ["noted"])],
            ),
            StreamPlan::new(
                "memory-recall-second",
                vec![
                    StreamResponse::tool_call(
                        "call-memory-problems",
                        gents_protocol::tool_names::MEMORY_TOOL_NAME,
                        r#"{"action":"problems"}"#,
                    ),
                    StreamResponse::text("recalled"),
                ],
            ),
        ],
    )
    .expect("mock backend");
    let home = AgentRuntimeHome::start(
        "memory-recall-runtime",
        None,
        backend.endpoint(),
        2,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
    )
    .await;
    let agent_did = home.agent.did().to_owned();
    let runtime = BootedRuntime::boot(&home, DocumentRuntimeOptions::default()).await;
    runtime
        .readiness_when("the fixture agent holds a ready executor", |snapshot| {
            snapshot.process_state == NodeReadinessProcessState::Ready
                && snapshot.agents.iter().any(|entry| {
                    entry.agent_did == agent_did && entry.state == AgentReadinessState::Ready
                })
        })
        .await;

    let first = home
        .submit_request(
            &agent_did,
            "request-memory-recall-first",
            FIRST_SESSION,
            "memory-recall-first",
        )
        .await;
    assert_eq!(
        wait_for_request_terminal_state(&home.home.user_access, &first).await,
        RequestLifecycleState::Completed
    );

    let tool = gents_tools::memory::build_memory_tool(
        home.home.node.clone(),
        home.home.node_did().to_owned(),
        agent_did.clone(),
        home.agent.as_ref(),
    )
    .await
    .expect("build the memory tool");
    let context = runtime_for(&agent_did, "request-memory-recall-first");
    let problem = call(
        tool.as_ref(),
        json!({"action": "problem", "name": ROOT_CAUSE}),
        context.clone(),
    )
    .await;
    let problem_key = problem["problem_key"]
        .as_str()
        .expect("problem key")
        .to_owned();
    call(
        tool.as_ref(),
        json!({
            "action": "attempt",
            "problem_key": problem_key,
            "what": "wait for the migration before the first read",
            "predicted": ["the failure is gone"]
        }),
        context,
    )
    .await;

    let second = home
        .submit_request(
            &agent_did,
            "request-memory-recall-second",
            SECOND_SESSION,
            &format!("{ROOT_CAUSE} memory-recall-second"),
        )
        .await;
    assert_eq!(
        wait_for_request_terminal_state(&home.home.user_access, &second).await,
        RequestLifecycleState::Completed
    );
    backend.wait_for_request("memory-recall-second").await;

    let observed = backend.observed_turn_completion_bodies();
    let second_turn_bodies: Vec<&Value> = observed
        .iter()
        .filter(|body| {
            serde_json::to_string(body)
                .expect("the body serializes")
                .contains("memory-recall-second")
        })
        .collect();
    assert!(
        second_turn_bodies.len() >= 2,
        "second turn should dispatch the memory tool call and return its result to the provider, saw {} call(s)",
        second_turn_bodies.len()
    );
    let initial_second = serde_json::to_string(second_turn_bodies[0]).expect("serializes");
    assert!(
        !initial_second.contains("<experience>") && !initial_second.contains("<memory>"),
        "memory is pull-only via the memory tool, not auto-injected: {initial_second}"
    );
    let advertised_tools: Vec<&str> = second_turn_bodies[0]
        .get("tools")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|tool| {
            tool.pointer("/function/name")
                .or_else(|| tool.get("name"))
                .and_then(Value::as_str)
        })
        .collect();
    assert!(
        advertised_tools.contains(&gents_protocol::tool_names::MEMORY_TOOL_NAME),
        "memory-enabled agent must advertise the memory tool: {advertised_tools:?}"
    );
    let follow_up_second = serde_json::to_string(second_turn_bodies[1]).expect("serializes");
    assert!(
        follow_up_second.contains(&problem_key),
        "runtime memory tool dispatch must return the recorded problem key to the model: {follow_up_second}"
    );
    let first_body = observed
        .iter()
        .map(|body| serde_json::to_string(body).expect("the body serializes"))
        .find(|body| body.contains("memory-recall-first"))
        .expect("the first turn reached the provider");
    assert!(
        !first_body.contains("<experience>") && !first_body.contains("<memory>"),
        "the first turn must not auto-inject memory or experience: {first_body}"
    );

    runtime.shutdown().await.expect("the runtime shuts down");
}
