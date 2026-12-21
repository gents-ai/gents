use std::collections::BTreeSet;
use std::time::Duration;

use gents_documents::{
    BashMode, BashTools, BuiltInTools, FileToolMode, FileTools, HostTools, Tools,
};
use gents_inference::test_support::scripted_backend::{ScriptedBackend, StreamResponse};
use gents_protocol::node_readiness::{
    unavailable_rejection_reason, AgentReadinessState, AgentReadinessUnavailableReason,
};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_store::config_client::arm_node_operation_commit_timeout;
use gents_store::graphql::escape_graphql_string;
use gents_store::identity::NodeIdentity;
use gents_store::test_support::read_when_changed;
use gents_tools::surface::ToolCeiling;

use super::control_watcher::{WatchedAgent, TEST_CONTROL_WATCHER_TIMING};
use crate::runtime::agent::retry::RetryPolicy;
use crate::runtime::agent::runtime::control_watcher::ControlWatcherTiming;
use crate::runtime::agent::DocumentRuntimeOptions;
use crate::runtime::startup_readiness::StartupReadinessOptions;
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
                    if RequestLifecycleState::parse_opt(row["lifecycle_state"].as_str())
                        .is_some_and(RequestLifecycleState::is_terminal) =>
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
/// during `BootedRuntime` startup (and slot building, even with
/// `build_failure_budget = 1` and provider `max_retries = 0`) must retry rather
/// than demoting or degrading the agent; once the store clears, a request
/// receives the agent's full tool set.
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

    // 3 faults cover both startup tool-surface validation and slot worker
    // `SlotTools::build`, proving `slotFailureConsumesBudget(true) == false`
    // even with `build_failure_budget = 1` and provider `max_retries = 0`.
    let fault = arm_node_operation_commit_timeout(&home.home.node, "workspace_root.execution", 3);
    let runtime = BootedRuntime::boot(
        &home,
        DocumentRuntimeOptions {
            tool_ceiling: ToolCeiling::readwrite(&root),
            retry_policy: RetryPolicy {
                max_retries: 0,
                base_delay_ms: 5,
                max_delay_ms: 10,
            },
            startup_readiness: StartupReadinessOptions {
                build_failure_budget: 1,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .await;

    assert!(
        fault.injected_count() >= 3,
        "expected all 3 transient store timeouts during tool-surface/slot build, saw {}",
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

    // Submit the request immediately after writing the updated Tools: while the
    // transient store failure delays generation 2, configuration admission
    // defers the request until generation 2 activates with the full tool set.
    home.submit_request(
        &agent_did,
        "req-live-reconcile",
        "sess-live-reconcile",
        "hi",
    )
    .await;

    let updated = runtime
        .readiness_when("generation 2 ready after transient store retry", |r| {
            r.active_generation >= 2
                && r.agents.iter().any(|entry| {
                    entry.agent_did == agent_did && entry.state == AgentReadinessState::Ready
                })
        })
        .await;
    assert!(updated.active_generation >= 2);
    assert!(
        fault.injected_count() >= 1,
        "live reconcile must have hit the injected transient store timeout"
    );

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

/// Even when `control_watcher` reconciles outside any settle window (e.g. a
/// health-event wake with `settle_deadline = None`), a transient store timeout
/// during `demote_unbuildable_agents` retries via `retryReconcileResolve` and
/// proposes the healthy snapshot instead of demoting or going idle.
#[nuclei::test(threads = 2)]
async fn control_watcher_retries_transient_store_failure_without_settle_window() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let backend = ScriptedBackend::start("default", Vec::new()).unwrap();
    let home = AgentRuntimeHome::start(
        "tool-surface-watcher-no-settle",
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

    let watched = WatchedAgent::start(&home, ToolCeiling::readwrite(&root), None).await;
    let mut watcher = watched.spawn(
        watched.subscribe(),
        ControlWatcherTiming {
            debounce: Duration::from_millis(1),
            local_debounce: Duration::from_millis(1),
            settle_retry: Duration::from_millis(5),
            settle_window: Duration::from_millis(0),
            ..TEST_CONTROL_WATCHER_TIMING
        },
        None,
    );

    let fault = arm_node_operation_commit_timeout(&home.home.node, "workspace_root.execution", 2);
    // Health wake sets `settle_deadline = None`, so only `transient_store = true`
    // keeps the watcher retrying after the 2 injected commit timeouts.
    watcher.health.send(()).await.unwrap();
    let proposal = watcher
        .next_proposal("watcher must retry transient store timeout without a settle window")
        .await;
    assert!(
        fault.injected_count() >= 2,
        "expected both transient timeouts before healthy proposal, saw {}",
        fault.injected_count()
    );
    assert!(
        proposal.agents.contains_key(&agent_did),
        "agent must remain runnable after transient retry"
    );
    assert!(
        !proposal.unavailable_agents.contains_key(&agent_did),
        "agent must not be demoted on transient store timeout: {:?}",
        proposal.unavailable_agents
    );
    watcher.stop().await;
}

/// A transient store timeout during `control_watcher` initialization
/// (`load_document_runtime_view_as`) must retry until recovery instead of
/// exiting `run_control_watcher_with_timing` with `Err` and tearing down the
/// runtime.
#[nuclei::test(threads = 2)]
async fn control_watcher_retries_transient_store_failure_during_initialization() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let backend = ScriptedBackend::start("default", Vec::new()).unwrap();
    let home = AgentRuntimeHome::start(
        "tool-surface-watcher-init-retry",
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

    let watched = WatchedAgent::start(&home, ToolCeiling::readwrite(&root), None).await;
    let subscription = watched.subscribe();
    let fault = arm_node_operation_commit_timeout(&home.home.node, "load_runtime_document_view", 2);
    let mut watcher = watched.spawn(
        subscription,
        ControlWatcherTiming {
            debounce: Duration::from_millis(1),
            local_debounce: Duration::from_millis(1),
            settle_retry: Duration::from_millis(5),
            settle_window: Duration::from_millis(0),
            ..TEST_CONTROL_WATCHER_TIMING
        },
        None,
    );

    watcher.health.send(()).await.unwrap();
    let proposal = watcher
        .next_proposal("watcher must survive transient store timeout during initialization")
        .await;
    assert!(
        fault.injected_count() >= 2,
        "expected both transient timeouts during watcher initialization, saw {}",
        fault.injected_count()
    );
    assert!(
        proposal.agents.contains_key(&agent_did),
        "agent must remain runnable after watcher initialization retry"
    );
    assert!(
        !proposal.unavailable_agents.contains_key(&agent_did),
        "agent must not be demoted after watcher initialization retry: {:?}",
        proposal.unavailable_agents
    );
    watcher.stop().await;
}

/// A permanent tool-surface error (installed plugin digest does not match the
/// pinned digest) must surface visibly on `NodeReadiness` and fail the agent's
/// requests visibly with the pin-mismatch reason rather than running the agent
/// with a reduced tool set.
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
    let failure_reason = terminal["failure_reason"]
        .as_str()
        .expect("failure_reason present");
    assert_eq!(
        unavailable_rejection_reason(failure_reason),
        Some(AgentReadinessUnavailableReason::ToolSurfaceUnavailable),
        "client reason classifier must still recognize ToolSurfaceUnavailable: {failure_reason}"
    );
    assert!(
        failure_reason.contains("fixture/list_files") && failure_reason.contains("not the pinned"),
        "client failure_reason must name the pin mismatch: {failure_reason}"
    );
    assert!(
        backend.observed_completion_bodies().is_empty(),
        "an agent with a permanent tool-surface error must never run degraded"
    );

    runtime.shutdown().await.expect("clean shutdown");
}

/// A tenant-bounded agent whose tier resolution hits a transient store timeout
/// must still be clamped by `TenantToolsCeiling` once the store recovers:
/// forbidden host tools (`bash`, `read`, `write`, `edit`) never leak across
/// transient failure recovery.
#[nuclei::test(threads = 2)]
async fn booted_runtime_tenant_ceiling_holds_across_transient_tier_recovery() {
    use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
    use gents_store::collection::Collection;

    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let backend = ScriptedBackend::builder("default")
        .respond(|_| Some(StreamResponse::completes("default", ["tenant done"])))
        .start()
        .unwrap();
    let home = AgentRuntimeHome::start(
        "tool-surface-tenant-recovery",
        None,
        backend.endpoint(),
        1,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
    )
    .await;
    let node_did = home.home.node_did().to_owned();
    let default_backend_id = format!("{}:backend", home.binding.agent_did);

    let (_tenant_owner, tenant_owner_access, _created) = home
        .home
        .create_tenant_with_shared_backend(
            "acme",
            &default_backend_id,
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await
        .unwrap();

    // Provision a tenant-scoped agent whose authored Tools document requests
    // forbidden host tools (`bash`, `files: ReadWrite`) plus allowed built-ins
    // (`sessions`, `memory`).
    let tenant_binding = gents_store::identity::provision_agent_identity_authorized(
        &home.home.node,
        home.home.store.node_identity.as_ref(),
        &home.home.user.did().parse().unwrap(),
    )
    .await
    .unwrap();
    let tenant_agent_did = tenant_binding.agent_did.clone();
    gents_store::identity::enroll_tenant_member(
        &home.home.node,
        &tenant_owner_access,
        &home.home.node_access(),
        &node_did,
        "acme",
        home.home.user.did(),
        gents_store::identity::UserEnrollmentRole::Owner,
    )
    .await
    .unwrap();
    gents_store::identity::enroll_tenant_member(
        &home.home.node,
        &tenant_owner_access,
        &home.home.node_access(),
        &node_did,
        "acme",
        &tenant_agent_did,
        gents_store::identity::UserEnrollmentRole::Member,
    )
    .await
    .unwrap();
    let context_id = format!("{tenant_agent_did}:context");
    let tools_id = format!("{tenant_agent_did}:tools");
    let profile_id = format!("{tenant_agent_did}:inference");
    let documents = [
        (
            Collection::Agent,
            serde_json::json!({
                "node_did": node_did,
                "tenant_id": "acme",
                "agent_did": tenant_agent_did,
                "creation_nonce": tenant_binding.creation_nonce,
                "context_id": context_id,
                "inference_profile_id": profile_id,
            }),
        ),
        (
            Collection::AgentContext,
            serde_json::json!({
                "node_did": node_did,
                "tenant_id": "acme",
                "context_id": context_id,
                "tools_id": tools_id,
            }),
        ),
        (
            Collection::Tools,
            serde_json::json!({
                "node_did": node_did,
                "tenant_id": "acme",
                "tools_id": tools_id,
                "host": {
                    "root": root.display().to_string(),
                    "files": {"mode": "ReadWrite"},
                    "bash": {"mode": "Unrestricted"},
                },
                "built_ins": {
                    "enable_session_history_tool": true,
                    "enable_memory_tool": true,
                },
            }),
        ),
        (
            Collection::InferenceProfile,
            serde_json::json!({
                "node_did": node_did,
                "tenant_id": "acme",
                "profile_id": profile_id,
                "backend_id": default_backend_id,
                "model_name": "default",
            }),
        ),
    ];
    let plan = DesiredStateApplyPlan::new(
        documents
            .into_iter()
            .map(|(collection, value)| DesiredStateApplyDocument {
                collection,
                add: value.clone(),
                update: value,
            })
            .collect(),
    )
    .unwrap();
    home.home
        .user_access
        .transact_signed_conflict_rebuild("test.tool_surface.tenant_agent", |txn| {
            let plan = &plan;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .unwrap();
    publish_workspace_root(&home, &root, std::slice::from_ref(&tenant_agent_did)).await;

    let fault = arm_node_operation_commit_timeout(&home.home.node, "tenant.agent_owner_check", 1);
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
        fault.injected_count() >= 1,
        "expected transient tier timeout before tenant-clamped boot"
    );
    let readiness = runtime.readiness().await.expect("readiness published");
    assert!(
        readiness.agents.iter().any(|entry| {
            entry.agent_did == tenant_agent_did && entry.state == AgentReadinessState::Ready
        }),
        "tenant agent must be Ready after transient tier recovery: {readiness:?}"
    );

    home.submit_request(
        &tenant_agent_did,
        "req-tenant-recovery",
        "sess-tenant-recovery",
        "hi",
    )
    .await;
    let terminal = wait_for_request_terminal_row(&home, "req-tenant-recovery").await;
    assert_eq!(terminal["lifecycle_state"], "completed", "{terminal}");

    let tools = offered_tool_names(&backend);
    for forbidden in ["bash", "read", "write", "edit"] {
        assert!(
            !tools.contains(forbidden),
            "tenant ceiling must clamp `{forbidden}` after transient tier recovery, got {tools:?}"
        );
    }
    for allowed in ["sessions", "memory"] {
        assert!(
            tools.contains(allowed),
            "tenant-allowed built-in `{allowed}` should remain offered, got {tools:?}"
        );
    }

    // Verify `Drop` genuinely disarms remaining faults by executing the targeted
    // operation immediately after dropping the handle.
    let disarmed =
        arm_node_operation_commit_timeout(&home.home.node, "workspace_root.execution", 5);
    assert_eq!(disarmed.injected_count(), 0);
    drop(disarmed);
    gents_store::config_client::ConfigAccess::transact_local_readonly(
        &home.home.node,
        Some(node_did.parse().unwrap()),
        "workspace_root.execution",
        |_txn| Box::pin(async { Ok::<_, gents_store::config_client::ConfigClientError>(()) }),
    )
    .await
    .expect("dropped fault handle must stop injecting commit timeouts");

    runtime.shutdown().await.expect("clean shutdown");
}
