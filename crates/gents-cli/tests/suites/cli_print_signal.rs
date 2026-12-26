#![cfg(unix)]

use std::process::Stdio;

use anyhow::{ensure, Context, Result};
use gents_inference::test_support::scripted_backend::{
    StreamChunk, StreamPlan, StreamResponse, StreamScript,
};
use gents_store::test_support::STALL_CEILING;
use nuclei::process::Command;
use serde_json::Value;

use crate::support::*;

fn send_unix_signal(pid: u32, signal: libc::c_int) -> Result<()> {
    let pid = libc::pid_t::try_from(pid).context("child pid out of range")?;
    // SAFETY: `pid` is the live spawned `gents` child process owned by this test.
    let rc = unsafe { libc::kill(pid, signal) };
    ensure!(
        rc == 0,
        "sending signal {signal} to pid {pid} failed: {}",
        std::io::Error::last_os_error()
    );
    Ok(())
}

async fn request_by_content(served: &CliServedMockHome, content: &str) -> Result<Value> {
    let response = graphql_query(
        served.graphql(),
        &format!(
            r#"{{ AgentRequest(filter: {{node_did: {{_eq: "{}"}}, content: {{_eq: "{}"}}}}) {{ request_id session_id lifecycle_state }} }}"#,
            escape_graphql_string(served.node_did()),
            escape_graphql_string(content),
        ),
    )
    .await?;
    response["data"]["AgentRequest"]
        .as_array()
        .and_then(|rows| rows.first())
        .cloned()
        .context("expected one AgentRequest row for prompt")
}

async fn assert_signal_interrupts_and_awaits_ack(
    label: &str,
    signal: libc::c_int,
    signal_name: &str,
    expected_code: i32,
) -> Result<()> {
    let marker = format!("hold-{label}");
    let prompt = format!("{marker} wait until signaled");
    let served = CliServedMockHome::builder(label)
        .scripted({
            let marker = marker.clone();
            move |builder| {
                builder.scripts(vec![StreamScript::paused_before(
                    marker,
                    vec![StreamChunk::text("never reached")],
                )])
            }
        })
        .boot()
        .await?;
    let held = served.mock().hold(&marker);
    let child = Command::new(cli_bin())
        .env("HOME", served.home_dir())
        .env("RUST_LOG", "error")
        .current_dir(served.home_dir())
        .args(["-p", &prompt])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("spawning gents -p")?;
    let pid = child.id();
    nuclei::time::timeout(STALL_CEILING, held.entered())
        .await
        .context("held provider call did not enter")?;
    send_unix_signal(pid, signal)?;
    let output = nuclei::time::timeout(STALL_CEILING, child.wait_with_output())
        .await
        .context("gents -p did not exit after signal")??;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    ensure!(
        output.status.code() == Some(expected_code),
        "expected exit {expected_code} on {signal_name}, got {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status.code()
    );
    ensure!(stdout.is_empty(), "expected empty stdout, got: {stdout}");
    let row = request_by_content(&served, &prompt).await?;
    let request_id = row["request_id"].as_str().context("request_id")?;
    let session_id = row["session_id"].as_str().context("session_id")?;
    ensure!(
        row["lifecycle_state"].as_str() == Some("interrupted"),
        "request must already be interrupted before gents -p exits: {row}\nstderr:\n{stderr}"
    );
    for text in [
        signal_name,
        request_id,
        session_id,
        "stopped (interrupted)",
        &format!("request {request_id} in session {session_id}"),
    ] {
        ensure!(stderr.contains(text), "stderr missing {text:?}:\n{stderr}");
    }
    Ok(())
}

#[nuclei::test(threads = 2)]
async fn print_sigint_interrupts_request_and_waits_for_acknowledgement() -> Result<()> {
    assert_signal_interrupts_and_awaits_ack("print-sigint", libc::SIGINT, "SIGINT", 130).await
}

#[nuclei::test(threads = 2)]
async fn print_sigterm_interrupts_request_and_waits_for_acknowledgement() -> Result<()> {
    assert_signal_interrupts_and_awaits_ack("print-sigterm", libc::SIGTERM, "SIGTERM", 143).await
}

#[nuclei::test(threads = 2)]
async fn print_detach_on_signal_leaves_request_running_to_completion() -> Result<()> {
    let marker = "hold-print-detach";
    let prompt = format!("{marker} finish after detach");
    let served = CliServedMockHome::builder("print-detach")
        .scripted(move |builder| {
            builder.scripts(vec![StreamScript::paused_before(
                marker,
                vec![StreamChunk::text("detached-reply")],
            )])
        })
        .boot()
        .await?;
    let held = served.mock().hold(marker);
    let child = Command::new(cli_bin())
        .env("HOME", served.home_dir())
        .env("RUST_LOG", "error")
        .current_dir(served.home_dir())
        .args(["--detach", "-p", &prompt])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("spawning gents --detach -p")?;
    let pid = child.id();
    nuclei::time::timeout(STALL_CEILING, held.entered())
        .await
        .context("held provider call did not enter")?;
    send_unix_signal(pid, libc::SIGTERM)?;
    let output = nuclei::time::timeout(STALL_CEILING, child.wait_with_output())
        .await
        .context("gents --detach -p did not exit after SIGTERM")??;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    ensure!(
        output.status.code() == Some(4),
        "expected detach exit code 4, got {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status.code()
    );
    ensure!(stdout.is_empty(), "expected empty stdout, got: {stdout}");
    let row = request_by_content(&served, &prompt).await?;
    let request_id = row["request_id"].as_str().context("request_id")?;
    let session_id = row["session_id"].as_str().context("session_id")?;
    ensure!(
        row["lifecycle_state"].as_str() == Some("processing"),
        "detached request must keep running on the server: {row}\nstderr:\n{stderr}"
    );
    for text in [
        "SIGTERM",
        request_id,
        session_id,
        "gents utils debug response wait",
    ] {
        ensure!(stderr.contains(text), "stderr missing {text:?}:\n{stderr}");
    }
    held.release();
    let home = served.home_dir().to_path_buf();
    let request_id_owned = request_id.to_owned();
    let waited = nuclei::task::spawn_blocking(move || {
        run_cli_json(
            &home,
            &["utils", "debug", "response", "wait", &request_id_owned],
        )
    })
    .await?;
    ensure!(
        waited
            .pointer("/request/lifecycle_state")
            .and_then(Value::as_str)
            == Some("completed"),
        "detached request did not complete after release: {waited}"
    );
    ensure!(
        waited
            .pointer("/output/presentation/body_markdown")
            .and_then(Value::as_str)
            == Some("detached-reply"),
        "detached request did not produce expected reply: {waited}"
    );
    Ok(())
}

#[nuclei::test(threads = 2)]
async fn print_steer_sigint_interrupts_folded_successor_and_awaits_ack() -> Result<()> {
    let first_marker = "hold-steer-step1";
    let second_marker = "hold-steer-step2";
    let base_prompt = format!("{first_marker} initial running turn");
    let steer_prompt = format!("{second_marker} steered followup");
    let served = CliServedMockHome::builder("print-steer-signal")
        .scripted(move |builder| {
            builder.plans(vec![StreamPlan::new(
                first_marker,
                vec![
                    StreamResponse::Stream(StreamScript::paused_before(
                        first_marker,
                        vec![StreamChunk::tool_call(
                            "steer-fold-read",
                            "read",
                            r#"{"path":"note.txt"}"#,
                        )],
                    )),
                    StreamResponse::Stream(StreamScript::paused_before(
                        second_marker,
                        vec![StreamChunk::text("after-steer")],
                    )),
                ],
            )])
        })
        .boot()
        .await?;
    nuclei::fs::write(served.home_dir().join("note.txt"), "hello\n").await?;
    let first_held = served.mock().hold(first_marker);
    let second_held = served.mock().hold(second_marker);
    let session_id = format!("steer-signal-session-{}", uuid::Uuid::new_v4().simple());
    let home = served.home_dir().to_path_buf();
    let submitted = nuclei::task::spawn_blocking({
        let home = home.clone();
        let base_prompt = base_prompt.clone();
        let session_id = session_id.clone();
        move || {
            run_cli_json(
                &home,
                &[
                    "utils",
                    "debug",
                    "request",
                    "submit",
                    "--no-wait",
                    "--session-id",
                    &session_id,
                    "--content",
                    &base_prompt,
                ],
            )
        }
    })
    .await?;
    let base_request_id = submitted["request_id"]
        .as_str()
        .context("submitted base request_id")?
        .to_owned();
    nuclei::time::timeout(STALL_CEILING, first_held.entered())
        .await
        .context("base held provider call did not enter")?;

    let child = Command::new(cli_bin())
        .env("HOME", served.home_dir())
        .env("RUST_LOG", "error")
        .current_dir(served.home_dir())
        .args(["--continue", &session_id, "--steer", "-p", &steer_prompt])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("spawning gents --continue --steer -p")?;
    let pid = child.id();

    let access = gents_store::config_client::ConfigAccess::Graphql(
        crate::support::graphql::served_endpoint(served.graphql()),
    );
    let query = format!(
        r#"{{ AgentRequest(filter: {{node_did: {{_eq: "{}"}}, content: {{_eq: "{}"}}}}) {{ request_id lifecycle_state superseded_by_request }} }}"#,
        escape_graphql_string(served.node_did()),
        escape_graphql_string(&steer_prompt),
    );
    gents_store::test_support::rows_when(&access, "AgentRequest", &query, |data| {
        data["AgentRequest"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty())
    })
    .await;
    first_held.release();

    let folded = gents_store::test_support::rows_when(&access, "AgentRequest", &query, |data| {
        data["AgentRequest"].as_array().is_some_and(|rows| {
            rows.iter().any(|row| {
                row["lifecycle_state"].as_str() == Some("superseded")
                    && row["superseded_by_request"].as_str() == Some(base_request_id.as_str())
            })
        })
    })
    .await;
    ensure!(
        folded["AgentRequest"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty()),
        "steered request did not fold into base request: {folded}"
    );
    nuclei::time::timeout(STALL_CEILING, second_held.entered())
        .await
        .context("post-fold held provider call did not enter")?;

    send_unix_signal(pid, libc::SIGINT)?;
    let output = nuclei::time::timeout(STALL_CEILING, child.wait_with_output())
        .await
        .context("gents --steer -p did not exit after SIGINT")??;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    ensure!(
        output.status.code() == Some(130),
        "expected exit 130 on SIGINT after steer fold, got {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status.code()
    );
    ensure!(stdout.is_empty(), "expected empty stdout, got: {stdout}");
    let base_row = request_by_content(&served, &base_prompt).await?;
    ensure!(
        base_row["lifecycle_state"].as_str() == Some("interrupted"),
        "folded successor must be interrupted before gents --steer -p exits: {base_row}\nstderr:\n{stderr}"
    );
    for text in [
        "SIGINT",
        base_request_id.as_str(),
        session_id.as_str(),
        "stopped (interrupted)",
    ] {
        ensure!(stderr.contains(text), "stderr missing {text:?}:\n{stderr}");
    }
    Ok(())
}
