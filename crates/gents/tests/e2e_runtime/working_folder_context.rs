use std::path::Path;

use gents::runtime::agent::DocumentRuntimeOptions;
use gents::test_support::running_runtime::{AgentRuntimeHome, BootedRuntime, ProviderWire};
use gents_documents::{HostTools, Tools};
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamPlan, StreamResponse,
};
use gents_protocol::request_input::RequestInput;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_session::request::lifecycle::WorkspaceLineage;
use gents_session::workspace::{
    git, init_test_repo, provision_read_only_workspace, WorkspaceProvisioningSelection,
};
use gents_tools::surface::ToolCeiling;
use serde_json::Value;

use crate::support::interrupt::wait_for_request_terminal_state;

const SESSION: &str = "working-folder-context";
const BILLING_HEADER: &str = "x-anthropic-billing-header:";

/// A home whose Agent reads and writes beneath `root`, answered by a backend
/// that says `ok` to every completion.
async fn home_with_file_tools(name: &str, root: &Path) -> (ScriptedBackend, AgentRuntimeHome) {
    let backend = ScriptedBackend::start_with_plans(
        "default",
        vec![StreamPlan::new(
            "",
            vec![StreamResponse::completes("", ["ok"])],
        )],
    )
    .unwrap();
    let home = AgentRuntimeHome::start_on(name, backend.endpoint(), ProviderWire::Claude).await;
    let node_did = home.home.node_did().to_owned();
    crate::support::fixtures::configure_agent_tools_as(
        &home.home.user_access,
        &node_did,
        &home.binding.agent_did,
        None,
        Tools {
            tools_id: "folder-tools".into(),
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
    (backend, home)
}

/// The `<context>` messages of the request `body` was sent for, oldest first.
fn contexts(body: &Value) -> Vec<&str> {
    fn texts<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
        match value {
            Value::String(text) if text.starts_with("<context>") => out.push(text),
            Value::Array(items) => items.iter().for_each(|item| texts(item, out)),
            Value::Object(fields) => fields.values().for_each(|field| texts(field, out)),
            _ => {}
        }
    }
    let mut found = Vec::new();
    texts(&body["messages"], &mut found);
    found
}

fn assert_names_folder(body: &Value, folder: &Path) {
    let context = *contexts(body)
        .last()
        .expect("the request carries a <context>");
    let line = format!("Working folder: {}", folder.display());
    assert_eq!(
        context.lines().filter(|text| *text == line).count(),
        1,
        "{context}"
    );
}

fn system_without_billing_header(body: &Value) -> Vec<&Value> {
    body["system"]
        .as_array()
        .expect("system blocks")
        .iter()
        .filter(|block| {
            !block["text"]
                .as_str()
                .is_some_and(|text| text.starts_with(BILLING_HEADER))
        })
        .collect()
}

#[nuclei::test(threads = 2)]
async fn turns_in_different_folders_send_the_same_tools_and_system() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let first = root.join("first");
    let second = root.join("second");
    std::fs::create_dir(&first).unwrap();
    std::fs::create_dir(&second).unwrap();
    let (backend, home) = home_with_file_tools("folder-prefix", &root).await;
    let runtime = BootedRuntime::boot(
        &home,
        DocumentRuntimeOptions {
            tool_ceiling: ToolCeiling::readwrite(&root),
            ..Default::default()
        },
    )
    .await;
    runtime.readiness().await.unwrap();

    let turns = [Some(&first), Some(&second), None];
    for (index, cwd) in turns.iter().enumerate() {
        let request = home
            .submit_request_with_input(
                &home.binding.agent_did,
                &format!("folder-{index}"),
                SESSION,
                "hello",
                RequestInput {
                    cwd: cwd.map(|cwd| cwd.display().to_string()),
                    ..Default::default()
                },
            )
            .await;
        assert_eq!(
            wait_for_request_terminal_state(&home.agent_access(), &request).await,
            RequestLifecycleState::Completed
        );
    }

    let bodies = backend.observed_turn_completion_bodies();
    assert_eq!(bodies.len(), turns.len(), "{bodies:#?}");
    assert!(
        bodies[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "read"),
        "{}",
        bodies[0]["tools"]
    );
    let mut earlier = Vec::new();
    for (body, cwd) in bodies.iter().zip(turns) {
        assert_eq!(body["tools"], bodies[0]["tools"]);
        assert_eq!(
            system_without_billing_header(body),
            system_without_billing_header(&bodies[0])
        );
        assert_names_folder(body, cwd.unwrap_or(&root));
        let sent = contexts(body);
        assert!(sent.starts_with(&earlier), "{earlier:#?}\n{sent:#?}");
        earlier = sent;
    }
    runtime.shutdown().await.unwrap();
}

#[nuclei::test(threads = 2)]
async fn a_oneshot_run_is_told_its_working_folder() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let (backend, home) = home_with_file_tools("folder-oneshot", &root).await;
    let configured = gents::Gents::from_default_agent_documents(
        home.home.node.clone(),
        home.home.store.node_identity.clone(),
        DocumentRuntimeOptions {
            backend_admission: Some(home.home.store.backend_admission()),
            tool_ceiling: ToolCeiling::readwrite(&root),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let agent = configured
        .agents()
        .iter()
        .find(|agent| agent.agent.agent_did == home.binding.agent_did)
        .unwrap();

    gents::run_openai_oneshot_admitted(
        home.home.node.clone(),
        agent,
        "hello",
        &home.home.store.backend_admission(),
    )
    .await
    .unwrap();

    let bodies = backend.observed_turn_completion_bodies();
    assert_names_folder(&bodies[0], &root);
}

#[nuclei::test(threads = 2)]
async fn a_workspace_bound_turn_is_told_its_placement_folder() {
    let checkout = tempfile::tempdir().unwrap();
    let path = checkout.path().to_owned();
    let (repo, revision) = nuclei::task::spawn_blocking(move || {
        let repo = path.canonicalize().unwrap();
        init_test_repo(&repo, &["-b", "main"]);
        std::fs::write(repo.join("README.md"), "sealed\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "sealed"]);
        let revision = git(&repo, &["rev-parse", "HEAD"]);
        (repo, revision)
    })
    .await;
    let (backend, home) = home_with_file_tools("folder-workspace", &repo).await;
    let node_did = home.home.node_did().to_owned();
    let agent_did = home.binding.agent_did.clone();
    let sealed = provision_read_only_workspace(
        &home.home.user_access,
        &home.agent_access(),
        &repo,
        &revision,
        &WorkspaceProvisioningSelection {
            workspace_id: uuid::Uuid::new_v4().to_string(),
            node_did: node_did.clone(),
            creator_agent_did: agent_did.clone(),
            writer_agent_did: agent_did.clone(),
            integrator_agent_did: agent_did.clone(),
            reader_agent_dids: Vec::new(),
        },
    )
    .await
    .unwrap();
    let request = home
        .submit_workspace_request(
            &agent_did,
            "folder-bound",
            SESSION,
            "hello",
            WorkspaceLineage {
                workspace_id: Some(sealed.workspace.workspace_id.clone()),
                workspace_owner_node_did: Some(node_did),
                workspace_authority: Some("readOnly".into()),
                workspace_seal_hash: sealed.workspace.seal_hash.clone(),
            },
        )
        .await;
    let runtime = BootedRuntime::boot(
        &home,
        DocumentRuntimeOptions {
            tool_ceiling: ToolCeiling::readwrite(&repo),
            ..Default::default()
        },
    )
    .await;
    runtime.readiness().await.unwrap();
    assert_eq!(
        wait_for_request_terminal_state(&home.agent_access(), &request).await,
        RequestLifecycleState::Completed
    );

    let bodies = backend.observed_turn_completion_bodies();
    let placement = Path::new(&sealed.placement.host_path)
        .canonicalize()
        .unwrap();
    assert_names_folder(&bodies[0], &placement);
    runtime.shutdown().await.unwrap();
}
