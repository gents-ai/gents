#[cfg(feature = "vera")]
#[path = "cli_bulletin_operator.rs"]
mod cli_bulletin_operator;

use crate::support::*;

#[cfg(feature = "vera")]
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde_json::Value;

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
    let status = nuclei::task::spawn_blocking(move || -> Result<std::process::ExitStatus> {
        let signal = std::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status()
            .context("sending SIGTERM to the served runtime")?;
        anyhow::ensure!(signal.success(), "kill -TERM {pid} failed: {signal}");
        Ok(serve.child.wait()?)
    })
    .await?;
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
    let home = CliServedMockHome::builder("cli-home-access")
        .scripted(|builder| builder.replies(REPLY))
        .init_arg("--document-acp", document_acp)
        .initialize()?;
    let home_dir = home.home_dir();

    let (serve, graphql) = served(home_dir).await?;
    prompted(home_dir, "first start: answer the home's client")?;
    let first = sessions(home_dir, Some(&graphql))?;
    anyhow::ensure!(
        first.iter().any(|(_, requests)| *requests >= 1),
        "the client's request is not in any session: {first:?}"
    );
    stop(serve).await?;

    let (serve, graphql) = served(home_dir).await?;
    kept(
        &first,
        &sessions(home_dir, Some(&graphql))?,
        "across the restart",
    )?;
    prompted(home_dir, "second start: answer the home's client again")?;
    let second = sessions(home_dir, Some(&graphql))?;
    anyhow::ensure!(
        second.len() > first.len(),
        "the second start's request did not open a session: {second:?}"
    );
    stop(serve).await?;

    kept(
        &second,
        &sessions(home_dir, None)?,
        "for a client opening the stopped home",
    )?;
    Ok(())
}

#[nuclei::test(threads = 2)]
async fn a_home_on_the_node_store_is_initialized_served_used_and_reopened() -> Result<()> {
    a_home_is_initialized_served_used_and_reopened("local").await
}

#[cfg(feature = "vera")]
#[nuclei::test(threads = 2)]
async fn a_home_on_an_embedded_vera_node_is_initialized_served_used_and_reopened() -> Result<()> {
    a_home_is_initialized_served_used_and_reopened("vera").await
}

#[cfg(feature = "vera")]
#[nuclei::test(threads = 2)]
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
#[nuclei::test(threads = 2)]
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
    let data = gents_store::local::home::default_data_dir(Path::new(home));
    let node_dir = data.join("vera/node");
    let genesis_path = node_dir.join("solo-genesis.json");
    let genesis: Value = serde_json::from_slice(&fs::read(&genesis_path)?)?;
    let trust = run_cli_json(
        host.path(),
        &[
            "__vera-cluster-trust",
            genesis_path.to_str().context("genesis path")?,
        ],
    )?;
    let deployment = gents_store::local::document_acp::recorded_deployment(&data)?
        .context("shared home deployment")?;
    assert_eq!(
        trust,
        serde_json::json!({"chain_id": genesis["chain_id"], "consensus_key": deployment.consensus_key})
    );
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
    anyhow::ensure!(
        genesis["operators"] == serde_json::json!({"threshold": 1, "keys": [account]}),
        "shared genesis must be administered by the account alone: {genesis}"
    );
    for kept_in_files in ["validator.key", "secrets.json", "transport.key"] {
        anyhow::ensure!(
            !node_dir.join(kept_in_files).exists(),
            "the shared home keeps {kept_in_files} in its node directory"
        );
    }
    let devices = gents_shared_home::recorded_devices(&data)?;
    anyhow::ensure!(
        matches!(
            devices.as_slice(),
            [listed] if listed.node == device
                && listed.part == gents_shared_home::DevicePart::Active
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
#[nuclei::test(threads = 2)]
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
    let first_hubs = gents_shared_home::listed_hubs(&data)?;
    anyhow::ensure!(
        first_hubs.len() == 1 && first_hubs[0].ends_with(&format!("@{hub_addr}")),
        "expected listed hub ticket at {hub_addr}, got {first_hubs:?}"
    );
    let reach = gents_shared_home::home_reach(&data)?.context("shared home should record reach")?;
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
    let second_hubs = gents_shared_home::listed_hubs(&data)?;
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
#[nuclei::test(threads = 2)]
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

#[cfg(feature = "vera")]
fn p2p_ticket_from_status(home_dir: &Path, graphql: &str) -> Result<String> {
    let status = run_cli_json(
        home_dir,
        &["runtime", "p2p", "status", "--graphql", graphql],
    )?;
    status
        .get("p2p_shareable_address")
        .and_then(Value::as_str)
        .filter(|addr| !addr.is_empty())
        .or_else(|| {
            status
                .get("p2p_listen_addresses")
                .and_then(Value::as_array)
                .and_then(|addrs| addrs.first())
                .and_then(Value::as_str)
                .filter(|addr| !addr.is_empty())
        })
        .map(str::to_owned)
        .with_context(|| format!("P2P status did not report a listen address: {status}"))
}

#[cfg(feature = "vera")]
async fn kill_unclean(mut serve: ServeProcess) -> Result<()> {
    let pid = serve.child.id();
    nuclei::task::spawn_blocking(move || -> Result<()> {
        let signal = std::process::Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status()
            .context("sending SIGKILL to served runtime")?;
        anyhow::ensure!(signal.success(), "kill -KILL {pid} failed: {signal}");
        let _ = serve.child.wait()?;
        Ok(())
    })
    .await
}

#[cfg(feature = "vera")]
#[nuclei::test(threads = 4)]
async fn a_shared_home_hands_over_on_sigterm_and_recovers_with_verified_account_approval(
) -> Result<()> {
    use acp::RemotePolicies as _;
    use gents_protocol::enrollment::{
        derive_decision_id, encode_offer, EnrollmentDecisionKind, EnrollmentDecisionRecord,
        EnrollmentOfferRecord, EnrollmentRequestRecord, ENROLLMENT_PROTOCOL_VERSION,
    };
    use gents_shared_home::test_support::device_peers::HomePeer;
    use gents_shared_home::{enroll_voter, HomeDesk};
    use gents_shared_home::{open_pairing, pair_and_seal_device, recorded_devices, PairingKey};
    use gents_store::config_client::OwnerStagedRoute;
    use gents_store::identity::{KeyIdentity, NodeIdentity};
    use gents_store::local::backend_protection::{FreshBackendStore, ProtectedBackendStore};
    use gents_store::local::document_acp::DocumentAcp;
    use gents_store::test_support::found_on_node;
    use std::sync::Arc;

    let active_root = tempfile::tempdir()?;
    let backup_root = tempfile::tempdir()?;
    let model =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder("shared-switch")
            .replies(REPLY)
            .start()?;

    let active_init = run_init_json(
        active_root.path(),
        &[
            "--model-name",
            "shared-switch",
            "--inference-url",
            model.endpoint(),
            "--tool-package",
            "minimal",
            "--document-acp",
            "vera",
            "--shared",
        ],
    )?;
    let backup_init = run_init_json(
        backup_root.path(),
        &[
            "--model-name",
            "shared-switch",
            "--inference-url",
            model.endpoint(),
            "--tool-package",
            "minimal",
            "--document-acp",
            "local",
        ],
    )?;

    let active_home = Path::new(active_init["home"].as_str().context("active home path")?);
    let backup_home = Path::new(backup_init["home"].as_str().context("backup home path")?);
    let active_data = gents_store::local::home::default_data_dir(active_home);
    let backup_data = gents_store::local::home::default_data_dir(backup_home);

    // Boot each real `gents server` once on a fixed loopback UDP port so each
    // creates its real PINC key and reports its exact PINC peer ticket.
    let sock_a = std::net::UdpSocket::bind("127.0.0.1:0")?;
    let sock_b = std::net::UdpSocket::bind("127.0.0.1:0")?;
    let p2p_port_a = sock_a.local_addr()?.port();
    let p2p_port_b = sock_b.local_addr()?.port();
    drop((sock_a, sock_b));
    let p2p_port_a_str = p2p_port_a.to_string();
    let p2p_port_b_str = p2p_port_b.to_string();
    let p2p_args_a = [
        "--p2p-bind-addr",
        "127.0.0.1",
        "--p2p-port",
        p2p_port_a_str.as_str(),
    ];
    let p2p_args_b = [
        "--p2p-bind-addr",
        "127.0.0.1",
        "--p2p-port",
        p2p_port_b_str.as_str(),
    ];

    let (serve_a, port_a, _) = spawn_server_with_ready_json_recovering(
        active_root.path(),
        allocate_port()?,
        &p2p_args_a,
        &[],
    )?;
    let graphql_a = graphql_url(port_a);
    wait_for_runtime_state_graphql(
        active_root.path(),
        &graphql_a,
        gents_store::test_support::STALL_CEILING,
    )
    .await?;
    let active_ticket = p2p_ticket_from_status(active_root.path(), &graphql_a)?;
    stop(serve_a).await?;

    let (serve_b, port_b, _) = spawn_server_with_ready_json_recovering(
        backup_root.path(),
        allocate_port()?,
        &p2p_args_b,
        &[],
    )?;
    let graphql_b = graphql_url(port_b);
    wait_for_runtime_state_graphql(
        backup_root.path(),
        &graphql_b,
        gents_store::test_support::STALL_CEILING,
    )
    .await?;
    let backup_ticket = p2p_ticket_from_status(backup_root.path(), &graphql_b)?;
    stop(serve_b).await?;

    // Pair the backup home using the real hybrid sealed pairing owner and
    // initialize its Vera store with `initialize_paired`.
    let active_lock = gents_store::local::home::lock_store(active_home, &active_data)?;
    let active_key =
        gents_store::local::store_key::open_home_store_key(active_home, &active_data).await?;
    let active_key_path = Path::new(
        active_init["key_path"]
            .as_str()
            .context("active key_path")?,
    );
    let backup_key_path = Path::new(
        backup_init["key_path"]
            .as_str()
            .context("backup key_path")?,
    );
    let active_node_id: Arc<dyn NodeIdentity> =
        Arc::new(KeyIdentity::load_or_create(active_key_path, None)?);
    let backup_node_id: Arc<dyn NodeIdentity> =
        Arc::new(KeyIdentity::load_or_create(backup_key_path, None)?);
    let backup_vera_listen = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;

    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let temp_url = format!("http://{}/api/v0/graphql", listener.local_addr()?);
    let route = OwnerStagedRoute::new();
    let auth_router = route.router();
    let fence_route = route.clone();
    let router_transform: Arc<dyn Fn(axum::Router) -> axum::Router + Send + Sync> =
        Arc::new(move |router| fence_route.wrap_relationship_fence(router));
    let http: gents::runtime::node_start::HttpConfigFactory = Box::new(move || {
        let cloned = listener
            .try_clone()
            .expect("cloning bound loopback listener");
        defra_node::HttpConfig::with_listener(cloned)
            .expect("building HTTP config from bound listener")
            .with_authenticated_routes(auth_router.clone())
            .with_router_transform(router_transform.clone())
    });
    let active_cfg = gents_service::home_state::read_init_config(active_home)?
        .context("active home init config")?;
    let active_ceiling = gents_host::tool_ceiling::host_tool_ceiling(
        active_cfg.tool_ceiling,
        active_cfg.tool_root.as_deref().map(Path::new),
    )?;
    let preflight = ProtectedBackendStore::open(&active_data, &active_key, &active_lock)
        .await?
        .with_shared_home(gents_shared_home::lifecycle())
        .preflight(&active_key, &active_node_id, DocumentAcp::Vera)
        .await?;
    let (temp_active, _) = gents::runtime::node_start::start_node(
        preflight,
        &active_key,
        active_node_id.clone(),
        Some(http),
        None,
        active_ceiling.clone(),
        active_home,
    )
    .await?;
    route.serve(&temp_active, active_node_id.clone());

    let shared_audience = gents_store::local::document_acp::node_delegation_audience(&temp_active)
        .context("active node delegation audience")?;
    let expected_genesis = shared_audience
        .genesis_id
        .clone()
        .context("active node genesis_id")?;
    let client_paths = gents_store::local::home::recorded_client_identity(active_home)
        .map(gents_store::client_journal::paths::DesktopPaths::from_root)
        .unwrap_or_else(|| crate::support::graphql::cli_client_paths(active_root.path(), &[]));
    let client_identity =
        gents_store::client_journal::principal_identity::PrincipalIdentity::load_existing(
            &client_paths,
        )?;
    let client_cap = gents_store::config_client::ClientSigningCapability::from_ed25519_key(
        client_identity.private_key_bytes(),
    )?;
    let owner_access = gents_shared_home::test_support::shared_home::account_access(
        &temp_url,
        &client_cap,
        &temp_active,
    )?;
    let account_did = identity::Did::new(
        owner_access
            .client_held_signer_did()
            .context("active home must hold its account key")?,
    )?;

    let server_peer = active_ticket
        .split('@')
        .next()
        .context("active PINC peer id")?
        .to_owned();
    let candidate_peer = backup_ticket
        .split('@')
        .next()
        .context("backup PINC peer id")?
        .to_owned();
    let mut offer = EnrollmentOfferRecord {
        version: ENROLLMENT_PROTOCOL_VERSION,
        offer_id: "offer-shared-switch".to_owned(),
        challenge: "switch-challenge".to_owned(),
        network_id: "shared-switch-net".to_owned(),
        admin_did: active_node_id.did().to_owned(),
        server_peer: server_peer.clone(),
        server_ticket: active_ticket.clone(),
        owner_node_did: active_node_id.did().to_owned(),
        profile: "client".to_owned(),
        schema_fingerprint: "schema".to_owned(),
        live_schema_digest: format!("sha256:{}", "00".repeat(32)),
        issued_at: "2030-01-01T00:00:00Z".to_owned(),
        expires_at: "2030-01-01T01:00:00Z".to_owned(),
        admin_sig: Vec::new(),
    };
    offer.admin_sig = active_node_id.sign(&offer.signing_payload()).await?;
    let offer_token = encode_offer(&offer)?;
    let _ = gents_protocol::enrollment::decode_offer(&offer_token)
        .context("test offer token must decode cleanly so pairing records peer addresses")?;

    let pairing_key = PairingKey::generate()?;
    let public_key = pairing_key.public_key();
    let client_nonce = "switch-nonce-1";
    let request_id = format!(
        "enroll-{}",
        gents_protocol::enrollment::derive_enrollment_id(
            "gents-enrollment-request-id-v1",
            &[
                &offer.offer_id,
                backup_node_id.did(),
                &candidate_peer,
                client_nonce,
            ],
        )
    );
    let mut request = EnrollmentRequestRecord {
        protocol_version: ENROLLMENT_PROTOCOL_VERSION,
        request_id,
        request_digest: String::new(),
        offer_id: offer.offer_id.clone(),
        offer_token,
        challenge: offer.challenge.clone(),
        network_id: offer.network_id.clone(),
        admin_did: active_node_id.did().to_owned(),
        server_peer,
        candidate_did: backup_node_id.did().to_owned(),
        candidate_peer: candidate_peer.clone(),
        candidate_name: Some("backup-device".to_owned()),
        candidate_sealing_key: Some(public_key.x25519),
        candidate_sealing_kem_key: Some(public_key.ml_kem),
        candidate_listen: Some(backup_vera_listen.to_string()),
        candidate_ticket: backup_ticket.clone(),
        owner_node_did: active_node_id.did().to_owned(),
        profile: "client".to_owned(),
        client_nonce: client_nonce.to_owned(),
        issued_at: offer.issued_at.clone(),
        expires_at: offer.expires_at.clone(),
        candidate_sig: Vec::new(),
    };
    request.request_digest = request.computed_digest();
    request.candidate_sig = backup_node_id.sign(&request.signing_payload()).await?;
    request
        .validate_against_offer(&offer)
        .context("test enrollment request must validate against offer")?;

    let sealed = pair_and_seal_device(&active_data, &temp_active, &owner_access, &request).await?;
    let mut decision = EnrollmentDecisionRecord {
        protocol_version: ENROLLMENT_PROTOCOL_VERSION,
        decision_id: derive_decision_id(&request.request_id, &request.request_digest),
        request_id: request.request_id.clone(),
        request_digest: request.request_digest.clone(),
        network_id: request.network_id.clone(),
        admin_did: active_node_id.did().to_owned(),
        candidate_did: request.candidate_did.clone(),
        candidate_peer,
        owner_node_did: active_node_id.did().to_owned(),
        decision: EnrollmentDecisionKind::Approved,
        authorization_sequence: 1,
        authorization_expires_at: "2030-01-02T00:00:00Z".to_owned(),
        decided_at: "2030-01-01T00:01:00Z".to_owned(),
        signer_did: active_node_id.did().to_owned(),
        sealed_answer: Some(sealed),
        admin_sig: Vec::new(),
    };
    decision.admin_sig = active_node_id.sign(&decision.signing_payload()).await?;
    let pairing = open_pairing(
        pairing_key,
        &request,
        &decision,
        &account_did,
        backup_node_id.as_ref(),
    )
    .await?;

    // Replace backup's local data directory with the paired Vera store and
    // flip its init-config to `vera` while `temp_active` is still running so
    // `initialize_paired` can catch up with the active Vera node.
    let backup_key =
        gents_store::local::store_key::open_home_store_key(backup_home, &backup_data).await?;
    fs::remove_dir_all(&backup_data)?;
    fs::create_dir_all(&backup_data)?;
    let init_config_path = gents_store::local::home::init_config_path(backup_home);
    let mut backup_cfg: Value = serde_json::from_slice(
        &fs::read(&init_config_path)
            .with_context(|| format!("reading {}", init_config_path.display()))?,
    )?;
    backup_cfg["document_acp"] = serde_json::json!("vera");
    fs::write(&init_config_path, serde_json::to_vec_pretty(&backup_cfg)?)?;

    let backup_lock = gents_store::local::home::lock_store(backup_home, &backup_data)?;
    let fresh = FreshBackendStore::observe(&backup_data, &backup_lock).await?;
    gents_shared_home::initialize_paired(fresh, &backup_key, &backup_node_id, pairing).await?;

    let backup_preflight = ProtectedBackendStore::open(&backup_data, &backup_key, &backup_lock)
        .await?
        .with_shared_home(gents_shared_home::lifecycle())
        .preflight(&backup_key, &backup_node_id, DocumentAcp::Vera)
        .await?;
    let (temp_backup, _) = gents::runtime::node_start::start_node(
        backup_preflight,
        &backup_key,
        backup_node_id.clone(),
        None,
        None,
        active_ceiling,
        backup_home,
    )
    .await?;
    let backup_desk = HomeDesk::open(&backup_data, &backup_key)?.context("paired backup desk")?;
    let backup_transport_key = backup_desk.own_key();
    backup_desk.attach(&temp_backup);
    enroll_voter(
        &temp_active,
        &owner_access,
        &account_did,
        &HomePeer::new(backup_desk),
    )
    .await?;

    let hosted = temp_active.embedded_vera().context("active Vera node")?;
    let epoch_length = hosted.home_trust_root()?.epoch_length.get();
    let provider = temp_active.vera_acp().context("active Vera ACP")?;
    let owner = provider.self_did().context("active Vera worker")?;
    let height = || provider.light_client_status().map(|status| status.height);
    let next_epoch = (height()? / epoch_length + 1) * epoch_length;
    let policy = r#"name: switch-fixture
resources:
  - name: devices
    permissions:
      - name: read
        expr: reader
    relations:
      - name: reader
        types: [actor]
"#;
    for _ in 0..=epoch_length {
        if height()? > next_epoch {
            break;
        }
        provider.add_policy(&owner, policy, None).await?;
    }
    let enrolled_height = height()?;
    anyhow::ensure!(
        enrolled_height > next_epoch,
        "active Vera node did not finalize the backup's voter epoch"
    );
    found_on_node(&temp_backup, "backup reaches its voter epoch", async || {
        let status = temp_backup.vera_acp()?.light_client_status().ok()?;
        (status.height >= enrolled_height).then_some(())
    })
    .await;
    temp_backup.shutdown().await?;
    drop(temp_backup);
    drop(backup_lock);

    temp_active.shutdown().await?;
    drop(temp_active);
    drop(active_lock);

    let active_transport_key = recorded_devices(&active_data)?
        .into_iter()
        .find(|d| d.node == active_node_id.did())
        .context("active device transport key")?
        .key;

    // Start BOTH real `gents server` OS processes!
    let (serve_a, port_a, _) = spawn_server_with_ready_json_recovering(
        active_root.path(),
        allocate_port()?,
        &p2p_args_a,
        &[],
    )?;
    let graphql_a = graphql_url(port_a);
    wait_for_runtime_state_graphql(
        active_root.path(),
        &graphql_a,
        gents_store::test_support::STALL_CEILING,
    )
    .await?;

    let (serve_b, port_b, ready_b) = spawn_server_with_ready_json_recovering(
        backup_root.path(),
        allocate_port()?,
        &p2p_args_b,
        &[],
    )?;
    anyhow::ensure!(
        ready_b["readiness_status"] == "backup",
        "paired backup server did not enter backup standby: {ready_b}"
    );
    let graphql_b = graphql_url(port_b);
    wait_for_runtime_state_graphql(
        backup_root.path(),
        &graphql_b,
        gents_store::test_support::STALL_CEILING,
    )
    .await?;

    // Drive a real prompt through active before handover.
    prompted(active_root.path(), "write before graceful SIGTERM handover")?;

    stop(serve_a).await?;
    wait_for_handover(&active_data, &backup_data, &backup_transport_key).await?;
    // Verify promoted `serve_b` stays alive serving the active Vera validator.
    let mut serve_b = serve_b;
    if let Some(status) = serve_b.child.try_wait()? {
        let (stdout_text, stderr_text) = serve_b.captured_output()?;
        anyhow::bail!(
            "promoted backup server exited after SIGTERM handover ({status}):\nstdout:\n{stdout_text}\nstderr:\n{stderr_text}"
        );
    }

    // Restart the original active `gents server` — it must start cleanly in
    // backup standby following the promoted server.
    let (serve_a_backup, port_a2, ready_a2) = spawn_server_with_ready_json_recovering(
        active_root.path(),
        allocate_port()?,
        &p2p_args_a,
        &[],
    )?;
    anyhow::ensure!(
        ready_a2["readiness_status"] == "backup",
        "restarted original active server did not enter backup standby: {ready_a2}"
    );
    let graphql_a2 = graphql_url(port_a2);
    wait_for_runtime_state_graphql(
        active_root.path(),
        &graphql_a2,
        gents_store::test_support::STALL_CEILING,
    )
    .await?;

    // Uncleanly kill the promoted active server (`SIGKILL` — no handover!).
    kill_unclean(serve_b).await?;

    // Verify `gents runtime p2p recover-device` REFUSES to sign when `--graphql`
    // is given without both `--expected-genesis` and `--expected-holder`!
    let missing_expected = run_cli_json(
        active_root.path(),
        &[
            "runtime",
            "p2p",
            "recover-device",
            "--confirm-data-loss",
            "--graphql",
            &graphql_a2,
            "--expected-holder",
            &active_transport_key,
        ],
    );
    anyhow::ensure!(
        missing_expected.is_err(),
        "recover-device must refuse --graphql without both --expected-genesis and --expected-holder"
    );

    // Verify `gents runtime p2p recover-device` REFUSES to sign when `--expected-holder`
    // does not match the surviving backup!
    let wrong_holder = "00".repeat(32);
    let mismatch = run_cli_json(
        active_root.path(),
        &[
            "runtime",
            "p2p",
            "recover-device",
            "--confirm-data-loss",
            "--graphql",
            &graphql_a2,
            "--expected-genesis",
            &expected_genesis,
            "--expected-holder",
            &wrong_holder,
        ],
    );
    anyhow::ensure!(
        mismatch.is_err(),
        "recover-device must refuse to sign when --expected-holder mismatches"
    );

    // Now run real `gents runtime p2p recover-device` with the verified expected genesis
    // and holder -> must succeed and return a structured AccountRecoveryReceipt!
    let receipt = run_cli_json(
        active_root.path(),
        &[
            "runtime",
            "p2p",
            "recover-device",
            "--confirm-data-loss",
            "--graphql",
            &graphql_a2,
            "--expected-genesis",
            &expected_genesis,
            "--expected-holder",
            &active_transport_key,
        ],
    )?;
    anyhow::ensure!(
        receipt["active"] == serde_json::json!(true)
            && receipt["holder"].as_str() == Some(active_transport_key.as_str())
            && receipt["term"].as_u64().unwrap_or(0) >= 2,
        "unexpected account recovery receipt: {receipt}"
    );

    // Recovered server must now wake from backup standby, reach Ready, and
    // serve a real prompt!
    crate::support::waits::wait_for_runtime_state_active_agent(
        active_root.path(),
        &graphql_a2,
        gents_store::test_support::STALL_CEILING,
    )
    .await?;
    prompted(active_root.path(), "write after verified account recovery")?;
    let recovered_term = receipt["term"].as_u64().context("recovery receipt term")?;

    // Stop the recovered device as its service manager does. The device the
    // account recovered from is down, so nobody takes the home and it stays.
    stop(serve_a_backup).await?;
    let (part, _) = recorded_part(&active_data)?;
    anyhow::ensure!(
        part == "active",
        "the recovered device left the home while no other device ran: {part}"
    );

    // Restart both, the recovered device first: it validates in the term the
    // account certified.
    let (serve_a3, port_a3, ready_a3) = spawn_server_with_ready_json_recovering(
        active_root.path(),
        allocate_port()?,
        &p2p_args_a,
        &[],
    )
    .context("restarting the recovered device")?;
    anyhow::ensure!(
        ready_a3["readiness_status"] != "backup",
        "the recovered device did not start active again: {ready_a3}"
    );
    let graphql_a3 = graphql_url(port_a3);
    crate::support::waits::wait_for_runtime_state_active_agent(
        active_root.path(),
        &graphql_a3,
        gents_store::test_support::STALL_CEILING,
    )
    .await?;
    anyhow::ensure!(
        held_term(&active_data)? == (recovered_term, active_transport_key.clone()),
        "the recovered device does not hold the recovery term"
    );

    // The device killed while active still records itself active in the
    // earlier term. It must not validate against the later one: it comes
    // back as the recovered device's backup.
    let (serve_b2, port_b2, ready_b2) = spawn_server_with_ready_json_recovering(
        backup_root.path(),
        allocate_port()?,
        &p2p_args_b,
        &[],
    )
    .context("restarting the device killed while active")?;
    let graphql_b2 = graphql_url(port_b2);
    anyhow::ensure!(
        ["backup", "holding"].contains(&ready_b2["readiness_status"].as_str().unwrap_or_default()),
        "the device killed while active did not come back without its agent: {ready_b2}"
    );
    let (part, holder) = crate::support::waits::wait_for_file_matching(
        &backup_data,
        gents_store::test_support::STALL_CEILING,
        || recorded_part(&backup_data),
        |(part, holder)| {
            part == "backup" && holder.as_deref() == Some(active_transport_key.as_str())
        },
    )
    .await
    .context("the device killed while active does not follow the recovered device")?;
    anyhow::ensure!(part == "backup" && holder.is_some());
    wait_for_runtime_state_graphql(
        backup_root.path(),
        &graphql_b2,
        gents_store::test_support::STALL_CEILING,
    )
    .await?;
    anyhow::ensure!(
        held_term(&backup_data)? == (recovered_term, active_transport_key.clone()),
        "the device killed while active does not hold the recovery term"
    );

    let before = sessions(active_root.path(), Some(&graphql_a3))?;
    prompted(active_root.path(), "write after both devices restarted")?;
    let after = sessions(active_root.path(), Some(&graphql_a3))?;
    anyhow::ensure!(
        after.iter().map(|(_, requests)| requests).sum::<u64>()
            > before.iter().map(|(_, requests)| requests).sum::<u64>(),
        "the write after both restarts was not kept: {before:?} then {after:?}"
    );
    kept(&before, &after, "after both devices restarted")?;

    // A hand-over completes only once the successor holds the final block, so
    // the restarted backup taking the home shows it holds the write.
    stop(serve_a3).await?;
    wait_for_handover(&active_data, &backup_data, &backup_transport_key).await?;
    let mut serve_b2 = serve_b2;
    if let Some(status) = serve_b2.child.try_wait()? {
        let (stdout_text, stderr_text) = serve_b2.captured_output()?;
        anyhow::bail!(
            "the restarted backup exited after taking the home ({status}):\nstdout:\n{stdout_text}\nstderr:\n{stderr_text}"
        );
    }
    stop(serve_b2).await
}

// The old holder can finish shutdown while the successor is still recording its promotion.
#[cfg(feature = "vera")]
async fn wait_for_handover(outgoing: &Path, incoming: &Path, successor: &str) -> Result<()> {
    let (part, holder) = recorded_part(outgoing)?;
    anyhow::ensure!(
        part == "backup" && holder.as_deref() == Some(successor),
        "the stopped device did not follow its successor: {part}, {holder:?}"
    );
    crate::support::waits::wait_for_file_matching(
        incoming,
        gents_store::test_support::STALL_CEILING,
        || recorded_part(incoming),
        |(part, holder)| part == "active" && holder.as_deref() == Some(successor),
    )
    .await
    .context("the successor did not finish taking over after SIGTERM")?;
    let term = held_term(outgoing)?;
    anyhow::ensure!(
        term.1 == successor && held_term(incoming)? == term,
        "the devices did not agree on the successor's term"
    );
    Ok(())
}

/// The part the shared home at `data` records for this device, and the
/// transport key of the device it records as active.
#[cfg(feature = "vera")]
fn recorded_part(data: &Path) -> Result<(String, Option<String>)> {
    let record: Value =
        serde_json::from_slice(&fs::read(data.join(".gents-embedded-vera-deployment"))?)?;
    let part = record["connection"]["device"]["part"]
        .as_str()
        .with_context(|| format!("the home records no part: {record}"))?
        .to_owned();
    let holder = record["devices"]
        .as_array()
        .and_then(|devices| devices.iter().find(|device| device["part"] == "active"))
        .and_then(|device| device["key"].as_str())
        .map(str::to_owned);
    Ok((part, holder))
}

/// The term of the newest certificate the node of the home at `data` holds,
/// and the transport key of the device it names.
#[cfg(feature = "vera")]
fn held_term(data: &Path) -> Result<(u64, String)> {
    #[derive(serde::Deserialize)]
    struct TermRecord {
        certificate: defra_node::vera_embedded::TermAuthorization,
    }

    let path = data.join("vera").join("node").join("term.json");
    let record: TermRecord = serde_json::from_slice(&fs::read(&path)?)
        .with_context(|| format!("reading the certified term from {}", path.display()))?;
    let change = record.certificate.change();
    Ok((change.term, hex::encode(change.holder)))
}

#[cfg(feature = "vera")]
#[nuclei::test(threads = 4)]
async fn shared_pairing_cli_initializes_a_fresh_backup_through_signed_messages() -> Result<()> {
    use nuclei::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
    use nuclei::process::{Child, Command};
    use std::process::Stdio;

    async fn line(reader: &mut BufReader<nuclei::process::ChildStdout>) -> Result<String> {
        let mut message = String::new();
        let bytes = nuclei::time::timeout(
            gents_store::test_support::STALL_CEILING,
            reader.read_line(&mut message),
        )
        .await??;
        anyhow::ensure!(bytes > 0, "pairing command stopped before its next message");
        Ok(message)
    }

    fn spawn(root: &Path, args: &[&str]) -> Result<Child> {
        Ok(Command::new(cli_bin())
            .env("HOME", root)
            .env("RUST_LOG", "warn")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()?)
    }

    let active_root = tempfile::tempdir()?;
    let joining_root = tempfile::tempdir()?;
    let model =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder("shared-pairing")
            .replies(REPLY)
            .start()?;
    let init = run_init_json(
        active_root.path(),
        &[
            "--model-name",
            "shared-pairing",
            "--inference-url",
            model.endpoint(),
            "--tool-package",
            "minimal",
            "--document-acp",
            "vera",
            "--shared",
        ],
    )?;
    let active_home = init["home"].as_str().context("active home")?;
    let account = init["transport_group"]["account"]
        .as_str()
        .context("shared account")?;
    let admin = init["node_did"].as_str().context("active Node DID")?;
    let joining_home = joining_root.path().join("joined");
    let joining_home_arg = joining_home.to_str().context("joining home")?;
    // Interrupt delivery twice, enough to exhaust both backup slots if a
    // failed exchange leaves membership behind. Retry in the same home.
    let mut joining_did = None;
    for interrupt in [true, true, false] {
        let a = std::net::UdpSocket::bind("127.0.0.1:0")?;
        let b = std::net::UdpSocket::bind("127.0.0.1:0")?;
        let consensus = std::net::TcpListener::bind("127.0.0.1:0")?;
        let active_listen = a.local_addr()?.to_string();
        let joining_listen = b.local_addr()?.to_string();
        let vera_listen = consensus.local_addr()?.to_string();

        let mut candidate = spawn(
            joining_root.path(),
            &[
                "runtime",
                "p2p",
                "enrollment",
                "join-shared",
                "--home",
                joining_home_arg,
                "--account",
                account,
                "--active",
                admin,
                "--p2p-listen",
                &joining_listen,
                "--vera-listen",
                &vera_listen,
                "--store-key-custody",
                "file",
            ],
        )?;
        let mut candidate_out =
            BufReader::new(candidate.stdout.take().context("candidate stdout")?);
        let mut candidate_in = candidate.stdin.take().context("candidate stdin")?;
        let identity: Value = serde_json::from_str(&line(&mut candidate_out).await?)?;
        let did = identity["candidate"].as_str().context("joining Node DID")?;
        assert_eq!(joining_did.get_or_insert_with(|| did.to_owned()), did);
        drop(a);
        let mut active = spawn(
            active_root.path(),
            &[
                "runtime",
                "p2p",
                "enrollment",
                "pair-shared",
                "--home",
                active_home,
                "--candidate",
                did,
                "--p2p-listen",
                &active_listen,
            ],
        )?;
        let mut active_out = BufReader::new(active.stdout.take().context("active stdout")?);
        let mut active_in = active.stdin.take().context("active stdin")?;
        candidate_in
            .write_all(line(&mut active_out).await?.as_bytes())
            .await?;
        candidate_in.flush().await?;
        active_in
            .write_all(line(&mut candidate_out).await?.as_bytes())
            .await?;
        active_in.flush().await?;
        let decision = line(&mut active_out).await?;
        if interrupt {
            drop((active_in, candidate_in));
            assert!(!active.wait().await?.success());
            assert!(!candidate.wait().await?.success());
            continue;
        }
        // The joiner opens its listeners only after receiving the decision.
        drop((b, consensus));
        candidate_in.write_all(decision.as_bytes()).await?;
        candidate_in.flush().await?;
        for _ in 0..2 {
            active_in
                .write_all(line(&mut candidate_out).await?.as_bytes())
                .await?;
            active_in.flush().await?;
            candidate_in
                .write_all(line(&mut active_out).await?.as_bytes())
                .await?;
            candidate_in.flush().await?;
        }
        let joined: Value = serde_json::from_str(&line(&mut candidate_out).await?)?;
        assert_eq!(joined["joined"], true);
        assert!(matches!(
            joined["activation"].as_str(),
            Some("pending" | "eligible")
        ));
        drop((active_in, candidate_in));
        assert!(active.wait().await?.success());
        assert!(candidate.wait().await?.success());
        let data = gents_store::local::home::default_data_dir(&joining_home);
        let deployment = gents_store::local::document_acp::recorded_deployment(&data)?
            .context("joined deployment")?;
        assert_eq!(
            deployment
                .connection
                .shared_account()
                .map(|did| did.as_str()),
            Some(account)
        );
        assert!(matches!(
            deployment.connection,
            gents_store::local::document_acp::VeraConnection::Shared {
                device: gents_store::local::document_acp::SharedDevice::Backup { .. },
                ..
            }
        ));
        assert!(gents_shared_home::recorded_devices(&data)?
            .iter()
            .any(|device| device.node == did
                && Some(device.key.as_str()) == joined["device"].as_str()));
    }
    Ok(())
}
