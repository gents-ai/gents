use super::support::*;
use super::*;
use crate::runtime::agent::runtime::router::supervision::RestartPolicy as RouterRestartPolicy;
use crate::test_support::observers::RecordingProcessObserver;
use crate::test_support::readiness::{
    RejectRouterGenerationDefraWriter, ScriptedStartupWriter, StorageFullAfterReadyWriter,
};
use gents_store::identity::NodeIdentity;

const STARTUP_DEADLOCK_GUARD: Duration = Duration::from_secs(30);

async fn wait_for_held_request_state(
    access: &gents_store::config_client::ConfigAccess,
    doc_id: &str,
    expected: &str,
) {
    let doc_id = escape_graphql_string(doc_id);
    gents_store::test_support::read_when_changed(
        access,
        "AgentRequest",
        &format!("request {doc_id} reaching {expected}"),
        async || {
            let response = access
                .execute(&format!(
                    r#"{{ AgentRequest(filter: {{_docID: {{_eq: "{doc_id}"}}}}, limit: 1) {{lifecycle_state}} }}"#
                ))
                .await
                .unwrap();
            let rows = response["data"]["AgentRequest"].as_array().unwrap();
            let [row] = rows.as_slice() else {
                panic!("held Agent cannot read its request")
            };
            if row["lifecycle_state"] == expected {
                Ok(())
            } else {
                Err(format!("{row:?}"))
            }
        },
    )
    .await;
}

async fn fetch_backend_probe_row(
    node: &defra_node::Node,
    backend_id: &str,
) -> (String, Option<String>) {
    let escaped_backend_id = escape_graphql_string(backend_id);
    let query = format!(
        r#"{{
            InferenceBackendObservation(filter: {{ backend_id: {{ _eq: "{escaped_backend_id}" }} }}, limit: 1) {{
                probe_status
                last_probe
            }}
        }}"#
    );
    let response = node.execute(&query).await;
    assert!(
        !response.has_errors(),
        "InferenceBackendObservation probe row query failed: {:?}",
        response.errors
    );
    let row = response
        .data
        .as_ref()
        .and_then(|data| data.get("InferenceBackendObservation"))
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .cloned()
        .expect("InferenceBackendObservation row");
    let probe_status = row
        .get("probe_status")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let last_probe = row
        .get("last_probe")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    (probe_status, last_probe)
}

async fn wait_for_backend_probe_status(
    node: &defra_node::Node,
    backend_id: &str,
    expected_status: &str,
) -> (String, Option<String>) {
    gents_store::test_support::read_when_changed(
        node,
        "InferenceBackendObservation",
        &format!("InferenceBackend {backend_id} reaching probe_status={expected_status}"),
        async || {
            let row = fetch_backend_probe_row(node, backend_id).await;
            if row.0 == expected_status {
                Ok(row)
            } else {
                Err(format!("{row:?}"))
            }
        },
    )
    .await
}

#[nuclei::test]
async fn run_agent_starts_when_startup_probe_discovers_selected_model() {
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder("default")
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Refuse)
            .start()
            .unwrap();
    let fixture = held_runtime_fixture_with_status(
        "startup-probe-discovers-model",
        "backend-startup-probe",
        mock_endpoint.endpoint(),
        1,
        "unknown",
    )
    .await;
    let node = fixture.home.store.node.clone();
    let identity = fixture.home.store.node_identity.clone();
    let observer = Arc::new(RecordingProcessObserver::default());
    let agent = crate::Gents::from_default_agent_documents(
        node.clone(),
        identity.clone(),
        crate::runtime::agent::DocumentRuntimeOptions {
            backend_admission: Some(fixture.home.backend_admission()),
            tool_ceiling: ToolCeiling::meta_only(),
            process_state_observer: Some(observer.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let handle = nuclei::spawn(agent.run(shutdown_rx));

    wait_for_runtime_process_state(node.as_ref(), identity.did(), "ready").await;
    let status = fetch_runtime_status(node.as_ref(), identity.did()).await;
    assert_eq!(status.process_state, "ready");
    assert!(status.active_generation >= 1);
    assert!(status.last_reconcile_error.is_empty());
    let readiness = fetch_node_readiness(node.as_ref(), identity.did()).await;
    let default_agent_did = fixture.agent.did().to_owned();
    let agent = readiness
        .agents
        .iter()
        .find(|entry| entry.agent_did == default_agent_did)
        .expect("default agent readiness");
    assert_eq!(agent.state, AgentReadinessState::Ready);
    let (probe_status, last_probe) =
        wait_for_backend_probe_status(node.as_ref(), "backend-startup-probe", "healthy").await;
    assert_eq!(probe_status, "healthy");
    assert!(
        last_probe.is_some(),
        "startup unknown -> healthy promotion must stamp document last_probe"
    );

    let _ = shutdown_tx.send(true);
    handle.await.expect("agent run should return ok");

    let observed = observer.states();
    assert_eq!(
        observed,
        vec![
            crate::runtime::agent::ProcessLifecycleState::Ready,
            crate::runtime::agent::ProcessLifecycleState::ShuttingDown,
            crate::runtime::agent::ProcessLifecycleState::Shutdown,
        ]
    );
}

async fn delete_tools_document(access: &gents_store::config_client::ConfigAccess, tools_id: &str) {
    let response = access
        .execute(&format!(
            r#"{{ Tools(filter: {{ tools_id: {{ _eq: "{}" }} }}, limit: 1) {{ _docID }} }}"#,
            escape_graphql_string(tools_id),
        ))
        .await
        .unwrap();
    let doc_id = response["data"]["Tools"][0]["_docID"]
        .as_str()
        .expect("Tools document to delete")
        .to_owned();
    let doc_id = doc_id.as_str();
    access
        .transact_write("test.delete_tools_document", |txn| {
            Box::pin(async move { txn.delete_configuration_document("Tools", doc_id).await })
        })
        .await
        .unwrap();
}

#[nuclei::test]
async fn run_agent_fails_when_all_agents_are_unavailable_due_to_invalid_config() {
    let fixture = held_runtime_fixture(
        "startup-invalid-config",
        "backend-invalid-config",
        "http://127.0.0.1:9/v1",
    )
    .await;
    let node = fixture.home.store.node.clone();
    let identity = fixture.home.store.node_identity.clone();
    let default_agent_did = fixture.agent.did().to_owned();
    let context_id = format!("{default_agent_did}:context");
    // A selection edge may only name a Tools document that exists. The dangling
    // state is reached the way it can occur in a node: publish the reference
    // while the document is present, then delete the document.
    write_runtime_documents(
        &fixture.home.user_access,
        vec![(
            gents_store::collection::Collection::Tools,
            serde_json::json!({"node_did": identity.did(), "tools_id": "missing-tools"}),
        )],
    )
    .await;
    merge_fixture_document(
        &fixture.home.user_access,
        "test.invalid_context",
        gents_store::collection::Collection::AgentContext,
        identity.did(),
        &context_id,
        serde_json::json!({"tools_id": "missing-tools"}),
    )
    .await;
    delete_tools_document(&fixture.home.user_access, "missing-tools").await;

    let agent = crate::Gents::from_default_agent_documents(
        node.clone(),
        identity.clone(),
        crate::runtime::agent::DocumentRuntimeOptions {
            backend_admission: Some(fixture.home.backend_admission()),
            tool_ceiling: ToolCeiling::meta_only(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(agent.agents().is_empty());
    assert_eq!(agent.unavailable_agents().len(), 1);
    let unavailable_reason = agent
        .unavailable_agents()
        .get(&default_agent_did)
        .expect("default agent should be unavailable");
    assert!(
        unavailable_reason.diagnostic.contains("missing-tools"),
        "unexpected unavailable reason: {}",
        unavailable_reason.diagnostic
    );

    let (_shutdown_tx, shutdown_rx) = watch::channel(false);
    let error = agent
        .run(shutdown_rx)
        .await
        .expect_err("startup should fail for structurally invalid config");
    let error_text = format!("{error:#}");
    assert!(
        error_text.contains("no runnable agents at startup due to invalid configuration"),
        "unexpected startup error: {error_text}"
    );
    assert!(
        error_text.contains("tool configuration is invalid"),
        "unexpected startup error: {error_text}"
    );
    assert!(
        !error_text.contains("missing-tools"),
        "private configuration diagnostics leaked through startup error: {error_text}"
    );

    let status = fetch_runtime_status(node.as_ref(), identity.did()).await;
    assert_eq!(status.process_state, "shutdown");
    assert_eq!(status.reconcile_phase, "idle");
    assert_eq!(status.active_generation, 0);
    assert_eq!(status.last_reconcile_result, "error");
    assert!(status
        .last_reconcile_error
        .contains("tool configuration is invalid"));
    assert!(!status.last_reconcile_error.contains("missing-tools"));
    let readiness = fetch_node_readiness(node.as_ref(), identity.did()).await;
    assert_eq!(readiness.process_state, NodeReadinessProcessState::Shutdown);
    assert_eq!(readiness.agents.len(), 1);
    assert_eq!(
        readiness.agents[0].reason,
        Some(AgentReadinessUnavailableReason::RuntimeConfigurationInvalid)
    );
}

async fn last_reconcile_error(node: &defra_node::Node, node_did: &str) -> String {
    let query = format!(
        r#"{{ NodeRuntime(filter: {{ node_did: {{ _eq: "{}" }} }}, limit: 1) {{ last_reconcile_error }} }}"#,
        gents_store::graphql::escape_graphql_string(node_did)
    );
    let response = node.execute(&query).await;
    assert!(
        !response.has_errors(),
        "NodeRuntime query failed: {:?}",
        response.errors
    );
    response
        .data
        .as_ref()
        .and_then(|data| data.get("NodeRuntime"))
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .and_then(|row| row.get("last_reconcile_error"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

#[nuclei::test]
async fn router_generation_persistence_failure_holds_the_router_failed_and_keeps_the_process_up() {
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder("default")
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Refuse)
            .start()
            .unwrap();
    let fixture = held_runtime_fixture_with_status(
        "router-generation-persistence-run-agent",
        "backend-router-generation-persistence",
        mock_endpoint.endpoint(),
        1,
        "healthy",
    )
    .await;
    let node = fixture.home.store.node.clone();
    let identity = fixture.home.store.node_identity.clone();
    let agent = crate::Gents::from_default_agent_documents(
        node.clone(),
        identity.clone(),
        crate::runtime::agent::DocumentRuntimeOptions {
            backend_admission: Some(fixture.home.backend_admission()),
            tool_ceiling: ToolCeiling::meta_only(),
            router_restart_policy: Some(RouterRestartPolicy {
                base: Duration::from_millis(1),
                cap: Duration::from_millis(2),
                stable_run: Duration::from_secs(300),
                max_failed_restarts: 2,
            }),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let agent_access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        fixture.agent.did().parse().unwrap(),
        fixture.agent.as_ref(),
    )
    .unwrap();
    let request_doc_id = create_held_agent_request(
        &node,
        identity.did(),
        fixture.agent.as_ref(),
        "req-router-generation-persistence",
        "session-router-generation-persistence",
        "must remain pending",
    )
    .await;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    // Persists every readiness write except the router's acknowledgement, so
    // the row a Failed router leaves can be read below.
    let runtime = nuclei::spawn(super::startup::run_agent_with_readiness_writer(
        agent,
        shutdown_rx,
        Arc::new(RejectRouterGenerationDefraWriter { node: node.clone() }),
        Duration::from_millis(1),
    ));

    // The router fails on every acknowledgement, is restarted, and after its
    // restarts are exhausted is held Failed. The status surface says so.
    let node_did = identity.did().to_owned();
    let mut updates = node.subscribe(&[defra_node::EventName::Update]);
    let deadline = nuclei::time::Instant::now() + STARTUP_DEADLOCK_GUARD;
    loop {
        let error = last_reconcile_error(&node, &node_did).await;
        if error.contains("router failed terminally") {
            assert!(
                error.contains("injected fatal agent readiness write"),
                "the Failed status names the last router error: {error}"
            );
            break;
        }
        nuclei::time::timeout_at(deadline, updates.recv())
            .await
            .unwrap_or_else(|_| panic!("the router never reached Failed; last status: {error:?}"))
            .expect("runtime status subscription closed");
    }
    assert!(
        !runtime.is_finished(),
        "a Failed router must not stop the process"
    );
    // D2 = A, end to end: the real supervisor's terminal failure reached the
    // published readiness row (written before the status error above), and
    // every reader projects the node not ready with the router_failed reason.
    let readiness = fetch_node_readiness(node.as_ref(), &node_did).await;
    assert!(
        readiness.router_failed,
        "the Failed router is published in the readiness row: {readiness:?}"
    );
    let row = gents_protocol::node_readiness::NodeReadinessRow {
        node_did: node_did.clone(),
        snapshot_json: serde_json::to_string(&readiness).unwrap(),
        updated_at: String::new(),
    };
    assert_eq!(
        gents_protocol::node_readiness::project_node_readiness_summary(Some(&row), &node_did),
        gents_protocol::node_readiness::ProjectedNodeReadinessSummary::Unknown(
            gents_protocol::node_readiness::AgentReadinessUnknownReason::RouterFailed
        )
    );
    wait_for_held_request_state(&agent_access, &request_doc_id, "pending").await;

    shutdown_tx.send(true).unwrap();
    nuclei::time::timeout(STARTUP_DEADLOCK_GUARD, runtime)
        .await
        .expect("shutdown ends a runtime whose router is Failed")
        .expect("a runtime with a Failed router shuts down cleanly");
}

#[nuclei::test]
async fn startup_publication_follows_the_lean_persistence_model() {
    use gents_lean_vocab::families::startup_publication_startup;
    for case in gents_lean_vocab::families::startup_publication_startup::cases::<String>() {
        let mock_endpoint =
            gents_inference::test_support::scripted_backend::ScriptedBackend::builder("default")
                .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Refuse)
                .start()
                .unwrap();
        let fixture = held_runtime_fixture_with_status(
            "startup-publication",
            "backend-startup-publication",
            mock_endpoint.endpoint(),
            1,
            "healthy",
        )
        .await;
        let observer = Arc::new(RecordingProcessObserver::default());
        let agent = crate::Gents::from_default_agent_documents(
            fixture.home.store.node.clone(),
            fixture.home.store.node_identity.clone(),
            crate::runtime::agent::DocumentRuntimeOptions {
                backend_admission: Some(fixture.home.backend_admission()),
                tool_ceiling: ToolCeiling::meta_only(),
                process_state_observer: Some(observer.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let writer = Arc::new(ScriptedStartupWriter {
            source: std::sync::Mutex::new(case.input.source_writes.iter().cloned().collect()),
            ready: std::sync::Mutex::new(case.input.ready_writes.iter().cloned().collect()),
            ..Default::default()
        });
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let mut run = nuclei::spawn(super::startup::run_agent_with_readiness_writer(
            agent,
            shutdown_rx,
            writer.clone(),
            Duration::from_millis(1),
        ));
        let deadline = nuclei::time::Instant::now() + STARTUP_DEADLOCK_GUARD;
        let result = loop {
            if observer.contains(crate::runtime::agent::ProcessLifecycleState::Ready) {
                shutdown_tx.send_replace(true);
            }
            match nuclei::time::timeout(Duration::from_millis(50), &mut run).await {
                Ok(joined) => break joined,
                Err(_) => assert!(
                    nuclei::time::Instant::now() < deadline,
                    "startup run did not end boundedly"
                ),
            }
        };
        let failure = match result {
            Ok(()) => None,
            Err(error) => {
                assert_eq!(
                    error.root_cause().to_string(),
                    "injected startup persistence failure",
                    "the run error must be the exhausted write's own error: {error:#}"
                );
                let text = format!("{error:#}");
                if text.contains("durably publish startup agent_config readiness source") {
                    Some("source".to_owned())
                } else if text.contains("durably publish runtime Ready state") {
                    Some("ready".to_owned())
                } else {
                    panic!("runtime returned an unmodeled failure: {text}")
                }
            }
        };
        let attempts = match failure.as_deref() {
            Some("source") => writer
                .source_attempts
                .load(std::sync::atomic::Ordering::SeqCst),
            Some(_) => writer
                .ready_attempts
                .load(std::sync::atomic::Ordering::SeqCst),
            None => 0,
        };
        let persisted = writer
            .persisted
            .lock()
            .expect("scripted writer mutex poisoned")
            .iter()
            .map(|snapshot| snapshot.process_state)
            .collect::<Vec<_>>();
        let ready_observed = observer.contains(crate::runtime::agent::ProcessLifecycleState::Ready);
        case.check(startup_publication_startup::Output {
            failure,
            attempts,
            ready_persisted: persisted.contains(&NodeReadinessProcessState::Ready),
            shutdown_persisted: persisted.contains(&NodeReadinessProcessState::Shutdown),
            ready_observed,
        });
    }
}

#[nuclei::test]
async fn run_agent_starts_with_all_agents_unavailable_and_rejects_requests_at_runtime() {
    assert_degraded_request(AgentReadinessUnavailableReason::BackendTemporarilyUnavailable).await;
}

#[nuclei::test]
async fn missing_sampling_keeps_the_node_available_and_refuses_the_request() {
    assert_degraded_request(AgentReadinessUnavailableReason::InferenceProfileInvalid).await;
}

async fn assert_degraded_request(reason: AgentReadinessUnavailableReason) {
    let invalid_profile = reason == AgentReadinessUnavailableReason::InferenceProfileInvalid;
    let fixture = held_runtime_fixture_with_status(
        "startup-all-unavailable",
        "backend-unavailable",
        "http://127.0.0.1:9/v1",
        1,
        // A probed unhealthy backend: `unknown` awaits the first probe and
        // holds requests instead (Lean `awaitingFirstProbe`).
        if invalid_profile {
            "healthy"
        } else {
            "unhealthy"
        },
    )
    .await;
    let node = fixture.home.store.node.clone();
    let identity = fixture.home.store.node_identity.clone();
    if invalid_profile {
        set_sampling(&fixture, Some("missing")).await;
    }
    let agent = crate::Gents::from_default_agent_documents(
        node.clone(),
        identity.clone(),
        crate::runtime::agent::DocumentRuntimeOptions {
            backend_admission: Some(fixture.home.backend_admission()),
            tool_ceiling: ToolCeiling::meta_only(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(agent.agents().is_empty());
    assert_eq!(agent.unavailable_agents().len(), 1);

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let handle = nuclei::spawn(agent.run(shutdown_rx));

    wait_for_runtime_process_state(node.as_ref(), identity.did(), "ready").await;
    let status = fetch_runtime_status(node.as_ref(), identity.did()).await;
    assert_eq!(status.process_state, "ready");
    assert_eq!(status.reconcile_phase, "idle");
    assert_eq!(status.active_generation, 1);
    assert_eq!(status.last_reconcile_result, "startup");
    assert!(status.last_reconcile_error.is_empty());
    let readiness = fetch_node_readiness(node.as_ref(), identity.did()).await;
    assert_eq!(readiness.process_state, NodeReadinessProcessState::Ready);
    assert_eq!(readiness.agents.len(), 1);
    assert_eq!(readiness.agents[0].state, AgentReadinessState::Unavailable);
    assert_eq!(readiness.agents[0].reason, Some(reason));

    let agent_access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        fixture.agent.did().parse().unwrap(),
        fixture.agent.as_ref(),
    )
    .unwrap();
    create_user_agent_session(
        &fixture.home.user_access,
        identity.did(),
        Some(fixture.agent.did()),
        "session-unavailable-runtime",
        fixture.agent.did(),
        Some(fixture.agent.did()),
    )
    .await;
    let request_doc_id = create_held_agent_request(
        &node,
        identity.did(),
        fixture.agent.as_ref(),
        "req-unavailable-runtime",
        "session-unavailable-runtime",
        "hello",
    )
    .await;
    wait_for_held_request_state(&agent_access, &request_doc_id, "failed").await;

    let request_query = format!(
        r#"{{
            AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}, limit: 1) {{
                failure_reason
            }}
        }}"#,
        escape_graphql_string(&request_doc_id),
    );
    let request_response = agent_access.execute(&request_query).await.unwrap();
    let failure_reason = request_response["data"]["AgentRequest"][0]["failure_reason"]
        .as_str()
        .unwrap_or_default();
    assert_eq!(
        failure_reason,
        reason.public_message(),
        "runtime rejection must expose only the typed public readiness reason"
    );

    let _ = shutdown_tx.send(true);
    handle.await.expect("agent run should return ok");
}

#[nuclei::test]
async fn run_agent_recovers_backend_availability_without_restart() {
    let fixture = held_runtime_fixture_with_status(
        "startup-backend-recovers",
        "backend-recovers",
        "http://127.0.0.1:9/v1",
        1,
        "unknown",
    )
    .await;
    let node = fixture.home.store.node.clone();
    let identity = fixture.home.store.node_identity.clone();
    let agent = crate::Gents::from_default_agent_documents(
        node.clone(),
        identity.clone(),
        crate::runtime::agent::DocumentRuntimeOptions {
            backend_admission: Some(fixture.home.backend_admission()),
            tool_ceiling: ToolCeiling::meta_only(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(agent.agents().is_empty());
    assert_eq!(agent.unavailable_agents().len(), 1);

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let handle = nuclei::spawn(agent.run(shutdown_rx));

    wait_for_runtime_process_state(node.as_ref(), identity.did(), "ready").await;
    let startup_status = fetch_runtime_status(node.as_ref(), identity.did()).await;
    assert_eq!(startup_status.active_generation, 1);
    assert_eq!(startup_status.last_reconcile_result, "startup");
    let startup_readiness = fetch_node_readiness(node.as_ref(), identity.did()).await;
    assert_eq!(startup_readiness.agents.len(), 1);
    assert_eq!(
        startup_readiness.agents[0].state,
        AgentReadinessState::Unavailable
    );

    let mut changes = gents_store::subscription_source::subscribe_collections(
        &node,
        ["NodeRuntime", "NodeReadiness"],
    )
    .expect("subscribe runtime recovery collections");
    update_backend_probe_status(&node, identity.did(), "backend-recovers", "healthy").await;

    let deadline = nuclei::time::Instant::now() + Duration::from_secs(8);
    loop {
        let status = fetch_runtime_status(node.as_ref(), identity.did()).await;
        let readiness = fetch_node_readiness(node.as_ref(), identity.did()).await;
        if status.process_state == "ready"
            && status.active_generation >= 2
            && status.last_reconcile_result == "applied"
            && status.last_reconcile_error.is_empty()
            && readiness.active_generation >= 2
            && readiness.agents.len() == 1
            && readiness.agents[0].state == AgentReadinessState::Ready
        {
            break;
        }
        assert!(
            nuclei::time::timeout_at(deadline, changes.recv())
                .await
                .is_ok(),
            "timed out waiting for runtime to recover backend availability; last status: {:?}",
            status
        );
    }

    let _ = shutdown_tx.send(true);
    handle.await.expect("agent run should return ok");
}

async fn wait_for_held_inference_state(
    access: &gents_store::config_client::ConfigAccess,
    request_id: &str,
    expected: &str,
) {
    let request = escape_graphql_string(request_id);
    let query = format!(
        r#"{{ InferenceCall(filter: {{request_id: {{_eq: "{request}"}}}}) {{call_state}} }}"#
    );
    gents_store::test_support::rows_when(access, "InferenceCall", &query, |data| {
        data["InferenceCall"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["call_state"] == expected))
    })
    .await;
}

#[nuclei::test]
async fn run_agent_shutdown_is_prompt_while_request_waits_for_backend_capacity() {
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder("default")
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()
            .unwrap();
    let fixture = held_runtime_fixture_with_status(
        "shutdown-waiting-request",
        "backend-blocked",
        mock_endpoint.endpoint(),
        1,
        "healthy",
    )
    .await;
    let node = fixture.home.store.node.clone();
    let identity = fixture.home.store.node_identity.clone();
    let first_agent = fixture.agent.clone();
    let second_binding = gents_store::identity::provision_agent_identity_authorized(
        &node,
        identity.as_ref(),
        &fixture.home.user.did().parse().unwrap(),
    )
    .await
    .unwrap();
    let second_agent =
        gents_store::identity::resolve_agent_identity(identity.as_ref(), &second_binding).unwrap();
    grant_held_agent_operations(&node, identity.as_ref(), second_agent.as_ref()).await;
    let first_did = first_agent.did().to_owned();
    let second_did = second_agent.did().to_owned();
    write_runtime_documents(
        &fixture.home.user_access,
        vec![(
            gents_store::collection::Collection::Agent,
            serde_json::json!({
                "node_did": identity.did(), "agent_did": second_did,
                "creation_nonce": second_binding.creation_nonce,
                "inference_profile_id": format!("{first_did}:inference"),
            }),
        )],
    )
    .await;
    let first_access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        first_did.parse().unwrap(),
        first_agent.as_ref(),
    )
    .unwrap();
    let second_access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        second_did.parse().unwrap(),
        second_agent.as_ref(),
    )
    .unwrap();
    let agent = crate::Gents::from_default_agent_documents(
        node.clone(),
        identity.clone(),
        crate::runtime::agent::DocumentRuntimeOptions {
            backend_admission: Some(fixture.home.backend_admission()),
            tool_ceiling: ToolCeiling::meta_only(),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let handle = nuclei::spawn(agent.run(shutdown_rx));

    wait_for_runtime_process_state(node.as_ref(), identity.did(), "ready").await;

    let first_request_doc_id = fixture
        .submit_request(
            &first_did,
            "req-shutdown-running",
            "session-shutdown-running",
            "hello",
        )
        .await;
    wait_for_held_request_state(
        &fixture.home.user_access,
        &first_request_doc_id,
        "processing",
    )
    .await;
    wait_for_held_inference_state(&first_access, "req-shutdown-running", "running").await;

    let queued_request_doc_id = fixture
        .submit_request(
            &second_did,
            "req-shutdown-waiting",
            "session-shutdown-waiting",
            "hello",
        )
        .await;
    wait_for_held_request_state(
        &fixture.home.user_access,
        &queued_request_doc_id,
        "processing",
    )
    .await;
    wait_for_held_inference_state(&second_access, "req-shutdown-waiting", "queued").await;

    let _ = shutdown_tx.send(true);
    nuclei::time::timeout(Duration::from_secs(2), handle)
        .await
        .expect("agent shutdown should not wait for backend deadline")
        .expect("agent run should return ok");

    wait_for_held_request_state(
        &fixture.home.user_access,
        &first_request_doc_id,
        "waitingForBackend",
    )
    .await;
    wait_for_held_request_state(
        &fixture.home.user_access,
        &queued_request_doc_id,
        "waitingForBackend",
    )
    .await;
    for (request_doc_id, agent_access) in [
        (&first_request_doc_id, &first_access),
        (&queued_request_doc_id, &second_access),
    ] {
        let request_query = gents_protocol::document_query::Query::select(
            gents_protocol::document_query::Selection::doc_id()
                .field(gents_protocol::document_query::fields::agent_request::REQUEST_ID)
                .field(gents_protocol::document_query::fields::agent_request::LIFECYCLE_STATE)
                .field(
                    gents_protocol::document_query::fields::agent_request::EXECUTION_LEASE_EXPIRES_AT,
                )
                .field(gents_protocol::document_query::fields::agent_request::TERMINALIZED_AT),
        )
        .filter(gents_protocol::document_query::Filter::eq(
            gents_protocol::document_query::fields::agent_request::DOC_ID,
            request_doc_id.as_str(),
        ))
        .limit(2)
        .render();
        let response = fixture.home.user_access.read(&request_query).await.unwrap();
        let rows = response["data"]["AgentRequest"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "shutdown must park each exact owned request");
        assert_eq!(rows[0]["lifecycle_state"], "waitingForBackend");
        assert!(
            rows[0]["execution_lease_expires_at"].is_null(),
            "shutdown park must clear execution_lease_expires_at: {}",
            rows[0]
        );
        assert!(rows[0]["terminalized_at"].is_null());

        let wait_query = gents_protocol::document_query::Query::select(
            gents_protocol::document_query::Selection::new().field(
                gents_protocol::document_query::fields::agent_request_backend_wait::WAIT_KIND,
            ),
        )
        .filter(gents_protocol::document_query::Filter::eq(
            gents_protocol::document_query::fields::agent_request_backend_wait::REQUEST_DOC_ID,
            request_doc_id.as_str(),
        ))
        .limit(1)
        .render();
        let wait_response = agent_access.read(&wait_query).await.unwrap();
        assert_eq!(
            wait_response["data"]["AgentRequestBackendWait"][0]["wait_kind"],
            "shutdown"
        );
    }
}

#[nuclei::test]
async fn generated_snapshot_demotions_preserve_healthy_agents() {
    use gents_automation::triggers::runtime_snapshot::{ResolvedRuntimeSnapshot, UnavailableAgent};
    use rapidhash::RapidHashMap;

    fn ids(value: &[u64]) -> Vec<String> {
        value.iter().map(|id| id.to_string()).collect()
    }

    fn sorted_ids<'a, K>(keys: K) -> Vec<u64>
    where
        K: Iterator<Item = &'a String>,
    {
        let mut ids = keys.map(|id| id.parse().unwrap()).collect::<Vec<u64>>();
        ids.sort();
        ids
    }

    let endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder("default")
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Refuse)
            .start()
            .unwrap();
    let fixture = held_runtime_fixture_with_status(
        "snapshot-demotion",
        "demotion-backend",
        endpoint.endpoint(),
        1,
        "healthy",
    )
    .await;
    let node = fixture.home.store.node.clone();
    let identity = fixture.home.store.node_identity.clone();
    let agent = crate::Gents::from_default_agent_documents(
        node.clone(),
        identity,
        crate::runtime::agent::DocumentRuntimeOptions {
            backend_admission: Some(fixture.home.backend_admission()),
            tool_ceiling: ToolCeiling::meta_only(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let baseline = startup::snapshot::resolve_startup_snapshot(&agent)
        .await
        .unwrap();
    let template = baseline.agents.values().next().unwrap();
    let template_tools = baseline.tool_configs.values().next().unwrap();
    let surface = baseline.tool_surfaces.values().next().unwrap();
    for case in gents_lean_vocab::families::contracts_snapshot_demotion::cases() {
        let input = &case.input;
        let runnable = ids(&input.runnable);
        let mut snapshot = ResolvedRuntimeSnapshot::from_parts(
            input.default_agent.to_string(),
            runnable
                .iter()
                .map(|id| {
                    let mut configured = template.as_ref().clone();
                    configured.agent_did = id.clone();
                    gents_tools::surface::AgentWithTools {
                        agent: Arc::new(configured),
                        tools: template_tools.clone(),
                    }
                })
                .collect(),
            runnable
                .iter()
                .map(|id| (id.clone(), surface.clone()))
                .collect(),
            ids(&input.unavailable)
                .into_iter()
                .map(|id| {
                    (
                        id,
                        UnavailableAgent::new(
                            AgentReadinessUnavailableReason::ToolSurfaceUnavailable,
                            "unavailable fixture resource",
                        ),
                    )
                })
                .collect::<RapidHashMap<_, _>>(),
        );
        snapshot.validate_node_readiness_source().unwrap();
        for id in ids(&input.demotions) {
            snapshot.demote_agent(
                &id,
                UnavailableAgent::new(
                    AgentReadinessUnavailableReason::ToolSurfaceUnavailable,
                    "unavailable fixture resource",
                ),
            );
        }
        let post_runnable = sorted_ids(snapshot.agents.keys());
        assert_eq!(
            sorted_ids(snapshot.tool_surfaces.keys()),
            post_runnable,
            "{input:?}"
        );
        case.check(
            gents_lean_vocab::families::contracts_snapshot_demotion::SnapshotDemotionOutput {
                post_runnable,
                post_unavailable: sorted_ids(snapshot.unavailable_agents.keys()),
                post_default_agent: snapshot.default_agent_did.parse().unwrap(),
                well_formed: snapshot.validate_node_readiness_source().is_ok(),
            },
        );
    }
    node.shutdown().await.expect("node shutdown");
}

async fn write_runtime_documents(
    access: &gents_store::config_client::ConfigAccess,
    documents: Vec<(gents_store::collection::Collection, Value)>,
) {
    use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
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
    access
        .transact_write("test.runtime.configure", |txn| {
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
}

/// A node with runtime schemas, an identity and a default agent backend
/// bound to the returned model endpoint, which the caller keeps alive.
async fn missing_plugin_node(
    label: &str,
) -> (
    AgentRuntimeHome,
    String,
    gents_inference::test_support::scripted_backend::ScriptedBackend,
) {
    let endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder("default")
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Refuse)
            .start()
            .unwrap();
    let fixture = held_runtime_fixture(
        &format!("startup-{label}"),
        &format!("backend-{label}"),
        endpoint.endpoint(),
    )
    .await;
    let node_did = fixture.home.store.node_identity.did().to_owned();
    (fixture, node_did, endpoint)
}

async fn documents_agent(fixture: &AgentRuntimeHome) -> (crate::Gents, tempfile::TempDir) {
    documents_agent_with_ceiling(fixture, ToolCeiling::meta_only()).await
}

/// [`documents_agent`] with a chosen tool ceiling, so a test can run host tools.
async fn documents_agent_with_ceiling(
    fixture: &AgentRuntimeHome,
    tool_ceiling: ToolCeiling,
) -> (crate::Gents, tempfile::TempDir) {
    let plugin_home = tempfile::tempdir().unwrap();
    let agent = crate::Gents::from_default_agent_documents(
        fixture.home.store.node.clone(),
        fixture.home.store.node_identity.clone(),
        crate::runtime::agent::DocumentRuntimeOptions {
            backend_admission: Some(fixture.home.backend_admission()),
            tool_ceiling,
            plugin_home: Some(plugin_home.path().to_path_buf()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    (agent, plugin_home)
}

fn agent_document(
    node_did: &str,
    binding: &gents_protocol::agent_identity::AgentIdentityBinding,
    default_agent_did: &str,
) -> (gents_store::collection::Collection, Value) {
    let agent_did = &binding.agent_did;
    (
        gents_store::collection::Collection::Agent,
        serde_json::json!({"node_did": node_did, "agent_did": agent_did,
            "creation_nonce": binding.creation_nonce,
            "context_id": format!("{agent_did}:context"),
            "inference_profile_id": format!("{default_agent_did}:inference")}),
    )
}

fn context_document(
    node_did: &str,
    agent_did: &str,
) -> (gents_store::collection::Collection, Value) {
    (
        gents_store::collection::Collection::AgentContext,
        serde_json::json!({"node_did": node_did, "context_id": format!("{agent_did}:context"),
            "tools_id": format!("{agent_did}:tools")}),
    )
}

fn tools_naming_missing_plugin(
    node_did: &str,
    tools_id: &str,
) -> (gents_store::collection::Collection, Value) {
    (
        gents_store::collection::Collection::Tools,
        serde_json::json!({"node_did": node_did, "tools_id": tools_id,
            "integrations": {"plugins": [{"plugin": "acme/missing_plugin"}]}}),
    )
}

#[nuclei::test]
async fn run_agent_starts_without_an_agent_whose_tools_name_a_missing_plugin() {
    let (fixture, node_did, _endpoint) = missing_plugin_node("missing-plugin").await;
    let node = fixture.home.store.node.clone();
    let identity = fixture.home.store.node_identity.clone();
    let default_agent_did = fixture.agent.did().to_owned();
    let broken_binding = gents_store::identity::provision_agent_identity_authorized(
        &node,
        identity.as_ref(),
        &fixture.home.user.did().parse().unwrap(),
    )
    .await
    .unwrap();
    let broken = broken_binding.agent_did.as_str();
    write_runtime_documents(
        &fixture.home.user_access,
        vec![
            agent_document(&node_did, &broken_binding, &default_agent_did),
            context_document(&node_did, broken),
            tools_naming_missing_plugin(&node_did, &format!("{broken}:tools")),
        ],
    )
    .await;
    let (agent, _plugin_home) = documents_agent(&fixture).await;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let handle = nuclei::spawn(agent.run(shutdown_rx));

    wait_for_runtime_process_state(node.as_ref(), &node_did, "ready").await;
    let readiness = fetch_node_readiness(node.as_ref(), &node_did).await;
    assert_eq!(readiness.process_state, NodeReadinessProcessState::Ready);
    let entry = |agent_did: &str| {
        readiness
            .agents
            .iter()
            .find(|entry| entry.agent_did == agent_did)
            .unwrap_or_else(|| panic!("{agent_did} readiness in {readiness:?}"))
            .clone()
    };
    assert_eq!(entry(&default_agent_did).state, AgentReadinessState::Ready);
    let broken_entry = entry(broken);
    assert_eq!(broken_entry.state, AgentReadinessState::Unavailable);
    assert_eq!(
        broken_entry.reason,
        Some(AgentReadinessUnavailableReason::ToolSurfaceUnavailable)
    );

    let broken_identity =
        gents_store::identity::resolve_agent_identity(identity.as_ref(), &broken_binding).unwrap();
    grant_held_agent_operations(&node, identity.as_ref(), broken_identity.as_ref()).await;
    let broken_access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        broken.parse().unwrap(),
        broken_identity.as_ref(),
    )
    .unwrap();
    create_user_agent_session(
        &fixture.home.user_access,
        &node_did,
        Some(broken),
        "session-missing-plugin",
        broken,
        Some(broken),
    )
    .await;
    let request_doc_id = create_held_agent_request(
        &node,
        &node_did,
        broken_identity.as_ref(),
        "req-missing-plugin",
        "session-missing-plugin",
        "hello",
    )
    .await;
    wait_for_held_request_state(&broken_access, &request_doc_id, "failed").await;
    let response = broken_access
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}, limit: 1) {{ failure_reason }} }}"#,
            escape_graphql_string(&request_doc_id),
        ))
        .await
        .unwrap();
    assert_eq!(
        response["data"]["AgentRequest"][0]["failure_reason"],
        "tool surface is unavailable"
    );

    let _ = shutdown_tx.send(true);
    nuclei::time::timeout(STARTUP_DEADLOCK_GUARD, handle)
        .await
        .expect("agent task should join")
        .expect("agent run should return ok");
}

fn tools_with_host_root(
    node_did: &str,
    tools_id: &str,
    root: &str,
) -> (gents_store::collection::Collection, Value) {
    (
        gents_store::collection::Collection::Tools,
        serde_json::json!({"node_did": node_did, "tools_id": tools_id,
            "host": {"root": root, "files": {"mode": "ReadOnly"}},
            "self_config": {"enable_self_config": false}}),
    )
}

/// Publish a WorkspaceRoot the Agent is not a reader of. WorkspaceRoot is not
/// part of the desired-state plan, so it is written directly as the owner.
async fn publish_workspace_root(
    node: &std::sync::Arc<defra_node::Node>,
    node_did: &str,
    root_path: &str,
) {
    // The fixture's user_access is the GraphQL route, which cannot carry the
    // local Agent signer a write needs; the owner's local access can.
    let access =
        gents_store::config_client::ConfigAccess::local_as(node.clone(), node_did.parse().unwrap());
    let response = access
        .write(
            "test.workspace.root",
            &format!(
                r#"mutation {{ create_WorkspaceRoot(input: {{node_did:"{}", root_path:"{}", enabled:true}}) {{_docID}} }}"#,
                gents_store::graphql::escape_graphql_string(node_did),
                gents_store::graphql::escape_graphql_string(root_path),
            ),
        )
        .await
        .unwrap();
    assert!(
        gents_store::graphql::created_doc_id(&response, "WorkspaceRoot").is_ok(),
        "the root is published: {response}"
    );
}

/// The reported failure, end to end: an Agent created apart from its Tools, with
/// host tools under a published root it holds no `reader` on. Startup demotes it
/// for that cause — not "tool surface is unavailable" — and the request's
/// rejection carries the grant, naming this node's `--home`.
#[nuclei::test]
async fn an_agent_with_host_tools_under_an_unread_root_is_rejected_with_the_grant() {
    let (fixture, node_did, _endpoint) = missing_plugin_node("reader-missing").await;
    let node = fixture.home.store.node.clone();
    let identity = fixture.home.store.node_identity.clone();
    let default_agent_did = fixture.agent.did().to_owned();
    let binding = gents_store::identity::provision_agent_identity_authorized(
        &node,
        identity.as_ref(),
        &fixture.home.user.did().parse().unwrap(),
    )
    .await
    .unwrap();
    let agent_did = binding.agent_did.clone();
    let root_dir = tempfile::tempdir().unwrap();
    let root_text = root_dir.path().to_string_lossy().into_owned();
    write_runtime_documents(
        &fixture.home.user_access,
        vec![
            agent_document(&node_did, &binding, &default_agent_did),
            context_document(&node_did, &agent_did),
            tools_with_host_root(&node_did, &format!("{agent_did}:tools"), &root_text),
        ],
    )
    .await;
    publish_workspace_root(&node, &node_did, &root_text).await;
    let (agent, plugin_home) =
        documents_agent_with_ceiling(&fixture, ToolCeiling::readonly_at(root_dir.path())).await;
    let home_text = plugin_home.path().to_string_lossy().into_owned();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let handle = nuclei::spawn(agent.run(shutdown_rx));

    wait_for_runtime_process_state(node.as_ref(), &node_did, "ready").await;
    let readiness = fetch_node_readiness(node.as_ref(), &node_did).await;
    let entry = readiness
        .agents
        .iter()
        .find(|entry| entry.agent_did == agent_did)
        .unwrap_or_else(|| panic!("{agent_did} readiness in {readiness:?}"))
        .clone();
    assert_eq!(entry.state, AgentReadinessState::Unavailable);
    assert_eq!(
        entry.reason,
        Some(AgentReadinessUnavailableReason::WorkspaceRootReaderMissing),
        "the cause is the missing reader, not the generic surface: {entry:?}"
    );

    let agent_identity =
        gents_store::identity::resolve_agent_identity(identity.as_ref(), &binding).unwrap();
    grant_held_agent_operations(&node, identity.as_ref(), agent_identity.as_ref()).await;
    let agent_access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        agent_did.parse().unwrap(),
        agent_identity.as_ref(),
    )
    .unwrap();
    create_user_agent_session(
        &fixture.home.user_access,
        &node_did,
        Some(&agent_did),
        "session-reader-missing",
        &agent_did,
        Some(&agent_did),
    )
    .await;
    let request_doc_id = create_held_agent_request(
        &node,
        &node_did,
        agent_identity.as_ref(),
        "req-reader-missing",
        "session-reader-missing",
        "hello",
    )
    .await;
    wait_for_held_request_state(&agent_access, &request_doc_id, "failed").await;
    let response = agent_access
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}, limit: 1) {{ failure_reason }} }}"#,
            escape_graphql_string(&request_doc_id),
        ))
        .await
        .unwrap();
    let failure_reason = response["data"]["AgentRequest"][0]["failure_reason"]
        .as_str()
        .expect("a rejection states its reason")
        .to_owned();
    assert!(
        failure_reason.contains("it is not a reader of"),
        "the rejection names the cause: {failure_reason}"
    );
    assert!(
        !failure_reason.contains(&root_text),
        "the rejection must not leak unreadable published host paths: {failure_reason}"
    );
    assert!(
        failure_reason.contains(&agent_did),
        "the rejection names the Agent: {failure_reason}"
    );
    assert!(
        failure_reason.contains(&format!("--home {home_text}")),
        "the rejection's grant applies to this node: {failure_reason}"
    );
    assert_ne!(failure_reason, "tool surface is unavailable");
    assert_eq!(
        gents_protocol::node_readiness::unavailable_rejection_reason(&failure_reason),
        Some(AgentReadinessUnavailableReason::WorkspaceRootReaderMissing),
        "a client classifies the rejection as the reader cause: {failure_reason}"
    );

    let _ = shutdown_tx.send(true);
    nuclei::time::timeout(STARTUP_DEADLOCK_GUARD, handle)
        .await
        .expect("agent task should join")
        .expect("agent run should return ok");
}

#[nuclei::test]
async fn agent_create_with_root_grants_reader_and_first_request_runs_host_tool() {
    use gents_inference::test_support::scripted_backend::{
        ScriptedBackend, StreamPlan, StreamResponse,
    };
    use gents_protocol::operations::agent::{AgentCreateInput, AgentCreateOperation};
    use gents_protocol::operations::StringUpdate;

    let root_dir = tempfile::tempdir().expect("workspace root dir");
    let root_text =
        gents_session::workspace::root_resolution::resolve_configured_tool_root(root_dir.path())
            .expect("canonical root")
            .to_string_lossy()
            .into_owned();

    let marker = "create-root-first-turn";
    let backend = ScriptedBackend::start_with_plans(
        "default",
        vec![StreamPlan::new(
            marker,
            vec![
                StreamResponse::tool_call(
                    "call-write-1",
                    gents_protocol::tool_names::WRITE_FILE_TOOL_NAME,
                    r#"{"path":"created.txt","content":"hello from first turn"}"#,
                ),
                StreamResponse::text("wrote created.txt"),
            ],
        )],
    )
    .expect("start scripted backend");

    let fixture = AgentRuntimeHome::start(
        "agent-create-root-e2e",
        None,
        backend.endpoint(),
        2,
        "healthy",
    )
    .await;
    let node = fixture.home.store.node.clone();
    let identity = fixture.home.store.node_identity.clone();
    let node_did = fixture.home.node_did().to_owned();
    let default_agent_did = fixture.agent.did().to_owned();
    let profile_id = format!("{default_agent_did}:inference");
    gents_session::surface_root::root_publication::set_workspace_root(
        &fixture.home.user_access,
        &node_did,
        &root_text,
        Some("Test workspace"),
        true,
    )
    .await
    .expect("publish workspace root");

    let (agent, _plugin_home) =
        documents_agent_with_ceiling(&fixture, ToolCeiling::readwrite(root_dir.path())).await;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let handle = nuclei::spawn(agent.run(shutdown_rx));
    wait_for_runtime_process_state(node.as_ref(), &node_did, "ready").await;

    let new_binding = fixture.home.provision_agent().await;
    let new_agent_did = new_binding.agent_did.clone();
    let receipt = gents_session::operations::agent::create(
        &fixture.home.user_access,
        &node_did,
        new_binding.clone(),
        &AgentCreateInput {
            operation: AgentCreateOperation::Create,
            clone_from: None,
            context_id: None,
            display_name: "Writer".to_owned(),
            description: StringUpdate::Omitted,
            system_prompt: StringUpdate::Set("Write files under the workspace.".to_owned()),
            profile_id,
            preset: Some("write".to_owned()),
            root: StringUpdate::Set(root_text.clone()),
            make_default: false,
        },
        &Default::default(),
    )
    .await
    .expect("agent create with --root succeeds");
    assert!(receipt.host_root_access.is_none(), "{receipt:?}");
    assert_eq!(receipt.granted_workspace_roots, vec![root_text]);

    let new_agent_identity =
        gents_store::identity::resolve_agent_identity(identity.as_ref(), &new_binding)
            .expect("resolve new agent identity");
    let agent_access = fixture.access_for_agent(new_agent_identity.as_ref());
    let spec = gents_session::request::lifecycle::RequestSpec::new(
        gents_protocol::request_admission::RequestPurpose::Normal,
        gents_session::request::lifecycle::RequestIdentity {
            request_id: "req-create-first-turn".into(),
            node_did: node_did.clone(),
            requester_did: Some(fixture.home.user.did().to_owned()),
            agent_did: new_agent_did.clone(),
            session_id: "session-create-first-turn".into(),
            content: marker.into(),
            execution_origin: gents_session::request::lifecycle::ExecutionOrigin::Interactive,
            created_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        },
        gents_protocol::request_admission::AgentRequestAdmissionRecord::client(
            fixture.home.user.did(),
        ),
    );
    let create_req = gents_session::request::lifecycle::build_signed_client_request(
        &fixture.home.user_access,
        spec,
        gents_session::request::lifecycle::RequestSigner::Identity(&fixture.home.user),
    )
    .await
    .expect("build signed client request");
    gents_session::request::lifecycle::submit_client_request(
        &fixture.home.user_access,
        &create_req,
    )
    .await
    .expect("submit first request to newly created agent");
    let request_doc_id = agent_access
        .execute(r#"{ AgentRequest(filter: {request_id: {_eq: "req-create-first-turn"}}, limit: 1) { _docID } }"#)
        .await
        .unwrap()["data"]["AgentRequest"][0]["_docID"]
        .as_str()
        .expect("submitted request doc id")
        .to_owned();

    wait_for_held_request_state(&agent_access, &request_doc_id, "completed").await;
    assert_eq!(
        std::fs::read_to_string(root_dir.path().join("created.txt")).expect("written file"),
        "hello from first turn"
    );

    let _ = shutdown_tx.send(true);
    nuclei::time::timeout(STARTUP_DEADLOCK_GUARD, handle)
        .await
        .expect("agent task should join")
        .expect("agent run should return ok");
}

#[nuclei::test]
async fn workspace_root_grant_reader_takes_effect_on_immediately_next_request() {
    use gents_inference::test_support::scripted_backend::{
        ScriptedBackend, StreamPlan, StreamResponse,
    };

    let root_dir = tempfile::tempdir().expect("workspace root dir");
    std::fs::write(root_dir.path().join("note.txt"), "granted root content").expect("seed file");
    let root_text =
        gents_session::workspace::root_resolution::resolve_configured_tool_root(root_dir.path())
            .expect("canonical root")
            .to_string_lossy()
            .into_owned();

    let marker = "immediate-after-grant";
    let backend = ScriptedBackend::start_with_plans(
        "default",
        vec![StreamPlan::new(
            marker,
            vec![
                StreamResponse::tool_call(
                    "call-read-1",
                    gents_protocol::tool_names::READ_FILE_TOOL_NAME,
                    r#"{"path":"note.txt"}"#,
                ),
                StreamResponse::text("read note.txt"),
            ],
        )],
    )
    .expect("start scripted backend");

    let fixture = AgentRuntimeHome::start(
        "grant-reader-immediate",
        None,
        backend.endpoint(),
        2,
        "healthy",
    )
    .await;
    let node = fixture.home.store.node.clone();
    let identity = fixture.home.store.node_identity.clone();
    let node_did = fixture.home.node_did().to_owned();
    let default_agent_did = fixture.agent.did().to_owned();
    let binding = fixture.home.provision_agent().await;
    let agent_did = binding.agent_did.clone();
    write_runtime_documents(
        &fixture.home.user_access,
        vec![
            agent_document(&node_did, &binding, &default_agent_did),
            context_document(&node_did, &agent_did),
            tools_with_host_root(&node_did, &format!("{agent_did}:tools"), &root_text),
        ],
    )
    .await;
    gents_session::surface_root::root_publication::set_workspace_root(
        &fixture.home.user_access,
        &node_did,
        &root_text,
        Some("Test workspace"),
        true,
    )
    .await
    .expect("publish workspace root");

    let (agent, _plugin_home) =
        documents_agent_with_ceiling(&fixture, ToolCeiling::readonly_at(root_dir.path())).await;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let handle = nuclei::spawn(agent.run(shutdown_rx));

    wait_for_runtime_process_state(node.as_ref(), &node_did, "ready").await;
    let readiness = fetch_node_readiness(node.as_ref(), &node_did).await;
    let entry = readiness
        .agents
        .iter()
        .find(|entry| entry.agent_did == agent_did)
        .expect("ungranted agent in readiness");
    assert_eq!(
        entry.reason,
        Some(AgentReadinessUnavailableReason::WorkspaceRootReaderMissing),
        "agent starts demoted before grant: {entry:?}"
    );

    let agent_identity =
        gents_store::identity::resolve_agent_identity(identity.as_ref(), &binding).unwrap();
    let agent_access = fixture.access_for_agent(agent_identity.as_ref());

    gents_session::surface_root::root_publication::grant_workspace_root_reader(
        &fixture.home.user_access,
        &root_text,
        &agent_did,
    )
    .await
    .expect("grant workspace root reader");
    let spec = gents_session::request::lifecycle::RequestSpec::new(
        gents_protocol::request_admission::RequestPurpose::Normal,
        gents_session::request::lifecycle::RequestIdentity {
            request_id: "req-immediate-after-grant".into(),
            node_did: node_did.clone(),
            requester_did: Some(fixture.home.user.did().to_owned()),
            agent_did: agent_did.clone(),
            session_id: "session-immediate-after-grant".into(),
            content: marker.into(),
            execution_origin: gents_session::request::lifecycle::ExecutionOrigin::Interactive,
            created_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        },
        gents_protocol::request_admission::AgentRequestAdmissionRecord::client(
            fixture.home.user.did(),
        ),
    );
    let create_req = gents_session::request::lifecycle::build_signed_client_request(
        &fixture.home.user_access,
        spec,
        gents_session::request::lifecycle::RequestSigner::Identity(&fixture.home.user),
    )
    .await
    .expect("build signed client request");
    gents_session::request::lifecycle::submit_client_request(
        &fixture.home.user_access,
        &create_req,
    )
    .await
    .expect("submit immediate request after grant");
    let request_doc_id = agent_access
        .execute(r#"{ AgentRequest(filter: {request_id: {_eq: "req-immediate-after-grant"}}, limit: 1) { _docID } }"#)
        .await
        .unwrap()["data"]["AgentRequest"][0]["_docID"]
        .as_str()
        .expect("submitted request doc id")
        .to_owned();

    wait_for_held_request_state(&agent_access, &request_doc_id, "completed").await;
    let bodies = backend.observed_turn_completion_bodies();
    assert!(
        bodies
            .iter()
            .any(|body| body.to_string().contains("granted root content")),
        "the immediately next request must execute read_file and observe the file content: {bodies:?}"
    );

    let _ = shutdown_tx.send(true);
    nuclei::time::timeout(STARTUP_DEADLOCK_GUARD, handle)
        .await
        .expect("agent task should join")
        .expect("agent run should return ok");
}

#[nuclei::test]
async fn run_agent_fails_when_every_agent_names_a_missing_plugin() {
    let (fixture, node_did, _endpoint) = missing_plugin_node("all-missing-plugin").await;
    let tools_id = format!("{}:tools", fixture.agent.did());
    write_runtime_documents(
        &fixture.home.user_access,
        vec![tools_naming_missing_plugin(&node_did, &tools_id)],
    )
    .await;
    let (agent, _plugin_home) = documents_agent(&fixture).await;

    let (_shutdown_tx, shutdown_rx) = watch::channel(false);
    let error = agent
        .run(shutdown_rx)
        .await
        .expect_err("startup must refuse when no agent is runnable");
    let error_text = format!("{error:#}");
    assert!(
        error_text.contains("no runnable agents at startup due to invalid configuration")
            && error_text.contains("tool surface is unavailable"),
        "unexpected startup error: {error_text}"
    );
    assert!(
        !error_text.contains("acme/missing_plugin"),
        "private diagnostics leaked through the startup error: {error_text}"
    );
}

#[nuclei::test]
async fn startup_tool_admission_cascade_follows_the_lean_model() {
    use gents_lean_vocab::families::tool_admission_startup_cascade;
    for case in gents_lean_vocab::families::tool_admission_startup_cascade::cases::<
        String,
        AgentReadinessUnavailableReason,
    >() {
        let (fixture, node_did, _endpoint) = missing_plugin_node("demotion-cascade").await;
        let node = fixture.home.store.node.clone();
        let identity = fixture.home.store.node_identity.clone();
        let default_agent_did = fixture.agent.did().to_owned();
        let target_binding = gents_store::identity::provision_agent_identity_authorized(
            &node,
            identity.as_ref(),
            &fixture.home.user.did().parse().unwrap(),
        )
        .await
        .unwrap();
        let caller_binding = gents_store::identity::provision_agent_identity_authorized(
            &node,
            identity.as_ref(),
            &fixture.home.user.did().parse().unwrap(),
        )
        .await
        .unwrap();
        let target = target_binding.agent_did.as_str();
        let caller = caller_binding.agent_did.as_str();
        let target_tools = match case.input.admission.as_str() {
            "fails_to_build" => tools_naming_missing_plugin(&node_did, &format!("{target}:tools")),
            "builds" => (
                gents_store::collection::Collection::Tools,
                serde_json::json!({"node_did": node_did, "tools_id": format!("{target}:tools")}),
            ),
            other => panic!("unmodeled tool admission {other}"),
        };
        write_runtime_documents(
            &fixture.home.user_access,
            vec![
                agent_document(&node_did, &target_binding, &default_agent_did),
                context_document(&node_did, target),
                target_tools,
                agent_document(&node_did, &caller_binding, &default_agent_did),
                context_document(&node_did, caller),
                (
                    gents_store::collection::Collection::Tools,
                    serde_json::json!({"node_did": node_did, "tools_id": format!("{caller}:tools"),
                        "agents": {"target_ids": ["target-web-persona"], "enabled": true}}),
                ),
                (
                    gents_store::collection::Collection::AgentTarget,
                    serde_json::json!({"node_did": node_did, "target_id": "target-web-persona",
                        "target_node_did": node_did, "agent_did": target, "name": "web"}),
                ),
                (
                    gents_store::collection::Collection::Task,
                    serde_json::json!({"node_did": node_did, "task_id": "task-web", "agent_did": target,
                        "prompt_template": "tick", "enabled": true}),
                ),
                (
                    gents_store::collection::Collection::Schedule,
                    serde_json::json!({"node_did": node_did, "schedule_id": "schedule-web",
                        "cadence": {"kind": "interval", "interval_secs": 300}}),
                ),
                (
                    gents_store::collection::Collection::Trigger,
                    serde_json::json!({"node_did": node_did, "trigger_id": "trigger-web", "task_id": "task-web",
                        "source": {"kind": "schedule", "schedule_id": "schedule-web"}, "enabled": true}),
                ),
            ],
        )
        .await;
        let (agent, _plugin_home) = documents_agent(&fixture).await;
        let tool_runtime = gents_tools::surface::ToolRuntimeContext::new_with_node_did(
            agent.node.clone(),
            agent.mcp_pool.clone(),
            gents_session::mcp::health::ServiceHealthMap::new(),
            agent.local_hostname.clone(),
            agent.local_subnet.clone(),
            node_did.clone(),
            Some(identity.clone()),
        )
        .with_plugins(agent.plugins().clone());

        let mut snapshot = startup::snapshot::resolve_startup_snapshot(&agent)
            .await
            .unwrap();
        startup::snapshot::validate_startup_snapshot(
            &agent,
            &tool_runtime,
            &mut snapshot,
            nuclei::time::Instant::now() + gents_tools::surface::PUBLICATION_WAIT,
        )
        .await
        .unwrap();
        assert!(snapshot.agents.contains_key(caller));
        case.check(tool_admission_startup_cascade::CascadeOutput {
            runnable: snapshot.agents.contains_key(target),
            reason: snapshot
                .unavailable_agents
                .get(target)
                .map(|unavailable| unavailable.public_reason),
            offered_as_target: snapshot.tool_surfaces[caller]
                .agent_targets()
                .iter()
                .any(|offered| offered.agent_did == target),
            task_active: snapshot.active_tasks.contains_key("task-web"),
            schedule_active: snapshot.active_schedules.contains_key("trigger-web"),
            schedule_unavailable: snapshot.unavailable_schedules.contains("trigger-web"),
        });
    }
}

#[nuclei::test(threads = 4)]
async fn storage_full_readiness_writes_do_not_fail_or_stall_shutdown() {
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder("default")
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Refuse)
            .start()
            .unwrap();
    let fixture = held_runtime_fixture_with_status(
        "shutdown-storage-full",
        "backend-shutdown-storage-full",
        mock_endpoint.endpoint(),
        1,
        "healthy",
    )
    .await;
    let node = fixture.home.store.node.clone();
    let identity = fixture.home.store.node_identity.clone();
    let agent = crate::Gents::from_default_agent_documents(
        node.clone(),
        identity.clone(),
        crate::runtime::agent::DocumentRuntimeOptions {
            backend_admission: Some(fixture.home.backend_admission()),
            tool_ceiling: ToolCeiling::meta_only(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let storage_fault = agent.storage_fault();
    let writer = Arc::new(StorageFullAfterReadyWriter::default());
    let ready = writer.clone();

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let run = nuclei::spawn(super::startup::run_agent_with_readiness_writer(
        agent,
        shutdown_rx,
        writer.clone(),
        Duration::from_millis(1),
    ));

    nuclei::time::timeout(STARTUP_DEADLOCK_GUARD, async {
        while !ready.ready_seen.load(std::sync::atomic::Ordering::SeqCst) {
            let notified = ready.ready.notified();
            if ready.ready_seen.load(std::sync::atomic::Ordering::SeqCst) {
                break;
            }
            notified.await;
        }
    })
    .await
    .expect("runtime must publish Ready before the store latches");

    let _ = shutdown_tx.send(true);
    nuclei::time::timeout(STARTUP_DEADLOCK_GUARD, run)
        .await
        .expect("teardown must be bounded when readiness writes fail")
        .expect("an unwritable store is the incident, not a teardown failure");

    assert!(
        storage_fault.is_unavailable(),
        "the refused readiness writes must leave an observable storage fault"
    );
}

#[nuclei::test]
async fn run_agent_in_recovery_mode_fences_admission_and_records_startup_recovery() {
    let fixture = held_runtime_fixture_with_status(
        "recovery-mode-fencing",
        "backend-recovery-mode",
        "http://127.0.0.1:9/v1",
        1,
        "healthy",
    )
    .await;
    let node = fixture.home.store.node.clone();
    let identity = fixture.home.store.node_identity.clone();
    let observer = Arc::new(RecordingProcessObserver::default());
    let agent = crate::Gents::from_default_agent_documents(
        node.clone(),
        identity.clone(),
        crate::runtime::agent::DocumentRuntimeOptions {
            backend_admission: Some(fixture.home.backend_admission()),
            tool_ceiling: ToolCeiling::meta_only(),
            process_state_observer: Some(observer.clone()),
            recovery_mode: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(agent.is_recovery_mode());
    let agent_probe = agent.clone();

    let agent_access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        fixture.agent.did().parse().unwrap(),
        fixture.agent.as_ref(),
    )
    .unwrap();
    create_user_agent_session(
        &fixture.home.user_access,
        identity.did(),
        Some(fixture.agent.did()),
        "session-recovery-fenced",
        fixture.agent.did(),
        Some(fixture.agent.did()),
    )
    .await;
    let request_doc_id = create_held_agent_request(
        &node,
        identity.did(),
        fixture.agent.as_ref(),
        "req-recovery-fenced",
        "session-recovery-fenced",
        "must remain pending in recovery mode",
    )
    .await;

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let handle = nuclei::spawn(agent.run(shutdown_rx));

    nuclei::time::timeout(
        STARTUP_DEADLOCK_GUARD,
        observer.wait_for(crate::runtime::agent::ProcessLifecycleState::Recovering),
    )
    .await
    .unwrap_or_else(|_| {
        panic!(
            "recovery mode runtime did not notify Recovering; observed: {:?}",
            observer.states()
        )
    });

    assert!(
        !observer.contains(crate::runtime::agent::ProcessLifecycleState::Ready),
        "fenced recovery mode must never transition to Ready"
    );
    assert!(
        agent_probe.last_startup_recovery().is_some(),
        "fenced recovery mode must record the startup recovery report"
    );
    let readiness = fetch_node_readiness(node.as_ref(), identity.did()).await;
    assert_eq!(
        readiness.process_state,
        NodeReadinessProcessState::Recovering,
        "fenced recovery mode must durably publish Recovering readiness"
    );

    nuclei::task::yield_now().await;
    wait_for_held_request_state(&agent_access, &request_doc_id, "pending").await;

    let _ = shutdown_tx.send(true);
    nuclei::time::timeout(STARTUP_DEADLOCK_GUARD, handle)
        .await
        .expect("recovery mode runtime should shut down cleanly")
        .expect("recovery mode run should return ok");

    assert_eq!(
        observer.states(),
        vec![
            crate::runtime::agent::ProcessLifecycleState::Recovering,
            crate::runtime::agent::ProcessLifecycleState::ShuttingDown,
            crate::runtime::agent::ProcessLifecycleState::Shutdown,
        ]
    );
    let status = fetch_runtime_status(node.as_ref(), identity.did()).await;
    assert_eq!(status.process_state, "shutdown");
}

pub(super) async fn set_sampling(fixture: &AgentRuntimeHome, sampling: Option<&'static str>) {
    let profile_id = format!("{}:inference", fixture.agent.did());
    let did = fixture.home.store.node_identity.did().to_owned();
    fixture.home.user_access.transact_write("test.missing_sampling", |txn| {
            let did = &did;
            let profile_id = &profile_id;
            Box::pin(async move {
                let (doc_id, _) = gents_documents::read_desired_state_record_in_txn(
                    txn, gents_store::collection::Collection::InferenceProfile, did, profile_id,
                ).await?.expect("installed profile");
                let mutation = format!(r#"mutation($input: InferenceProfileMutationInputArg!) {{ update_InferenceProfile(docID: "{}", input: $input) {{ _docID }} }}"#, escape_graphql_string(&doc_id));
                txn.execute_client_signed_update(&mutation, &serde_json::json!({"input":{"sampling_id":sampling}}), gents_protocol::schemas::INFERENCE_PROFILE).await?;
                Ok::<_, anyhow::Error>(())
            })
        }).await.unwrap();
}
