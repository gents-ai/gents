use crate::support::*;

use anyhow::Result;
use serde_json::Value;
use uuid::Uuid;

#[nuclei::test(threads = 2)]
async fn request_show_expanded_view_surfaces_background_tools_and_child_lineage() -> Result<()> {
    let home = CliServedMockHome::builder("cli-show").initialize()?;
    let init = home.init().clone();
    let node_did = home.node_did().to_owned();
    let served = home.serve().await?;
    let home_dir = served.home_dir().to_path_buf();
    let graphql = served.graphql().to_owned();

    let session_id = format!("show-session-{}", Uuid::new_v4().simple());
    let parent_request_id = format!("show-parent-{}", Uuid::new_v4().simple());
    let child_request_id = format!("show-child-{}", Uuid::new_v4().simple());
    let child_session_id = format!("show-child-session-{}", Uuid::new_v4().simple());
    let tool_call_id = format!("show-tool-{}", Uuid::new_v4().simple());
    let tool_call_key = format!("{session_id}:{tool_call_id}");
    let parent_create = graphql_query(
        &graphql,
        &format!(
            r#"mutation {{
                create_AgentRequest(input: {{purpose: "normal", 
                    request_id: "{parent_request_id}",
                    node_did: "{node_did}",
                    agent_did: "{node_did}",
                    session_id: "{session_id}",
                    content: "parent request that started a session",
                    lifecycle_state: "processing",
                    backend_id: "studios-cluster",
                    execution_origin: "operatorCli",
                    created_at: "2026-05-20T10:00:00Z",
                    claimed_at: "2026-05-20T10:00:01Z",
                    deadline: "2026-05-20T10:05:00Z",
                    retry_count: 0,
                    request_hop: 0
                }}) {{ _docID }}
            }}"#
        ),
    )
    .await?;
    let parent_doc_id = doc_id_from_create(&parent_create, "create_AgentRequest")?;
    let tool_create = graphql_query(
        &graphql,
        &format!(
            r#"mutation {{
                create_AgentToolCall(input: {{
                    tool_call_key: "{tool_call_key}",
                    node_did: "{node_did}",
                    request_id: "{parent_request_id}",
                    request_doc_id: "{parent_doc_id}",
                    session_id: "{session_id}",
                    message_sequence: 1,
                    tool_name: "agent",
                    tool_call_id: "{tool_call_id}",
                    status: "called",
                    lifecycle_state: "running",
                    started_at: "2026-05-20T10:00:02Z",
                    deadline_at: "2026-05-20T10:05:00Z",
                    await_mode: "background"
                }}) {{ _docID }}
            }}"#,
            parent_doc_id = escape_graphql_string(&parent_doc_id),
        ),
    )
    .await?;
    let tool_call_doc_id = doc_id_from_create(&tool_create, "create_AgentToolCall")?;
    let child_session = create_started_session(
        &graphql,
        gents_protocol::session::AgentSession {
            session_id: child_session_id.clone(),
            node_did: node_did.clone(),
            requester_did: Some(node_did.clone()),
            agent_did: "child-agent".to_owned(),
            created_at: "2026-05-20T10:00:03Z".to_owned(),
            closed_at: None,
            archived_at: None,
            archive_revision: 0,
            stopped_at: None,
            title: None,
            tags: Vec::new(),
            provenance: None,
            observation: None,
        },
        gents_protocol::session::SessionReference {
            node_did: node_did.clone(),
            session_id: session_id.clone(),
            requester_did: None,
        },
        &parent_doc_id,
        &tool_call_doc_id,
    )
    .await?;
    let child_create = graphql_query(
        &graphql,
        &format!(
            r#"mutation {{
                create_AgentRequest(input: {{purpose: "normal", 
                    request_id: "{child_request_id}",
                    node_did: "{node_did}",
                    requester_did: "{node_did}",
                    agent_did: "child-agent",
                    session_id: "{child_session_id}",
                    content: "request caused by the agent_new tool call",
                    lifecycle_state: "processing",
                    created_at: "2026-05-20T10:00:03Z",
                    claimed_at: "2026-05-20T10:00:04Z",
                    retry_count: 0,
                    request_hop: 1,
                    caused_by_parent_request_id: "{parent_request_id}",
                    caused_by_parent_request_doc_id: "{parent_doc_id}",
                    caused_by_parent_tool_call_id: "{tool_call_id}",
                    caused_by_parent_tool_call_doc_id: "{tool_call_doc_id}"
                }}) {{ _docID }}
            }}"#,
            parent_doc_id = escape_graphql_string(&parent_doc_id),
            tool_call_doc_id = escape_graphql_string(&tool_call_doc_id),
        ),
    )
    .await?;
    let child_doc_id = doc_id_from_create(&child_create, "create_AgentRequest")?;
    record_session_creation(
        &graphql,
        &identity_from_init(&init)?,
        child_session,
        &child_doc_id,
    )
    .await?;

    let json_output = run_cli_json(
        &home_dir,
        &[
            "utils",
            "debug",
            "request",
            "show",
            "--output",
            "json",
            &parent_request_id,
        ],
    )?;
    assert_eq!(
        json_output
            .pointer("/request/request_id")
            .and_then(Value::as_str),
        Some(parent_request_id.as_str())
    );
    assert_eq!(
        json_output
            .pointer("/tool_calls/0/await_mode")
            .and_then(Value::as_str),
        Some("background")
    );
    assert_eq!(
        json_output
            .pointer("/tool_calls/0/cancel_cause")
            .and_then(Value::as_str),
        Some("unknown"),
        "request show must render an absent cancel_cause as unknown"
    );
    assert_eq!(
        json_output
            .pointer("/tool_calls/0/active_tool_call")
            .and_then(Value::as_bool),
        Some(true),
        "running tool call must be linked to liveness.active_tool_calls"
    );
    assert_eq!(
        json_output
            .pointer("/backgrounded_tools/0/tool_call_id")
            .and_then(Value::as_str),
        Some(tool_call_id.as_str())
    );
    assert_eq!(
        json_output
            .pointer("/child_requests/0/request_id")
            .and_then(Value::as_str),
        Some(child_request_id.as_str())
    );
    assert_eq!(
        json_output
            .pointer("/child_requests/0/agent_did")
            .and_then(Value::as_str),
        Some("child-agent")
    );
    assert_eq!(
        json_output
            .pointer("/child_requests/0/session_id")
            .and_then(Value::as_str),
        Some(child_session_id.as_str())
    );
    assert_eq!(
        json_output
            .pointer("/child_requests/0/caused_by_parent_tool_call_id")
            .and_then(Value::as_str),
        Some(tool_call_id.as_str())
    );

    let text_output = run_cli_text(
        &home_dir,
        &[
            "utils",
            "debug",
            "request",
            "show",
            "--graphql",
            &graphql,
            &parent_request_id,
        ],
    )?;
    assert!(text_output.contains("Transition history:"));
    assert!(text_output.contains("Backgrounded tools:"));
    assert!(text_output.contains("await_mode=background"));
    assert!(text_output.contains(&child_request_id));
    assert_eq!(json_output.get("blocked"), Some(&Value::Null));

    let limited_request_id = format!("show-limited-{}", Uuid::new_v4().simple());
    let failure = "provider usage limit reached (resets at 2030-01-01T00:00:00Z): The usage limit has been reached";
    let usage_limited = gents_protocol::provider_limit::ProviderLimitVerdict::UsageLimited.as_str();
    graphql_query(
        &graphql,
        &format!(
            r#"mutation {{
                create_AgentRequest(input: {{purpose: "normal",
                    request_id: "{limited_request_id}", node_did: "{node_did}",
                    agent_did: "{node_did}", session_id: "{session_id}",
                    content: "limited", lifecycle_state: "failed",
                    failure_reason: "{failure}", created_at: "2026-05-20T10:01:00Z"
                }}) {{ _docID }}
                create_InferenceCall(input: {{
                    call_id: "{limited_request_id}-call", request_id: "{limited_request_id}",
                    session_id: "{session_id}",
                    call_seq: 1, backend_id: "studios-cluster", agent_did: "{node_did}",
                    node_did: "{node_did}", call_kind: "inference", attempt: 1,
                    call_state: "failed", failure_reason: "{failure}",
                    provider_limit: "{usage_limited}",
                    provider_limit_resets_at: "2030-01-01T00:00:00Z",
                    queued_at: "2026-05-20T10:01:00Z", started_at: "2026-05-20T10:01:00Z",
                    ended_at: "2026-05-20T10:01:01Z"
                }}) {{ _docID }}
            }}"#
        ),
    )
    .await?;
    let limited = run_cli_json(
        &home_dir,
        &[
            "utils",
            "debug",
            "request",
            "show",
            "--graphql",
            &graphql,
            "--output",
            "json",
            &limited_request_id,
        ],
    )?;
    assert_eq!(
        limited.pointer("/blocked/reason").and_then(Value::as_str),
        Some("usage_limit"),
        "{limited}"
    );
    assert_eq!(
        limited
            .pointer("/blocked/resets_at")
            .and_then(Value::as_str),
        Some("2030-01-01T00:00:00Z")
    );

    Ok(())
}

/// The backlog names an agent this node does not run, so nothing but the
/// command settles it.
#[nuclei::test(threads = 2)]
async fn request_stop_backlog_ends_a_triggers_pending_requests_a_run_at_a_time() -> Result<()> {
    let home = CliServedMockHome::builder("cli-stop-backlog").initialize()?;
    let node_did = home.node_did().to_owned();
    let served = home.serve().await?;
    let home_dir = served.home_dir().to_path_buf();
    let graphql = served.graphql().to_owned();
    for (index, cause) in [
        r#"execution_origin: "scheduled", caused_by_trigger_kind: "event", caused_by_trigger_id: "flood""#,
        r#"execution_origin: "scheduled", caused_by_trigger_kind: "event", caused_by_trigger_id: "flood""#,
        r#"execution_origin: "scheduled", caused_by_trigger_kind: "event", caused_by_trigger_id: "flood""#,
        r#"execution_origin: "scheduled", caused_by_trigger_kind: "event", caused_by_trigger_id: "other""#,
        r#"execution_origin: "interactive""#,
    ]
    .into_iter()
    .enumerate()
    {
        graphql_query(
            &graphql,
            &format!(
                r#"mutation {{ create_AgentRequest(input: {{ purpose: "normal",
                    request_id: "backlog-{index}", node_did: "{node_did}",
                    requester_did: "{node_did}", agent_did: "absent-agent",
                    session_id: "backlog-session-{index}", content: "fire {index}",
                    lifecycle_state: "pending", {cause},
                    created_at: "2026-05-20T10:00:0{index}Z", retry_count: 0
                }}) {{ _docID }} }}"#
            ),
        )
        .await?;
    }
    let sessions_before = graphql_query(
        &graphql,
        r#"{ AgentSession(filter: { agent_did: { _eq: "absent-agent" } }, order: { session_id: ASC }) { session_id observation } }"#,
    )
    .await?["data"]["AgentSession"]
        .clone();
    let stop = [
        "utils",
        "debug",
        "request",
        "stop-backlog",
        "--graphql",
        &graphql,
        "--output",
        "json",
        "--limit",
        "2",
    ];
    assert!(
        run_cli_json(&home_dir, &stop).is_err(),
        "a selection is required"
    );
    let mut stop = stop.to_vec();
    stop.extend(["--trigger-id", "flood"]);
    for (stopped, more) in [(2, true), (1, false), (0, false)] {
        let receipt = run_cli_json(&home_dir, &stop)?;
        assert_eq!(receipt["stopped"], stopped, "{receipt}");
        assert_eq!(receipt["more"], more, "{receipt}");
        assert_eq!(receipt["refused"], serde_json::json!([]), "{receipt}");
    }
    let left = graphql_query(
        &graphql,
        r#"{ AgentRequest(filter: { agent_did: { _eq: "absent-agent" } }, order: { created_at: ASC }) { lifecycle_state }
            AgentSession(filter: { agent_did: { _eq: "absent-agent" } }, order: { session_id: ASC }) { session_id observation } }"#,
    )
    .await?;
    let states: Vec<_> = left["data"]["AgentRequest"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| row["lifecycle_state"].as_str())
        .collect();
    assert_eq!(
        states,
        [
            "interrupted",
            "interrupted",
            "interrupted",
            "pending",
            "pending"
        ]
    );
    assert_eq!(left["data"]["AgentSession"], sessions_before);
    Ok(())
}

/// A session a tool call started, and the receipt its opening request completes.
struct StartedSession {
    provenance: gents_protocol::session::SessionProvenance,
    receipt: gents_protocol::session::SessionCreationReceipt,
}

/// The session its opening request is then filed under, as `agent_new` starts one.
async fn create_started_session(
    graphql: &str,
    session: gents_protocol::session::AgentSession,
    source: gents_protocol::session::SessionReference,
    parent_doc_id: &str,
    tool_call_doc_id: &str,
) -> Result<StartedSession> {
    use gents_protocol::session::{
        SessionCreationCause, SessionCreationReceipt, SessionCreationStarter, SessionProvenance,
    };

    let provenance = SessionProvenance {
        parent_request_doc_id: Some(parent_doc_id.to_owned()),
        started_by: Some(source.clone()),
        ..Default::default()
    };
    let mut input = serde_json::to_value(gents_protocol::session::AgentSession {
        provenance: Some(provenance.clone()),
        ..session.clone()
    })?;
    input["started_by_node_did"] = source.node_did.clone().into();
    input["started_by_session_id"] = source.session_id.clone().into();
    let created = graphql_query(
        graphql,
        &format!(
            "mutation {{ create_AgentSession(input: {}) {{ _docID }} }}",
            gents_protocol::graphql::graphql_input_literal(&input)?
        ),
    )
    .await?;
    let session_doc_id = doc_id_from_create(&created, "create_AgentSession")?;
    let receipt = SessionCreationReceipt {
        node_did: session.node_did,
        session_id: session.session_id,
        session_doc_id,
        requester_did: session.requester_did,
        agent_did: session.agent_did,
        opening_request_doc_id: String::new(),
        cause: SessionCreationCause::AgentNew,
        cause_binding: tool_call_doc_id.to_owned(),
        starter: Some(SessionCreationStarter {
            source,
            parent_request_doc_id: parent_doc_id.to_owned(),
        }),
        signature: Vec::new(),
    };
    Ok(StartedSession {
        provenance,
        receipt,
    })
}

async fn record_session_creation(
    graphql: &str,
    node: &gents_store::identity::KeyIdentity,
    started: StartedSession,
    opening_doc_id: &str,
) -> Result<()> {
    use gents_store::identity::NodeIdentity as _;

    let StartedSession {
        mut provenance,
        mut receipt,
    } = started;
    provenance.opening_request_doc_id = Some(opening_doc_id.to_owned());
    receipt.opening_request_doc_id = opening_doc_id.to_owned();
    let session_doc_id = receipt.session_doc_id.clone();
    receipt.signature = node.sign(&receipt.signing_payload()).await?;
    provenance.creation_receipt = Some(receipt);
    graphql_query(
        graphql,
        &format!(
            r#"mutation {{ update_AgentSession(docID: "{}", input: {}) {{ _docID }} }}"#,
            escape_graphql_string(&session_doc_id),
            gents_protocol::graphql::graphql_input_literal(
                &serde_json::json!({ "provenance": provenance })
            )?
        ),
    )
    .await?;
    Ok(())
}

/// While a read-only CLI command holds the home store lock and a polling CLI
/// runs `gents utils debug request show`, starting `gents runtime server` still
/// wins the home instead of failing with "another Gents runtime is already
/// using", and the polling CLI waits for startup and succeeds against the live
/// runtime.
#[nuclei::test(threads = 2)]
async fn starting_runtime_wins_home_over_cli_lock_and_polling_debug_show() -> Result<()> {
    use anyhow::Context as _;
    use gents_store::local::home::{is_runtime_startup_reserved, lock_home_store_as, StoreHolder};

    let home = CliServedMockHome::builder("cli-lock-yield").initialize()?;
    let node_did = home.node_did().to_owned();
    let home_dir = home.home_dir().to_path_buf();
    let gents_home = home_dir.join(".gents");
    let request_id = format!("lock-yield-{}", Uuid::new_v4().simple());
    let session_id = format!("lock-yield-session-{}", Uuid::new_v4().simple());

    // Boot once to seed a request row, then stop the server so the home is
    // offline as during a service restart (while `home` keeps the tempdir alive).
    let wait_deadline = gents_store::test_support::STALL_CEILING;
    let seed_port = allocate_port()?;
    let seed_graphql = graphql_url(seed_port);
    {
        let _seed_server = spawn_server(&home_dir, seed_port)?;
        wait_for_runtime_state_graphql(&home_dir, &seed_graphql, wait_deadline).await?;
        graphql_query(
            &seed_graphql,
            &format!(
                r#"mutation {{
                    create_AgentRequest(input: {{purpose: "normal",
                        request_id: "{request_id}",
                        node_did: "{node_did}",
                        agent_did: "test-agent",
                        session_id: "{session_id}",
                        content: "request inspected across service restart",
                        lifecycle_state: "completed",
                        created_at: "2026-05-20T10:00:00Z",
                        retry_count: 0,
                        request_hop: 0
                    }}) {{ _docID }}
                }}"#
            ),
        )
        .await?;
    }
    // Wait until the stopped seed server has released `data.lock` before taking it as a CLI.
    nuclei::time::timeout(
        wait_deadline,
        gents_store::local::home::wait_for_store_release(
            &gents_home,
            &gents_store::local::home::default_data_dir(&gents_home),
        ),
    )
    .await
    .context("timed out waiting for seed server to release store")??;

    // Remove the unheld reservation file left by the seed server so creating it
    // emits an OS filesystem event as soon as the restarted server enters startup.
    let _ = std::fs::remove_file(
        gents_home.join(gents_store::local::home::RUNTIME_STARTUP_LOCK_FILE_NAME),
    );

    // 1. Hold `data.lock` as a CLI command (`gents utils debug request show`).
    let cli_lock = lock_home_store_as(
        &gents_home,
        &StoreHolder::cli(Some("gents utils debug request show".to_owned())),
    )
    .context("holding store lock as CLI command")?;

    let (fs_tx, fs_rx) = std::sync::mpsc::channel();
    let mut watcher = notify::recommended_watcher(move |event| {
        let _ = fs_tx.send(event);
    })
    .context("watching home for runtime-startup.lock")?;
    notify::Watcher::watch(
        &mut watcher,
        &gents_home,
        notify::RecursiveMode::NonRecursive,
    )
    .context("watching gents home directory")?;

    // 2. Start `gents runtime server` while `cli_lock` holds `data.lock`.
    let port = allocate_port()?;
    let graphql = graphql_url(port);
    let mut server = nuclei::process::Command::new(cli_bin())
        .env("HOME", &home_dir)
        .env("RUST_LOG", "error")
        .current_dir(&home_dir)
        .args(["runtime", "server", "--http-port", &port.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("spawning gents runtime server")?;
    let mut server_stderr = nuclei::io::AsyncBufReadExt::lines(nuclei::io::BufReader::new(
        server.stderr.take().context("taking server stderr")?,
    ));
    let stderr_drain = nuclei::spawn(async move {
        let mut rest = String::new();
        while let Ok(Some(line)) = server_stderr.next_line().await {
            rest.push_str(&line);
            rest.push('\n');
        }
        rest
    });

    // Wait for the OS event showing `runtime-startup.lock` is reserved by the starting server.
    let gents_home_for_wait = gents_home.clone();
    let reserved = nuclei::task::spawn_blocking(move || -> Result<bool> {
        let deadline = std::time::Instant::now() + wait_deadline;
        loop {
            if is_runtime_startup_reserved(&gents_home_for_wait)? {
                return Ok(true);
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return Ok(false);
            }
            let _ = fs_rx.recv_timeout(remaining.min(std::time::Duration::from_millis(50)));
        }
    })
    .await?;
    drop(watcher);
    if !reserved {
        let _ = server.kill().await;
        let stderr = stderr_drain.join().await.unwrap_or_default();
        anyhow::bail!(
            "starting server did not reserve runtime-startup.lock while waiting on CLI holder; server stderr:\n{stderr}"
        );
    }
    if let Some(status) = server.try_wait()? {
        let stderr = stderr_drain.join().await.unwrap_or_default();
        anyhow::bail!(
            "server exited prematurely ({status}) while CLI held data.lock; server stderr:\n{stderr}"
        );
    }

    // 3. While the server holds `runtime-startup.lock` and waits for `cli_lock`,
    //    launch two concurrent `gents utils debug request show` subprocesses.
    let spawn_debug_show = || {
        nuclei::process::Command::new(cli_bin())
            .env("HOME", &home_dir)
            .current_dir(&home_dir)
            .args([
                "utils",
                "debug",
                "request",
                "show",
                "--output",
                "json",
                &request_id,
            ])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("spawning polling debug request show")
    };
    let polling_cli_a = spawn_debug_show()?;
    let polling_cli_b = spawn_debug_show()?;

    // 4. Release the initial CLI lock: the server wins `data.lock`, boots, and
    //    publishes `runtime.json`, then both polling CLIs succeed against it.
    drop(cli_lock);

    if let Err(error) = wait_for_runtime_state_graphql(&home_dir, &graphql, wait_deadline).await {
        let _ = server.kill().await;
        let stderr = stderr_drain.join().await.unwrap_or_default();
        return Err(error.context(format!("server stderr:\n{stderr}")));
    }
    for polling_cli in [polling_cli_a, polling_cli_b] {
        let cli_output = match nuclei::time::timeout(wait_deadline, polling_cli.wait_with_output())
            .await
        {
            Ok(output) => output?,
            Err(elapsed) => {
                let _ = server.kill().await;
                let stderr = stderr_drain.join().await.unwrap_or_default();
                anyhow::bail!(
                    "timed out waiting for polling debug request show ({elapsed}); server stderr:\n{stderr}"
                );
            }
        };
        if !cli_output.status.success() {
            let _ = server.kill().await;
            let stderr = stderr_drain.join().await.unwrap_or_default();
            anyhow::bail!(
                "polling debug request show failed: stdout={}, stderr={}\nserver stderr:\n{stderr}",
                String::from_utf8_lossy(&cli_output.stdout),
                String::from_utf8_lossy(&cli_output.stderr),
            );
        }
        let shown: Value = serde_json::from_slice(&cli_output.stdout)
            .context("decoding polling debug request show JSON")?;
        assert_eq!(
            shown.pointer("/request/request_id").and_then(Value::as_str),
            Some(request_id.as_str())
        );
    }

    let _ = server.kill().await;
    let _ = stderr_drain.join().await;
    Ok(())
}
