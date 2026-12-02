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

const SEED: &str = "{\r\n  \"max_turns\": 20,  \r\n  \"model_name\": \"fixture-model\"\r\n}\r\n";
const SETTINGS: &str = "name = \"fixture-service\"\nretries = 1\ntimeout = 30\nmode = \"slow\"\n";

async fn run_live_edit(name: &str, file: &str, seed: &str, prompt: &str) -> String {
    let target = live_target().await;

    let db = trial_store(name).await;

    let workspace = tempfile::tempdir().expect("workspace tempdir");
    std::fs::write(workspace.path().join(file), seed).unwrap();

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

    let request_id = format!("{name}-req-1");
    submit_request(
        &actors,
        &request_id,
        &format!("{name}-session-1"),
        "interactive",
        prompt,
    )
    .await;

    let terminal = wait_for_request_terminal(reader, &request_id).await;
    assert_eq!(terminal, "completed", "live edit run must complete");

    let calls = fetch_tool_call_payloads_for_request_as(reader, &request_id).await;
    assert!(!calls.is_empty(), "tool calls must be persisted");
    let completed_edits = calls
        .iter()
        .filter(|c| c.tool_name == "edit" && c.lifecycle_state.as_deref() == Some("completed"))
        .collect::<Vec<_>>();
    assert!(
        !completed_edits.is_empty(),
        "a completed edit call is required; calls: {:?}",
        calls
            .iter()
            .map(|c| (c.tool_name.clone(), c.lifecycle_state.clone()))
            .collect::<Vec<_>>()
    );
    for call in completed_edits {
        let result = call.result.as_deref().unwrap_or_else(|| {
            panic!(
                "the result of completed edit call {} did not load",
                call.tool_call_id
            )
        });
        let header = result
            .strip_prefix("gents_fs: ")
            .map_or(result, |rest| rest.lines().next().unwrap_or_default());
        let metadata: serde_json::Value = serde_json::from_str(header).unwrap_or_else(|error| {
            panic!("the edit result header is not JSON ({error}): {result}")
        });
        assert!(
            metadata["edits"].as_array().is_some_and(|edits| {
                !edits.is_empty()
                    && edits
                        .iter()
                        .all(|edit| edit["strategy"].as_str().is_some_and(|s| !s.is_empty()))
            }),
            "a completed edit call carries a match strategy per edit: {result}"
        );
    }
    booted.shutdown().await;

    String::from_utf8_lossy(&std::fs::read(workspace.path().join(file)).unwrap()).into_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn edit_file_live_model_preserves_other_content_and_line_endings() {
    let text = run_live_edit(
        "edit-file-live",
        "profile.json",
        SEED,
        "In profile.json, change max_turns from 20 to 250. Use read first, \
         then make the change with edit, passing the content_hash from the \
         read as expected_content_hash. Do not use write. Reply DONE when \
         the edit is applied.",
    )
    .await;

    assert!(
        text.contains("\"max_turns\": 250"),
        "edited content:\n{text}"
    );
    assert!(
        !text.contains("\"max_turns\": 20"),
        "old value gone:\n{text}"
    );
    assert!(
        text.contains("\r\n"),
        "CRLF endings must survive the edit:\n{text:?}"
    );
    assert!(
        text.contains("  \"model_name\": \"fixture-model\""),
        "unrelated line untouched:\n{text}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn edit_file_live_model_changes_several_places_in_one_request() {
    let text = run_live_edit(
        "edit-file-live-several",
        "settings.toml",
        SETTINGS,
        "In settings.toml, set retries to 5, timeout to 90 and mode to \"fast\". \
         Make the changes with edit. Do not use write. Reply DONE when \
         the edits are applied.",
    )
    .await;

    assert_eq!(
        text,
        "name = \"fixture-service\"\nretries = 5\ntimeout = 90\nmode = \"fast\"\n"
    );
}
