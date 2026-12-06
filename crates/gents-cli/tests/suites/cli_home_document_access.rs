use crate::support::*;

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde_json::Value;
use uuid::Uuid;

const REPLY: &str = "HOME_DOCUMENT_ACCESS_REPLY";

/// The runtime as a person starts it, once it reports itself serving and has
/// published the endpoint its clients find.
async fn served(home_dir: &Path) -> Result<(ServeProcess, String)> {
    let (serve, port, readiness) =
        spawn_server_with_ready_json_recovering(home_dir, allocate_port()?, &[], &[])?;
    anyhow::ensure!(
        readiness.get("status").and_then(Value::as_str) == Some("serving"),
        "the runtime did not report itself serving: {readiness}"
    );
    let graphql = graphql_url(port);
    wait_for_runtime_state_graphql(home_dir, &graphql, gents_store::test_support::STALL_CEILING)
        .await?;
    Ok((serve, graphql))
}

/// Stops the runtime as its service manager does and waits for it to finish
/// draining, so the next start finds the home as a stopped runtime leaves it.
async fn stop(mut serve: ServeProcess) -> Result<()> {
    let pid = serve.child.id();
    let status = tokio::task::spawn_blocking(move || -> Result<std::process::ExitStatus> {
        let signal = std::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status()
            .context("sending SIGTERM to the served runtime")?;
        anyhow::ensure!(signal.success(), "kill -TERM {pid} failed: {signal}");
        Ok(serve.child.wait()?)
    })
    .await??;
    anyhow::ensure!(
        status.success(),
        "the runtime did not stop cleanly: {status}"
    );
    Ok(())
}

fn prompted(home_dir: &Path, prompt: &str) -> Result<()> {
    let output = run_cli_text(home_dir, &["-p", prompt])?;
    anyhow::ensure!(
        output.contains(REPLY),
        "the Agent's reply did not reach the client: {output}"
    );
    Ok(())
}

/// The home's sessions with their request counts, read through the running
/// runtime at `graphql`, or by the client opening the stopped home itself.
fn sessions(home_dir: &Path, graphql: Option<&str>) -> Result<Vec<(String, u64)>> {
    let mut args = vec!["sessions", "list", "--output", "json"];
    if let Some(graphql) = graphql {
        args.extend(["--graphql", graphql]);
    }
    let list = run_cli_json(home_dir, &args)?;
    list.get("items")
        .and_then(Value::as_array)
        .with_context(|| format!("session list has no items: {list}"))?
        .iter()
        .map(|row| {
            let id = row
                .get("session_id")
                .and_then(Value::as_str)
                .with_context(|| format!("session row has no id: {row}"))?;
            let requests = row
                .get("request_count")
                .and_then(Value::as_u64)
                .with_context(|| format!("session row has no request count: {row}"))?;
            Ok((id.to_owned(), requests))
        })
        .collect()
}

fn kept(before: &[(String, u64)], after: &[(String, u64)], when: &str) -> Result<()> {
    for (session, requests) in before {
        anyhow::ensure!(
            after
                .iter()
                .any(|(id, kept)| id == session && kept >= requests),
            "session {session} with {requests} requests was not kept {when}: {after:?}"
        );
    }
    Ok(())
}

async fn a_home_is_initialized_served_used_and_reopened(document_acp: &str) -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;
    let model_name = format!("mock-home-access-{}", Uuid::new_v4().simple());
    let model =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model_name)
            .replies(REPLY)
            .start()?;

    let init = run_init_json(
        &home_dir,
        &[
            "--node-name",
            &format!("cli-home-access-{}", Uuid::new_v4().simple()),
            "--model-name",
            &model_name,
            "--inference-url",
            model.endpoint(),
            "--document-acp",
            document_acp,
        ],
    )?;
    node_did_from_init(&init)?;

    let (serve, graphql) = served(&home_dir).await?;
    prompted(&home_dir, "first start: answer the home's client")?;
    let first = sessions(&home_dir, Some(&graphql))?;
    anyhow::ensure!(
        first.iter().any(|(_, requests)| *requests >= 1),
        "the client's request is not in any session: {first:?}"
    );
    stop(serve).await?;

    let (serve, graphql) = served(&home_dir).await?;
    kept(
        &first,
        &sessions(&home_dir, Some(&graphql))?,
        "across the restart",
    )?;
    prompted(&home_dir, "second start: answer the home's client again")?;
    let second = sessions(&home_dir, Some(&graphql))?;
    anyhow::ensure!(
        second.len() > first.len(),
        "the second start's request did not open a session: {second:?}"
    );
    stop(serve).await?;

    kept(
        &second,
        &sessions(&home_dir, None)?,
        "for a client opening the stopped home",
    )?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_home_on_the_node_store_is_initialized_served_used_and_reopened() -> Result<()> {
    a_home_is_initialized_served_used_and_reopened("local").await
}

#[cfg(feature = "vera")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_home_on_an_embedded_vera_node_is_initialized_served_used_and_reopened() -> Result<()> {
    a_home_is_initialized_served_used_and_reopened("vera").await
}

#[cfg(feature = "vera")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_vera_home_serves_with_its_client_owned_device_group() -> Result<()> {
    let home = tempfile::tempdir()?;
    let model =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder("device-group")
            .replies(REPLY)
            .start()?;
    let init = run_init_json(
        home.path(),
        &[
            "--model-name",
            "device-group",
            "--inference-url",
            model.endpoint(),
            "--document-acp",
            "vera",
            "--create-transport-group",
        ],
    )?;
    let group = &init["transport_group"];
    let account = group["account"]
        .as_str()
        .context("missing device group owner")?;
    anyhow::ensure!(
        !group["group"].as_str().unwrap_or_default().is_empty(),
        "missing device group ID"
    );
    let (serve, _, readiness) = spawn_server_with_ready_json_recovering(
        home.path(),
        allocate_port()?,
        &["--transport-account", account],
        &[],
    )?;
    anyhow::ensure!(readiness["status"] == "serving", "{readiness}");
    stop(serve).await
}

#[cfg(feature = "vera")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shared_home_keeps_its_signing_keys_out_of_files_and_reopens() -> Result<()> {
    let host = tempfile::tempdir()?;
    let model =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder("shared-home")
            .replies(REPLY)
            .start()?;
    let provisioned = run_init_json(
        host.path(),
        &[
            "--model-name",
            "shared-home",
            "--inference-url",
            model.endpoint(),
            "--document-acp",
            "vera",
            "--shared",
        ],
    )?;
    let home = provisioned["home"].as_str().context("home path")?;
    let node_dir = gents_store::local::home::default_data_dir(Path::new(home)).join("vera/node");
    let genesis: Value = serde_json::from_slice(&fs::read(node_dir.join("solo-genesis.json"))?)?;
    let account = provisioned["transport_group"]["account"]
        .as_str()
        .context("transport group owner")?;
    anyhow::ensure!(
        !provisioned["transport_group"]["group"]
            .as_str()
            .unwrap_or_default()
            .is_empty(),
        "missing device group ID: {provisioned}"
    );
    let device = node_did_from_init(&provisioned)?;
    let mut operators = [account, device.as_str()];
    operators.sort_unstable();
    anyhow::ensure!(
        genesis["operators"] == serde_json::json!({"threshold": 2, "keys": operators}),
        "shared genesis must require the account and the device"
    );
    for kept_in_files in ["validator.key", "secrets.json", "transport.key"] {
        anyhow::ensure!(
            !node_dir.join(kept_in_files).exists(),
            "the shared home keeps {kept_in_files} in its node directory"
        );
    }
    let devices = gents_store::local::document_acp::recorded_devices(
        &gents_store::local::home::default_data_dir(Path::new(home)),
    )?;
    anyhow::ensure!(
        matches!(
            devices.as_slice(),
            [listed] if listed.node == device
                && listed.part == gents_store::local::document_acp::DevicePart::Active
                && listed.key.len() == 64
                && listed.address.ip().is_loopback()
                && listed.address.port() != 0
        ),
        "the shared home must list this device as its active one: {devices:?}"
    );

    let (serving, graphql) = served(host.path()).await?;
    prompted(host.path(), "record a session on the shared home")?;
    let first = sessions(host.path(), Some(&graphql))?;
    anyhow::ensure!(!first.is_empty(), "the shared home has no sessions");
    stop(serving).await?;
    let (serving, graphql) = served(host.path()).await?;
    kept(
        &first,
        &sessions(host.path(), Some(&graphql))?,
        "after the shared home restarted",
    )?;
    stop(serving).await
}

#[cfg(feature = "vera")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shared_home_serves_with_always_on_hub_and_refuses_older_records() -> Result<()> {
    let host = tempfile::tempdir()?;
    let model =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder("shared-hub")
            .replies(REPLY)
            .start()?;
    let provisioned = run_init_json(
        host.path(),
        &[
            "--model-name",
            "shared-hub",
            "--inference-url",
            model.endpoint(),
            "--document-acp",
            "vera",
            "--shared",
        ],
    )?;
    let home = Path::new(provisioned["home"].as_str().context("home path")?);
    let data = gents_store::local::home::default_data_dir(home);
    let udp_port = std::net::UdpSocket::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    let hub_addr = format!("127.0.0.1:{udp_port}");
    let reach_addr = format!("127.0.0.1:{}", allocate_port()?);
    let extra_args = [
        "--always-on",
        hub_addr.as_str(),
        "--reach-me-at",
        reach_addr.as_str(),
    ];

    let (serve, port, readiness) =
        spawn_server_with_ready_json_recovering(host.path(), allocate_port()?, &extra_args, &[])?;
    anyhow::ensure!(readiness["status"] == "serving", "{readiness}");
    let graphql = graphql_url(port);
    wait_for_runtime_state_graphql(
        host.path(),
        &graphql,
        gents_store::test_support::STALL_CEILING,
    )
    .await?;

    anyhow::ensure!(
        home.join(gents_store::local::home::HUB_SECRET_KEY_FILE_NAME)
            .is_file(),
        "always-on server must persist hub-secret-key"
    );
    let first_hubs = gents_store::local::document_acp::listed_hubs(&data)?;
    anyhow::ensure!(
        first_hubs.len() == 1 && first_hubs[0].ends_with(&format!("@{hub_addr}")),
        "expected listed hub ticket at {hub_addr}, got {first_hubs:?}"
    );
    let reach = gents_store::local::document_acp::home_reach(&data)?
        .context("shared home should record reach")?;
    anyhow::ensure!(
        reach.listed.to_string() == reach_addr,
        "expected listed reach {reach_addr}, got {reach:?}"
    );

    prompted(host.path(), "answer through the always-on shared home")?;
    let first_sessions = sessions(host.path(), Some(&graphql))?;
    anyhow::ensure!(!first_sessions.is_empty(), "expected recorded session");
    stop(serve).await?;

    // Restart with the same always-on hub address and verify the hub identity
    // and sessions persist across restarts.
    let (serve, port, readiness) =
        spawn_server_with_ready_json_recovering(host.path(), allocate_port()?, &extra_args, &[])?;
    anyhow::ensure!(readiness["status"] == "serving", "{readiness}");
    let graphql = graphql_url(port);
    wait_for_runtime_state_graphql(
        host.path(),
        &graphql,
        gents_store::test_support::STALL_CEILING,
    )
    .await?;
    let second_hubs = gents_store::local::document_acp::listed_hubs(&data)?;
    anyhow::ensure!(
        second_hubs == first_hubs,
        "hub peer identity changed across restart: {first_hubs:?} vs {second_hubs:?}"
    );
    kept(
        &first_sessions,
        &sessions(host.path(), Some(&graphql))?,
        "across always-on shared-home restart",
    )?;
    stop(serve).await?;

    // Verify an intact earlier-version embedded Vera solo record (no `keys`
    // field) in a clean directory without a `.lock` file is refused by the
    // real server without creating or altering any file in that directory.
    let old_home = tempfile::tempdir()?;
    let old_init = run_init_json(
        old_home.path(),
        &[
            "--model-name",
            "shared-hub",
            "--inference-url",
            model.endpoint(),
            "--document-acp",
            "local",
        ],
    )?;
    let old_data = gents_store::local::home::default_data_dir(Path::new(
        old_init["home"].as_str().context("old home path")?,
    ));
    let record_path = old_data.join(".gents-embedded-vera-deployment");
    let old_record = br#"{"consensus_key":"recorded","connection":{"role":"solo"}}"#.to_vec();
    fs::write(&record_path, &old_record)?;
    let before_entries: std::collections::BTreeSet<_> = fs::read_dir(&old_data)?
        .map(|entry| Ok::<_, std::io::Error>(entry?.file_name()))
        .collect::<std::result::Result<_, _>>()?;
    let refused = match spawn_server_with_ready_json(old_home.path(), allocate_port()?, &[], &[]) {
        Ok((serve, readiness)) => {
            let _ = stop(serve).await;
            anyhow::bail!(
                "server unexpectedly succeeded against earlier-version record: {readiness}"
            );
        }
        Err(error) => error,
    };
    let message = format!("{refused:#}");
    anyhow::ensure!(
        message.contains("earlier version of Gents"),
        "expected earlier-version refusal, got: {message}"
    );
    let after_entries: std::collections::BTreeSet<_> = fs::read_dir(&old_data)?
        .map(|entry| Ok::<_, std::io::Error>(entry?.file_name()))
        .collect::<std::result::Result<_, _>>()?;
    anyhow::ensure!(
        after_entries == before_entries,
        "refusal created or removed files in older home: before={before_entries:?}, after={after_entries:?}"
    );
    anyhow::ensure!(
        fs::read(&record_path)? == old_record,
        "earlier-version record was modified during refusal"
    );
    Ok(())
}

#[cfg(feature = "vera")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_shared_overwrite_preserves_existing_home() -> Result<()> {
    let host = tempfile::tempdir()?;
    let model =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder("preserve-home")
            .replies(REPLY)
            .start()?;
    let init = run_init_json(
        host.path(),
        &[
            "--model-name",
            "preserve-home",
            "--inference-url",
            model.endpoint(),
            "--document-acp",
            "local",
        ],
    )?;
    let home = Path::new(init["home"].as_str().context("home path")?);
    let sentinel = home.join("preserve-sentinel.txt");
    fs::write(&sentinel, "do-not-delete")?;

    let refused = run_init_json(
        host.path(),
        &[
            "--dangerously-overwrite",
            "--shared",
            "--model-name",
            "preserve-home",
            "--inference-url",
            model.endpoint(),
            "--document-acp",
            "local",
        ],
    )
    .expect_err("--shared with local ACP must be rejected");
    anyhow::ensure!(
        format!("{refused:#}").contains("--shared requires"),
        "unexpected error: {refused:#}"
    );
    anyhow::ensure!(
        fs::read_to_string(&sentinel)? == "do-not-delete",
        "invalid --shared --dangerously-overwrite wiped an existing home"
    );
    Ok(())
}
