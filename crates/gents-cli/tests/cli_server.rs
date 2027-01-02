#[path = "support/p2p_bind.rs"]
mod p2p_bind;
use crate::support;
use support::graphql::graphql_mutation_with_variables;
use support::*;

use std::fs;
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::process::Command;

use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use uuid::Uuid;

fn generated_tools_id_for_agent(agent_did: &str) -> String {
    format!("{agent_did}-tools")
}

async fn mock_mcp_health_service() -> Result<(String, nuclei::Task<()>)> {
    use axum::response::IntoResponse;
    async fn handle(axum::Json(request): axum::Json<Value>) -> axum::response::Response {
        let result = match request["method"].as_str() {
            Some("initialize") => json!({
                "protocolVersion":"2025-06-18", "capabilities":{"tools":{}},
                "serverInfo":{"name":"metrics-fixture","version":"1"}
            }),
            Some("notifications/initialized") => {
                return axum::http::StatusCode::ACCEPTED.into_response()
            }
            Some("tools/list") => json!({"tools":[
                {"name":"one","inputSchema":{"type":"object"}},
                {"name":"two","inputSchema":{"type":"object"}},
                {"name":"three","inputSchema":{"type":"object"}}
            ]}),
            _ => return axum::http::StatusCode::BAD_REQUEST.into_response(),
        };
        axum::Json(json!({"jsonrpc":"2.0","id":request["id"],"result":result})).into_response()
    }
    let router = axum::Router::new().route("/mcp", axum::routing::post(handle));
    let (addr, task) = gents_store::test_support::spawn_test_router(router).await;
    let endpoint = format!("http://{addr}/mcp");
    Ok((endpoint, task))
}

fn find_snapshot_row<'a>(
    snapshot: &'a Value,
    collection: &str,
    key: &str,
    expected: &str,
) -> Result<&'a Value> {
    snapshot
        .get(collection)
        .and_then(Value::as_array)
        .and_then(|rows| {
            rows.iter()
                .find(|row| row.get(key).and_then(Value::as_str) == Some(expected))
        })
        .ok_or_else(|| anyhow!("missing {collection} row with {key}={expected}: {snapshot}"))
}

async fn wait_for_inference_call_state(
    graphql: &str,
    request_id: &str,
    expected_state: &str,
) -> Result<Value> {
    let access = gents_store::config_client::ConfigAccess::Graphql(
        support::graphql::served_endpoint(graphql),
    );
    let mut changes =
        gents_store::test_support::snapshot_reader::SnapshotReader::subscribe_changes(
            &access,
            "InferenceCall",
        )
        .await;
    let deadline = nuclei::time::Instant::now() + Duration::from_secs(30);
    loop {
        let response = graphql_query(
            graphql,
            &format!(
                r#"{{
                    InferenceCall(
                        filter: {{ request_id: {{ _eq: "{}" }} }},
                        order: {{ call_seq: ASC }}
                    ) {{
                        request_id
                        backend_id
                        agent_did
                        call_state
                    }}
                }}"#,
                escape_graphql_string(request_id),
            ),
        )
        .await?;
        let rows = response
            .pointer("/data/InferenceCall")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if let Some(row) = rows
            .iter()
            .find(|row| row.get("call_state").and_then(Value::as_str) == Some(expected_state))
        {
            return Ok(row.clone());
        }

        if nuclei::time::timeout_at(deadline, changes.recv())
            .await
            .is_err()
        {
            return Err(anyhow!(
                "timed out waiting for InferenceCall request_id={request_id} call_state={expected_state}; last rows={}",
                Value::Array(rows)
            ));
        }
    }
}

async fn active_inference_calls_for_backend(graphql: &str, backend_id: &str) -> Result<Vec<Value>> {
    let response = graphql_query(
        graphql,
        &format!(
            r#"{{
                InferenceCall(
                    filter: {{ backend_id: {{ _eq: "{}" }} }},
                    order: {{ call_seq: ASC }}
                ) {{
                    request_id
                    backend_id
                    agent_did
                    call_state
                }}
            }}"#,
            escape_graphql_string(backend_id),
        ),
    )
    .await?;
    Ok(response
        .pointer("/data/InferenceCall")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|row| {
            matches!(
                row.get("call_state").and_then(Value::as_str),
                Some("running" | "queued")
            )
        })
        .collect())
}

fn count_inference_calls(rows: &[Value], agent_did: Option<&str>, call_state: &str) -> i64 {
    rows.iter()
        .filter(|row| {
            row.get("call_state").and_then(Value::as_str) == Some(call_state)
                && agent_did.is_none_or(|expected| {
                    row.get("agent_did").and_then(Value::as_str) == Some(expected)
                })
        })
        .count() as i64
}

fn wait_for_server_exit(
    serve: &mut ServeProcess,
    timeout: Duration,
) -> Result<std::process::ExitStatus> {
    if let Some(status) = gents_store::native_spawn::wait_timeout(&mut serve.child, timeout)
        .context("waiting for server exit")?
    {
        return Ok(status);
    }
    let (stdout, stderr) = serve.captured_output()?;
    Err(anyhow!(
        "server did not exit within {timeout:?}\nstdout:\n{stdout}\nstderr:\n{stderr}"
    ))
}

#[cfg(unix)]
#[nuclei::test(threads = 2)]
async fn server_sigterm_runs_the_graceful_shutdown_path() -> Result<()> {
    use std::os::unix::process::ExitStatusExt as _;

    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;
    let agent_name = format!("cli-sigterm-{}", Uuid::new_v4().simple());

    run_init_json(
        &home_dir,
        &[
            "--node-name",
            &agent_name,
            "--inference-url",
            "http://127.0.0.1:9/v1",
            "--model-name",
            "sigterm-no-provider",
        ],
    )?;
    let port = allocate_port()?;
    let (mut serve, readiness) =
        spawn_server_with_ready_json(&home_dir, port, &["--p2p-transport", "none"], &[])?;
    assert_eq!(
        readiness.get("status").and_then(Value::as_str),
        Some("serving"),
        "server must be fully ready before SIGTERM: {readiness}"
    );

    let pid = serve.child.id();
    let signal = Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status()
        .context("sending SIGTERM to the exact gents server fixture PID")?;
    assert!(signal.success(), "kill -TERM {pid} failed: {signal}");

    let status = wait_for_server_exit(&mut serve, Duration::from_secs(15))?;
    assert!(
        status.success(),
        "SIGTERM must be handled by the server and exit successfully, not terminate the fixture by signal: {status}"
    );
    assert_eq!(
        status.signal(),
        None,
        "server exited because of a signal instead of completing its graceful SIGTERM shutdown: {status}"
    );
    assert!(
        std::net::TcpStream::connect(("127.0.0.1", port)).is_err(),
        "the terminated foreground runtime still owns its HTTP port"
    );
    Ok(())
}
#[cfg(unix)]
#[nuclei::test(threads = 2)]
async fn server_error_after_runtime_spawn_drains_the_runtime() -> Result<()> {
    use gents::defra_node::{Node as EmbeddedNode, StorageBackend};
    use gents_protocol::row::{
        decode_node_readiness_snapshot, NodeReadinessProcessState, NodeReadinessRow,
    };
    use std::process::Stdio;

    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;
    let agent_name = format!("cli-broken-stdout-{}", Uuid::new_v4().simple());
    let init = run_init_json(
        &home_dir,
        &[
            "--node-name",
            &agent_name,
            "--inference-url",
            "http://127.0.0.1:9/v1",
            "--model-name",
            "broken-stdout-no-provider",
        ],
    )?;
    let node_did = node_did_from_init(&init)?;

    let port = allocate_port()?;
    let stderr_log = tempfile::NamedTempFile::new().context("creating gents stderr log")?;
    let mut command = Command::new(cli_bin());
    command
        .env("HOME", &home_dir)
        .env("RUST_LOG", "error")
        .current_dir(&home_dir)
        .args(["server", "--http-port", &port.to_string()])
        .args(["--p2p-transport", "none"])
        .stdout(Stdio::piped())
        .stderr(Stdio::from(
            stderr_log.reopen().context("opening gents stderr log")?,
        ));
    support::process::configure_foreground_server_env(&mut command, &[]);
    let mut child = command.spawn().context("spawning gents runtime server")?;
    drop(child.stdout.take());
    let mut serve = ServeProcess {
        child,
        stdout_log: None,
        stderr_log: Some(stderr_log),
    };

    let status = wait_for_server_exit(&mut serve, Duration::from_secs(60))?;
    let (_, stderr) = serve.captured_output()?;
    assert_eq!(
        status.code(),
        Some(1),
        "a failed readiness report must be a returned error, not a panic or signal: {status}\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("writing JSON report to stdout"),
        "server exited without the report write failure:\n{stderr}"
    );

    // Readiness is the runtime's own protected row; read it back as the Node.
    let _runtime = identity_from_init(&init)?;
    let data_dir = home_dir.join(".gents").join("data");
    let node = std::sync::Arc::new(
        gents_store::local::store_key::open_home_store_key(&home_dir.join(".gents"), &data_dir)
            .await?
            .encrypt(
                EmbeddedNode::builder()
                    .data_path(&data_dir)
                    .with_storage_backend(StorageBackend::Regolith),
            )
            .with_node_identity_did(&node_did)
            .build()
            .await
            .with_context(|| format!("opening embedded node at {}", data_dir.display()))?,
    );
    let response =
        gents_store::config_client::ConfigAccess::local_as(node.clone(), node_did.parse()?)
            .execute(&format!(
                r#"{{ NodeReadiness(filter: {{ node_did: {{ _eq: "{}" }} }}, limit: 1) {{
            node_did snapshot_json updated_at
        }} }}"#,
                escape_graphql_string(&node_did),
            ))
            .await;
    node.shutdown().await.expect("node shutdown");
    let response = response.context("reading agent readiness")?;
    let row = response
        .pointer("/data/NodeReadiness/0")
        .cloned()
        .context("server left no agent readiness row")?;
    let row: NodeReadinessRow = serde_json::from_value(row)?;
    let snapshot = decode_node_readiness_snapshot(&row, &node_did)
        .map_err(|reason| anyhow!("undecodable agent readiness: {reason:?}"))?;
    assert_eq!(
        snapshot.process_state,
        NodeReadinessProcessState::Shutdown,
        "the runtime was not drained after the post-spawn error\nstderr:\n{stderr}"
    );
    Ok(())
}

// macOS process start (dyld) can take several seconds; this is a
// process-startup budget, not an HTTP/readiness deadline.
const SERVER_REJECTION_EXIT_TIMEOUT: Duration = Duration::from_secs(30);

#[nuclei::test(threads = 2)]
async fn server_rejects_ephemeral_http_port_before_publishing_readiness() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;
    run_init_json(&home_dir, &["--node-name", "ephemeral-port"])?;

    let mut serve = spawn_server(&home_dir, 0)?;
    let status = wait_for_server_exit(&mut serve, SERVER_REJECTION_EXIT_TIMEOUT)?;
    let (stdout, stderr) = serve.captured_output()?;

    assert!(!status.success(), "server unexpectedly exited successfully");
    assert!(
        !stdout.contains("\"status\": \"serving\""),
        "server published readiness for an unknowable ephemeral port:\n{stdout}"
    );
    assert!(
        stderr.contains("--http-port 0 is not supported")
            && stderr.contains("choose an explicit non-zero port"),
        "missing actionable ephemeral-port diagnostic:\n{stderr}"
    );
    Ok(())
}

#[nuclei::test(threads = 2)]
async fn server_rejects_unspecified_explicit_http_addresses() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().join("home");
    fs::create_dir_all(&home)?;
    run_init_json(
        &home,
        &[
            "--home",
            home.to_str().context("utf-8 home")?,
            "--node-name",
            "unspecified-address",
        ],
    )?;
    for address in ["0.0.0.0", "::"] {
        let stderr = run_cli_failure_stderr(
            &home,
            &[
                "server",
                "--home",
                home.to_str().unwrap(),
                "--http-addr",
                address,
                "--http-port",
                &allocate_port()?.to_string(),
            ],
        )?;
        assert!(
            stderr.contains("refusing to bind") && stderr.contains("unspecified address"),
            "{stderr}"
        );
        assert!(!home.join("runtime.json").exists());
    }
    Ok(())
}

#[nuclei::test(threads = 2)]
async fn server_fails_closed_when_http_port_is_occupied() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;

    let model_name = format!("mock-bind-model-{}", Uuid::new_v4().simple());
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;
    let agent_name = format!("cli-bind-{}", Uuid::new_v4().simple());
    run_init_json(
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

    let listener =
        std::net::TcpListener::bind(("127.0.0.1", 0)).context("reserving occupied HTTP port")?;
    let port = listener.local_addr()?.port();
    let mut serve = spawn_server(&home_dir, port)?;
    let status = wait_for_server_exit(&mut serve, SERVER_REJECTION_EXIT_TIMEOUT)?;
    let (stdout, stderr) = serve.captured_output()?;

    assert!(!status.success(), "server unexpectedly exited successfully");
    assert!(
        !stdout.contains("\"status\": \"serving\""),
        "server published readiness after bind failure:\n{stdout}"
    );
    assert!(
        stderr.contains("embedded HTTP listener cannot bind")
            && stderr.contains(&format!("127.0.0.1:{port}")),
        "missing actionable bind diagnostic:\n{stderr}"
    );
    drop(listener);
    Ok(())
}

#[nuclei::test(threads = 2)]
async fn ready_json_recovers_when_a_foreign_listener_holds_the_allocated_port() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;

    let model_name = format!("mock-stolen-port-model-{}", Uuid::new_v4().simple());
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;
    let agent_name = format!("cli-stolen-port-{}", Uuid::new_v4().simple());
    run_init_json(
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

    let stolen = allocate_port()?;
    let thief =
        std::net::TcpListener::bind(("127.0.0.1", stolen)).context("holding the test port")?;

    let (_serve, bound, readiness) = spawn_server_with_ready_json_recovering(
        &home_dir,
        stolen,
        &["--p2p-transport", "none"],
        &[],
    )?;

    assert_ne!(
        bound, stolen,
        "harness reported the port a foreign listener still holds"
    );
    let expected_graphql = graphql_url(bound);
    assert_eq!(
        readiness.get("graphql").and_then(Value::as_str),
        Some(expected_graphql.as_str()),
        "readiness must come from the child on its replacement port: {readiness}"
    );
    drop(thief);
    Ok(())
}

#[nuclei::test(threads = 2)]
async fn ready_json_without_recovery_still_fails_on_a_held_port() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;

    let model_name = format!("mock-held-port-model-{}", Uuid::new_v4().simple());
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;
    let agent_name = format!("cli-held-port-{}", Uuid::new_v4().simple());
    run_init_json(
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

    let held = allocate_port()?;
    let thief =
        std::net::TcpListener::bind(("127.0.0.1", held)).context("holding the test port")?;

    let error = spawn_server_with_ready_json(&home_dir, held, &["--p2p-transport", "none"], &[])
        .err()
        .ok_or_else(|| anyhow!("the non-recovering spawn must fail while the port is held"))?;

    let message = format!("{error:#}");
    assert!(
        message.contains("embedded HTTP listener cannot bind"),
        "must surface the child's own bind diagnostic, not a replacement port:\n{message}"
    );
    drop(thief);
    Ok(())
}

#[test]
fn server_refuses_a_secure_enclave_home_before_building_a_node() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    let gents_home = home_dir.join(".gents");
    fs::create_dir_all(&gents_home)?;
    fs::write(
        gents_home.join("init.json"),
        serde_json::json!({
            "home": gents_home,
            "node_name": "enclave",
            "node_did": "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK",
            "key_path": null,
            "identity_backend": "macos-secure-enclave",
            "secure_enclave_label": "gents-test-enclave",
            "tool_ceiling": "Readonly",
            "tool_root": null,
        })
        .to_string(),
    )?;
    let port = allocate_port()?;
    let stderr = run_cli_failure_stderr(&home_dir, &["server", "--http-port", &port.to_string()])?;
    assert!(stderr.contains("macos-secure-enclave"), "{stderr}");
    assert!(stderr.contains("--identity-backend file"), "{stderr}");
    let store_entries = fs::read_dir(gents_home.join("data"))
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(store_entries, 0, "no store was opened: {stderr}");
    Ok(())
}

#[nuclei::test(threads = 2)]
async fn served_home_admits_only_its_principal_over_http() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;
    let model_name = format!("mock-nac-model-{}", Uuid::new_v4().simple());
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;
    let agent_name = format!("cli-nac-{}", Uuid::new_v4().simple());
    run_init_json(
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

    for phase in ["first", "restarted"] {
        let (serve, port, _) =
            spawn_server_with_ready_json_recovering(&home_dir, allocate_port()?, &[], &[])?;
        let graphql = graphql_url(port);
        let mutation = format!(
            r#"mutation {{ create_CompactionEntry(input: {{ compaction_key: "nac-{phase}", node_did: "did:test:nac", session_id: "nac-session", sequence: 1, original_tokens: 2, compacted_tokens: 1, created_at: "2026-06-02T10:00:00Z" }}) {{ _docID }} }}"#
        );
        let refused = gents_store::config_client::ConfigAccess::graphql(graphql.clone())
            .write("test.nac.anonymous", &mutation)
            .await
            .expect_err("anonymous HTTP writes must be refused");
        assert!(
            refused.is_permission_denied(),
            "{phase}: unexpected refusal: {refused:#}"
        );
        gents_store::config_client::ConfigAccess::Graphql(support::graphql::served_endpoint(
            &graphql,
        ))
        .write("test.nac.signed", &mutation)
        .await
        .with_context(|| format!("{phase}: principal-signed HTTP write"))?;
        let replicators = run_cli_json(
            &home_dir,
            &["runtime", "p2p", "admin", "replicators", "list"],
        )
        .with_context(|| format!("{phase}: CLI P2P administration over HTTP"))?;
        assert_eq!(replicators["status"], "ok", "{phase}: {replicators}");

        let query = r#"{ CompactionEntry(filter: { node_did: { _eq: "did:test:nac" } }) { _docID compaction_key } }"#;
        let response = net::http::Client::new(gents_store::test_support::test_edge())
            .post(&graphql)
            .json(&json!({ "query": query }))
            .send()
            .await
            .context("anonymous raw GraphQL read")?;
        let status = response.status();
        let raw_body = response
            .text()
            .await
            .context("reading anonymous GraphQL response")?;
        if status == net::http::StatusCode::UNAUTHORIZED
            || status == net::http::StatusCode::FORBIDDEN
        {
            if let Ok(body) = serde_json::from_str::<Value>(&raw_body) {
                assert!(
                    body.pointer("/data/CompactionEntry").is_none(),
                    "{phase}: anonymous 401/403 GraphQL response must not leak rows: {body}"
                );
            }
        } else {
            let body: Value =
                serde_json::from_str(&raw_body).context("decoding anonymous GraphQL")?;
            assert_eq!(status, net::http::StatusCode::OK, "{phase}: {body}");
            assert!(
                body.pointer("/data/CompactionEntry").is_none(),
                "{phase}: anonymous GraphQL read must not return a silent data object: {body}"
            );
            assert!(
                body["errors"]
                    .as_array()
                    .is_some_and(|errors| errors.iter().any(|error| {
                        error["message"].as_str().is_some_and(
                            gents_protocol::database_error::is_node_access_refusal_message,
                        )
                    })),
                "{phase}: anonymous GraphQL read must name the refusal: {body}"
            );
        }
        let anonymous = gents_store::config_client::ConfigAccess::graphql(graphql.clone())
            .execute(query)
            .await
            .expect_err("anonymous HTTP read must be refused");
        assert!(anonymous.is_permission_denied(), "{phase}: {anonymous:#}");
        let owner_access = gents_store::config_client::ConfigAccess::Graphql(
            support::graphql::served_endpoint(&graphql),
        );
        let owner_rows = owner_access
            .execute(query)
            .await
            .with_context(|| format!("{phase}: principal HTTP read"))?;
        let doc_id = owner_rows
            .pointer("/data/CompactionEntry")
            .and_then(Value::as_array)
            .and_then(|rows| {
                rows.iter()
                    .find(|row| row["compaction_key"] == format!("nac-{phase}"))
                    .and_then(|row| row["_docID"].as_str())
            })
            .with_context(|| format!("{phase}: principal row has no document id: {owner_rows}"))?;
        assert!(
            owner_rows["data"]["CompactionEntry"]
                .as_array()
                .is_some_and(|rows| rows
                    .iter()
                    .any(|row| row["compaction_key"] == format!("nac-{phase}"))),
            "{phase}: principal could not read its row: {owner_rows}"
        );

        let owner_authorization = support::graphql::served_endpoint(&graphql)
            .runtime_authorization()
            .await?
            .context("served owner authorization")?;
        let node_relationship_url = format!("http://127.0.0.1:{port}/api/v0/acp/node/relationship");
        let wildcard_relationships = [
            json!({
                "Relation": "get-collection",
                "TargetActor": identity::Did::wildcard().as_str(),
            }),
            json!({
                "Relation": "read-document",
                "TargetActor": identity::Did::wildcard().as_str(),
            }),
        ];
        for relationship in &wildcard_relationships {
            let response = net::http::Client::new(gents_store::test_support::test_edge())
                .post(&node_relationship_url)
                .header(net::http::header::AUTHORIZATION, &owner_authorization)
                .json(relationship)
                .send()
                .await
                .with_context(|| format!("{phase}: granting wildcard node read"))?;
            assert!(
                response.status().is_success(),
                "{phase}: wildcard node read grant returned {}: {}",
                response.status(),
                response.text().await.unwrap_or_default()
            );
        }
        let filtered = gents_store::config_client::ConfigAccess::graphql(graphql.clone())
            .execute(query)
            .await
            .with_context(|| format!("{phase}: wildcard collection read"))?;
        assert_eq!(
            filtered.pointer("/data/CompactionEntry"),
            Some(&json!([])),
            "{phase}: collection access without a document grant must return the field: {filtered}"
        );
        owner_access
            .add_actor_relationship(
                "CompactionEntry",
                doc_id,
                "reader",
                &identity::Did::wildcard(),
            )
            .await
            .with_context(|| format!("{phase}: granting wildcard document read"))?;
        let public_rows = gents_store::config_client::ConfigAccess::graphql(graphql.clone())
            .execute(query)
            .await
            .with_context(|| format!("{phase}: wildcard document read"))?;
        assert!(
            public_rows["data"]["CompactionEntry"]
                .as_array()
                .is_some_and(|rows| rows
                    .iter()
                    .any(|row| row["compaction_key"] == format!("nac-{phase}"))),
            "{phase}: wildcard document reader could not read its row: {public_rows}"
        );
        owner_access
            .delete_actor_relationship(
                "CompactionEntry",
                doc_id,
                "reader",
                &identity::Did::wildcard(),
            )
            .await
            .with_context(|| format!("{phase}: revoking wildcard document read"))?;
        let after_doc_revoke = gents_store::config_client::ConfigAccess::graphql(graphql.clone())
            .execute(query)
            .await
            .with_context(|| format!("{phase}: wildcard read after document revoke"))?;
        assert_eq!(
            after_doc_revoke.pointer("/data/CompactionEntry"),
            Some(&json!([])),
            "{phase}: revoking wildcard document reader must hide row before node revoke: {after_doc_revoke}"
        );
        for relationship in &wildcard_relationships {
            let response = net::http::Client::new(gents_store::test_support::test_edge())
                .delete(&node_relationship_url)
                .header(net::http::header::AUTHORIZATION, &owner_authorization)
                .json(relationship)
                .send()
                .await
                .with_context(|| format!("{phase}: revoking wildcard node read"))?;
            assert!(
                response.status().is_success(),
                "{phase}: wildcard node read revoke returned {}: {}",
                response.status(),
                response.text().await.unwrap_or_default()
            );
        }
        let node_authorization = support::graphql::node_principal_endpoint(&graphql)
            .runtime_authorization()
            .await?
            .context("served node authorization")?;
        for surface in ["self", "sessions"] {
            let anonymous = net::http::Client::new(gents_store::test_support::test_edge())
                .get(format!("http://127.0.0.1:{port}/{surface}"))
                .send()
                .await?;
            assert_eq!(
                anonymous.status(),
                net::http::StatusCode::UNAUTHORIZED,
                "{phase}: anonymous /{surface} must require the served principal"
            );
            let response = net::http::Client::new(gents_store::test_support::test_edge())
                .get(format!("http://127.0.0.1:{port}/{surface}"))
                .header(net::http::header::AUTHORIZATION, &node_authorization)
                .send()
                .await?;
            assert!(
                response.status().is_success(),
                "{phase}: /{surface} returned {}",
                response.status()
            );
        }
        drop(serve);
    }
    Ok(())
}

#[nuclei::test(threads = 2)]
async fn server_exposes_prometheus_metrics_endpoint() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;

    let model_name = format!("mock-metrics-model-{}", Uuid::new_v4().simple());
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;
    let port = allocate_port()?;
    let agent_name = format!("cli-metrics-{}", Uuid::new_v4().simple());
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
    let default_agent_did = agent_did_from_init(&init)?;

    let (mcp_endpoint, _mcp_server) = mock_mcp_health_service().await?;
    // MCP registration is a User-signed write; it is published through a
    // configuring server before the observed server starts.
    let registration_port = allocate_port()?;
    let registration_graphql = graphql_url(registration_port);
    let mut registration = spawn_server(&home_dir, registration_port)?;
    wait_for_port(registration_port, &mut registration)?;
    wait_for_runtime_ready(&registration_graphql, &node_did, Duration::from_secs(30)).await?;
    let register_home = home_dir.clone();
    let registration_node_did = node_did.clone();
    nuclei::task::spawn_blocking(move || {
        run_cli_text(
            &register_home,
            &[
                "config",
                "mcp",
                "register",
                "--graphql",
                &registration_graphql,
                "--node-did",
                &registration_node_did,
                "--endpoint",
                &mcp_endpoint,
                "--display-name",
                "Runtime Observability",
                "runtime-mcp-pool-obs",
            ],
        )
    })
    .await?;
    registration.child.kill()?;
    registration.child.wait()?;

    let mut serve = spawn_server(&home_dir, port)?;
    wait_for_port(port, &mut serve)?;
    wait_for_runtime_ready(&graphql, &node_did, Duration::from_secs(30)).await?;

    let authorization = support::graphql::node_principal_endpoint(&graphql)
        .runtime_authorization()
        .await?
        .context("fixture operator is missing")?;
    let mut headers = net::http::header::HeaderMap::new();
    headers.insert(net::http::header::AUTHORIZATION, authorization.parse()?);
    let client = gents_protocol::graphql::http_client_builder()?
        .default_headers(headers)
        .build()?;

    let version_response = client
        .get(format!("http://127.0.0.1:{port}/version"))
        .send()
        .await
        .context("fetching /version")?;
    assert!(
        version_response.status().is_success(),
        "unexpected /version status: {version_response:?}"
    );
    let version: Value = version_response
        .json()
        .await
        .context("reading /version body")?;
    assert_eq!(
        version.get("service").and_then(Value::as_str),
        Some("gents")
    );
    assert_eq!(version.get("binary").and_then(Value::as_str), Some("gents"));
    assert_eq!(
        version.get("package").and_then(Value::as_str),
        Some("gents-cli")
    );
    assert_eq!(
        version.get("version").and_then(Value::as_str),
        Some(env!("CARGO_PKG_VERSION"))
    );
    assert!(
        version.get("build").and_then(Value::as_object).is_some(),
        "expected build metadata in /version body: {version}"
    );

    let bootstrap = gents_store::runtime_status::fetch_runtime_connection_payload(&format!(
        "http://127.0.0.1:{port}"
    ))
    .await?;
    assert_eq!(bootstrap["node_did"], node_did);
    assert!(bootstrap.get("enrollment").is_some());
    for field in [
        "home",
        "tool_root",
        "agents",
        "backends",
        "runtimes",
        "p2p",
        "context_budget",
    ] {
        assert!(bootstrap.get(field).is_none(), "{field}: {bootstrap}");
    }
    let anonymous = net::http::Client::new(gents_store::test_support::test_edge());
    let refused = anonymous
        .get(format!("http://127.0.0.1:{port}/sessions"))
        .send()
        .await?;
    assert_eq!(refused.status(), net::http::StatusCode::UNAUTHORIZED);
    for path in [
        "/sessions",
        "/status",
        "/version",
        "/explorer",
        "/explorer/",
        "/explorer/assets/missing.js",
    ] {
        let rebound = anonymous
            .get(format!("http://127.0.0.1:{port}{path}"))
            .header(net::http::header::HOST, "attacker.example")
            .send()
            .await?;
        assert_eq!(
            rebound.status(),
            net::http::StatusCode::MISDIRECTED_REQUEST,
            "{path}"
        );
    }

    let health_response = client
        .get(format!("http://127.0.0.1:{port}/healthz"))
        .send()
        .await
        .context("fetching /healthz")?;
    assert!(
        health_response.status().is_success(),
        "unexpected /healthz status: {health_response:?}"
    );
    let health: Value = health_response
        .json()
        .await
        .context("reading /healthz body")?;
    assert_eq!(health.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(health.get("status").and_then(Value::as_str), Some("ok"));
    assert_eq!(health.get("service").and_then(Value::as_str), Some("gents"));
    assert_eq!(
        health
            .pointer("/checks/runtime/ready")
            .and_then(Value::as_bool),
        Some(true)
    );
    assert!(
        health
            .get("runtimes")
            .and_then(Value::as_array)
            .is_some_and(|runtimes| runtimes.iter().any(|runtime| {
                runtime.get("node_did").and_then(Value::as_str) == Some(node_did.as_str())
            })),
        "expected runtime row for {node_did} in /healthz body: {health}"
    );

    let status_response = client
        .get(format!("http://127.0.0.1:{port}/status"))
        .header(
            net::http::header::AUTHORIZATION,
            support::graphql::node_principal_endpoint(&graphql)
                .runtime_authorization()
                .await?
                .context("fixture operator is missing")?,
        )
        .send()
        .await
        .context("fetching /status")?;
    assert!(
        status_response.status().is_success(),
        "unexpected /status response: {status_response:?}"
    );
    let status: Value = status_response
        .json()
        .await
        .context("reading /status body")?;
    assert_eq!(
        status.get("node_name").and_then(Value::as_str),
        Some(agent_name.as_str())
    );
    assert_eq!(
        status.get("node_did").and_then(Value::as_str),
        Some(node_did.as_str())
    );
    assert_eq!(
        status.get("graphql").and_then(Value::as_str),
        Some(graphql.as_str())
    );
    assert!(
        matches!(
            status.get("tool_ceiling").and_then(Value::as_str),
            Some("meta-only" | "readonly" | "readwrite")
        ),
        "desktop start reads tool_ceiling from /status: {status}"
    );
    assert!(
        status
            .as_object()
            .is_some_and(|map| map.contains_key("tool_root")),
        "desktop start reads tool_root from /status: {status}"
    );
    assert!(
        status
            .get("p2p_listen_addresses")
            .and_then(Value::as_array)
            .is_some_and(|rows| !rows.is_empty()),
        "expected /status to include P2P listen addresses: {status}"
    );
    assert!(
        status
            .pointer("/liveness/active_native_executors")
            .and_then(Value::as_array)
            .is_some(),
        "expected /status liveness to include active_native_executors: {status}"
    );
    assert_eq!(
        status
            .pointer("/liveness/active_native_executors_available")
            .and_then(Value::as_bool),
        Some(true)
    );

    // The Node observes these rows as their author, so the operator lets it open
    // a session with the default Agent.
    let agent = support::graphql::graphql_query(
        &graphql,
        &format!(
            r#"{{ Agent(filter: {{ agent_did: {{ _eq: "{}" }} }}, limit: 2) {{ _docID }} }}"#,
            escape_graphql_string(&default_agent_did)
        ),
    )
    .await?;
    gents_store::config_client::ConfigAccess::Graphql(support::graphql::served_endpoint(&graphql))
        .add_actor_relationship(
            "Agent",
            first_graphql_row(&agent, "Agent")?["_docID"]
                .as_str()
                .context("default Agent physical ID")?,
            "session_writer",
            &node_did.parse()?,
        )
        .await?;

    for mutation in [
        format!(
            r#"mutation {{ create_AgentSession(input: {{ session_id: "self-budget-session", node_did: "{}", agent_did: "{}", created_at: "2026-06-02T09:59:00Z" }}) {{ _docID }} }}"#,
            escape_graphql_string(&node_did),
            escape_graphql_string(&default_agent_did),
        ),
        format!(
            r#"mutation {{ create_AgentRequest(input: {{purpose: "normal",  request_id: "self-budget-req", node_did: "{node_did}", session_id: "self-budget-session", lifecycle_state: "completed", created_at: "2026-06-02T10:00:00Z" }}) {{ _docID }} }}"#
        ),
        format!(
            r#"mutation {{ create_CompactionEntry(input: {{ compaction_key: "self-budget-ce", node_did: "{}", session_id: "self-budget-session", sequence: 1, original_tokens: 1234, compacted_tokens: 567, created_at: "2026-06-02T10:00:00Z" }}) {{ _docID }} }}"#,
            escape_graphql_string(&node_did),
        ),
    ] {
        support::graphql::node_graphql_query(&graphql, &mutation)
            .await
            .context("seeding self-view fixtures")?;
    }

    use gents_protocol::output::rows::{
        output_segment_create_variables, transcript_message_create_variables,
        CREATE_AGENT_MESSAGE_MUTATION, CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
    };
    use gents_protocol::output::{
        MessageBlock, MessagePublication, MessageRole, OutputOutcome, OutputSegment, OutputSource,
        OutputWriter, PayloadPresentation, PayloadRef, PresentedPayload, SegmentRun, SourceClose,
        StreamDeclaration, StreamPayload, TranscriptMessage,
    };
    let request = support::graphql::node_graphql_query(
        &graphql,
        r#"{ AgentRequest(filter: { request_id: { _eq: "self-budget-req" } }, limit: 2) { _docID } }"#,
    )
    .await?;
    let request_doc_id = first_graphql_row(&request, "AgentRequest")?["_docID"]
        .as_str()
        .context("self-budget request physical ID")?;
    let access = gents_store::config_client::ConfigAccess::Graphql(
        crate::support::graphql::node_principal_endpoint(&graphql),
    );
    let segment = OutputSegment {
        node_did: node_did.clone(),
        requester_did: None,
        session_id: "self-budget-session".into(),
        request_doc_id: request_doc_id.into(),
        source: OutputSource::Authored {
            key: "self-budget-user:1".into(),
        },
        writer: OutputWriter::RequestExecution {
            execution_generation: "self-budget-fixture".into(),
        },
        ordinal: Some(0),
        runs: vec![SegmentRun {
            stream: 0,
            bytes: 5,
            declaration: Some(StreamDeclaration {
                block_index: 0,
                part_index: 0,
                payload: StreamPayload::Text,
            }),
        }],
        stream_bytes_after: None,
        payload: "hello".into(),
        close: Some(SourceClose::Closed {
            outcome: OutputOutcome::Complete,
            segments: 1,
            stream_bytes: vec![5],
        }),
        created_at: "2026-06-02T10:01:00Z".into(),
    };
    let segment_response = graphql_mutation_with_variables(
        &access,
        CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
        &output_segment_create_variables(&segment)?,
    )
    .await?;
    let close_doc_id =
        gents_protocol::graphql::extract_mutation_doc_id(&segment_response, "AgentOutputSegment")?;
    let message = TranscriptMessage {
        native_request_id: None,
        message_key: "self-budget-session:1".into(),
        session_id: "self-budget-session".into(),
        node_did: node_did.clone(),
        requester_did: None,
        request_doc_id: Some(request_doc_id.into()),
        publication: MessagePublication::RequestExecution {
            execution_generation: "self-budget-fixture".into(),
        },
        outcome: OutputOutcome::Complete,
        sequence: 1,
        role: MessageRole::User,
        native_id: None,
        blocks: vec![MessageBlock::Text {
            text: PresentedPayload {
                output: PayloadRef {
                    close_doc_id,
                    stream: 0,
                },
                presentation: PayloadPresentation::Full,
            },
        }],
        created_at: "2026-06-02T10:01:00Z".into(),
    };
    graphql_mutation_with_variables(
        &access,
        CREATE_AGENT_MESSAGE_MUTATION,
        &transcript_message_create_variables(&message)?,
    )
    .await?;

    let foreign_readiness_snapshot = serde_json::json!({
        "format_version": gents_protocol::row::NODE_READINESS_FORMAT_VERSION,
        "process_state": "ready",
        "active_generation": 1,
        "router_generation": 1,
        "default_agent_did": "foreign-agent",
        "agents": [{
            "agent_did": "foreign-agent",
            "state": "ready",
            "reason": null,
        }],
    })
    .to_string();
    let foreign_readiness_updated_at = escape_graphql_string(&chrono::Utc::now().to_rfc3339());
    let foreign_readiness_snapshot = escape_graphql_string(&foreign_readiness_snapshot);
    for mutation in [
        r#"mutation { create_AgentRequest(input: {purpose: "normal",  request_id: "foreign-metrics-req", node_did: "did:test:foreign-cli", agent_did: "foreign-agent", session_id: "foreign-metrics-session", lifecycle_state: "processing", created_at: "2026-06-02T11:00:00Z" }) { _docID } }"#.to_string(),
        r#"mutation { create_AgentToolCall(input: { tool_call_key: "foreign-metrics-session:tc-foreign", request_id: "foreign-metrics-req", request_doc_id: "", session_id: "foreign-metrics-session", node_did: "did:test:foreign-cli", tool_name: "bash", tool_call_id: "tc-foreign", status: "running", lifecycle_state: "running", started_at: "2026-06-02T10:00:00Z" }) { _docID } }"#.to_string(),
        r#"mutation {
                create_CompactionEntry(input: {
                    compaction_key: "foreign-metrics-ce",
                    session_id: "foreign-metrics-session",
                    node_did: "did:test:foreign-cli",
                    sequence: 1,
                    original_tokens: 4321,
                    compacted_tokens: 21,
                    created_at: "2026-06-02T11:00:00Z"
                }) { _docID }
            }"#.to_string(),
        format!(
            r#"mutation {{
                create_NodeReadiness(input: {{
                    node_did: "did:test:foreign-cli",
                    snapshot_json: "{foreign_readiness_snapshot}",
                    updated_at: "{foreign_readiness_updated_at}"
                }}) {{ _docID }}
            }}"#
        ),
    ] {
        support::graphql::node_graphql_query(&graphql, &mutation)
            .await
            .context("seeding foreign-principal fences")?;
    }

    let status_response = client
        .get(format!("http://127.0.0.1:{port}/status"))
        .header(
            net::http::header::AUTHORIZATION,
            support::graphql::node_principal_endpoint(&graphql)
                .runtime_authorization()
                .await?
                .context("fixture operator is missing")?,
        )
        .send()
        .await
        .context("fetching /status after seeding context fixtures")?;
    assert!(
        status_response.status().is_success(),
        "unexpected /status response: {status_response:?}"
    );
    let status: Value = status_response
        .json()
        .await
        .context("reading /status body")?;
    let agents = status
        .get("agents")
        .and_then(Value::as_array)
        .filter(|rows| !rows.is_empty())
        .unwrap_or_else(|| panic!("expected /status to include agents: {status}"));
    assert!(
        agents.iter().any(|agent| {
            agent.get("model_name").and_then(Value::as_str) == Some(model_name.as_str())
                && agent
                    .get("endpoint")
                    .and_then(Value::as_str)
                    .is_some_and(|endpoint| !endpoint.is_empty())
        }),
        "expected /status agent joined with backend endpoint for model {model_name}: {status}"
    );
    let budget = status
        .get("context_budget")
        .unwrap_or_else(|| panic!("expected /status to include context_budget: {status}"));
    assert_eq!(
        budget.get("compaction_count").and_then(Value::as_i64),
        Some(1),
        "expected agent-scoped context_budget to count exactly the seeded compaction: {status}"
    );
    assert_eq!(
        budget.get("latest_original_tokens").and_then(Value::as_i64),
        Some(1234),
        "expected context_budget latest tokens from the seeded compaction: {status}"
    );
    let context = status
        .get("context")
        .unwrap_or_else(|| panic!("expected /status to include context indicator: {status}"));
    assert_eq!(
        context.get("compaction_count").and_then(Value::as_i64),
        Some(1),
        "expected /status context to mirror compaction count: {status}"
    );
    assert_eq!(
        context.get("current_estimate").and_then(Value::as_i64),
        Some(567),
        "expected /status context current_estimate from latest compacted tokens: {status}"
    );

    assert!(
        status
            .pointer("/liveness/active_request_ids")
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty),
        "foreign processing rows must not count as local activity: {status}"
    );
    assert!(
        status
            .pointer("/liveness/active_tool_calls")
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty),
        "foreign running tool calls must not count as local activity: {status}"
    );
    assert_eq!(
        status
            .pointer("/liveness/expired_processing_count")
            .and_then(Value::as_i64),
        Some(0),
        "foreign processing rows must not degrade local liveness: {status}"
    );
    assert_eq!(
        budget.get("compaction_count").and_then(Value::as_i64),
        Some(1),
        "the foreign session's compaction must not join the local context budget: {status}"
    );
    assert_eq!(
        budget.get("latest_original_tokens").and_then(Value::as_i64),
        Some(1234),
        "the foreign compaction (4321 tokens) must not win the latest-token slot: {status}"
    );
    assert_eq!(
        status.get("ok").and_then(Value::as_bool),
        Some(true),
        "foreign rows must not degrade the local runtime verdict: {status}"
    );
    assert_eq!(
        status.get("status").and_then(Value::as_str),
        Some("ok"),
        "foreign rows must not leave /status degraded: {status}"
    );

    let health_response = client
        .get(format!("http://127.0.0.1:{port}/healthz"))
        .send()
        .await
        .context("fetching /healthz after seeding foreign fences")?;
    assert!(
        health_response.status().is_success(),
        "unexpected /healthz status after foreign seeds: {health_response:?}"
    );
    let health: Value = health_response
        .json()
        .await
        .context("reading /healthz body after foreign seeds")?;
    assert_eq!(
        health
            .pointer("/checks/runtime/ready")
            .and_then(Value::as_bool),
        Some(true),
        "the local readiness row must stay selected under /healthz: {health}"
    );
    assert_eq!(
        health
            .pointer("/checks/liveness/expired_processing_count")
            .and_then(Value::as_i64),
        Some(0),
        "foreign processing rows must not degrade the local liveness check: {health}"
    );
    assert_eq!(
        health.get("status").and_then(Value::as_str),
        Some("ok"),
        "foreign rows must not leave /healthz degraded: {health}"
    );

    let sessions_response = client
        .get(format!("http://127.0.0.1:{port}/sessions?limit=1"))
        .send()
        .await
        .context("fetching /sessions")?;
    let sessions_status = sessions_response.status();
    let sessions_body = sessions_response
        .text()
        .await
        .context("reading /sessions body")?;
    assert!(
        sessions_status.is_success(),
        "unexpected /sessions response: {sessions_status}: {sessions_body}"
    );
    let sessions: Value =
        serde_json::from_str(&sessions_body).context("decoding /sessions body")?;
    assert_eq!(
        sessions.get("node_did").and_then(Value::as_str),
        Some(node_did.as_str())
    );
    let session = sessions
        .get("sessions")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .unwrap_or_else(|| panic!("expected /sessions to include the seeded row: {sessions}"));
    assert_eq!(
        session.get("session_id").and_then(Value::as_str),
        Some("self-budget-session")
    );
    assert_eq!(
        session.get("request_count").and_then(Value::as_i64),
        Some(1)
    );
    assert_eq!(
        session.get("message_count").and_then(Value::as_i64),
        Some(1)
    );
    assert_eq!(
        session.get("compaction_count").and_then(Value::as_i64),
        Some(1)
    );

    let fleet_response = client
        .get(format!("http://127.0.0.1:{port}/fleet"))
        .send()
        .await
        .context("fetching /fleet")?;
    assert!(
        fleet_response.status().is_success(),
        "unexpected /fleet response: {fleet_response:?}"
    );
    let fleet: Value = fleet_response.json().await.context("reading /fleet body")?;
    assert!(
        fleet
            .get("agents")
            .and_then(Value::as_array)
            .is_some_and(|agents| agents.iter().any(|agent| {
                agent.get("node_did").and_then(Value::as_str) == Some(node_did.as_str())
                    && agent.get("process_state").and_then(Value::as_str) == Some("ready")
            })),
        "expected /fleet to list this agent in ready state: {fleet}"
    );

    let node_access = gents_store::config_client::ConfigAccess::Graphql(
        support::graphql::node_principal_endpoint(&graphql),
    );
    let mut health_changes =
        gents_store::test_support::snapshot_reader::SnapshotReader::subscribe_changes(
            &node_access,
            "ToolServiceHealth",
        )
        .await;
    let mcp_pool: Value = nuclei::time::timeout(Duration::from_secs(10), async {
        loop {
            let response = client
                .get(format!("http://127.0.0.1:{port}/mcp/pool"))
                .send()
                .await
                .context("fetching /mcp/pool")?;
            anyhow::ensure!(
                response.status().is_success(),
                "unexpected /mcp/pool status: {}",
                response.status()
            );
            let snapshot: Value = response.json().await.context("reading /mcp/pool body")?;
            if snapshot["services"].as_array().is_some_and(|services| {
                services.iter().any(|service| {
                    service["service_id"] == "runtime-mcp-pool-obs"
                        && service["health_status"] == "healthy"
                })
            }) {
                break Ok::<_, anyhow::Error>(snapshot);
            }
            health_changes.recv().await;
        }
    })
    .await
    .context("runtime MCP health observation did not arrive")??;
    assert_eq!(
        mcp_pool.get("node_did").and_then(Value::as_str),
        Some(node_did.as_str())
    );
    assert_eq!(
        mcp_pool.pointer("/totals/online").and_then(Value::as_i64),
        Some(1),
        "expected /mcp/pool totals to count the seeded online service: {mcp_pool}"
    );
    assert_eq!(
        mcp_pool.pointer("/totals/healthy").and_then(Value::as_i64),
        Some(1),
        "expected /mcp/pool totals to count the seeded healthy service: {mcp_pool}"
    );
    assert!(
        mcp_pool
            .get("services")
            .and_then(Value::as_array)
            .is_some_and(|services| services.iter().any(|service| {
                service.get("service_id").and_then(Value::as_str) == Some("runtime-mcp-pool-obs")
                    && service.get("tool_count").and_then(Value::as_i64) == Some(3)
                    && service.get("health_status").and_then(Value::as_str) == Some("healthy")
            })),
        "expected /mcp/pool to include the seeded service and tool count: {mcp_pool}"
    );
    assert!(
        !mcp_pool
            .get("services")
            .and_then(Value::as_array)
            .is_some_and(|services| services.iter().any(|service| {
                service.get("service_id").and_then(Value::as_str) == Some("runtime-mcp-pool-obs")
                    && service.get("health_status").and_then(Value::as_str) == Some("unreachable")
            })),
        "the runtime service must not be reported unreachable: {mcp_pool}"
    );
    assert_eq!(
        mcp_pool.pointer("/totals/healthy").and_then(Value::as_i64),
        Some(1),
        "the local measured service must count as healthy: {mcp_pool}"
    );
    assert_eq!(
        mcp_pool
            .pointer("/totals/unreachable")
            .and_then(Value::as_i64),
        Some(0),
        "the measured local service must not count as unreachable: {mcp_pool}"
    );
    assert_eq!(
        mcp_pool.pointer("/totals/unknown").and_then(Value::as_i64),
        Some(0),
        "the measured local service must not count as unknown: {mcp_pool}"
    );

    let mcp_off = client
        .get(format!("http://127.0.0.1:{port}/mcp"))
        .send()
        .await
        .context("probing /mcp")?;
    assert_eq!(
        mcp_off.status(),
        net::http::StatusCode::NOT_FOUND,
        "expected /mcp to be absent without --enable-mcp"
    );

    let response = client
        .get(format!("http://127.0.0.1:{port}/metrics"))
        .send()
        .await
        .context("fetching /metrics")?;
    assert!(
        response.status().is_success(),
        "unexpected status: {response:?}"
    );
    let content_type = response
        .headers()
        .get(net::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(
        content_type.starts_with("text/plain"),
        "unexpected content-type: {content_type}"
    );
    let body = response.text().await.context("reading /metrics body")?;
    assert!(
        body.contains("# HELP gents_up"),
        "expected gents_up help text in metrics body:\n{body}"
    );
    assert!(
        body.contains(r#"gents_up 1"#),
        "expected gents_up sample in metrics body:\n{body}"
    );
    assert!(
        body.contains(&format!(
            r#"gents_runtime_process_state{{node_did="{node_did}",state="ready"}} 1"#
        )),
        "expected ready process-state metric in metrics body:\n{body}"
    );
    assert!(
        body.contains(&format!(
            r#"gents_runtime_active_generation{{node_did="{node_did}"}}"#
        )),
        "expected active-generation metric in metrics body:\n{body}"
    );
    assert!(
        body.contains("gents_backend_enabled"),
        "expected backend metrics in metrics body:\n{body}"
    );

    assert!(
        body.contains(
            &r#"gents_runtime_runnable_agents{node_did="did:test:foreign-cli"} 1"#.to_string()
        ),
        "the foreign readiness row must be projected under its own DID:\n{body}"
    );
    assert!(
        body.contains(&format!(
            r#"gents_runtime_node_readiness_observed{{node_did="{node_did}"}} 1"#
        )),
        "the local readiness row must stay observed after the foreign seed:\n{body}"
    );
    assert!(
        body.contains(
            &r#"gents_runtime_process_state{node_did="did:test:foreign-cli",state="ready"} 1"#
                .to_string()
        ),
        "the foreign process-state one-hot must be projected from its own row:\n{body}"
    );

    Ok(())
}

#[nuclei::test(threads = 2)]
async fn server_exposes_fleet_slot_snapshot_endpoint() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;

    let model_name = format!("mock-fleet-slots-model-{}", Uuid::new_v4().simple());
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;
    let port = allocate_port()?;
    let agent_name = format!("cli-fleet-slots-{}", Uuid::new_v4().simple());
    let graphql = graphql_url(port);
    let request_content = format!("fleet slots live request {}", Uuid::new_v4());

    let init = run_init_json(
        &home_dir,
        &[
            "--node-name",
            &agent_name,
            "--model-name",
            &model_name,
            "--max-concurrent",
            "1",
            "--max-queue-depth",
            "2",
            "--inference-url",
            mock_endpoint.endpoint(),
        ],
    )?;
    let node_did = node_did_from_init(&init)?;
    let backend_id = init
        .pointer("/init/backend_id")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("init output missing backend_id: {init}"))?
        .to_string();
    let default_agent_did = init
        .pointer("/init/default_agent_did")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .context("init output missing provisioned default agent")?;

    let mut serve = spawn_server(&home_dir, port)?;
    wait_for_port(port, &mut serve)?;
    wait_for_runtime_ready(&graphql, &node_did, Duration::from_secs(30)).await?;

    let submitted = run_cli_json(
        &home_dir,
        &[
            "utils",
            "debug",
            "request",
            "submit",
            "--graphql",
            &graphql,
            "--node-did",
            &node_did,
            "--content",
            &request_content,
            "--no-wait",
        ],
    )?;
    let request_id = submitted
        .get("request_id")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("request submit output missing request_id: {submitted}"))?
        .to_string();
    wait_for_request_lifecycle_state(
        &graphql,
        &request_id,
        &["processing"],
        Duration::from_secs(30),
    )
    .await?;
    wait_for_inference_call_state(&graphql, &request_id, "running").await?;

    // The client key, as the node's native admin, reads the slot snapshot as
    // itself and so sees the Agent-owned inference calls.
    let authorization = support::graphql::served_endpoint(&graphql)
        .runtime_authorization()
        .await?
        .context("fixture client key is missing")?;
    let mut headers = net::http::header::HeaderMap::new();
    headers.insert(net::http::header::AUTHORIZATION, authorization.parse()?);
    let client = gents_protocol::graphql::http_client_builder()?
        .default_headers(headers)
        .build()?;
    let call_access = gents_store::config_client::ConfigAccess::Graphql(
        support::graphql::served_endpoint(&graphql),
    );
    let mut call_changes =
        gents_store::test_support::snapshot_reader::SnapshotReader::subscribe_changes(
            &call_access,
            "InferenceCall",
        )
        .await;
    let stable_deadline = nuclei::time::Instant::now() + Duration::from_secs(5);
    let (
        snapshot,
        active_calls,
        expected_backend_running,
        expected_backend_queued,
        expected_agent_running,
        expected_agent_queued,
    ) = loop {
        let response = client
            .get(format!("http://127.0.0.1:{port}/fleet/slots"))
            .send()
            .await
            .context("fetching /fleet/slots")?;
        assert!(
            response.status().is_success(),
            "unexpected /fleet/slots response: {response:?}"
        );
        let snapshot: Value = response.json().await.context("reading /fleet/slots body")?;
        let active_calls = active_inference_calls_for_backend(&graphql, &backend_id).await?;
        let backend_running = count_inference_calls(&active_calls, None, "running");
        let backend_queued = count_inference_calls(&active_calls, None, "queued");
        let snapshot_running = snapshot.pointer("/totals/assigned").and_then(Value::as_i64);
        let snapshot_queued = snapshot.pointer("/totals/queued").and_then(Value::as_i64);
        if snapshot_running == Some(backend_running) && snapshot_queued == Some(backend_queued) {
            break (
                snapshot,
                active_calls.clone(),
                backend_running,
                backend_queued,
                count_inference_calls(&active_calls, Some(&default_agent_did), "running"),
                count_inference_calls(&active_calls, Some(&default_agent_did), "queued"),
            );
        }
        if nuclei::time::timeout_at(stable_deadline, call_changes.recv())
            .await
            .is_err()
        {
            return Err(anyhow!(
                "fleet slot snapshot did not stabilize with active inference calls; snapshot={snapshot}; active_calls={}",
                Value::Array(active_calls)
            ));
        }
    };
    let expected_available = 1_i64.saturating_sub(expected_backend_running);
    assert!(
        expected_backend_running >= 1,
        "test setup should hold at least one running call; active calls={}",
        Value::Array(active_calls)
    );

    assert_eq!(
        snapshot.pointer("/source").and_then(Value::as_str),
        Some("graphql.derived_admission_state")
    );
    assert_eq!(
        snapshot.pointer("/totals/assigned").and_then(Value::as_i64),
        Some(expected_backend_running)
    );
    assert_eq!(
        snapshot
            .pointer("/totals/available")
            .and_then(Value::as_i64),
        Some(expected_available)
    );
    assert_eq!(
        snapshot.pointer("/totals/max").and_then(Value::as_i64),
        Some(1)
    );
    assert_eq!(
        snapshot.pointer("/totals/queued").and_then(Value::as_i64),
        Some(expected_backend_queued)
    );
    assert_eq!(
        snapshot
            .pointer("/expired/processing_requests")
            .and_then(Value::as_i64),
        Some(0)
    );

    let backend = find_snapshot_row(&snapshot, "backends", "backend_id", &backend_id)?;
    assert_eq!(
        backend.get("running").and_then(Value::as_i64),
        Some(expected_backend_running)
    );
    assert_eq!(
        backend.get("queued").and_then(Value::as_i64),
        Some(expected_backend_queued)
    );
    assert_eq!(
        backend.get("available").and_then(Value::as_i64),
        Some(expected_available)
    );
    assert_eq!(
        backend.get("max_concurrent").and_then(Value::as_i64),
        Some(1)
    );
    assert_eq!(
        backend.get("max_queue_depth").and_then(Value::as_i64),
        Some(2)
    );
    assert_eq!(
        backend.get("accepting_admission").and_then(Value::as_bool),
        Some(true)
    );

    let agent = find_snapshot_row(&snapshot, "agents", "agent_did", &default_agent_did)?;
    assert_eq!(
        agent.get("backend_id").and_then(Value::as_str),
        Some(backend_id.as_str())
    );
    assert_eq!(
        agent.get("assigned").and_then(Value::as_i64),
        Some(expected_agent_running)
    );
    assert_eq!(
        agent.get("available").and_then(Value::as_i64),
        Some(expected_available)
    );
    assert_eq!(agent.get("max").and_then(Value::as_i64), Some(1));
    assert_eq!(
        agent.get("queued").and_then(Value::as_i64),
        Some(expected_agent_queued)
    );

    let cli_snapshot = run_cli_json(
        &home_dir,
        &["utils", "debug", "fleet", "slots", "--graphql", &graphql],
    )?;
    assert_eq!(
        cli_snapshot.pointer("/totals/assigned"),
        snapshot.pointer("/totals/assigned")
    );
    assert_eq!(
        cli_snapshot.pointer("/backends/0/backend_id"),
        snapshot.pointer("/backends/0/backend_id")
    );

    Ok(())
}

/// Initializes a real home store at `agent_home`, then replaces the identity
/// fields of its `init.json`: serve opens the initialized store before it
/// resolves the configured identity.
fn initialized_home_with_identity(
    home_env: &std::path::Path,
    agent_home: &std::path::Path,
    identity: Value,
) -> Result<String> {
    let init = run_init_json(
        home_env,
        &[
            "--home",
            agent_home.to_str().context("utf-8 home")?,
            "--node-name",
            "mini-1-steward",
        ],
    )?;
    let init_path = agent_home.join("init.json");
    let mut config = read_json_file(&init_path)?;
    for (field, value) in identity.as_object().context("identity fields")? {
        config[field] = value.clone();
    }
    write_json_file(&init_path, &config)?;
    if let Some(key_path) = init["key_path"].as_str() {
        fs::remove_file(key_path)
            .with_context(|| format!("removing initialized key {key_path}"))?;
    }
    config["node_did"]
        .as_str()
        .map(str::to_owned)
        .context("initialized node DID")
}

#[nuclei::test(threads = 2)]
async fn server_rejects_real_initialized_did_without_key_path() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_env = tempdir.path().join("home-env");
    let agent_home = home_env.join(".gents");
    fs::create_dir_all(&agent_home)?;
    initialized_home_with_identity(
        &home_env,
        &agent_home,
        serde_json::json!({ "key_path": null, "identity_backend": null }),
    )?;
    let held_keys = || -> Result<Vec<std::path::PathBuf>> {
        let keys = agent_home.join("keys");
        if !keys.exists() {
            return Ok(Vec::new());
        }
        let mut entries = fs::read_dir(keys)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<std::io::Result<Vec<_>>>()?;
        entries.sort();
        Ok(entries)
    };
    let keys_before = held_keys()?;

    let port = allocate_port()?;
    let stderr = run_cli_failure_stderr(
        &home_env,
        &[
            "server",
            "--home",
            agent_home.to_str().expect("utf-8 home"),
            "--http-port",
            &port.to_string(),
        ],
    )?;
    assert!(
        stderr.contains("has no key_path and unsupported identity_backend"),
        "expected no-key-path/backend error, got:\n{stderr}"
    );
    assert_eq!(
        held_keys()?,
        keys_before,
        "server must not create a fallback file-key identity for a no-key initialized home"
    );

    Ok(())
}

#[nuclei::test(threads = 2)]
async fn server_rejects_macos_keychain_identity_without_label() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_env = tempdir.path().join("home-env");
    let agent_home = home_env.join(".gents");
    fs::create_dir_all(&agent_home)?;
    initialized_home_with_identity(
        &home_env,
        &agent_home,
        serde_json::json!({
            "key_path": null,
            "identity_backend": "macos-keychain",
            "keychain_label": null,
        }),
    )?;

    let port = allocate_port()?;
    let stderr = run_cli_failure_stderr(
        &home_env,
        &[
            "server",
            "--home",
            agent_home.to_str().expect("utf-8 home"),
            "--http-port",
            &port.to_string(),
        ],
    )?;
    assert!(
        stderr.contains("macos-keychain"),
        "expected macos-keychain error, got:\n{stderr}"
    );
    assert!(
        stderr.contains("no keychain_label"),
        "expected missing keychain label error, got:\n{stderr}"
    );

    Ok(())
}

#[nuclei::test(threads = 2)]
async fn server_rejects_real_initialized_did_with_missing_key_file_without_creating_it(
) -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_env = tempdir.path().join("home-env");
    let agent_home = home_env.join(".gents");
    let key_path = agent_home.join("missing-keys").join("missing.key");
    fs::create_dir_all(&agent_home)?;
    initialized_home_with_identity(
        &home_env,
        &agent_home,
        serde_json::json!({
            "key_path": key_path.to_string_lossy(),
            "identity_backend": null,
        }),
    )?;

    let port = allocate_port()?;
    let stderr = run_cli_failure_stderr(
        &home_env,
        &[
            "server",
            "--home",
            agent_home.to_str().expect("utf-8 home"),
            "--http-port",
            &port.to_string(),
        ],
    )?;
    assert!(
        stderr.contains("requires identity key"),
        "expected missing-key error, got:\n{stderr}"
    );
    assert!(
        stderr.contains("to already exist"),
        "expected no-create hint, got:\n{stderr}"
    );
    assert!(
        !key_path.exists(),
        "server must not create a new key for a real initialized DID with missing key file"
    );
    assert!(
        !key_path.parent().expect("key parent").exists(),
        "server must not create the missing key directory for an initialized DID"
    );

    Ok(())
}

#[nuclei::test(threads = 2)]
async fn server_startup_with_pinc_p2p_reports_runtime_connectivity() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;

    let model_name = format!("mock-p2p-ready-model-{}", Uuid::new_v4().simple());
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;

    let port = allocate_port()?;
    let agent_name = format!("cli-p2p-ready-{}", Uuid::new_v4().simple());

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
    let default_agent_did = agent_did_from_init(&init)?;
    let (mut serve, port, readiness) = p2p_bind::spawn_observed_server(
        &home_dir,
        port,
        &["--p2p-bind-addr", "127.0.0.1", "--p2p-port", "0"],
        "127.0.0.1:0".parse()?,
    )
    .await?;
    let graphql = graphql_url(port);
    wait_for_port(port, &mut serve)?;
    wait_for_runtime_ready(&graphql, &node_did, Duration::from_secs(30)).await?;

    assert_eq!(
        readiness.get("node_did").and_then(Value::as_str),
        Some(node_did.as_str())
    );
    assert_eq!(
        readiness.get("graphql").and_then(Value::as_str),
        Some(graphql.as_str())
    );
    assert_eq!(
        readiness.get("default_agent_did").and_then(Value::as_str),
        Some(default_agent_did.as_str())
    );
    assert_eq!(
        readiness.get("p2p_transport").and_then(Value::as_str),
        Some("pinc")
    );
    assert!(readiness
        .get("p2p_peer_id")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.is_empty()));
    assert!(readiness
        .get("p2p_listen_addresses")
        .and_then(Value::as_array)
        .is_some_and(|rows| !rows.is_empty()));

    let status_response = net::http::Client::new(gents_store::test_support::test_edge())
        .get(format!("http://127.0.0.1:{port}/status"))
        .header(
            net::http::header::AUTHORIZATION,
            support::graphql::node_principal_endpoint(&graphql)
                .runtime_authorization()
                .await?
                .context("fixture operator is missing")?,
        )
        .send()
        .await
        .context("fetching /status")?;
    assert!(
        status_response.status().is_success(),
        "unexpected /status response: {status_response:?}"
    );
    let status: Value = status_response
        .json()
        .await
        .context("reading /status body")?;
    assert_eq!(
        status.get("node_did").and_then(Value::as_str),
        Some(node_did.as_str())
    );
    assert_eq!(
        status.get("node_name").and_then(Value::as_str),
        Some(agent_name.as_str())
    );
    assert_eq!(
        status.get("p2p_transport").and_then(Value::as_str),
        Some("pinc")
    );
    assert!(status
        .get("p2p_peer_id")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.is_empty()));
    assert!(status
        .get("p2p_listen_addresses")
        .and_then(Value::as_array)
        .is_some_and(|rows| !rows.is_empty()));

    let runtime_state = read_runtime_state_json(&home_dir)?;
    assert_eq!(
        runtime_state.get("p2p_transport").and_then(Value::as_str),
        Some("pinc")
    );
    assert_eq!(
        runtime_state.get("p2p_peer_id"),
        readiness.get("p2p_peer_id")
    );
    assert_eq!(
        runtime_state.get("p2p_listen_addresses"),
        readiness.get("p2p_listen_addresses")
    );

    Ok(())
}

#[nuclei::test(threads = 2)]
async fn server_listens_where_the_homes_network_settings_say() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;

    let model_name = format!("mock-network-settings-model-{}", Uuid::new_v4().simple());
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;
    let port = allocate_port()?;
    let p2p_port = allocate_port()?;
    let agent_name = format!("cli-network-settings-{}", Uuid::new_v4().simple());
    run_init_json(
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
    fs::write(
        home_dir.join(".gents").join("network.json"),
        serde_json::to_vec(&json!({
            "http_addr": "127.0.0.1",
            "p2p_bind_addr": "127.0.0.1",
            "p2p_port": p2p_port,
        }))?,
    )?;

    let (mut serve, port, readiness) = p2p_bind::spawn_observed_server(
        &home_dir,
        port,
        &[],
        std::net::SocketAddr::from(([127, 0, 0, 1], p2p_port)),
    )
    .await?;
    wait_for_port(port, &mut serve)?;
    let listen = readiness
        .get("p2p_listen_addresses")
        .and_then(Value::as_array)
        .context("readiness lists P2P listen addresses")?;
    assert!(
        listen
            .iter()
            .filter_map(Value::as_str)
            .any(|address| address.contains(&format!("127.0.0.1:{p2p_port}"))),
        "P2P must listen on the persisted port {p2p_port}: {listen:?}"
    );
    Ok(())
}

#[nuclei::test(threads = 2)]
async fn server_disables_p2p_when_persisted_network_settings_choose_none() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;

    let model_name = format!("mock-network-none-model-{}", Uuid::new_v4().simple());
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;
    let port = allocate_port()?;
    let agent_name = format!("cli-network-none-{}", Uuid::new_v4().simple());
    let _init = run_init_json(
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
    fs::write(
        home_dir.join(".gents").join("network.json"),
        serde_json::to_vec(&json!({
            "p2p_transport": "none",
        }))?,
    )?;

    let (mut serve, readiness) = spawn_server_with_ready_json(&home_dir, port, &[], &[])?;
    wait_for_port(port, &mut serve)?;

    assert_eq!(
        readiness.get("p2p_transport").and_then(Value::as_str),
        Some("none")
    );
    assert!(readiness.get("p2p_peer_id").is_some_and(Value::is_null));

    let status = run_cli_json(&home_dir, &["status"])?;
    assert_eq!(
        status.get("p2p_transport").and_then(Value::as_str),
        Some("none")
    );
    assert_eq!(
        status.get("p2p_enabled").and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        status.get("p2p_broadcast_state").and_then(Value::as_str),
        Some("disabled")
    );
    assert!(status.get("p2p_error").is_some_and(Value::is_null));
    Ok(())
}

#[nuclei::test(threads = 2)]
async fn server_startup_defaults_to_pinc_p2p_for_desktop_pairing() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;

    let model_name = format!("mock-default-pinc-model-{}", Uuid::new_v4().simple());
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;

    let port = allocate_port()?;
    let agent_name = format!("cli-default-pinc-{}", Uuid::new_v4().simple());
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
    let (mut serve, readiness) = spawn_server_with_ready_json(&home_dir, port, &[], &[])?;
    wait_for_port(port, &mut serve)?;
    wait_for_runtime_ready(&graphql, &node_did, Duration::from_secs(30)).await?;

    assert_eq!(
        readiness.get("p2p_transport").and_then(Value::as_str),
        Some("pinc")
    );
    assert!(readiness
        .get("p2p_peer_id")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.is_empty()));
    assert!(readiness
        .get("p2p_listen_addresses")
        .and_then(Value::as_array)
        .is_some_and(|rows| !rows.is_empty()));

    let runtime_state = read_runtime_state_json(&home_dir)?;
    assert_eq!(
        runtime_state.get("p2p_transport").and_then(Value::as_str),
        Some("pinc")
    );
    assert_eq!(
        runtime_state.get("p2p_peer_id"),
        readiness.get("p2p_peer_id")
    );
    assert_eq!(
        runtime_state.get("p2p_listen_addresses"),
        readiness.get("p2p_listen_addresses")
    );

    Ok(())
}

#[nuclei::test(threads = 2)]
async fn server_starts_in_degraded_mode_when_backend_is_unavailable() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;

    let model_name = format!("mock-degraded-model-{}", Uuid::new_v4().simple());
    let agent_name = format!("cli-degraded-{}", Uuid::new_v4().simple());

    let init = run_init_json(
        &home_dir,
        &[
            "--node-name",
            &agent_name,
            "--model-name",
            &model_name,
            "--inference-url",
            "http://127.0.0.1:9/v1",
        ],
    )?;
    let node_did = node_did_from_init(&init)?;
    let backend_id = init
        .pointer("/init/backend_id")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("init output missing backend_id: {init}"))?
        .to_string();

    let (mut warm_server, warm_port, _) =
        spawn_server_with_ready_json_recovering(&home_dir, allocate_port()?, &[], &[])?;
    wait_for_runtime_ready(&graphql_url(warm_port), &node_did, Duration::from_secs(30)).await?;
    graphql_query(
        &graphql_url(warm_port),
        &format!(
            r#"mutation {{
                update_InferenceBackend(
                    filter: {{
                        node_did: {{ _eq: "{}" }},
                        backend_id: {{ _eq: "{}" }}
                    }},
                    input: {{ probe_status: "unknown", last_probe: null }}
                ) {{ _docID }}
            }}"#,
            escape_graphql_string(&node_did),
            escape_graphql_string(&backend_id),
        ),
    )
    .await
    .context("seeding an unavailable backend observation")?;
    warm_server
        .child
        .kill()
        .context("stopping warm server after backend downgrade")?;
    warm_server
        .child
        .wait()
        .context("waiting for warm server shutdown")?;

    let (_serve, port, readiness) =
        spawn_server_with_ready_json_recovering(&home_dir, allocate_port()?, &[], &[])?;
    let graphql = graphql_url(port);
    wait_for_runtime_ready(&graphql, &node_did, Duration::from_secs(30)).await?;

    assert_eq!(
        readiness.get("status").and_then(Value::as_str),
        Some("serving")
    );
    assert_eq!(
        readiness.get("readiness_status").and_then(Value::as_str),
        Some("degraded")
    );
    assert_eq!(
        readiness
            .get("runnable_agents")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0)
    );
    let unavailable = readiness
        .get("unavailable_agents")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("readiness missing unavailable_agents: {readiness}"))?;
    assert_eq!(unavailable.len(), 1);
    let reason = unavailable
        .first()
        .and_then(|entry| entry.get("message"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    assert!(
        reason.contains("inference backend is temporarily unavailable"),
        "unexpected unavailable reason: {reason}"
    );
    assert_eq!(
        readiness.get("graphql").and_then(Value::as_str),
        Some(graphql.as_str())
    );

    let status = run_cli_json(&home_dir, &["status"])?;
    assert_eq!(
        status.get("process_state").and_then(Value::as_str),
        Some("ready")
    );
    assert_eq!(
        status.get("readiness_status").and_then(Value::as_str),
        Some("degraded")
    );
    assert_eq!(
        status.get("runnable_agent_count").and_then(Value::as_i64),
        Some(0)
    );
    let status_unavailable = status
        .get("unavailable_agents")
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow!("status output missing unavailable_agents: {status}"))?;
    assert_eq!(status_unavailable.len(), 1);
    let status_reason = status_unavailable
        .values()
        .next()
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    assert!(
        status_reason.contains("inference backend is temporarily unavailable"),
        "unexpected status unavailable reason: {status_reason}"
    );

    Ok(())
}

#[nuclei::test(threads = 2)]
async fn init_and_server_use_backend_specific_api_key_env_var() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;

    let model_name = format!("mock-auth-model-{}", Uuid::new_v4().simple());
    let expected_reply = "AUTH_BACKEND_OK";
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .replies(expected_reply)
            .require_bearer(Some("backend-key"))
            .start()?;

    let port = allocate_port()?;
    let agent_name = format!("cli-auth-{}", Uuid::new_v4().simple());

    let init = run_init_json(
        &home_dir,
        &[
            "--node-name",
            &agent_name,
            "--model-name",
            &model_name,
            "--api-key-env-var",
            "GENTS_TEST_CLI_BACKEND_KEY",
            "--inference-url",
            mock_endpoint.endpoint(),
        ],
    )?;
    assert_eq!(
        init.pointer("/init/api_key_env_var")
            .and_then(Value::as_str),
        Some("GENTS_TEST_CLI_BACKEND_KEY")
    );
    let node_did = node_did_from_init(&init)?;
    let backend_id = init
        .pointer("/init/backend_id")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("init output missing backend_id: {init}"))?
        .to_string();
    let tools_id = generated_tools_id_for_agent(&agent_did_from_init(&init)?);

    let (_serve, port, readiness) = spawn_server_with_ready_json_recovering(
        &home_dir,
        port,
        &[],
        &[("GENTS_TEST_CLI_BACKEND_KEY", "backend-key")],
    )?;
    let graphql = graphql_url(port);
    assert_eq!(
        readiness.get("graphql").and_then(Value::as_str),
        Some(graphql.as_str()),
        "serving payload must identify the allocated GraphQL endpoint"
    );

    assert_runtime_init_state(
        &graphql,
        &node_did,
        &backend_id,
        &tools_id,
        ExpectedBackend {
            provider_kind: "OpenAiCompatible",
            endpoint: mock_endpoint.endpoint(),
            api_key: None,
            api_key_env_var: Some("GENTS_TEST_CLI_BACKEND_KEY"),
            model_name: &model_name,
        },
        ExpectedModes {
            file_tools_mode: "ReadOnly",
            bash_mode: None,
            prompt_snippet: "read-only operating mode",
        },
    )
    .await?;

    let output = run_cli_text(
        &home_dir,
        &[
            "-p",
            "backend auth should flow through the configured env var",
        ],
    )?;
    assert!(
        output.contains(expected_reply),
        "expected chat output to contain {expected_reply}, got:\n{output}"
    );

    Ok(())
}

#[nuclei::test(threads = 2)]
async fn query_command_reconstructs_a_trace() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;

    let model_name = format!("mock-query-model-{}", Uuid::new_v4().simple());
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;
    let port = allocate_port()?;
    let agent_name = format!("cli-query-{}", Uuid::new_v4().simple());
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

    let node_did_literal = escape_graphql_string(&node_did);
    let request_response = graphql_query(
        &graphql,
        &format!(
            r#"mutation {{ create_AgentRequest(input: {{purpose: "normal",  request_id: "trace-req", node_did: "{node_did_literal}", session_id: "trace-session", lifecycle_state: "completed", content: "hi", created_at: "2026-06-03T10:00:00Z" }}) {{ _docID }} }}"#
        ),
    )
    .await
    .context("seeding trace request")?;
    let request_doc_id =
        gents_protocol::graphql::extract_mutation_doc_id(&request_response, "AgentRequest")?;

    let request_doc_id_literal = escape_graphql_string(&request_doc_id);
    graphql_query(
        &graphql,
        &format!(
            r#"mutation {{ create_AgentToolCall(input: {{ tool_call_key: "trace-tc", request_id: "trace-req", request_doc_id: "{request_doc_id_literal}", session_id: "trace-session", node_did: "{node_did_literal}", message_sequence: 1, tool_name: "query", tool_call_id: "trace-tc-1", status: "completed", lifecycle_state: "completed", started_at: "2026-06-03T10:00:01Z", completed_at: "2026-06-03T10:00:02Z" }}) {{ _docID }} }}"#
        ),
    )
    .await
    .context("seeding trace tool call")?;

    use gents_protocol::output::rows::{
        output_segment_create_variables, transcript_message_create_variables,
        CREATE_AGENT_MESSAGE_MUTATION, CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
    };
    use gents_protocol::output::{
        MessageBlock, MessagePublication, MessageRole, OutputOutcome, OutputSegment, OutputSource,
        OutputWriter, PayloadPresentation, PayloadRef, PresentedPayload, SegmentRun, SourceClose,
        StreamDeclaration, StreamPayload, TerminalOutput, TranscriptMessage,
    };
    use gents_protocol::rendered_request::{CaptureScope, CaptureScopeKind};

    let access = gents_store::config_client::ConfigAccess::Graphql(
        crate::support::graphql::served_endpoint(&graphql),
    );
    let segment = OutputSegment {
        node_did: node_did.clone(),
        requester_did: None,
        session_id: "trace-session".to_string(),
        request_doc_id: request_doc_id.clone(),
        source: OutputSource::ProviderTurn {
            scope: CaptureScope {
                kind: CaptureScopeKind::Inference,
                seq: 1,
            },
            turn_index: 0,
            attempt: 0,
        },
        writer: OutputWriter::RequestExecution {
            execution_generation: "trace-generation".to_string(),
        },
        ordinal: Some(0),
        runs: vec![SegmentRun {
            stream: 0,
            bytes: "hello".len() as u32,
            declaration: Some(StreamDeclaration {
                block_index: 0,
                part_index: 0,
                payload: StreamPayload::Text,
            }),
        }],
        stream_bytes_after: None,
        payload: "hello".to_string(),
        close: Some(SourceClose::Closed {
            outcome: OutputOutcome::Complete,
            segments: 1,
            stream_bytes: vec!["hello".len() as u64],
        }),
        created_at: "2026-06-03T10:00:03Z".to_string(),
    };
    let segment_response = graphql_mutation_with_variables(
        &access,
        CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
        &output_segment_create_variables(&segment)?,
    )
    .await?;
    let close_doc_id =
        gents_protocol::graphql::extract_mutation_doc_id(&segment_response, "AgentOutputSegment")?;

    let header = TranscriptMessage {
        native_request_id: None,
        message_key: gents_session::session::sequence_message_key(
            &node_did,
            "trace-session",
            None,
            1,
        ),
        session_id: "trace-session".to_string(),
        node_did: node_did.clone(),
        requester_did: None,
        request_doc_id: Some(request_doc_id.clone()),
        publication: MessagePublication::RequestExecution {
            execution_generation: "trace-generation".to_string(),
        },
        outcome: OutputOutcome::Complete,
        sequence: 1,
        role: MessageRole::Assistant,
        native_id: None,
        blocks: vec![MessageBlock::Text {
            text: PresentedPayload {
                output: PayloadRef {
                    close_doc_id: close_doc_id.clone(),
                    stream: 0,
                },
                presentation: PayloadPresentation::Full,
            },
        }],
        created_at: "2026-06-03T10:00:04Z".to_string(),
    };
    let header_response = graphql_mutation_with_variables(
        &access,
        CREATE_AGENT_MESSAGE_MUTATION,
        &transcript_message_create_variables(&header)?,
    )
    .await?;
    let message_doc_id =
        gents_protocol::graphql::extract_mutation_doc_id(&header_response, "AgentMessage")?;

    let selection = serde_json::to_value(TerminalOutput::Message {
        message_doc_id: message_doc_id.clone(),
    })?;
    graphql_mutation_with_variables(
        &access,
        r#"mutation($request_doc_id: ID!, $terminal_output: JSON!, $lifecycle_state: String!) {
                update_AgentRequest(
                    filter: { _docID: { _eq: $request_doc_id } }
                    input: { terminal_output: $terminal_output, lifecycle_state: $lifecycle_state }
                ) { _docID }
            }"#,
        &serde_json::json!({
            "request_doc_id": request_doc_id,
            "terminal_output": selection,
            "lifecycle_state": "completed",
        }),
    )
    .await
    .context("stamping trace terminal selection")?;

    let request = run_cli_json(
        &home_dir,
        &[
            "utils",
            "data",
            "query",
            "--graphql",
            &graphql,
            "--collection",
            "AgentRequest",
            "--field",
            "request_id",
            "--field",
            "session_id",
            "--field",
            "lifecycle_state",
            "--filter",
            r#"{"request_id":{"_eq":"trace-req"}}"#,
        ],
    )?;
    assert_eq!(
        request.get("returned_count").and_then(Value::as_i64),
        Some(1),
        "{request}"
    );
    let req_row = &request["results"][0];
    assert_eq!(req_row["session_id"].as_str(), Some("trace-session"));
    assert_eq!(req_row["lifecycle_state"].as_str(), Some("completed"));

    let tool_calls = run_cli_json(
        &home_dir,
        &[
            "utils",
            "data",
            "query",
            "--graphql",
            &graphql,
            "--collection",
            "AgentToolCall",
            "--field",
            "request_id",
            "--field",
            "request_doc_id",
            "--field",
            "tool_name",
            "--field",
            "status",
            "--field",
            "lifecycle_state",
            "--filter",
            r#"{"request_id":{"_eq":"trace-req"}}"#,
        ],
    )?;
    assert_eq!(
        tool_calls.get("returned_count").and_then(Value::as_i64),
        Some(1),
        "{tool_calls}"
    );
    let tc = &tool_calls["results"][0];
    assert_eq!(tc["tool_name"].as_str(), Some("query"));
    assert_eq!(
        tc["lifecycle_state"].as_str(),
        Some("completed"),
        "tool lifecycle is the execution outcome owner"
    );

    let request_response = graphql_query(
        &graphql,
        &format!(
            r#"{{
                AgentRequest(
                    filter: {{ request_id: {{ _eq: "{}" }} }},
                    limit: 1
                ) {{
                    _docID node_did requester_did session_id request_id
                    lifecycle_state failure_reason terminal_output
                }}
            }}"#,
            escape_graphql_string("trace-req"),
        ),
    )
    .await?;
    let request_row_value = first_graphql_row(&request_response, "AgentRequest")?.clone();
    let request_row: gents_protocol::row::AgentRequestRow =
        serde_json::from_value(request_row_value).context("decoding canonical AgentRequest row")?;
    assert_eq!(
        request_row.session_id.as_deref(),
        Some("trace-session"),
        "request row lost session_id"
    );
    assert_eq!(
        request_row
            .lifecycle_state
            .context("request row lost lifecycle_state")?
            .as_str(),
        "completed"
    );
    let output = gents_session::session::observe_request_output(
        &gents_store::config_client::ConfigAccess::Graphql(
            crate::support::graphql::served_endpoint(&graphql),
        ),
        &request_row,
    )
    .await?;
    let gents_session::session::CanonicalRequestOutput::TerminalMessage {
        header: exported_header,
        message: exported_message,
        ..
    } = &output
    else {
        panic!("expected canonical terminal message export, got: {output:?}");
    };
    assert_eq!(
        exported_header.request_doc_id.as_deref(),
        request_row.doc_id.as_deref(),
        "export resolves the exact physical request"
    );
    assert_eq!(exported_header.session_id, "trace-session");
    let gents_protocol::message::Message::Assistant { content, .. } = exported_message else {
        panic!("expected reconstructed assistant message, got: {exported_message:?}");
    };
    assert_eq!(
        content.first().and_then(|block| match block {
            gents_protocol::message::AssistantContent::Text(gents_protocol::message::Text {
                text,
                ..
            }) => Some(text.as_str()),
            _ => None,
        }),
        Some("hello"),
        "exported transcript must reconstruct the streamed text"
    );

    let messages = run_cli_json(
        &home_dir,
        &[
            "utils",
            "data",
            "query",
            "--graphql",
            &graphql,
            "--collection",
            "AgentMessage",
            "--field",
            "session_id",
            "--field",
            "role",
            "--field",
            "sequence",
            "--filter",
            r#"{"session_id":{"_eq":"trace-session"}}"#,
        ],
    )?;
    let msg_row = &messages["results"][0];
    assert_eq!(msg_row["role"].as_str(), Some("assistant"));

    assert_eq!(
        req_row["session_id"].as_str(),
        msg_row["session_id"].as_str()
    );
    assert_eq!(
        tc["request_id"].as_str(),
        Some("trace-req"),
        "tool call stays bound to the logical request coordinate"
    );
    assert_eq!(
        exported_header.request_doc_id.as_deref(),
        request_row.doc_id.as_deref(),
        "tool call request and terminal header resolve to one physical request"
    );

    let denied = run_cli_failure_stderr(
        &home_dir,
        &[
            "utils",
            "data",
            "query",
            "--graphql",
            &graphql,
            "--collection",
            "InferenceBackend",
            "--field",
            "auth",
        ],
    )?;
    assert!(
        denied.contains("restricted"),
        "expected secret guard to fire: {denied}"
    );

    let diagnostic = run_cli_failure_stderr(
        &home_dir,
        &[
            "utils",
            "data",
            "query",
            "--graphql",
            &graphql,
            "--collection",
            "AgentToolCall",
            "--field",
            "created_at",
        ],
    )?;
    assert!(diagnostic.contains("created_at"), "{diagnostic}");
    assert!(
        diagnostic.contains("started_at") && diagnostic.contains("completed_at"),
        "suggestions missing: {diagnostic}"
    );
    assert!(
        diagnostic.contains("tool_call_key"),
        "field inventory missing: {diagnostic}"
    );

    let inventory = run_cli_json(
        &home_dir,
        &[
            "utils",
            "data",
            "query",
            "--graphql",
            &graphql,
            "--collection",
            "InferenceBackend",
            "--field",
            "*",
        ],
    )?;
    assert_eq!(inventory["discovery"], Value::Bool(true), "{inventory}");
    let field_names: Vec<&str> = inventory["fields"]
        .as_array()
        .context("discovery fields array")?
        .iter()
        .filter_map(|f| f["name"].as_str())
        .collect();
    assert!(field_names.contains(&"backend_id"), "{field_names:?}");
    assert!(
        !field_names.contains(&"auth"),
        "secret leaked into discovery inventory: {field_names:?}"
    );

    Ok(())
}

#[nuclei::test(threads = 2)]
async fn trace_of_a_served_home_reads_only_as_its_user() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    let caller_dir = tempdir.path().join("caller");
    fs::create_dir_all(&home_dir)?;
    fs::create_dir_all(&caller_dir)?;
    let model_name = format!("mock-trace-home-model-{}", Uuid::new_v4().simple());
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;
    let init = run_init_json(
        &home_dir,
        &[
            "--node-name",
            &format!("cli-trace-home-{}", Uuid::new_v4().simple()),
            "--model-name",
            &model_name,
            "--inference-url",
            mock_endpoint.endpoint(),
        ],
    )?;
    let node_did = node_did_from_init(&init)?;
    let (_serve, port, _) =
        spawn_server_with_ready_json_recovering(&home_dir, allocate_port()?, &[], &[])?;
    let graphql = graphql_url(port);
    graphql_query(
        &graphql,
        &format!(
            r#"mutation {{ create_AgentRequest(input: {{purpose: "normal", request_id: "home-trace-req", node_did: "{}", session_id: "home-trace-session", lifecycle_state: "completed", content: "hi", created_at: "2026-06-03T10:00:00Z" }}) {{ _docID }} }}"#,
            escape_graphql_string(&node_did)
        ),
    )
    .await
    .context("seeding the traced request")?;

    let trace = ["utils", "debug", "trace", "timeline", "--graphql", &graphql];
    let request = ["--request-id", "home-trace-req"];
    // Every CLI caller holds its own User key: the served node admits only its own.
    let foreign = run_cli_failure_stderr(&caller_dir, &[&trace[..], &request[..]].concat())?;
    assert!(
        foreign.contains("does not admit this identity"),
        "{foreign}"
    );
    assert!(!foreign.contains("gents init"), "{foreign}");

    let served_home = home_dir.join(".gents");
    let served_home = served_home.to_str().context("home path is not UTF-8")?;
    // Naming the home does not lend its User's key to another caller.
    let named = run_cli_failure_stderr(
        &caller_dir,
        &[&trace[..], &["--home", served_home], &request[..]].concat(),
    )?;
    assert!(named.contains("does not admit this identity"), "{named}");
    assert!(!named.contains("gents init"), "{named}");
    let timeline = run_cli_json(
        &home_dir,
        &[&trace[..], &["--home", served_home], &request[..]].concat(),
    )?;
    assert_eq!(
        timeline.pointer("/request_id").and_then(Value::as_str),
        Some("home-trace-req"),
        "{timeline}"
    );
    Ok(())
}

#[nuclei::test(threads = 2)]
async fn mcp_endpoint_serves_defra_query() -> Result<()> {
    use gents_protocol::mcp::CallToolRequestParams;
    use gents_session::mcp::client::{StreamableHttpClient, StreamableHttpClientConfig};

    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;

    let model_name = format!("mock-mcp-model-{}", Uuid::new_v4().simple());
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;
    let agent_name = format!("cli-mcp-{}", Uuid::new_v4().simple());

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

    let (_serve, port, _) = spawn_server_with_ready_json_recovering(
        &home_dir,
        allocate_port()?,
        &["--enable-mcp", "--mcp-write-collection", "McpParcel"],
        &[],
    )?;
    let graphql = graphql_url(port);
    wait_for_runtime_ready(&graphql, &node_did, Duration::from_secs(30)).await?;

    for mutation in [
        format!(
            r#"mutation {{ create_AgentRequest(input: {{purpose: "normal",  request_id: "mcp-req", node_did: "{node_did}", session_id: "mcp-session", lifecycle_state: "completed", created_at: "2026-06-03T10:00:00Z" }}) {{ _docID }} }}"#
        ),
        r#"mutation { create_AgentToolCall(input: { tool_call_key: "mcp-tc", request_id: "mcp-req", session_id: "mcp-session", tool_name: "query", status: "completed" }) { _docID } }"#.to_string(),
    ] {
        graphql_query(&graphql, &mutation)
            .await
            .context("seeding mcp trace")?;
    }

    let config = StreamableHttpClientConfig::with_uri(format!("http://127.0.0.1:{port}/mcp"));
    let mcp = StreamableHttpClient::connect_on(gents_store::test_support::test_edge(), config)
        .await
        .context("MCP client handshake with /mcp")?;
    assert_eq!(
        mcp.protocol_version(),
        gents_protocol::mcp::PROTOCOL_VERSION
    );

    let _identity = identity_from_init(&init)?;
    let bearer = gents_store::identity::defradb_bearer_authorization(
        &node_did,
        &format!("127.0.0.1:{port}"),
    )?;
    let config = StreamableHttpClientConfig::with_uri(format!("http://127.0.0.1:{port}/mcp"))
        .auth_header(bearer.strip_prefix("Bearer ").unwrap());
    let authenticated =
        StreamableHttpClient::connect_on(gents_store::test_support::test_edge(), config).await?;

    let tools = mcp.list_tools().await.context("list_tools")?;
    assert!(
        tools.tools.iter().any(|tool| tool.name == "query"),
        "expected defra_query in advertised tools: {:?}",
        tools
            .tools
            .iter()
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>()
    );

    let fields = serde_json::json!({
        "argv": ["fields"], "collection": "AgentToolCall"
    });
    let unsigned_fields = mcp
        .call_tool(
            CallToolRequestParams::new("query").with_arguments(fields.as_object().unwrap().clone()),
        )
        .await;
    assert!(
        match unsigned_fields {
            Err(_) => true,
            Ok(response) => response
                .as_complete()
                .is_some_and(|result| result.is_error == Some(true)),
        },
        "anonymous MCP query must fail"
    );

    let protected_args = serde_json::json!({
        "argv": ["find"], "collection": "AgentToolCall",
        "options": {"fields": ["request_id", "request_doc_id", "tool_name", "lifecycle_state"],
        "filter": { "request_id": { "_eq": "mcp-req" } }}
    });
    let params = CallToolRequestParams::new("query")
        .with_arguments(protected_args.as_object().unwrap().clone());
    let protected = mcp.call_tool(params).await;
    let protected_text = match protected {
        Err(error) => error.to_string(),
        Ok(response) => response
            .into_complete()
            .expect("expected complete query response")
            .content
            .iter()
            .filter_map(|content| content.as_text())
            .collect::<String>(),
    };
    assert!(
        !protected_text.contains("mcp-req"),
        "anonymous MCP query exposed a protected AgentToolCall row: {protected_text}"
    );

    let user_bearer = support::graphql::served_endpoint(&graphql)
        .runtime_authorization()
        .await?
        .context("served user authorization")?;
    let user_config = StreamableHttpClientConfig::with_uri(format!("http://127.0.0.1:{port}/mcp"))
        .auth_header(user_bearer.strip_prefix("Bearer ").unwrap());
    let user_mcp =
        StreamableHttpClient::connect_on(gents_store::test_support::test_edge(), user_config)
            .await?;
    let allowed = user_mcp
        .call_tool(
            CallToolRequestParams::new("query")
                .with_arguments(protected_args.as_object().unwrap().clone()),
        )
        .await?
        .into_complete()
        .context("expected complete query result")?;
    let allowed_text = allowed
        .content
        .iter()
        .filter_map(|content| content.as_text())
        .collect::<String>();
    assert!(allowed_text.contains("mcp-req"), "{allowed_text}");

    let denied_args = serde_json::json!({"argv":["find"], "collection": "InferenceBackend", "options":{"fields": ["auth"]} });
    let denied_params = CallToolRequestParams::new("query")
        .with_arguments(denied_args.as_object().unwrap().clone());
    let denied = authenticated.call_tool(denied_params).await;
    let blocked = match denied {
        Err(_) => true,
        Ok(response) => response.as_complete().is_some_and(|result| {
            result.is_error == Some(true)
                || result.content.iter().any(|content| {
                    content
                        .as_text()
                        .map(|t| t.contains("restricted"))
                        .unwrap_or(false)
                })
        }),
    };
    assert!(
        blocked,
        "expected MCP defra_query to block backend auth selection"
    );

    assert!(tools.tools.iter().any(|tool| tool.name == "write"));
    let preview = serde_json::json!({"argv":["preview","create"],"collection":"McpParcel","options":{"input":{"reference":"MCP-7","status":"queued"}}});
    let unsigned = mcp
        .call_tool(
            CallToolRequestParams::new("write")
                .with_arguments(preview.as_object().unwrap().clone()),
        )
        .await;
    assert!(
        match unsigned {
            Err(_) => true,
            Ok(response) => response
                .as_complete()
                .is_some_and(|result| result.is_error == Some(true)),
        },
        "anonymous MCP write must fail"
    );
    let access = gents_store::config_client::ConfigAccess::Graphql(
        support::graphql::node_principal_endpoint(&graphql),
    );
    access
        .add_collection("type McpParcel { reference: String status: String }")
        .await?;
    let bearer = gents_store::identity::defradb_bearer_authorization(
        &node_did,
        &format!("127.0.0.1:{port}"),
    )?;
    let config = StreamableHttpClientConfig::with_uri(format!("http://127.0.0.1:{port}/mcp"))
        .auth_header(bearer.strip_prefix("Bearer ").unwrap());
    let authenticated =
        StreamableHttpClient::connect_on(gents_store::test_support::test_edge(), config).await?;
    let result = authenticated
        .call_tool(
            CallToolRequestParams::new("query").with_arguments(fields.as_object().unwrap().clone()),
        )
        .await
        .context("call_tool defra_query fields")?
        .into_complete()
        .context("expected complete fields result")?;
    let text = result
        .content
        .iter()
        .filter_map(|content| content.as_text())
        .collect::<String>();
    let payload: Value = serde_json::from_str(&text).context("MCP field inventory is JSON")?;
    assert_eq!(payload["discovery"], true, "{payload}");
    assert!(
        payload["fields"]
            .as_array()
            .is_some_and(|fields| fields.iter().any(|field| field["name"] == "tool_name")),
        "a signed caller's schema introspection should list AgentToolCall fields: {payload}"
    );
    for command in [
        preview,
        serde_json::json!({"argv":["preview","update"],"collection":"McpParcel","options":{"filter":{"reference":{"_eq":"MCP-7"}},"max_targets":1,"input":{"status":"delivered"}}}),
        serde_json::json!({"argv":["preview","delete"],"collection":"McpParcel","options":{"filter":{"reference":{"_eq":"MCP-7"}},"max_targets":1}}),
    ] {
        let result = authenticated
            .call_tool(
                CallToolRequestParams::new("write")
                    .with_arguments(command.as_object().unwrap().clone()),
            )
            .await?
            .into_complete()
            .context("expected complete write preview result")?;
        assert_ne!(result.is_error, Some(true), "{result:?}");
        let text = result
            .content
            .iter()
            .filter_map(|v| v.as_text())
            .collect::<String>();
        let preview: Value = serde_json::from_str(&text)?;
        assert_eq!(preview["effect"]["target_count"], 1);
        let applied = authenticated
            .call_tool(
                CallToolRequestParams::new("write")
                    .with_arguments(preview["next_call"]["args"].as_object().unwrap().clone()),
            )
            .await?
            .into_complete()
            .context("expected complete write apply result")?;
        assert_ne!(applied.is_error, Some(true), "{applied:?}");
    }
    assert_eq!(
        access.execute("{McpParcel{reference status}}").await?["data"]["McpParcel"],
        serde_json::json!([])
    );
    authenticated.close().await;
    mcp.close().await;
    Ok(())
}

#[nuclei::test(threads = 2)]
async fn owner_reads_job_fields() -> Result<()> {
    use gents_protocol::job::{JobBudget, JobCeiling, JobOrigin, JobPin, JobProgress, JobState};

    let served = McpHome::start("owner-job-fields", &[]).await?;
    let access = gents_store::config_client::ConfigAccess::Graphql(
        support::graphql::served_endpoint(&graphql_url(served.port)),
    );
    let did = served.owner_did.as_str();

    let pin = JobPin {
        script_id: "fixture-script".into(),
        source_digest: "sha256:source".into(),
        origin: JobOrigin::Installed,
        engine_digest: "sha256:engine".into(),
        plugin_ref: "fixture/workflow".into(),
        agent_budget: 4,
        handle: "call-mcp".into(),
        cwd: "/fixture/cwd".into(),
        adopted_at: 1_780_000_000_000,
        args_digest: "sha256:args".into(),
        chain_root_doc_id: String::new(),
        resume_of: None,
        replayed_from: None,
        ceiling_at_pin: JobCeiling {
            targets: vec!["general".into()],
            max_live: 2,
            max_spawns: 8,
            max_messages_per_slot: 4,
            result_bytes: 65_536,
            max_wall_secs: 600,
        },
    };
    let progress = JobProgress {
        title: "Job call-mcp".into(),
        state: JobState::Completed,
        pause_reason: None,
        phases: Vec::new(),
        active: Vec::new(),
        spawned: 2,
        budget: JobBudget {
            total: 4,
            spent: 2,
            remaining: 2,
        },
        last_event: "seeded".into(),
        last_event_at: None,
        question: None,
        observed_terminal_children: 0,
        revision: 1,
    };
    let step_state = json!({"fixture": "step-state"});
    let mutation = format!(
        r#"mutation($job_pin: JSON, $job_progress: JSON, $job_step_state: JSON) {{ create_AgentToolCall(input: {{
            tool_call_key: "{key}", request_id: "request-call-mcp", request_doc_id: "",
            session_id: "{session}", node_did: "{node_did}", tool_name: "workflow",
            tool_call_id: "call-mcp", message_sequence: 1, await_mode: "background",
            status: "completed", lifecycle_state: "completed",
            started_at: "2026-06-01T10:00:00Z", completed_at: "2026-06-01T10:05:00Z",
            has_job_pin: true, job_pin: $job_pin, job_progress: $job_progress, job_step_state: $job_step_state
        }}) {{ _docID }} }}"#,
        key = escape_graphql_string("mcp-job:call-mcp"),
        session = escape_graphql_string("mcp-job"),
        node_did = escape_graphql_string(did),
    );
    let response = graphql_mutation_with_variables(
        &access,
        &mutation,
        &json!({ "job_pin": pin, "job_progress": progress, "job_step_state": step_state }),
    )
    .await?;
    let row_doc_id = gents_protocol::graphql::extract_mutation_doc_id(&response, "AgentToolCall")?;

    for slot in ["alpha", "beta"] {
        let mutation = format!(
            r#"mutation {{ create_AgentRequest(input: {{
                request_id: "{request}", purpose: "normal", node_did: "{node_did}",
                agent_did: "default", session_id: "{session}", retry_key: "{retry}",
                content: "child {slot}", lifecycle_state: "failed", failure_reason: "seeded",
                caused_by_parent_tool_call_doc_id: "{row}",
                created_at: "2026-06-01T10:01:00Z", terminalized_at: "2026-06-01T10:02:00Z"
            }}) {{ _docID }} }}"#,
            request = escape_graphql_string(&format!("mcp-child-{slot}")),
            node_did = escape_graphql_string(did),
            session = escape_graphql_string(&format!("mcp-child-session-{slot}")),
            retry = escape_graphql_string(&format!("mcp-child-retry-{slot}")),
            row = escape_graphql_string(&row_doc_id),
        );
        graphql_mutation_with_variables(&access, &mutation, &json!({})).await?;
    }

    let found = access
        .execute(&format!(
            r#"{{ AgentToolCall(filter: {{tool_call_key: {{_eq: "{key}"}}}}) {{
                tool_call_key job_pin job_progress job_step_state }} }}"#,
            key = escape_graphql_string("mcp-job:call-mcp"),
        ))
        .await?;
    let rows = found["data"]["AgentToolCall"]
        .as_array()
        .context("owner read returns AgentToolCall rows")?;
    assert_eq!(rows.len(), 1, "{found}");
    let row = &rows[0];
    let read_progress: JobProgress = serde_json::from_value(row["job_progress"].clone())
        .context("job_progress decodes as JobProgress")?;
    assert_eq!(read_progress, progress);
    let read_pin: JobPin =
        serde_json::from_value(row["job_pin"].clone()).context("job_pin decodes as JobPin")?;
    assert_eq!(read_pin, pin);
    assert_eq!(row["job_step_state"], step_state);

    let children = access
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{caused_by_parent_tool_call_doc_id: {{_eq: "{row}"}}}}) {{
                request_id }} }}"#,
            row = escape_graphql_string(&row_doc_id),
        ))
        .await?;
    let mut ids: Vec<&str> = children["data"]["AgentRequest"]
        .as_array()
        .context("owner read returns AgentRequest rows")?
        .iter()
        .filter_map(|child| child["request_id"].as_str())
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, ["mcp-child-alpha", "mcp-child-beta"], "{children}");

    Ok(())
}

struct McpHome {
    _tempdir: tempfile::TempDir,
    port: u16,
    owner_did: String,
    _owner: gents_store::identity::KeyIdentity,
    _server: ServeProcess,
}

impl McpHome {
    async fn start(label: &str, serve_flags: &[&str]) -> Result<Self> {
        let tempdir = tempfile::tempdir().context("creating tempdir")?;
        let home = tempdir.path().join("agent-home");
        let home_arg = home.to_str().context("home path is not UTF-8")?.to_owned();
        let init = run_init_json(
            tempdir.path(),
            &[
                "--node-name",
                label,
                "--home",
                home_arg.as_str(),
                "--inference-url",
                "http://127.0.0.1:9/v1",
                "--model-name",
                "m",
            ],
        )?;
        let owner_did = node_did_from_init(&init)?;
        let owner = identity_from_init(&init)?;
        let port = allocate_port()?;
        let mut serve = vec!["--home", home_arg.as_str()];
        serve.extend_from_slice(serve_flags);
        // The server runs under the HOME whose CLI client key initialized it.
        let (server, readiness) = spawn_server_with_ready_json(tempdir.path(), port, &serve, &[])?;
        anyhow::ensure!(
            readiness.get("status").and_then(Value::as_str) == Some("serving"),
            "server did not become ready: {readiness}"
        );
        wait_for_runtime_ready(&graphql_url(port), &owner_did, Duration::from_secs(30)).await?;
        Ok(Self {
            _tempdir: tempdir,
            port,
            owner_did,
            _owner: owner,
            _server: server,
        })
    }
}

#[cfg(unix)]
async fn poll_stalled_server_until<T, F, Fut>(
    serve: ServeProcess,
    timeout: Duration,
    description: &str,
    mut probe: F,
) -> Result<(ServeProcess, T)>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = probe().await {
            return Ok((serve, value));
        }
        if Instant::now() >= deadline {
            let (stdout, stderr) =
                nuclei::task::spawn_blocking(move || serve.captured_output()).await?;
            anyhow::bail!(
                "timed out waiting for {description}\nstdout:\n{stdout}\nstderr:\n{stderr}"
            );
        }
        nuclei::time::sleep(Duration::from_millis(50)).await;
    }
}

#[cfg(unix)]
#[nuclei::test(threads = 2)]
async fn restarted_server_never_reports_the_killed_process_ready() -> Result<()> {
    let (tempdir, home_dir, _mock_endpoint, node_did, killed_port, killed) =
        nuclei::task::spawn_blocking(|| -> Result<_> {
            let tempdir = tempfile::tempdir().context("creating tempdir")?;
            let home_dir = tempdir.path().join("home");
            fs::create_dir_all(&home_dir)?;

            let model_name = format!("mock-restart-claim-model-{}", Uuid::new_v4().simple());
            let mock_endpoint =
                gents_inference::test_support::scripted_backend::ScriptedBackend::builder(
                    &model_name,
                )
                .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
                .start()?;
            let agent_name = format!("cli-restart-claim-{}", Uuid::new_v4().simple());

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

            let killed_port = allocate_port()?;
            let mut killed = spawn_server(&home_dir, killed_port)?;
            wait_for_port(killed_port, &mut killed)?;
            Ok((
                tempdir,
                home_dir,
                mock_endpoint,
                node_did,
                killed_port,
                killed,
            ))
        })
        .await?;
    wait_for_runtime_ready(
        &graphql_url(killed_port),
        &node_did,
        Duration::from_secs(30),
    )
    .await?;
    nuclei::task::spawn_blocking(move || -> Result<()> {
        let mut killed = killed;
        killed.child.kill()?;
        killed.child.wait()?;
        Ok(())
    })
    .await?;

    let stall = tempdir.path().join("startup-stall");
    let mkfifo = nuclei::process::Command::new("mkfifo")
        .arg(&stall)
        .status()
        .await
        .context("creating the startup stall FIFO")?;
    assert!(mkfifo.success(), "mkfifo failed: {mkfifo}");

    let (port, serve) = nuclei::task::spawn_blocking({
        let home_dir = home_dir.clone();
        let stall = stall.clone();
        move || -> Result<_> {
            let port = allocate_port()?;
            let mut serve = spawn_server_with_env(
                &home_dir,
                port,
                &[
                    "--stall-after-client-access",
                    stall.to_str().context("stall path is not UTF-8")?,
                ],
                &[],
            )?;
            wait_for_port(port, &mut serve)?;
            Ok((port, serve))
        }
    })
    .await?;

    let authorization = support::graphql::node_principal_endpoint(&graphql_url(port))
        .runtime_authorization()
        .await?
        .context("served home has no node principal")?;
    let mut headers = net::http::header::HeaderMap::new();
    headers.insert(net::http::header::AUTHORIZATION, authorization.parse()?);
    let client = gents_protocol::graphql::http_client_builder()?
        .default_headers(headers)
        .build()?;

    let healthz_url = format!("http://127.0.0.1:{port}/healthz");
    let (serve, (stalled_status, stalled_body)) = poll_stalled_server_until(
        serve,
        Duration::from_secs(30),
        "the restarted server to serve a health payload",
        || {
            let client = client.clone();
            let healthz_url = healthz_url.clone();
            async move {
                let response = client.get(&healthz_url).send().await.ok()?;
                let status = response.status();
                let body = response.json::<Value>().await.ok()?;
                body.get("checks").is_some().then_some((status, body))
            }
        },
    )
    .await?;
    assert_eq!(
        stalled_body.pointer("/checks/runtime/count").and_then(Value::as_u64),
        Some(1),
        "the killed process's readiness row must still be the one this process reads: {stalled_body}"
    );
    let claimed: Value = serde_json::from_str(
        stalled_body
            .pointer("/node_readiness/0/snapshot_json")
            .and_then(Value::as_str)
            .context("health payload carries no readiness snapshot")?,
    )?;
    assert_eq!(
        claimed.get("process_state").and_then(Value::as_str),
        Some("recovering"),
        "the restarted server must claim the row before it opens client access: {claimed}"
    );
    assert_eq!(
        stalled_body
            .pointer("/checks/runtime/ready")
            .and_then(Value::as_bool),
        Some(false),
        "a restarted server must not report the killed process's readiness: {stalled_body}"
    );
    assert_eq!(
        stalled_status,
        net::http::StatusCode::SERVICE_UNAVAILABLE,
        "health must fail closed for the whole restart window: {stalled_body}"
    );
    let status_body = client
        .get(format!("http://127.0.0.1:{port}/status"))
        .send()
        .await
        .context("fetching /status during the restart window")?
        .json::<Value>()
        .await
        .context("reading /status during the restart window")?;
    assert_eq!(
        status_body.get("lifecycle").and_then(Value::as_str),
        Some("starting"),
        "the stalled server must still report its own lifecycle as starting: {status_body}"
    );
    assert_eq!(
        status_body.get("ok").and_then(Value::as_bool),
        Some(false),
        "/status ok shares the health definition: {status_body}"
    );

    let release = stall.clone();
    nuclei::task::spawn_blocking(move || {
        std::fs::OpenOptions::new()
            .write(true)
            .open(&release)
            .map(|_| ())
    })
    .await
    .context("releasing the startup stall")?;

    wait_for_runtime_ready(&graphql_url(port), &node_did, Duration::from_secs(30)).await?;
    let ready = client
        .get(&healthz_url)
        .send()
        .await
        .context("fetching /healthz after readiness")?;
    let ready_status = ready.status();
    let ready_body = ready
        .json::<Value>()
        .await
        .context("reading /healthz after readiness")?;
    assert_eq!(
        ready_status,
        net::http::StatusCode::OK,
        "the restarted server must report healthy once its own runtime publishes: {ready_body}"
    );
    assert_eq!(
        ready_body.get("ok").and_then(Value::as_bool),
        Some(true),
        "{ready_body}"
    );

    nuclei::task::spawn_blocking(move || -> Result<()> {
        let mut serve = serve;
        serve.child.kill()?;
        serve.child.wait()?;
        Ok(())
    })
    .await?;
    Ok(())
}

#[cfg(unix)]
#[nuclei::test(threads = 2)]
async fn p2p_status_is_populated_as_soon_as_status_returns_200() -> Result<()> {
    let (tempdir, home_dir) = nuclei::task::spawn_blocking(|| -> Result<_> {
        let tempdir = tempfile::tempdir().context("creating tempdir")?;
        let home_dir = tempdir.path().join("home");
        fs::create_dir_all(&home_dir)?;

        let agent_name = format!("cli-p2p-status-race-{}", Uuid::new_v4().simple());
        run_init_json(
            &home_dir,
            &[
                "--node-name",
                &agent_name,
                "--inference-url",
                "http://127.0.0.1:9/v1",
                "--model-name",
                "p2p-status-race-no-provider",
            ],
        )?;
        Ok((tempdir, home_dir))
    })
    .await?;

    let stall = tempdir.path().join("p2p-startup-stall");
    let mkfifo = nuclei::process::Command::new("mkfifo")
        .arg(&stall)
        .status()
        .await
        .context("creating the startup stall FIFO")?;
    assert!(mkfifo.success(), "mkfifo failed: {mkfifo}");

    let (port, serve) = nuclei::task::spawn_blocking({
        let home_dir = home_dir.clone();
        let stall = stall.clone();
        move || -> Result<_> {
            let port = allocate_port()?;
            let mut serve = spawn_server_with_env(
                &home_dir,
                port,
                &[
                    "--p2p-transport",
                    "pinc",
                    "--p2p-bind-addr",
                    "127.0.0.1",
                    "--p2p-port",
                    "0",
                    "--stall-after-client-access",
                    stall.to_str().context("stall path is not UTF-8")?,
                ],
                &[],
            )?;
            wait_for_port(port, &mut serve)?;
            Ok((port, serve))
        }
    })
    .await?;

    let graphql = graphql_url(port);
    let authorization = support::graphql::node_principal_endpoint(&graphql)
        .runtime_authorization()
        .await?
        .context("served home has no node principal")?;
    let mut headers = net::http::header::HeaderMap::new();
    headers.insert(net::http::header::AUTHORIZATION, authorization.parse()?);
    let client = gents_protocol::graphql::http_client_builder()?
        .default_headers(headers)
        .build()?;

    let status_url = format!("http://127.0.0.1:{port}/status");
    let (serve, status_body) = poll_stalled_server_until(
        serve,
        Duration::from_secs(30),
        "/status to return HTTP 200",
        || {
            let client = client.clone();
            let status_url = status_url.clone();
            async move {
                let response = client.get(&status_url).send().await.ok()?;
                if response.status() != net::http::StatusCode::OK {
                    return None;
                }
                response.json::<Value>().await.ok()
            }
        },
    )
    .await?;

    assert_eq!(
        status_body.get("lifecycle").and_then(Value::as_str),
        Some("starting"),
        "expected stalled server to still be in starting lifecycle: {status_body}"
    );
    assert_eq!(
        status_body.get("p2p_enabled").and_then(Value::as_bool),
        Some(true),
        "authenticated /status must report P2P enabled as soon as HTTP 200 opens: {status_body}"
    );
    assert_eq!(
        status_body.get("p2p_transport").and_then(Value::as_str),
        Some("pinc"),
        "authenticated /status must report PINC transport immediately: {status_body}"
    );
    assert!(
        status_body.get("p2p_error").is_some_and(Value::is_null),
        "authenticated /status must not report a P2P error on first HTTP 200: {status_body}"
    );
    assert!(
        status_body
            .get("p2p_peer_id")
            .and_then(Value::as_str)
            .is_some_and(|value| !value.trim().is_empty()),
        "authenticated /status must populate p2p_peer_id immediately: {status_body}"
    );
    assert!(
        status_body
            .get("p2p_listen_addresses")
            .and_then(Value::as_array)
            .is_some_and(|rows| {
                !rows.is_empty()
                    && rows
                        .iter()
                        .all(|row| row.as_str().is_some_and(|value| !value.trim().is_empty()))
            }),
        "authenticated /status must populate p2p_listen_addresses immediately: {status_body}"
    );
    assert!(
        status_body
            .get("p2p_shareable_address")
            .and_then(Value::as_str)
            .is_some_and(|value| !value.trim().is_empty()),
        "authenticated /status must populate p2p_shareable_address immediately: {status_body}"
    );

    let p2p_status = nuclei::task::spawn_blocking({
        let home_dir = home_dir.clone();
        let graphql = graphql.clone();
        move || {
            run_cli_json(
                &home_dir,
                &["runtime", "p2p", "status", "--graphql", &graphql],
            )
        }
    })
    .await?;
    assert_eq!(
        p2p_status.get("p2p_enabled").and_then(Value::as_bool),
        Some(true),
        "runtime p2p status must report P2P enabled as soon as /status returns 200: {p2p_status}"
    );
    assert_eq!(
        p2p_status.get("p2p_transport").and_then(Value::as_str),
        Some("pinc"),
        "runtime p2p status must report PINC transport immediately: {p2p_status}"
    );
    assert!(
        p2p_status.get("p2p_error").is_some_and(Value::is_null),
        "runtime p2p status must not report a P2P error on first HTTP 200: {p2p_status}"
    );
    assert!(
        p2p_status
            .get("p2p_peer_id")
            .and_then(Value::as_str)
            .is_some_and(|value| !value.trim().is_empty()),
        "runtime p2p status must populate p2p_peer_id immediately: {p2p_status}"
    );
    assert!(
        p2p_status
            .get("p2p_listen_addresses")
            .and_then(Value::as_array)
            .is_some_and(|rows| {
                !rows.is_empty()
                    && rows
                        .iter()
                        .all(|row| row.as_str().is_some_and(|value| !value.trim().is_empty()))
            }),
        "runtime p2p status must populate p2p_listen_addresses immediately: {p2p_status}"
    );
    assert!(
        p2p_status
            .get("p2p_shareable_address")
            .and_then(Value::as_str)
            .is_some_and(|value| !value.trim().is_empty()),
        "runtime p2p status must populate p2p_shareable_address immediately: {p2p_status}"
    );

    nuclei::task::spawn_blocking(move || -> Result<()> {
        let mut serve = serve;
        serve.child.kill()?;
        serve.child.wait()?;
        Ok(())
    })
    .await?;
    Ok(())
}

/// Over the HTTP CLI a peer that names Agents is refused, and a member whose
/// operator enrollment was revoked is admitted as a peer once the
/// administration that revocation still owes is withdrawn, by grant and by
/// approval alike.
#[nuclei::test(threads = 2)]
async fn http_enrollment_admits_peer_and_participant_after_revoking_an_operator() -> Result<()> {
    async fn served(label: &str) -> Result<(CliInitializedMockHome, ServeProcess, String)> {
        let home = CliServedMockHome::builder(label).initialize()?;
        let (mut serve, port, _readiness) = p2p_bind::spawn_observed_server(
            home.home_dir(),
            allocate_port()?,
            &["--p2p-bind-addr", "127.0.0.1", "--p2p-port", "0"],
            "127.0.0.1:0".parse()?,
        )
        .await?;
        let graphql = graphql_url(port);
        wait_for_port(port, &mut serve)?;
        wait_for_runtime_ready(
            &graphql,
            home.node_did(),
            gents_store::test_support::STALL_CEILING,
        )
        .await?;
        Ok((home, serve, graphql))
    }
    fn enrollment(home: &CliInitializedMockHome, args: &[&str]) -> Result<Value> {
        run_cli_json(
            home.home_dir(),
            &[&["runtime", "p2p", "enrollment"], args].concat(),
        )
    }

    let (approver, _approver_serve, graphql) = served("enrollment-approver").await?;
    let (joiner, _joiner_serve, _) = served("enrollment-joiner").await?;
    let join = || -> Result<String> {
        let offer = enrollment(&approver, &["offer"])?;
        let token = offer["token"]
            .as_str()
            .with_context(|| format!("the approver offers no enrollment: {offer}"))?;
        let requested = enrollment(&joiner, &["request", token])?;
        let request_id = requested["request_id"]
            .as_str()
            .with_context(|| format!("the request names no id: {requested}"))?
            .to_owned();
        let pending = enrollment(&approver, &["pending"])?;
        anyhow::ensure!(
            pending["pending"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row["request_id"] == request_id)),
            "request {request_id} is not pending: {pending}"
        );
        Ok(request_id)
    };
    let owner = gents_store::config_client::ConfigAccess::Graphql(
        support::graphql::served_endpoint(&graphql),
    );
    let nodes = support::graphql::graphql_query(&graphql, "{ Node { _docID } }").await?;
    let node_doc = support::graphql::first_graphql_row(&nodes, "Node")?["_docID"]
        .as_str()
        .context("the Node has a document id")?
        .to_owned();
    let member = identity::Did::new(joiner.node_did())?;
    let administers =
        || owner.observe_actor_relationship("Node", &node_doc, "administrator", &member);

    let first = join()?;
    let refused = run_cli_failure_stderr(
        approver.home_dir(),
        &[
            "runtime",
            "p2p",
            "enrollment",
            "approve",
            &first,
            "--level",
            "peer",
            "--agent",
            "worker",
        ],
    )?;
    assert!(refused.contains("a peer uses no Agent"), "{refused}");
    let operator = enrollment(&approver, &["approve", &first, "--level", "operator"])?;
    assert_eq!(operator["granted"]["level"], "operator", "{operator}");
    assert_eq!(operator["granted"]["candidate_did"], member.as_str());
    assert!(administers().await?);

    enrollment(&approver, &["revoke", &first])?;
    assert!(
        administers().await?,
        "the runtime's revocation leaves the administration owed to its owner's client"
    );

    let second = join()?;
    let granted = enrollment(&approver, &["grant", &second, "--level", "peer"])?;
    assert_eq!(
        (
            &granted["level"],
            &granted["recorded"],
            &granted["reissued"]
        ),
        (&json!("peer"), &json!([]), &json!(false)),
        "{granted}"
    );
    assert!(!administers().await?);
    let approved = enrollment(&approver, &["approve", &second, "--level", "peer"])?;
    assert_eq!(
        (
            &approved["granted"]["level"],
            &approved["granted"]["recorded"],
            &approved["granted"]["reissued"]
        ),
        (&json!("peer"), &json!([]), &json!(true)),
        "{approved}"
    );
    assert!(!administers().await?);
    enrollment(&approver, &["revoke", &second])?;
    let worker = run_cli_json(
        approver.home_dir(),
        &[
            "config",
            "agent",
            "create",
            "--display-name",
            "Worker",
            "--system-prompt",
            "Answer questions.",
            "--preset",
            "readonly",
            "--root",
            approver.init()["tool_root"].as_str().context("root")?,
            "--profile-id",
            approver.init()["inference_profile_id"]
                .as_str()
                .context("profile")?,
        ],
    )?;
    let worker_did = worker["agent_did"].as_str().context("worker DID")?;
    let agents =
        support::graphql::graphql_query(&graphql, "{ Agent { _docID agent_did } }").await?;
    let worker_doc = agents["data"]["Agent"]
        .as_array()
        .context("agents")?
        .iter()
        .find(|agent| agent["agent_did"] == worker_did)
        .and_then(|agent| agent["_docID"].as_str())
        .context("worker document")?;
    let third = join()?;
    let refused = run_cli_failure_stderr(
        approver.home_dir(),
        &[
            "runtime",
            "p2p",
            "enrollment",
            "approve",
            &third,
            "--level",
            "participant",
            "--agent",
            "missing-worker",
        ],
    )?;
    assert!(refused.contains("missing-worker"), "{refused}");
    assert!(!administers().await?);
    let grant = enrollment(
        &approver,
        &[
            "grant",
            &third,
            "--level",
            "participant",
            "--agent",
            worker_did,
        ],
    )?;
    assert_eq!(grant["level"], "participant");
    assert!(
        owner
            .observe_actor_relationship("Agent", worker_doc, "session_writer", &member)
            .await?
    );
    assert!(!administers().await?);
    let approved = enrollment(
        &approver,
        &[
            "approve",
            &third,
            "--level",
            "participant",
            "--agent",
            worker_did,
        ],
    )?;
    assert_eq!(approved["granted"]["reissued"], true);
    assert_eq!(approved["granted"]["level"], "participant");
    assert!(!administers().await?);
    let node_home = support::graphql::served_home(&graphql).context("missing served home")?;
    let members =
        gents_service::server_host::managed_enrollment_members(&node_home, &graphql).await?;
    assert_eq!(members.len(), 1);
    assert_eq!(
        members[0].level,
        Some(
            gents_protocol::operations::p2p::EnrollmentLevel::Participant {
                agents: vec![worker_doc.to_owned()]
            }
        )
    );
    let pending = enrollment(&approver, &["pending"])?;
    assert_eq!(pending["pending"], json!([]), "{pending}");
    Ok(())
}
