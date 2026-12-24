use crate::support::*;

use std::fs;

use anyhow::{anyhow, Context, Result};
use serde_json::Value;
use uuid::Uuid;

#[nuclei::test(threads = 2)]
async fn diagnose_works_from_local_home_without_server() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;

    let model_name = format!("mock-diagnose-model-{}", Uuid::new_v4().simple());
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;
    let agent_name = format!("cli-diagnose-{}", Uuid::new_v4().simple());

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

    let output = run_cli_json(&home_dir, &["runtime", "diagnose"])?;
    assert_eq!(output.get("status").and_then(Value::as_str), Some("ok"));
    let runtime_schema = output
        .pointer("/checks/schemas")
        .and_then(Value::as_array)
        .and_then(|checks| {
            checks.iter().find(|check| {
                check.get("collection").and_then(Value::as_str) == Some("NodeRuntime")
            })
        })
        .ok_or_else(|| anyhow!("diagnose output missing NodeRuntime schema check: {output}"))?;
    assert_eq!(
        runtime_schema
            .get("required_for_config")
            .and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        runtime_schema.get("ok").and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        output.get("access_mode").and_then(Value::as_str),
        Some("local")
    );
    assert_eq!(
        output.get("node_did").and_then(Value::as_str),
        Some(node_did.as_str())
    );
    assert_eq!(
        output.get("graphql_reachable").and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        output
            .pointer("/checks/default_agent/ok")
            .and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        output
            .pointer("/checks/tool_ceiling/ok")
            .and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        output
            .pointer("/checks/runtime_node_readiness/required")
            .and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        output
            .pointer("/checks/runtime_node_readiness/ok")
            .and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        output
            .pointer("/checks/backends/0/ok")
            .and_then(Value::as_bool),
        Some(true)
    );
    assert!(
        output.pointer("/checks/chatgpt_auth/ok").is_some(),
        "diagnose output missing ChatGPT auth check: {output}"
    );

    Ok(())
}

#[nuclei::test(threads = 2)]
async fn live_diagnose_uses_authoritative_readiness_and_rejects_malformed_rows() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;
    let model_name = format!("mock-live-diagnose-model-{}", Uuid::new_v4().simple());
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;
    let init = run_init_json(
        &home_dir,
        &[
            "--node-name",
            "live-diagnose",
            "--model-name",
            &model_name,
            "--inference-url",
            mock_endpoint.endpoint(),
        ],
    )?;
    let node_did = node_did_from_init(&init)?;
    let (serve, port, _) =
        spawn_server_with_ready_json_recovering(&home_dir, allocate_port()?, &[], &[])?;
    let graphql = graphql_url(port);

    let healthy = run_cli_json(&home_dir, &["runtime", "diagnose", "--graphql", &graphql])?;
    assert_eq!(
        healthy
            .pointer("/checks/runtime_node_readiness/required")
            .and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        healthy
            .pointer("/checks/runtime_node_readiness/ok")
            .and_then(Value::as_bool),
        Some(true)
    );

    let malformed_node_did = format!("did:key:malformed-diagnose-{}", Uuid::new_v4().simple());
    graphql_query(
        &graphql,
        &format!(
            r#"mutation {{
                create_NodeRuntime(input: {{
                    node_did: "{node_did}",
                    reconcile_phase: "ready"
                }}) {{ _docID }}
                create_NodeReadiness(input: {{
                    node_did: "{node_did}",
                    snapshot_json: "{{}}"
                }}) {{ _docID }}
            }}"#,
            node_did = escape_graphql_string(&malformed_node_did),
        ),
    )
    .await?;
    let malformed = run_cli_json(
        &home_dir,
        &[
            "runtime",
            "diagnose",
            "--graphql",
            &graphql,
            "--node-did",
            &malformed_node_did,
        ],
    )?;
    assert_eq!(
        malformed.get("status").and_then(Value::as_str),
        Some("degraded")
    );
    assert_eq!(
        malformed
            .pointer("/checks/runtime_node_readiness/ok")
            .and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        malformed
            .pointer("/runtime_node_readiness/state")
            .and_then(Value::as_str),
        Some("unknown")
    );

    let default_agent_did = agent_did_from_init(&init)?;
    let stale_degraded_snapshot = serde_json::json!({
        "format_version": gents_protocol::node_readiness::NODE_READINESS_FORMAT_VERSION,
        "process_state": "ready",
        "active_generation": 1,
        "router_generation": 1,
        "default_agent_did": default_agent_did,
        "agents": [{
            "agent_did": default_agent_did,
            "state": "unavailable",
            "reason": "backend_disabled",
        }],
    });
    crate::support::graphql::node_graphql_query(
        &graphql,
        &format!(
            r#"mutation {{
                update_NodeReadiness(
                    filter: {{ node_did: {{ _eq: "{}" }} }},
                    input: {{ snapshot_json: "{}" }}
                ) {{ _docID }}
            }}"#,
            escape_graphql_string(&node_did),
            escape_graphql_string(&serde_json::to_string(&stale_degraded_snapshot)?),
        ),
    )
    .await?;
    drop(serve);

    let offline = run_cli_json(&home_dir, &["runtime", "diagnose"])?;
    assert_eq!(offline.get("status").and_then(Value::as_str), Some("ok"));
    assert_eq!(
        offline
            .pointer("/checks/runtime_node_readiness/required")
            .and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        offline
            .pointer("/checks/runtime_node_readiness/ok")
            .and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        offline
            .pointer("/checks/runtime_node_readiness/status")
            .and_then(Value::as_str),
        Some("degraded")
    );

    Ok(())
}

#[nuclei::test(threads = 2)]
async fn diagnose_with_explicit_graphql_does_not_reuse_unrelated_local_p2p_state() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;

    let model_name = format!("mock-p2p-diagnose-model-{}", Uuid::new_v4().simple());
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;

    let port = allocate_port()?;
    let agent_name = format!("cli-p2p-diagnose-{}", Uuid::new_v4().simple());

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
    let (_serve, readiness) = spawn_server_with_ready_json(
        &home_dir,
        port,
        &["--p2p-bind-addr", "127.0.0.1", "--p2p-port", "0"],
        &[],
    )?;
    assert!(
        readiness
            .get("p2p_peer_id")
            .and_then(Value::as_str)
            .is_some_and(|peer_id| !peer_id.is_empty()),
        "server readiness did not establish unrelated local P2P state: {readiness}"
    );

    let output = run_cli_json(
        &home_dir,
        &[
            "runtime",
            "diagnose",
            "--graphql",
            "http://127.0.0.1:1/api/v0/graphql",
        ],
    )?;
    assert!(
        output.get("p2p_transport").is_some_and(Value::is_null),
        "unreachable explicit graphql must not reuse local transport or fabricate none: {output}"
    );
    assert!(output.get("p2p_peer_id").is_none_or(Value::is_null));
    assert!(
        output
            .get("p2p_broadcast_state")
            .is_some_and(Value::is_null),
        "unreachable explicit graphql must not fabricate broadcast state: {output}"
    );
    assert!(
        output
            .pointer("/checks/p2p/transport")
            .is_some_and(Value::is_null),
        "unreachable explicit graphql check must not reuse local transport or fabricate none: {output}"
    );

    Ok(())
}
