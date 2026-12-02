use std::sync::Arc;

use gents::{DocumentRuntimeOptions, Gents};
use gents_documents::FileToolMode;
use gents_documents::{FileTools, HostTools, Tools};
use gents_tools::surface::ToolCeiling;

use crate::support::builder_runtime::submit_request;
use crate::support::fixtures::configure_agent_tools_as;
use crate::support::interrupt::{wait_for_runtime_ready, BootedAgent};
use crate::support::live_inference::{bind_target, live_target, wait_for_request_terminal};
use crate::support::snapshots::fetch_tool_call_payloads_for_request_as;
use crate::support::trial_store;

const EXPECTED: &str = "{\r\n  \"max_turns\": 250,  \r\n  \"model_name\": \"fixture-model\",\r\n  \"stream\": true\r\n}\r\n";
const SEED: &str = "{\r\n  \"max_turns\": 20,  \r\n  \"model_name\": \"fixture-model\",\r\n  \"stream\": false\r\n}\r\n";

#[tokio::test(flavor = "multi_thread")]
async fn edit_file_live_model_preserves_other_content_and_line_endings() {
    let target = live_target().await;

    let db = trial_store("edit-file-live").await;

    let workspace = tempfile::tempdir().expect("workspace tempdir");
    std::fs::write(workspace.path().join("profile.json"), SEED).unwrap();

    let actors = bind_target(&db, &target).await;
    let (node_did, agent_did) = (actors.node_did().to_owned(), actors.agent_did().to_owned());
    let reader = &actors.fixture.access;

    configure_agent_tools_as(
        reader,
        &node_did,
        &agent_did,
        None,
        Tools {
            tools_id: "edit-live-tools".to_string(),
            node_did: node_did.clone(),
            host: Some(HostTools {
                root: Some(workspace.path().display().to_string()),
                files: Some(FileTools {
                    mode: FileToolMode::ReadWrite,
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        },
        Vec::new(),
    )
    .await;

    let agent = Gents::from_default_agent_documents(
        db.node.clone(),
        Arc::clone(&db.node_identity),
        DocumentRuntimeOptions {
            backend_admission: Some(db.backend_admission()),
            tool_ceiling: ToolCeiling::readwrite(workspace.path()),
            ..Default::default()
        },
    )
    .await
    .expect("boot agent");
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let handle = tokio::spawn(agent.run(shutdown_rx));
    wait_for_runtime_ready(&db.node, &node_did).await;
    let booted = BootedAgent::new(shutdown_tx, handle, node_did.clone());

    let request_id = "edit-file-live-req-1";
    submit_request(
        &actors,
        request_id,
        "edit-file-live-session-1",
        "interactive",
        "In profile.json, change max_turns from 20 to 250 and stream from false to true. \
         Use read first, then make both replacements with a single edit call containing two \
         entries in edits, passing the content_hash from read as expected_content_hash. \
         Preserve all other bytes, including whitespace and line endings. Do not use write. \
         Reply DONE when the edit is applied.",
    )
    .await;

    let terminal = wait_for_request_terminal(reader, request_id).await;
    assert_eq!(terminal, "completed", "live edit run must complete");

    let bytes = std::fs::read(workspace.path().join("profile.json")).unwrap();
    assert_eq!(bytes, EXPECTED.as_bytes());

    let calls = fetch_tool_call_payloads_for_request_as(reader, request_id).await;
    let edits: Vec<_> = calls
        .iter()
        .filter(|call| call.tool_name == "edit")
        .collect();
    assert_eq!(edits.len(), 1, "expected one edit call: {edits:?}");
    let edit = edits[0];
    assert_eq!(edit.lifecycle_state.as_deref(), Some("completed"));
    let args: serde_json::Value = serde_json::from_str(edit.arguments.as_deref().unwrap()).unwrap();
    assert_eq!(args["edits"].as_array().unwrap().len(), 2);
    booted.shutdown().await;
}
