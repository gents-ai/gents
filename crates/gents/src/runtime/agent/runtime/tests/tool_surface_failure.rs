use std::collections::BTreeSet;

use gents_documents::{
    BashMode, BashTools, BuiltInTools, FileToolMode, FileTools, HostTools, Tools,
};
use gents_inference::test_support::scripted_backend::{ScriptedBackend, StreamResponse};
use gents_protocol::node_readiness::{AgentReadinessState, AgentReadinessUnavailableReason};
use gents_store::config_client::arm_node_operation_commit_timeout;
use gents_store::graphql::escape_graphql_string;
use gents_store::test_support::{read_when_changed, STALL_CEILING};
use gents_tools::surface::ToolCeiling;

use crate::runtime::agent::retry::RetryPolicy;
use crate::runtime::agent::DocumentRuntimeOptions;
use crate::test_support::running_runtime::{AgentRuntimeHome, BootedRuntime};

fn fast_retry_policy() -> RetryPolicy {
    RetryPolicy {
        max_retries: 5,
        base_delay_ms: 5,
        max_delay_ms: 10,
    }
}

async fn publish_workspace_root(
    home: &AgentRuntimeHome,
    root: &std::path::Path,
    readers: &[String],
) {
    gents_session::surface_root::root_publication::set_workspace_root_with_readers(
        &home.home.user_access,
        home.home.node_did(),
        &root.to_string_lossy(),
        None,
        true,
        readers,
    )
    .await
    .unwrap();
}

async fn write_coder_tools(
    home: &AgentRuntimeHome,
    agent_did: &str,
    root: &std::path::Path,
    file_mode: FileToolMode,
    bash_mode: BashMode,
) {
    let tools = Tools {
        tools_id: format!("{agent_did}:tools"),
        node_did: home.home.node_did().to_owned(),
        host: Some(HostTools {
            root: Some(root.display().to_string()),
            files: Some(FileTools {
                mode: file_mode,
                ..Default::default()
            }),
            bash: Some(BashTools {
                mode: bash_mode,
                ..Default::default()
            }),
            ..Default::default()
        }),
        built_ins: Some(BuiltInTools {
            enable_session_history_tool: Some(true),
            enable_memory_tool: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    };
    gents_documents::write_tools_document(
        &home.home.user_access,
        &tools,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .unwrap();
}

async fn wait_for_request_terminal_row(
    home: &AgentRuntimeHome,
    request_id: &str,
) -> serde_json::Value {
    let query = format!(
        r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "{}" }} }}, limit: 1) {{ lifecycle_state failure_reason }} }}"#,
        escape_graphql_string(request_id)
    );
    read_when_changed(
        home.home.node.as_ref(),
        "AgentRequest",
        &format!("request {request_id} terminal"),
        async || {
            let response = home.home.user_access.execute(&query).await.unwrap();
            let row = response["data"]["AgentRequest"]
                .as_array()
                .and_then(|rows| rows.first())
                .cloned();
            match row {
                Some(row)
                    if matches!(
                        row["lifecycle_state"].as_str(),
                        Some("completed" | "failed" | "cancelled")
                    ) =>
                {
                    Ok(row)
                }
                other => Err(format!("{other:?}")),
            }
        },
    )
    .await
}

fn offered_tool_names(backend: &ScriptedBackend) -> BTreeSet<String> {
    let bodies = backend.observed_completion_bodies();
    assert!(!bodies.is_empty(), "expected at least one provider call");
    bodies[0]["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tool| {
            tool["function"]["name"]
                .as_str()
                .or_else(|| tool["name"].as_str())
                .map(str::to_owned)
        })
        .collect()
}

/// Injecting a transient store commit timeout (`embedded transaction commit
/// timed out after 60s`) into tool-surface building (`workspace_root.execution`)
/// during `BootedRuntime` startup must retry rather than demoting or degrading
/// the agent; once the store clears, a request receives the agent's full tool set.
#[nuclei::test(threads = 2)]
async fn booted_runtime_retries_transient_store_failure_in_tool_surface_build_and_offers_full_tools(
) {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let backend = ScriptedBackend::builder("default")
        .respond(|_| Some(StreamResponse::completes("default", ["done"])))
        .start()
        .unwrap();
    let home = AgentRuntimeHome::start(
        "tool-surface-transient-build",
        None,
        backend.endpoint(),
        1,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
    )
    .await;
    let agent_did = home.binding.agent_did.clone();
    publish_workspace_root(&home, &root, std::slice::from_ref(&agent_did)).await;
    write_coder_tools(
        &home,
        &agent_did,
        &root,
        FileToolMode::ReadWrite,
        BashMode::Unrestricted,
    )
    .await;

    let fault = arm_node_operation_commit_timeout(&home.home.node, "workspace_root.execution", 2);
    let runtime = BootedRuntime::boot(
        &home,
        DocumentRuntimeOptions {
            tool_ceiling: ToolCeiling::readwrite(&root),
            retry_policy: fast_retry_policy(),
            ..Default::default()
        },
    )
    .await;

    assert!(
        fault.injected_count() >= 2,
        "expected both transient store timeouts during tool-surface build, saw {}",
        fault.injected_count()
    );
    let readiness = runtime.readiness().await.expect("readiness published");
    assert!(
        readiness.agents.iter().any(|entry| {
            entry.agent_did == agent_did && entry.state == AgentReadinessState::Ready
        }),
        "agent must be Ready after transient store retry: {readiness:?}"
    );

    home.submit_request(
        &agent_did,
        "req-transient-build",
        "sess-transient-build",
        "hi",
    )
    .await;
    let terminal = wait_for_request_terminal_row(&home, "req-transient-build").await;
    assert_eq!(terminal["lifecycle_state"], "completed", "{terminal}");

    let tools = offered_tool_names(&backend);
    for expected in ["bash", "read", "write", "edit", "sessions", "memory"] {
        assert!(
            tools.contains(expected),
            "expected full tool set including `{expected}`, got {tools:?}"
        );
    }

    runtime.shutdown().await.expect("clean shutdown");
}

/// Injecting a transient store commit timeout into `resolve_agent_tier`
/// (`tenant.agent_owner_check`) must retry rather than silently clamping the
/// agent to `TenantToolsCeiling` (which would strip bash/read/edit/write and
/// leave only sessions and memory).
#[nuclei::test(threads = 2)]
async fn booted_runtime_retries_transient_store_failure_in_agent_tier_without_clamping_tools() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let backend = ScriptedBackend::builder("default")
        .respond(|_| Some(StreamResponse::completes("default", ["done"])))
        .start()
        .unwrap();
    let home = AgentRuntimeHome::start(
        "tool-surface-transient-tier",
        None,
        backend.endpoint(),
        1,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
    )
    .await;
    let agent_did = home.binding.agent_did.clone();
    publish_workspace_root(&home, &root, std::slice::from_ref(&agent_did)).await;
    write_coder_tools(
        &home,
        &agent_did,
        &root,
        FileToolMode::ReadWrite,
        BashMode::Unrestricted,
    )
    .await;

    let fault = arm_node_operation_commit_timeout(&home.home.node, "tenant.agent_owner_check", 2);
    let runtime = BootedRuntime::boot(
        &home,
        DocumentRuntimeOptions {
            tool_ceiling: ToolCeiling::readwrite(&root),
            retry_policy: fast_retry_policy(),
            ..Default::default()
        },
    )
    .await;

    assert!(
        fault.injected_count() >= 2,
        "expected both transient store timeouts during agent tier resolution, saw {}",
        fault.injected_count()
    );

    home.submit_request(
        &agent_did,
        "req-transient-tier",
        "sess-transient-tier",
        "hi",
    )
    .await;
    let terminal = wait_for_request_terminal_row(&home, "req-transient-tier").await;
    assert_eq!(terminal["lifecycle_state"], "completed", "{terminal}");

    let tools = offered_tool_names(&backend);
    for expected in ["bash", "read", "write", "edit", "sessions", "memory"] {
        assert!(
            tools.contains(expected),
            "tier timeout must never silently clamp away `{expected}`, got {tools:?}"
        );
    }

    runtime.shutdown().await.expect("clean shutdown");
}

/// During a live control-watcher reconcile, a transient store commit timeout
/// while building the updated tool surface must keep the agent healthy and
/// retry until the new generation activates with its full tool set.
#[nuclei::test(threads = 2)]
async fn booted_runtime_live_reconcile_retries_transient_store_failure_and_preserves_full_tools() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let backend = ScriptedBackend::builder("default")
        .respond(|_| Some(StreamResponse::completes("default", ["done"])))
        .start()
        .unwrap();
    let home = AgentRuntimeHome::start(
        "tool-surface-live-reconcile",
        None,
        backend.endpoint(),
        1,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
    )
    .await;
    let agent_did = home.binding.agent_did.clone();
    publish_workspace_root(&home, &root, std::slice::from_ref(&agent_did)).await;
    write_coder_tools(
        &home,
        &agent_did,
        &root,
        FileToolMode::ReadOnly,
        BashMode::Off,
    )
    .await;

    let runtime = BootedRuntime::boot(
        &home,
        DocumentRuntimeOptions {
            tool_ceiling: ToolCeiling::readwrite(&root),
            retry_policy: fast_retry_policy(),
            ..Default::default()
        },
    )
    .await;
    let initial = runtime.readiness().await.expect("initial readiness");
    assert_eq!(initial.active_generation, 1);

    let fault = arm_node_operation_commit_timeout(&home.home.node, "workspace_root.execution", 1);
    write_coder_tools(
        &home,
        &agent_did,
        &root,
        FileToolMode::ReadWrite,
        BashMode::Unrestricted,
    )
    .await;

    nuclei::time::timeout(STALL_CEILING, fault.wait_injected(1))
        .await
        .expect("live reconcile must hit the injected transient store timeout");

    let updated = runtime
        .readiness_when("generation 2 ready after transient store retry", |r| {
            r.active_generation >= 2
                && r.agents.iter().any(|entry| {
                    entry.agent_did == agent_did && entry.state == AgentReadinessState::Ready
                })
        })
        .await;
    assert!(updated.active_generation >= 2);

    home.submit_request(
        &agent_did,
        "req-live-reconcile",
        "sess-live-reconcile",
        "hi",
    )
    .await;
    let terminal = wait_for_request_terminal_row(&home, "req-live-reconcile").await;
    assert_eq!(terminal["lifecycle_state"], "completed", "{terminal}");

    let tools = offered_tool_names(&backend);
    for expected in ["bash", "read", "write", "edit", "sessions", "memory"] {
        assert!(
            tools.contains(expected),
            "expected updated full tool set including `{expected}`, got {tools:?}"
        );
    }

    runtime.shutdown().await.expect("clean shutdown");
}

/// A permanent tool-surface error (installed plugin digest does not match the
/// pinned digest) must surface visibly on `NodeReadiness` and fail the agent's
/// requests visibly rather than running the agent with a reduced tool set.
#[nuclei::test(threads = 2)]
async fn booted_runtime_permanent_plugin_pin_mismatch_fails_requests_visibly() {
    let plugin_home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    super::plugin_readmission::install_fixture_plugin(plugin_home.path());

    let backend = ScriptedBackend::builder("default")
        .respond(|_| Some(StreamResponse::completes("default", ["should not run"])))
        .start()
        .unwrap();
    let home = AgentRuntimeHome::start(
        "tool-surface-permanent-pin",
        None,
        backend.endpoint(),
        1,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
    )
    .await;
    let healthy_did = home.binding.agent_did.clone();
    let (broken_binding, _) = home
        .add_agent_with_tools(serde_json::json!({
            "host": {
                "root": root.display().to_string(),
                "files": {"mode": "ReadOnly"},
            },
            "integrations": {
                "plugins": [{
                    "plugin": "fixture/list_files",
                    "digest": "sha256:0000000000000000000000000000000000000000000000000000000000000000"
                }]
            }
        }))
        .await;
    let broken_did = broken_binding.agent_did;
    publish_workspace_root(&home, &root, std::slice::from_ref(&broken_did)).await;

    let runtime = BootedRuntime::boot(
        &home,
        DocumentRuntimeOptions {
            tool_ceiling: ToolCeiling::readwrite(&root),
            plugin_home: Some(plugin_home.path().to_path_buf()),
            retry_policy: fast_retry_policy(),
            ..Default::default()
        },
    )
    .await;

    let readiness = runtime.readiness().await.expect("readiness published");
    assert!(
        readiness.agents.iter().any(|entry| {
            entry.agent_did == healthy_did && entry.state == AgentReadinessState::Ready
        }),
        "healthy agent stays Ready: {readiness:?}"
    );
    let broken_entry = readiness
        .agents
        .iter()
        .find(|entry| entry.agent_did == broken_did)
        .expect("pin-mismatched agent must appear in readiness");
    assert_eq!(broken_entry.state, AgentReadinessState::Unavailable);
    assert_eq!(
        broken_entry.reason,
        Some(AgentReadinessUnavailableReason::ToolSurfaceUnavailable)
    );

    home.submit_request(&broken_did, "req-pin-mismatch", "sess-pin-mismatch", "hi")
        .await;
    let terminal = wait_for_request_terminal_row(&home, "req-pin-mismatch").await;
    assert_eq!(terminal["lifecycle_state"], "failed", "{terminal}");
    assert_eq!(
        terminal["failure_reason"],
        AgentReadinessUnavailableReason::ToolSurfaceUnavailable.public_message(),
        "{terminal}"
    );
    assert!(
        backend.observed_completion_bodies().is_empty(),
        "an agent with a permanent tool-surface error must never run degraded"
    );

    runtime.shutdown().await.expect("clean shutdown");
}
