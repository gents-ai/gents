use gents::runtime::agent::DocumentRuntimeOptions;
use gents::test_support::running_runtime::{AgentRuntimeHome, BootedRuntime};
use gents_documents::{HostTools, Tools};
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamChunk, StreamPlan, StreamResponse,
};
use gents_observe::observe::run_timeline_fetch::load_accepted_tool_calls;
use gents_protocol::request_input::RequestInput;
use gents_session::plugin_approval::watch::{watch_queue, PromptSubscriptions, HEARTBEAT_INTERVAL};
use gents_session::plugin_approval::workspace::{self, Mode, WorkspaceKey};
use gents_session::plugin_approval::{self as approval, Answer};
use gents_store::graphql::escape_graphql_string;
use gents_store::identity::NodeIdentity;
use gents_store::test_support::{rows_when, STALL_CEILING};
use gents_tools::native::preview_file_mutation;
use gents_tools::surface::ToolCeiling;
use serde_json::json;

const SESSION: &str = "approval-names-its-call";

/// A queued file change names the document of the call that waits on it, whose
/// recorded arguments give the diff an answer allows, and allowing it once
/// makes exactly that change.
#[nuclei::test(threads = 2)]
async fn a_queued_edit_names_its_call_and_shows_the_change_it_makes() {
    let workspace_dir = tempfile::tempdir().unwrap();
    let root = workspace_dir.path().canonicalize().unwrap();
    std::fs::write(root.join("notes.txt"), "one\ntwo\n").unwrap();
    let approval_dir = tempfile::tempdir().unwrap();
    let approval_home = approval_dir.path().canonicalize().unwrap();
    let marker = "edit-the-notes";
    let arguments = json!({
        "path": "notes.txt",
        "edits": [{"old_text": "two", "new_text": "2"}],
    });
    let backend = ScriptedBackend::start_with_plans(
        "default",
        vec![StreamPlan::new(
            marker,
            vec![
                StreamResponse::streams(
                    marker,
                    vec![StreamChunk::tool_call(
                        "edit-1",
                        "edit",
                        arguments.to_string(),
                    )],
                ),
                StreamResponse::completes(marker, ["edited"]),
            ],
        )],
    )
    .unwrap();
    let home = AgentRuntimeHome::start_with_wire_api(
        SESSION,
        None,
        backend.endpoint(),
        1,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
        Some(gents_loop::openai_wire::OpenAiWireApi::Responses),
    )
    .await;
    let agent_did = home.binding.agent_did.clone();
    let node_did = home.home.node_did().to_owned();
    crate::support::fixtures::configure_agent_tools_as(
        &home.home.user_access,
        &node_did,
        &agent_did,
        None,
        Tools {
            tools_id: "editing-tools".into(),
            node_did: node_did.clone(),
            host: Some(HostTools {
                root: Some(root.display().to_string()),
                files: Some(gents_documents::FileTools {
                    mode: gents_documents::FileToolMode::ReadWrite,
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        },
        Vec::new(),
    )
    .await;
    let user = home.home.user.did();
    let key = WorkspaceKey::canonical(&node_did, user, &agent_did, &root).unwrap();
    workspace::save_mode(&approval_home, &key, 0, Mode::Ask, None).unwrap();

    let (told, mut waiting) = nuclei::sync::watch::channel(Vec::new());
    let mut listening = PromptSubscriptions::default();
    let activity = listening.changes();
    listening.subscribe("test", "test".to_owned());
    approval::mark_listening(&approval_home).unwrap();
    let read = approval_home.clone();
    let _watch = nuclei::spawn(watch_queue(
        approval_home.clone(),
        HEARTBEAT_INTERVAL,
        activity,
        move |_| {
            let _ = told.send(approval::pending_requests(&read).unwrap());
        },
    ));

    let runtime = BootedRuntime::boot(
        &home,
        DocumentRuntimeOptions {
            tool_ceiling: ToolCeiling::readwrite(&root),
            plugin_home: Some(approval_home.clone()),
            ..Default::default()
        },
    )
    .await;
    runtime.readiness().await.unwrap();
    let request_doc = home
        .submit_request_with_input(
            &agent_did,
            "approval-req-1",
            SESSION,
            marker,
            RequestInput {
                cwd: Some(root.display().to_string()),
                ..Default::default()
            },
        )
        .await;
    let asked = nuclei::time::timeout(STALL_CEILING, waiting.wait_for(|asked| !asked.is_empty()))
        .await
        .expect("the edit asks for approval")
        .unwrap()[0]
        .clone();

    let access = home.agent_access();
    let request_doc = escape_graphql_string(&request_doc);
    let calls = access
        .execute(&format!(
            r#"{{ AgentToolCall(filter: {{request_doc_id: {{_eq: "{request_doc}"}}}}) {{ _docID }} }}"#
        ))
        .await
        .unwrap();
    let call = calls["data"]["AgentToolCall"][0]["_docID"].as_str();
    assert!(call.is_some(), "{calls}");
    assert_eq!(asked.tool_call_doc_id.as_deref(), call);
    assert_eq!(asked.session_id.as_deref(), Some(SESSION));
    assert_eq!(asked.answers(), [Answer::Once, Answer::Deny]);

    let recorded = load_accepted_tool_calls(
        &access,
        &node_did,
        SESSION,
        Some(user),
        &[call.unwrap().to_owned()],
    )
    .await
    .unwrap();
    let action = &asked.binding().expect("a bound edit").action;
    let diff = preview_file_mutation(action, &recorded[0].args).unwrap();
    assert_eq!(
        diff,
        "@@ line 1\n     1 | one\n-    2 | two\n+    2 | 2\n     3 |"
    );
    let untouched = std::fs::read_to_string(root.join("notes.txt")).unwrap();
    assert_eq!(untouched, "one\ntwo\n");

    approval::decide(&approval_home, &asked.id, Answer::Once).unwrap();
    let ended = format!(
        r#"{{ AgentRequest(filter: {{_docID: {{_eq: "{request_doc}"}}}}) {{ lifecycle_state }} }}"#
    );
    rows_when(&access, "AgentRequest", &ended, |data| {
        data["AgentRequest"][0]["lifecycle_state"] == "completed"
    })
    .await;
    let edited = std::fs::read_to_string(root.join("notes.txt")).unwrap();
    assert_eq!(edited, "one\n2\n");
    runtime.shutdown().await.unwrap();
}
