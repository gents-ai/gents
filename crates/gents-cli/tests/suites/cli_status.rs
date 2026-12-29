use crate::support::*;

use std::fs;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::Value;
use uuid::Uuid;

#[nuclei::test(threads = 2)]
async fn status_reads_local_runtime_context_by_default() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;

    let model_name = format!("mock-status-model-{}", Uuid::new_v4().simple());
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;

    let port = allocate_port()?;
    let agent_name = format!("cli-status-{}", Uuid::new_v4().simple());
    let graphql = graphql_url(port);

    let init = run_init_json(
        &home_dir,
        &[
            "--node-name",
            &agent_name,
            "--model-name",
            &model_name,
            "--inference-url",
            mock_endpoint.endpoint(),
        ],
    )?;
    let node_did = node_did_from_init(&init)?;
    let mut serve = spawn_server(&home_dir, port)?;
    wait_for_port(port, &mut serve)?;
    wait_for_runtime_ready(&graphql, &node_did, Duration::from_secs(30)).await?;
    wait_for_runtime_quiescence(&graphql, &node_did, 1, Duration::from_millis(200)).await?;
    wait_for_runtime_state_graphql(&home_dir, &graphql, Duration::from_secs(30)).await?;

    let output = run_cli_json(&home_dir, &["status"])?;
    assert_eq!(
        output.get("node_did").and_then(Value::as_str),
        Some(node_did.as_str())
    );
    assert_eq!(
        output
            .pointer("/runtime/process_state")
            .and_then(Value::as_str),
        None,
        "NodeRuntime is diagnostics-only; readiness owns process state"
    );
    assert_eq!(
        output.get("process_state").and_then(Value::as_str),
        Some("ready")
    );
    let reconcile_phase = output
        .get("reconcile_phase")
        .and_then(Value::as_str)
        .context("status omitted reconcile_phase")?;
    assert!(
        matches!(
            reconcile_phase,
            "idle" | "debouncing" | "resolving" | "diffing" | "applying"
        ),
        "status returned an unknown reconcile phase: {output}"
    );
    assert_eq!(
        output.get("runnable_agent_count").and_then(Value::as_i64),
        Some(1),
        "status: {output}"
    );
    assert_eq!(
        output.get("graphql").and_then(Value::as_str),
        Some(graphql.as_str())
    );

    Ok(())
}

#[nuclei::test(threads = 2)]
async fn status_includes_p2p_runtime_info() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;

    let model_name = format!("mock-p2p-status-model-{}", Uuid::new_v4().simple());
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;

    let port = allocate_port()?;
    let agent_name = format!("cli-p2p-status-{}", Uuid::new_v4().simple());
    let graphql = graphql_url(port);

    let init = run_init_json(
        &home_dir,
        &[
            "--node-name",
            &agent_name,
            "--model-name",
            &model_name,
            "--inference-url",
            mock_endpoint.endpoint(),
        ],
    )?;
    let node_did = node_did_from_init(&init)?;
    let (mut serve, _) = spawn_server_with_ready_json(
        &home_dir,
        port,
        &["--p2p-bind-addr", "127.0.0.1", "--p2p-port", "0"],
        &[],
    )?;
    wait_for_port(port, &mut serve)?;
    wait_for_runtime_ready(&graphql, &node_did, Duration::from_secs(30)).await?;
    wait_for_runtime_state_graphql(&home_dir, &graphql, Duration::from_secs(30)).await?;

    let output = run_cli_json(&home_dir, &["status"])?;
    assert_eq!(
        output.get("p2p_transport").and_then(Value::as_str),
        Some("pinc")
    );
    assert_eq!(
        output.pointer("/p2p/p2p_transport").and_then(Value::as_str),
        Some("pinc")
    );
    assert_eq!(
        output.get("p2p_enabled").and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        output.get("p2p_broadcast_state").and_then(Value::as_str),
        Some("idle_no_peers")
    );
    assert_eq!(
        output
            .pointer("/p2p/p2p_broadcast_state")
            .and_then(Value::as_str),
        Some("idle_no_peers")
    );
    assert_eq!(
        output
            .get("p2p_enrolled_peer_count")
            .and_then(Value::as_u64),
        Some(0)
    );
    assert_eq!(output.get("p2p_hub_count").and_then(Value::as_u64), Some(0));
    assert!(output
        .get("p2p_broadcast_note")
        .and_then(Value::as_str)
        .is_some_and(|note| note.contains("periodic peer heartbeats are idle")));
    assert!(output
        .get("p2p_peer_id")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.is_empty()));
    assert!(output
        .get("p2p_listen_addresses")
        .and_then(Value::as_array)
        .is_some_and(|rows| !rows.is_empty()));
    assert!(output
        .get("p2p_shareable_address")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.is_empty()));
    assert!(output
        .pointer("/p2p/p2p_shareable_address")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.is_empty()));
    assert_eq!(
        output
            .pointer("/p2p_admission/max_pending_dags")
            .and_then(Value::as_u64),
        Some(p2p::sync::DEFAULT_MAX_PENDING_DAGS as u64)
    );
    assert_eq!(
        output
            .pointer("/p2p_admission/max_concurrent_push_tasks")
            .and_then(Value::as_u64),
        Some(p2p::sync::DEFAULT_MAX_CONCURRENT_PUSH_TASKS as u64)
    );
    assert_eq!(
        output
            .pointer("/p2p/p2p_admission/max_pending_dags")
            .and_then(Value::as_u64),
        Some(p2p::sync::DEFAULT_MAX_PENDING_DAGS as u64)
    );

    let response = net::http::Client::new(gents_store::test_support::test_edge())
        .get(format!("http://127.0.0.1:{port}/metrics"))
        .header(
            net::http::header::AUTHORIZATION,
            crate::support::graphql::node_principal_endpoint(&graphql)
                .runtime_authorization()
                .await?
                .context("missing fixture operator")?,
        )
        .send()
        .await
        .context("GET /metrics")?;
    let status = response.status();
    let metrics = response.text().await.context("/metrics body")?;
    anyhow::ensure!(status.is_success(), "/metrics returned {status}: {metrics}");
    assert!(
        metrics.contains("gents_p2p_enabled 1"),
        "metrics missing p2p_enabled: {metrics}"
    );
    assert!(
        metrics.contains(&format!(
            "gents_p2p_admission_max_pending_dags {}",
            p2p::sync::DEFAULT_MAX_PENDING_DAGS
        )),
        "metrics missing pending-dag admission: {metrics}"
    );
    assert!(
        metrics.contains(&format!(
            "gents_p2p_admission_max_concurrent_push_tasks {}",
            p2p::sync::DEFAULT_MAX_CONCURRENT_PUSH_TASKS
        )),
        "metrics missing push-task admission: {metrics}"
    );

    Ok(())
}

#[nuclei::test(threads = 2)]
async fn status_and_metrics_surface_overridden_p2p_admission_knobs() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;

    let model_name = format!("mock-p2p-admission-model-{}", Uuid::new_v4().simple());
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;

    let port = allocate_port()?;
    let agent_name = format!("cli-p2p-admission-{}", Uuid::new_v4().simple());
    let graphql = graphql_url(port);

    let init = run_init_json(
        &home_dir,
        &[
            "--node-name",
            &agent_name,
            "--model-name",
            &model_name,
            "--inference-url",
            mock_endpoint.endpoint(),
        ],
    )?;
    let node_did = node_did_from_init(&init)?;
    let (mut serve, ready) = spawn_server_with_ready_json(
        &home_dir,
        port,
        &[
            "--p2p-bind-addr",
            "127.0.0.1",
            "--p2p-port",
            "0",
            "--p2p-max-pending-dags",
            "17",
            "--p2p-max-concurrent-push-tasks",
            "3",
            "--p2p-max-concurrent-dag-fetches",
            "5",
            "--p2p-rate-limit-burst",
            "111",
            "--p2p-rate-limit-rate",
            "22.5",
        ],
        &[],
    )?;
    wait_for_port(port, &mut serve)?;
    wait_for_runtime_ready(&graphql, &node_did, Duration::from_secs(30)).await?;
    wait_for_runtime_state_graphql(&home_dir, &graphql, Duration::from_secs(30)).await?;

    assert_eq!(
        ready
            .pointer("/p2p_admission/max_pending_dags")
            .and_then(Value::as_u64),
        Some(17),
        "ready JSON: {ready}"
    );
    assert_eq!(
        ready
            .pointer("/p2p_admission/max_concurrent_push_tasks")
            .and_then(Value::as_u64),
        Some(3),
        "ready JSON: {ready}"
    );

    let output = run_cli_json(&home_dir, &["status"])?;
    assert_eq!(
        output
            .pointer("/p2p_admission/max_pending_dags")
            .and_then(Value::as_u64),
        Some(17),
        "status: {output}"
    );
    assert_eq!(
        output
            .pointer("/p2p_admission/max_concurrent_push_tasks")
            .and_then(Value::as_u64),
        Some(3),
        "status: {output}"
    );
    assert_eq!(
        output
            .pointer("/p2p_admission/max_concurrent_dag_fetches")
            .and_then(Value::as_u64),
        Some(5),
        "status: {output}"
    );
    assert_eq!(
        output
            .pointer("/p2p_admission/rate_limit_burst")
            .and_then(Value::as_u64),
        Some(111),
        "status: {output}"
    );
    assert_eq!(
        output
            .pointer("/p2p_admission/rate_limit_rate")
            .and_then(Value::as_f64),
        Some(22.5),
        "status: {output}"
    );

    let response = net::http::Client::new(gents_store::test_support::test_edge())
        .get(format!("http://127.0.0.1:{port}/metrics"))
        .header(
            net::http::header::AUTHORIZATION,
            crate::support::graphql::node_principal_endpoint(&graphql)
                .runtime_authorization()
                .await?
                .context("missing fixture operator")?,
        )
        .send()
        .await
        .context("GET /metrics")?;
    let status = response.status();
    let metrics = response.text().await.context("/metrics body")?;
    anyhow::ensure!(status.is_success(), "/metrics returned {status}: {metrics}");
    for needle in [
        "gents_p2p_admission_max_pending_dags 17",
        "gents_p2p_admission_max_concurrent_push_tasks 3",
        "gents_p2p_admission_max_concurrent_dag_fetches 5",
        "gents_p2p_admission_rate_limit_burst 111",
        "gents_p2p_admission_rate_limit_rate 22.5",
    ] {
        assert!(
            metrics.contains(needle),
            "metrics missing `{needle}`: {metrics}"
        );
    }

    Ok(())
}

#[nuclei::test(threads = 2)]
async fn status_liveness_surfaces_expired_processing_request_and_running_tool() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;

    let model_name = format!("mock-liveness-model-{}", Uuid::new_v4().simple());
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;

    let port = allocate_port()?;
    let agent_name = format!("cli-liveness-{}", Uuid::new_v4().simple());
    let graphql = graphql_url(port);

    let init = run_init_json(
        &home_dir,
        &[
            "--node-name",
            &agent_name,
            "--model-name",
            &model_name,
            "--inference-url",
            mock_endpoint.endpoint(),
        ],
    )?;
    let node_did = node_did_from_init(&init)?;
    let mut serve = spawn_server(&home_dir, port)?;
    wait_for_port(port, &mut serve)?;
    wait_for_runtime_ready(&graphql, &node_did, Duration::from_secs(30)).await?;
    wait_for_runtime_state_graphql(&home_dir, &graphql, Duration::from_secs(30)).await?;

    let stuck_request_id = format!("stuck-req-{}", Uuid::new_v4().simple());
    let stuck_session_id = format!("stuck-session-{}", Uuid::new_v4().simple());
    let stuck_tool_call_key = format!("stuck-tc-{}", Uuid::new_v4().simple());
    let stuck_tool_call_id = format!("toolcall-{}", Uuid::new_v4().simple());

    graphql_query(
        &graphql,
        &format!(
            r#"mutation {{
                create_AgentRequest(input: {{purpose: "normal", 
                    request_id: "{request_id}",
                    node_did: "{node_did}",
                    agent_did: "default",
                    session_id: "{session_id}",
                    content: "stuck request seeded for liveness surface test",
                    lifecycle_state: "processing",
                    backend_id: "studios-cluster",
                    created_at: "2024-01-01T11:00:00Z",
                    claimed_at: "2024-01-01T11:00:01Z",
                    deadline: "2024-01-01T11:00:30Z",
                    retry_count: 0
                }}) {{ _docID }}
            }}"#,
            request_id = escape_graphql_string(&stuck_request_id),
            node_did = escape_graphql_string(&node_did),
            session_id = escape_graphql_string(&stuck_session_id),
        ),
    )
    .await?;

    graphql_query(
        &graphql,
        &format!(
            r#"mutation {{
                create_AgentToolCall(input: {{
                    tool_call_key: "{key}",
                    node_did: "{node_did}",
                    request_id: "{request_id}",
                    session_id: "{session_id}",
                    message_sequence: 1,
                    tool_name: "glob",
                    tool_call_id: "{tool_call_id}",
                    status: "called",
                    lifecycle_state: "running",
                    started_at: "2024-01-01T11:00:05Z",
                    deadline_at: "2024-01-01T11:00:30Z"
                }}) {{ _docID }}
            }}"#,
            key = escape_graphql_string(&stuck_tool_call_key),
            node_did = escape_graphql_string(&node_did),
            request_id = escape_graphql_string(&stuck_request_id),
            session_id = escape_graphql_string(&stuck_session_id),
            tool_call_id = escape_graphql_string(&stuck_tool_call_id),
        ),
    )
    .await?;

    let output = run_cli_json(&home_dir, &["status"])?;
    let liveness = output
        .get("liveness")
        .expect("status output must include liveness block");
    assert!(
        liveness
            .get("active_native_executors")
            .and_then(Value::as_array)
            .is_some(),
        "CLI status liveness must include active_native_executors from live HTTP status when available: {liveness}"
    );
    assert_eq!(
        liveness
            .get("active_native_executors_available")
            .and_then(Value::as_bool),
        Some(true),
        "CLI status must distinguish live HTTP executor visibility from GraphQL-only liveness: {liveness}"
    );
    let expired = liveness
        .get("expired_processing_count")
        .and_then(Value::as_i64)
        .expect("liveness must expose expired_processing_count as i64");
    assert!(
        expired >= 1,
        "expired_processing_count must reflect the seeded stuck request, got {expired} in {liveness}"
    );

    let active_ids = liveness
        .get("active_request_ids")
        .and_then(Value::as_array)
        .expect("liveness must expose active_request_ids array");
    assert!(
        active_ids
            .iter()
            .any(|id| id.as_str() == Some(stuck_request_id.as_str())),
        "active_request_ids must contain seeded {stuck_request_id}, got {active_ids:?}"
    );

    let tool_calls = liveness
        .get("active_tool_calls")
        .and_then(Value::as_array)
        .expect("liveness must expose active_tool_calls array");
    let seeded_tool = tool_calls
        .iter()
        .find(|tc| tc.get("request_id").and_then(Value::as_str) == Some(stuck_request_id.as_str()))
        .unwrap_or_else(|| {
            panic!("active_tool_calls must contain a row for {stuck_request_id}: {tool_calls:?}")
        });
    assert_eq!(
        seeded_tool.get("tool_name").and_then(Value::as_str),
        Some("glob")
    );
    let running_age_ms = seeded_tool
        .get("running_age_ms")
        .and_then(Value::as_i64)
        .expect("active tool call must report running_age_ms");
    assert!(
        running_age_ms > 0,
        "running_age_ms must be positive for a row with started_at in the past, got {running_age_ms}"
    );
    assert_eq!(
        seeded_tool.get("deadline_expired").and_then(Value::as_bool),
        Some(true)
    );

    let request_view = liveness
        .get("requests")
        .and_then(Value::as_array)
        .and_then(|requests| {
            requests.iter().find(|r| {
                r.get("request_id").and_then(Value::as_str) == Some(stuck_request_id.as_str())
            })
        })
        .expect("requests array must include seeded stuck request");
    match request_view
        .get("progress_observation")
        .and_then(Value::as_str)
    {
        Some("observed") => {
            let last_progress_age_ms = request_view
                .get("last_progress_age_ms")
                .and_then(Value::as_i64)
                .expect("observed request view must expose last_progress_age_ms");
            assert!(
                last_progress_age_ms > 0,
                "last_progress_age_ms must be positive for stale request, got {last_progress_age_ms}"
            );
        }
        Some("unavailable") => {
            assert_eq!(
                request_view.get("last_progress_at"),
                Some(&Value::Null),
                "{request_view}"
            );
            assert_eq!(
                request_view.get("last_progress_age_ms"),
                Some(&Value::Null),
                "{request_view}"
            );
        }
        other => panic!("unexpected progress observation {other:?}: {request_view}"),
    }
    assert_eq!(
        request_view
            .get("deadline_expired")
            .and_then(Value::as_bool),
        Some(true)
    );

    Ok(())
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn status_liveness_progress_counts_completed_tools_and_inference() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;

    let model_name = format!("mock-progress-model-{}", Uuid::new_v4().simple());
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;
    let port = allocate_port()?;
    let agent_name = format!("cli-progress-{}", Uuid::new_v4().simple());
    let graphql = graphql_url(port);
    let init = run_init_json(
        &home_dir,
        &[
            "--node-name",
            &agent_name,
            "--model-name",
            &model_name,
            "--inference-url",
            mock_endpoint.endpoint(),
        ],
    )?;
    let node_did = node_did_from_init(&init)?;
    let mut serve = spawn_server(&home_dir, port)?;
    wait_for_port(port, &mut serve)?;
    wait_for_runtime_ready(&graphql, &node_did, Duration::from_secs(30)).await?;
    wait_for_runtime_state_graphql(&home_dir, &graphql, Duration::from_secs(30)).await?;

    let now = chrono::Utc::now();
    let at = |offset_secs: i64| (now + chrono::Duration::seconds(offset_secs)).to_rfc3339();

    let seed_request = |request_id: String| {
        let graphql = graphql.clone();
        let node_did = node_did.clone();
        let claimed_at = at(-600);
        let deadline = at(3600);
        async move {
            let request_id = escape_graphql_string(&request_id);
            let node_did = escape_graphql_string(&node_did);
            let claimed_at = escape_graphql_string(&claimed_at);
            let deadline = escape_graphql_string(&deadline);
            let response = graphql_query(
                &graphql,
                &format!(
                    r#"mutation {{
                        create_AgentRequest(input: {{purpose: "normal", 
                            request_id: "{request_id}",
                            node_did: "{node_did}",
                            agent_did: "default",
                            session_id: "session-{request_id}",
                            content: "liveness progress seed",
                            lifecycle_state: "processing",
                            created_at: "{claimed_at}",
                            claimed_at: "{claimed_at}",
                            deadline: "{deadline}",
                            retry_count: 0
                        }}) {{ _docID }}
                    }}"#
                ),
            )
            .await?;
            doc_id_from_create(&response, "create_AgentRequest")
        }
    };
    let seed_tool = |request_id: String,
                     request_doc_id: String,
                     index: usize,
                     started_at: String,
                     completed_at: Option<String>| {
        let graphql = graphql.clone();
        let node_did = node_did.clone();
        async move {
            let request_id = escape_graphql_string(&request_id);
            let request_doc_id = escape_graphql_string(&request_doc_id);
            let node_did = escape_graphql_string(&node_did);
            let started_at = escape_graphql_string(&started_at);
            let (state, completed) = match completed_at {
                Some(completed_at) => (
                    "completed",
                    format!(
                        r#"completed_at: "{}","#,
                        escape_graphql_string(&completed_at)
                    ),
                ),
                None => ("running", String::new()),
            };
            graphql_query(
                &graphql,
                &format!(
                    r#"mutation {{
                        create_AgentToolCall(input: {{
                            tool_call_key: "{request_id}-tc-{index}",
                            node_did: "{node_did}",
                            request_id: "{request_id}",
                            request_doc_id: "{request_doc_id}",
                            session_id: "session-{request_id}",
                            message_sequence: {index},
                            tool_name: "read",
                            tool_call_id: "{request_id}-call-{index}",
                            status: "{state}",
                            lifecycle_state: "{state}",
                            {completed}
                            started_at: "{started_at}"
                        }}) {{ _docID }}
                    }}"#
                ),
            )
            .await
        }
    };
    let seed_inference = |request_id: String,
                          request_doc_id: String,
                          seq: usize,
                          started_at: String,
                          ended_at: Option<String>| {
        let graphql = graphql.clone();
        let node_did = node_did.clone();
        async move {
            let request_id = escape_graphql_string(&request_id);
            let request_doc_id = escape_graphql_string(&request_doc_id);
            let node_did = escape_graphql_string(&node_did);
            let started_at = escape_graphql_string(&started_at);
            let (state, ended) = match ended_at {
                Some(ended_at) => (
                    "completed",
                    format!(r#"ended_at: "{}","#, escape_graphql_string(&ended_at)),
                ),
                None => ("running", String::new()),
            };
            graphql_query(
                &graphql,
                &format!(
                    r#"mutation {{
                        create_InferenceCall(input: {{
                            call_id: "{request_id}-inference-{seq}",
                            request_id: "{request_id}",
                            request_doc_id: "{request_doc_id}",
                            node_did: "{node_did}",
                            call_kind: "inference",
                            call_seq: {seq},
                            call_state: "{state}",
                            {ended}
                            queued_at: "{started_at}",
                            started_at: "{started_at}"
                        }}) {{ _docID }}
                    }}"#
                ),
            )
            .await
        }
    };

    let batched = format!("batched-{}", Uuid::new_v4().simple());
    let batched_doc = seed_request(batched.clone()).await?;
    for (index, (started, completed)) in [(-200, -190), (-40, -20), (-120, -100)]
        .into_iter()
        .enumerate()
    {
        seed_tool(
            batched.clone(),
            batched_doc.clone(),
            index + 1,
            at(started),
            Some(at(completed)),
        )
        .await?;
    }
    seed_inference(
        batched.clone(),
        batched_doc.clone(),
        1,
        at(-300),
        Some(at(-250)),
    )
    .await?;

    graphql_query(
        &graphql,
        &format!(
            r#"mutation {{
                create_AgentToolCall(input: {{
                    tool_call_key: "{batched}-foreign",
                    node_did: "did:key:zForeignProgress",
                    request_id: "{batched}",
                    request_doc_id: "{batched_doc}",
                    session_id: "session-{batched}",
                    message_sequence: 9,
                    tool_name: "read",
                    tool_call_id: "{batched}-foreign-call",
                    status: "completed",
                    lifecycle_state: "completed",
                    started_at: "{started_at}",
                    completed_at: "{completed_at}"
                }}) {{ _docID }}
            }}"#,
            batched = escape_graphql_string(&batched),
            batched_doc = escape_graphql_string(&batched_doc),
            started_at = escape_graphql_string(&at(-2)),
            completed_at = escape_graphql_string(&at(-1)),
        ),
    )
    .await?;

    let thinking = format!("thinking-{}", Uuid::new_v4().simple());
    let thinking_doc = seed_request(thinking.clone()).await?;
    seed_tool(
        thinking.clone(),
        thinking_doc.clone(),
        1,
        at(-90),
        Some(at(-60)),
    )
    .await?;
    seed_inference(
        thinking.clone(),
        thinking_doc.clone(),
        1,
        at(-120),
        Some(at(-95)),
    )
    .await?;
    seed_inference(thinking.clone(), thinking_doc.clone(), 2, at(-5), None).await?;

    let output = run_cli_json(&home_dir, &["status"])?;
    let requests = output
        .pointer("/liveness/requests")
        .and_then(Value::as_array)
        .context("status liveness must expose requests")?;
    let reader = crate::support::graphql::served_endpoint(&graphql);
    nuclei::time::pause();
    let observed = gents_store::test_support::with_manual_clock(
        gents_host::http::prometheus::store::load_metrics_query_data(&reader, &node_did),
    )
    .await?;
    nuclei::time::resume();

    for (request_id, progress_at) in [(&batched, at(-20)), (&thinking, at(-5))] {
        let activity = observed
            .liveness
            .requests
            .iter()
            .find(|row| &row.request_id == request_id)
            .with_context(|| format!("missing stored activity for {request_id}"))?;
        assert_eq!(
            activity.progress_observation,
            gents_host::http::liveness::ProgressObservation::Observed,
            "{activity:?}",
        );
        assert_eq!(activity.last_progress_at, Some(progress_at.parse()?));

        let row = requests
            .iter()
            .find(|row| row.get("request_id").and_then(Value::as_str) == Some(request_id.as_str()))
            .with_context(|| format!("missing liveness row for {request_id}: {output}"))?;
        match row["progress_observation"].as_str() {
            Some("observed") => {
                let timestamp = row["last_progress_at"]
                    .as_str()
                    .context("missing progress timestamp")?;
                assert_eq!(
                    timestamp.parse::<chrono::DateTime<chrono::Utc>>()?,
                    progress_at.parse::<chrono::DateTime<chrono::Utc>>()?,
                    "{request_id}: {row}",
                );
                assert!(
                    row["last_progress_age_ms"].as_i64().is_some(),
                    "{request_id}: {row}"
                );
            }
            Some("unavailable") => {
                assert_eq!(
                    row.get("last_progress_at"),
                    Some(&Value::Null),
                    "{request_id}: {row}"
                );
                assert_eq!(
                    row.get("last_progress_age_ms"),
                    Some(&Value::Null),
                    "{request_id}: {row}"
                );
            }
            other => panic!("unexpected progress observation {other:?}: {row}"),
        };
    }

    Ok(())
}
