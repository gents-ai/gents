use crate::support::*;

use std::fs;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use serde_json::Value;
use uuid::Uuid;

#[nuclei::test(threads = 2)]
async fn session_list_and_show_include_request_count() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    let root = tempdir.path().join("infra").join("agents").join("default");
    fs::create_dir_all(&home_dir)?;

    let model_name = format!("mock-session-{}", Uuid::new_v4().simple());
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;
    let port = allocate_port()?;
    let agent_name = format!("cli-session-{}", Uuid::new_v4().simple());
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

    run_cli_text(
        &home_dir,
        &["config", "export", "--root", &root.to_string_lossy()],
    )?;
    let config = read_json_file(&root.join("pack_config.json"))?;
    let agent_did = config["default_agent_selection"]
        .get("default_agent_did")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("missing default_agent_did after export"))?
        .to_string();

    let session_id = format!("session-{}", Uuid::new_v4().simple());
    let expected = std::iter::once(session_id.clone())
        .chain(["b", "c", "d", "e"].map(|suffix| format!("{session_id}-{suffix}")))
        .collect::<Vec<_>>();
    for id in &expected {
        graphql_query(
            &graphql,
            &format!(
                r#"mutation {{
                create_AgentSession(input: {{
                    session_id: "{}",
                    node_did: "{}",
                    agent_did: "{}",
                    created_at: "2026-06-12T10:00:00Z"
                }}) {{ _docID }}
            }}"#,
                escape_graphql_string(id),
                escape_graphql_string(&node_did),
                escape_graphql_string(&agent_did),
            ),
        )
        .await?;
    }
    for mutation in [
        format!(
            r#"mutation {{
                create_AgentRequest(input: {{purpose: "normal", 
                    request_id: "{}",
                    node_did: "{}",
                    agent_did: "{}",
                    session_id: "{}",
                    lifecycle_state: "completed",
                    created_at: "2026-06-12T10:01:00Z"
                }}) {{ _docID }}
            }}"#,
            escape_graphql_string(&format!("{session_id}-request-a")),
            escape_graphql_string(&node_did),
            escape_graphql_string(&agent_did),
            escape_graphql_string(&session_id),
        ),
        format!(
            r#"mutation {{
                create_AgentRequest(input: {{purpose: "normal", 
                    request_id: "{}",
                    node_did: "{}",
                    agent_did: "{}",
                    session_id: "{}",
                    lifecycle_state: "completed",
                    created_at: "2026-06-12T10:02:00Z"
                }}) {{ _docID }}
            }}"#,
            escape_graphql_string(&format!("{session_id}-request-b")),
            escape_graphql_string(&node_did),
            escape_graphql_string(&agent_did),
            escape_graphql_string(&session_id),
        ),
    ] {
        graphql_query(&graphql, &mutation).await?;
    }
    for (index, (backend, model)) in [("zai-glm", "glm-5.3"), ("opencode-go", "kimi-k3.1-pro")]
        .into_iter()
        .enumerate()
    {
        let request_id = format!(
            "{session_id}-request-{}",
            if index == 0 { "a" } else { "b" }
        );
        graphql_query(
            &graphql,
            &format!(
                r#"mutation {{
                    create_InferenceCall(input: {{
                        call_id: "{}", request_id: "{}", session_id: "{}",
                        node_did: "{}", agent_did: "{}", backend_id: "{}",
                        model_name: "{}", call_seq: 1, attempt: 1,
                        call_kind: "inference", call_state: "completed",
                        queued_at: "2026-06-12T10:0{}:00Z",
                        started_at: "2026-06-12T10:0{}:01Z",
                        ended_at: "2026-06-12T10:0{}:02Z"
                    }}) {{ _docID }}
                }}"#,
                escape_graphql_string(&format!("{session_id}-call-{index}")),
                escape_graphql_string(&request_id),
                escape_graphql_string(&session_id),
                escape_graphql_string(&node_did),
                escape_graphql_string(&agent_did),
                escape_graphql_string(backend),
                escape_graphql_string(model),
                index + 1,
                index + 1,
                index + 1,
            ),
        )
        .await?;
    }

    let implicit = run_cli_json(&home_dir, &["sessions", "list", "--output", "json"])?;
    let table = run_cli_text(&home_dir, &["sessions", "list"])?;
    let ndjson = run_cli_text(&home_dir, &["sessions", "list", "--output", "ndjson"])?;
    let items = implicit["items"]
        .as_array()
        .context("missing session items")?;
    assert_eq!(implicit["count"], items.len());
    let ndjson_items = ndjson
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).context("parsing sessions list ndjson"))
        .collect::<Result<Vec<_>>>()?;
    assert_eq!(
        ndjson_items, *items,
        "ndjson must emit one session per line"
    );
    for id in expected {
        assert!(
            items.iter().any(|row| row["session_id"] == id),
            "{implicit}"
        );
        assert!(table.split_whitespace().any(|cell| cell == id), "{table}");
    }
    let list = run_cli_json(
        &home_dir,
        &[
            "sessions",
            "list",
            "--graphql",
            &graphql,
            "--output",
            "json",
        ],
    )?;
    assert_eq!(implicit["count"], list["count"]);
    let list_row = list
        .get("items")
        .and_then(Value::as_array)
        .and_then(|items| {
            items
                .iter()
                .find(|row| row.get("session_id").and_then(Value::as_str) == Some(&session_id))
        })
        .ok_or_else(|| anyhow!("session list did not include {session_id}: {list}"))?;
    assert_eq!(
        list_row.get("request_count").and_then(Value::as_u64),
        Some(2)
    );

    let show = run_cli_json(&home_dir, &["sessions", "show", &session_id])?;
    assert_eq!(
        show.get("session_id").and_then(Value::as_str),
        Some(session_id.as_str())
    );
    assert_eq!(show.get("request_count").and_then(Value::as_u64), Some(2));
    let turn_targets = show
        .get("turn_targets")
        .and_then(Value::as_array)
        .context("missing turn_targets")?;
    assert_eq!(turn_targets.len(), 2, "{show}");
    assert_eq!(
        turn_targets[0].get("backend_id").and_then(Value::as_str),
        Some("zai-glm")
    );
    assert_eq!(
        turn_targets[1].get("backend_id").and_then(Value::as_str),
        Some("opencode-go")
    );
    assert_eq!(
        turn_targets[1].get("notice").and_then(Value::as_str),
        Some(
            "Switched to opencode-go / kimi-k3.1-pro from zai-glm / glm-5.3: configured target changed."
        )
    );
    assert_eq!(
        turn_targets
            .iter()
            .filter(|target| target.get("notice").is_some())
            .count(),
        1
    );

    let show_by_flag = run_cli_json(
        &home_dir,
        &[
            "sessions",
            "show",
            "--graphql",
            &graphql,
            "--id",
            &session_id,
        ],
    )?;
    assert_eq!(
        show_by_flag.get("session_id").and_then(Value::as_str),
        Some(session_id.as_str())
    );

    Ok(())
}

#[nuclei::test(threads = 2)]
async fn sessions_prune_asks_what_to_do_and_a_dry_run_deletes_nothing() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    let (_mock_endpoint, _node_did) = init_fork_home(&home_dir)?;

    let stderr = run_cli_failure_stderr(&home_dir, &["sessions", "prune", "--older-than", "7d"])?;
    assert!(
        stderr.contains("--dry-run"),
        "prune without a choice names both flags: {stderr}"
    );
    assert!(
        stderr.contains("--delete"),
        "prune without a choice names both flags: {stderr}"
    );
    let stderr = run_cli_failure_stderr(
        &home_dir,
        &["sessions", "prune", "--older-than", "7d", "--delete"],
    )?;
    assert!(
        stderr.contains("needs the running node"),
        "prune --delete without a node says so: {stderr}"
    );

    let before = run_cli_json(&home_dir, &["sessions", "list", "--output", "json"])?;
    let all = run_cli_json(
        &home_dir,
        &[
            "sessions",
            "prune",
            "--older-than",
            "7d",
            "--dry-run",
            "--all",
        ],
    )?;
    assert_eq!(
        all.get("would_delete").and_then(Value::as_u64),
        Some(0),
        "{all}"
    );
    let sessions = all
        .get("sessions")
        .and_then(Value::as_array)
        .with_context(|| format!("prune plan has no sessions: {all}"))?;
    assert!(sessions.is_empty(), "{all}");
    let kept = all
        .get("kept")
        .and_then(Value::as_object)
        .with_context(|| format!("prune plan has no kept counts: {all}"))?;
    assert!(kept.is_empty(), "{all}");

    let deletable = run_cli_json(
        &home_dir,
        &["sessions", "prune", "--older-than", "7d", "--dry-run"],
    )?;
    let deletable_sessions = deletable
        .get("sessions")
        .and_then(Value::as_array)
        .with_context(|| format!("prune plan has no sessions: {deletable}"))?;
    assert!(deletable_sessions.is_empty(), "{deletable}");

    let after = run_cli_json(&home_dir, &["sessions", "list", "--output", "json"])?;
    assert_eq!(
        before, after,
        "prune --dry-run leaves the sessions list unchanged"
    );

    Ok(())
}

fn init_fork_home(
    home_dir: &std::path::Path,
) -> Result<(
    gents_inference::test_support::scripted_backend::ScriptedBackend,
    String,
)> {
    fs::create_dir_all(home_dir)?;
    let model_name = format!("mock-session-fork-{}", Uuid::new_v4().simple());
    let mock_endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;
    let init = run_init_json(
        home_dir,
        &[
            "--node-name",
            &format!("cli-session-fork-{}", Uuid::new_v4().simple()),
            "--model-name",
            &model_name,
            "--inference-url",
            mock_endpoint.endpoint(),
        ],
    )?;
    Ok((mock_endpoint, node_did_from_init(&init)?))
}

#[test]
fn offline_session_access_writes_point_to_the_serving_runtime() -> Result<()> {
    let tempdir = tempfile::tempdir()?;
    let home_dir = tempdir.path().join("home");
    let (_mock_endpoint, node_did) = init_fork_home(&home_dir)?;
    for operation in ["grant", "revoke"] {
        let stderr = run_cli_failure_stderr(
            &home_dir,
            &[
                "sessions",
                "access",
                operation,
                "--session",
                "any-session",
                "--did",
                &node_did,
                "--role",
                "reader",
            ],
        )?;
        assert!(
            stderr.contains("gents runtime server") && stderr.contains("--graphql"),
            "{stderr}"
        );
    }
    let grants = run_cli_json(&home_dir, &["sessions", "access", "list"])?;
    assert_eq!(grants["count"], 0);
    Ok(())
}

fn fork_an_unknown_session(home_dir: &std::path::Path, node_did: &str) -> Result<String> {
    run_cli_failure_stderr(
        home_dir,
        &[
            "sessions",
            "fork",
            "--node-did",
            node_did,
            "--from",
            "any-session",
            "--at-user-turn",
            "0",
        ],
    )
}

/// TLA `OfflineAccessRouting` (`MCOfflineAccessRoutingHeld`): a holder that
/// never serves is refused, naming it and the `--graphql` escape.
#[test]
fn session_fork_against_a_held_store_refuses_with_the_holder_and_the_graphql_escape() -> Result<()>
{
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    let (_mock_endpoint, node_did) = init_fork_home(&home_dir)?;

    let _held = gents_store::local::home::lock_home_store(&home_dir.join(".gents"))?;
    let stderr = fork_an_unknown_session(&home_dir, &node_did)?;

    assert!(
        stderr.contains("already using")
            && stderr.contains(&format!("process {}", std::process::id())),
        "a fork against a held store names the holder: {stderr}"
    );
    assert!(
        stderr.contains("--graphql"),
        "a fork against a held store points at the graphql escape: {stderr}"
    );

    Ok(())
}

/// TLA `OfflineAccessRouting` (`MCOfflineAccessRouting`): once the server
/// published its runtime state the command is routed to it and answered
/// there. Its port alone is not that event: between the bind and the
/// publication the same command is refused (`MCOfflineAccessRoutingPortWait`).
#[nuclei::test(threads = 2)]
async fn session_fork_against_a_ready_server_is_answered_by_that_server() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    let port = allocate_port()?;
    let graphql = graphql_url(port);
    let (_mock_endpoint, node_did) = init_fork_home(&home_dir)?;

    let mut serve = spawn_server(&home_dir, port)?;
    wait_for_port(port, &mut serve)?;
    wait_for_runtime_state_graphql(
        &home_dir,
        &graphql,
        gents_store::test_support::STALL_CEILING,
    )
    .await?;

    let stderr = fork_an_unknown_session(&home_dir, &node_did)?;

    assert!(
        stderr.contains("session any-session was not found"),
        "the serving runtime answers a fork of a session it does not have: {stderr}"
    );
    assert!(
        !stderr.contains("already using"),
        "a fork reaches the serving runtime instead of contending for its store: {stderr}"
    );

    Ok(())
}

/// The home's sessions as `gents sessions list` reports them.
fn listed_sessions(home_dir: &std::path::Path) -> Result<Vec<Value>> {
    let list = run_cli_json(home_dir, &["sessions", "list", "--output", "json"])?;
    list.get("items")
        .and_then(Value::as_array)
        .cloned()
        .with_context(|| format!("session list has no items: {list}"))
}

fn request_count(sessions: &[Value], id: &str) -> Result<u64> {
    sessions
        .iter()
        .find(|row| row["session_id"] == id)
        .and_then(|row| row["request_count"].as_u64())
        .with_context(|| format!("session {id} is not listed: {sessions:?}"))
}

/// The session the shell and the desktop list first.
fn listed_first(sessions: &[Value]) -> Result<String> {
    sessions
        .iter()
        .min_by_key(|row| {
            gents_protocol::operations::session::session_order_key(
                row["observation"]["last_activity_at"].as_str(),
                row["created_at"].as_str(),
                row["session_id"].as_str().unwrap_or_default(),
                row["requester_did"].as_str(),
            )
        })
        .and_then(|row| row["session_id"].as_str())
        .map(str::to_owned)
        .with_context(|| format!("no session is listed: {sessions:?}"))
}

#[nuclei::test(threads = 2)]
async fn continue_without_a_session_id_picks_up_the_latest_session() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;
    let model_name = format!("mock-session-continue-{}", Uuid::new_v4().simple());
    let model =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .replies("CONTINUED")
            .start()?;
    let init = run_init_json(
        &home_dir,
        &[
            "--node-name",
            &format!("cli-session-continue-{}", Uuid::new_v4().simple()),
            "--model-name",
            &model_name,
            "--inference-url",
            model.endpoint(),
        ],
    )?;
    node_did_from_init(&init)?;
    let (_serve, port, _) =
        spawn_server_with_ready_json_recovering(&home_dir, allocate_port()?, &[], &[])?;
    wait_for_runtime_state_graphql(
        &home_dir,
        &graphql_url(port),
        gents_store::test_support::STALL_CEILING,
    )
    .await?;

    let refused = run_cli_failure_stderr(&home_dir, &["--continue", "-p", "hello"])?;
    anyhow::ensure!(
        refused.contains("`gents sessions list`") && refused.contains("`gents`"),
        "continuing a home without sessions names how to find or start one: {refused}"
    );

    run_cli_text(&home_dir, &["-p", "open the first session"])?;
    run_cli_text(&home_dir, &["-p", "open the second session"])?;
    let opened = listed_sessions(&home_dir)?;
    anyhow::ensure!(
        opened.len() == 2,
        "two prompts open two sessions: {opened:?}"
    );
    let latest = listed_first(&opened)?;
    let other = opened
        .iter()
        .filter_map(|row| row["session_id"].as_str())
        .find(|id| *id != latest)
        .context("the other session")?
        .to_owned();

    run_cli_text(&home_dir, &["--continue", &other, "-p", "continue by id"])?;
    let by_id = listed_sessions(&home_dir)?;
    anyhow::ensure!(
        request_count(&by_id, &other)? == request_count(&opened, &other)? + 1
            && request_count(&by_id, &latest)? == request_count(&opened, &latest)?,
        "an explicit id continues that session, not the latest one: {by_id:?}"
    );

    let transcript = run_cli_json(
        &home_dir,
        &["sessions", "transcript", &other, "--output", "json"],
    )?;
    let said: Vec<_> = transcript["messages"]
        .as_array()
        .context("transcript messages")?
        .iter()
        .filter_map(|message| message["text"].as_str())
        .filter(|text| !text.starts_with("<context>"))
        .collect();
    anyhow::ensure!(
        said.len() == 4 && said[1..] == ["CONTINUED", "continue by id", "CONTINUED"],
        "the transcript holds both turns in order: {transcript}"
    );
    let newest = run_cli_text(
        &home_dir,
        &["sessions", "transcript", &other, "--tail", "--limit", "1"],
    )?;
    anyhow::ensure!(
        newest.contains("CONTINUED") && newest.contains("--tail --to-sequence "),
        "the newest message names how to read the ones before it: {newest}"
    );

    let latest = listed_first(&by_id)?;
    run_cli_text(&home_dir, &["--continue", "-p", "continue the latest"])?;
    let continued = listed_sessions(&home_dir)?;
    anyhow::ensure!(
        continued.len() == 2
            && request_count(&continued, &latest)? == request_count(&by_id, &latest)? + 1,
        "--continue without an id continues {latest}, the session listed first: {continued:?}"
    );
    Ok(())
}
