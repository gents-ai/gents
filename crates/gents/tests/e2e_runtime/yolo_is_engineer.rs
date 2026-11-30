use gents::runtime::agent::DocumentRuntimeOptions;
use gents::test_support::running_runtime::{AgentRuntimeHome, BootedRuntime};
use gents_documents::{BashMode, BashTools, HostTools, Tools};
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamChunk, StreamPlan, StreamResponse,
};
use gents_loop::tool_policy::CommandExecutionMode;
use gents_protocol::request_input::RequestInput;
use gents_session::tool_call::query::result::{load_tool_call_read, render_tool_result};
use gents_store::graphql::escape_graphql_string;
use gents_store::identity::NodeIdentity;
use gents_store::test_support::rows_when;
use gents_tools::plugin::approval::workspace::{self, Mode, WorkspaceKey};
use gents_tools::surface::ToolCeiling;
use serde_json::json;

/// `--yolo` reuses the node's default Agent (The Engineer) itself and disables
/// only approvals and command sandboxing for that run, without creating a
/// second Agent document or mutating persisted `Tools` or workspace settings.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn yolo_run_reuses_engineer_and_bypasses_approvals_and_sandbox_only_for_that_run() {
    let workspace_dir = tempfile::tempdir().unwrap();
    let root = workspace_dir.path().canonicalize().unwrap();
    let approval_dir = tempfile::tempdir().unwrap();
    let approval_home = approval_dir.path().canonicalize().unwrap();

    let yolo_marker = "yolo-engineer-turn";
    let normal_marker = "normal-engineer-turn";
    let bash_args = json!({
        "command": "printf",
        "args": ["yolo-ok"],
        "raw_json": true
    })
    .to_string();

    // List `normal_marker` before `yolo_marker` because both turns share one
    // session: turn 2's history contains turn 1's `yolo_marker`, so matching
    // `normal_marker` first selects turn 2's plan cleanly.
    let backend = ScriptedBackend::start_with_plans(
        "default",
        vec![
            StreamPlan::new(
                normal_marker,
                vec![
                    StreamResponse::streams(
                        normal_marker,
                        vec![StreamChunk::tool_call(
                            "normal-bash",
                            "bash_unrestricted",
                            bash_args.clone(),
                        )],
                    ),
                    StreamResponse::completes(normal_marker, ["normal finished"]),
                ],
            ),
            StreamPlan::new(
                yolo_marker,
                vec![
                    StreamResponse::streams(
                        yolo_marker,
                        vec![StreamChunk::tool_call(
                            "yolo-bash",
                            "bash_unrestricted",
                            bash_args,
                        )],
                    ),
                    StreamResponse::completes(yolo_marker, ["yolo finished"]),
                ],
            ),
        ],
    )
    .unwrap();

    let home = AgentRuntimeHome::start_with_wire_api(
        "yolo-is-engineer",
        None,
        backend.endpoint(),
        1,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
        Some(gents_loop::openai_wire::OpenAiWireApi::Responses),
    )
    .await;
    let engineer_did = home.binding.agent_did.clone();
    let node_did = home.home.node_did().to_owned();
    let configured_mode = if gents_session::workspace::sandbox::workspace_write_sandbox_enforced() {
        CommandExecutionMode::WorkspaceWrite
    } else {
        CommandExecutionMode::Unrestricted
    };
    crate::support::fixtures::configure_agent_tools_as(
        &home.home.user_access,
        &node_did,
        &engineer_did,
        None,
        Tools {
            tools_id: "engineer-tools".into(),
            node_did: node_did.clone(),
            host: Some(HostTools {
                root: Some(root.display().to_string()),
                bash: Some(BashTools {
                    mode: BashMode::Unrestricted,
                    execution_mode: Some(configured_mode),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        },
        Vec::new(),
    )
    .await;

    let key =
        WorkspaceKey::canonical(&node_did, home.home.user.did(), &engineer_did, &root).unwrap();
    workspace::save_mode(&approval_home, &key, 0, Mode::Ask, None).unwrap();

    let runtime = BootedRuntime::boot(
        &home,
        DocumentRuntimeOptions {
            tool_ceiling: ToolCeiling::readwrite(&root),
            plugin_home: Some(approval_home.clone()),
            ..Default::default()
        },
    )
    .await;
    let readiness = runtime.readiness().await.unwrap();
    let entry = readiness
        .agents
        .iter()
        .find(|entry| entry.agent_did == engineer_did)
        .unwrap();
    assert_eq!(
        entry.state,
        gents_protocol::node_readiness::AgentReadinessState::Ready,
        "{entry:?}"
    );

    let yolo_doc = home
        .submit_request_with_input(
            &engineer_did,
            "yolo-req-1",
            "engineer-shared-session",
            yolo_marker,
            RequestInput {
                cwd: Some(root.display().to_string()),
                unrestricted_run: true,
                ..Default::default()
            },
        )
        .await;
    let access = home.agent_access();
    let escaped_yolo = escape_graphql_string(&yolo_doc);
    let yolo_req_query = format!(
        r#"{{ AgentRequest(filter: {{_docID: {{_eq: "{escaped_yolo}"}}}}) {{ lifecycle_state agent_did }} }}"#
    );
    let yolo_done = rows_when(&access, "AgentRequest", &yolo_req_query, |data| {
        data["AgentRequest"][0]["lifecycle_state"] == "completed"
    })
    .await;
    assert_eq!(
        yolo_done["AgentRequest"][0]["agent_did"].as_str(),
        Some(engineer_did.as_str())
    );

    let yolo_call_query = format!(
        r#"{{ AgentToolCall(filter: {{request_doc_id: {{_eq: "{escaped_yolo}"}}}}) {{ _docID tool_name lifecycle_state tool_failure_class }} }}"#
    );
    let yolo_calls = access.execute(&yolo_call_query).await.unwrap();
    let call_doc = yolo_calls["data"]["AgentToolCall"][0]["_docID"]
        .as_str()
        .expect("yolo bash call doc");
    assert_eq!(
        yolo_calls["data"]["AgentToolCall"][0]["lifecycle_state"].as_str(),
        Some("completed"),
        "yolo bash call must complete without approval: {yolo_calls}"
    );
    let read = load_tool_call_read(
        &access,
        call_doc,
        &node_did,
        "engineer-shared-session",
        Some(home.home.user.did()),
    )
    .await
    .unwrap();
    let raw_output = render_tool_result(read.result.as_ref().expect("bash tool result"))
        .expect("rendered bash tool output");
    let parsed: serde_json::Value =
        serde_json::from_str(&raw_output).expect("raw_json bash output");
    assert_eq!(parsed["ok"], json!(true), "{parsed}");
    assert_eq!(parsed["stdout"], json!("yolo-ok"), "{parsed}");
    assert_eq!(
        parsed["execution_mode"],
        json!("unrestricted"),
        "yolo run must lift workspace_write to unrestricted: {parsed}"
    );
    assert_eq!(
        parsed["sandbox"],
        json!("unsandboxed_unrestricted"),
        "yolo run must bypass command sandboxing: {parsed}"
    );

    let agents_query = format!(
        r#"{{ Agent(filter: {{node_did: {{_eq: "{}"}}}}) {{ agent_did display_name }} }}"#,
        escape_graphql_string(&node_did)
    );
    let agents = home.home.user_access.execute(&agents_query).await.unwrap();
    let agent_rows = agents["data"]["Agent"].as_array().unwrap();
    assert_eq!(
        agent_rows.len(),
        1,
        "yolo must not create a second Agent document: {agents}"
    );
    assert_eq!(
        agent_rows[0]["agent_did"].as_str(),
        Some(engineer_did.as_str())
    );

    let persisted_tools = home
        .home
        .user_access
        .transact_readonly("test.yolo.persisted_tools", |txn| {
            let (node_did, engineer_did) = (&node_did, &engineer_did);
            Box::pin(async move {
                gents_documents::load_agent_tools_in_txn(txn, node_did, engineer_did).await
            })
        })
        .await
        .unwrap()
        .expect("engineer tools");
    assert_eq!(
        persisted_tools
            .host
            .as_ref()
            .and_then(|host| host.bash.as_ref())
            .and_then(|bash| bash.execution_mode),
        Some(configured_mode),
        "yolo must not mutate the Engineer's persisted Tools document"
    );
    let persisted_pref = workspace::resolve(&approval_home, &key, None)
        .unwrap()
        .expect("saved workspace preference remains");
    assert_eq!(persisted_pref.selection.mode, Mode::Ask);

    // A subsequent normal request on the same Engineer and session is still
    // governed by Mode::Ask: an operator denying the approval question blocks
    // the command.
    let deny_operator = gents_tools::plugin::approval::testing::Operator::answer(
        &approval_home,
        gents_tools::plugin::approval::Answer::Deny,
    )
    .await
    .unwrap();
    let normal_doc = home
        .submit_request_with_input(
            &engineer_did,
            "normal-req-1",
            "engineer-shared-session",
            normal_marker,
            RequestInput {
                cwd: Some(root.display().to_string()),
                unrestricted_run: false,
                ..Default::default()
            },
        )
        .await;
    deny_operator
        .await
        .expect("normal Engineer run must prompt the Mode::Ask approval gate");
    let escaped_normal = escape_graphql_string(&normal_doc);
    let normal_req_query = format!(
        r#"{{ AgentRequest(filter: {{_docID: {{_eq: "{escaped_normal}"}}}}) {{ lifecycle_state }} }}"#
    );
    let _ = rows_when(&access, "AgentRequest", &normal_req_query, |data| {
        data["AgentRequest"][0]["lifecycle_state"] == "completed"
    })
    .await;
    let normal_call_query = format!(
        r#"{{ AgentToolCall(filter: {{request_doc_id: {{_eq: "{escaped_normal}"}}}}) {{ _docID tool_name lifecycle_state tool_failure_class }} }}"#
    );
    let normal_calls = access.execute(&normal_call_query).await.unwrap();
    let normal_call_doc = normal_calls["data"]["AgentToolCall"][0]["_docID"]
        .as_str()
        .expect("normal bash call doc");
    let normal_read = load_tool_call_read(
        &access,
        normal_call_doc,
        &node_did,
        "engineer-shared-session",
        Some(home.home.user.did()),
    )
    .await
    .unwrap();
    let normal_text = normal_read
        .result
        .as_ref()
        .and_then(|msg| render_tool_result(msg).ok())
        .unwrap_or_default();
    assert!(
        normal_calls["data"]["AgentToolCall"][0]["lifecycle_state"] != "completed"
            || !normal_text.contains("\"stdout\":\"yolo-ok\""),
        "normal Engineer run must remain governed by Mode::Ask: calls={normal_calls}, output={normal_text}"
    );

    runtime.shutdown().await.unwrap();
}
