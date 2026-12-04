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
async fn a_running_shared_home_admits_and_removes_a_real_backup() -> Result<()> {
    shared_home_device_lifecycle(false).await
}

#[cfg(feature = "vera")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signed_agent_configuration_follows_handover_and_account_recovery() -> Result<()> {
    shared_home_device_lifecycle(true).await
}

#[cfg(feature = "vera")]
async fn shared_home_device_lifecycle(verify_role_changes: bool) -> Result<()> {
    use gents_server::shared_home::{join_shared_home, JoinSharedHome};
    use gents_store::local::document_acp::{
        recorded_devices, recorded_shared_device_part, DevicePart,
    };
    use gents_store::local::store_key::StoreKeyCustodyChoice;

    let active = tempfile::tempdir()?;
    let backup = tempfile::tempdir()?;
    let model = gents_inference::test_support::scripted_backend::ScriptedBackend::builder(
        "shared-home-pairing",
    )
    .replies(REPLY)
    .start()?;
    let account_home = active.path().join("account-client");
    let initialized = run_init_json(
        active.path(),
        &[
            "--desktop-home",
            account_home.to_str().context("account client home path")?,
            "--model-name",
            "shared-home-pairing",
            "--inference-url",
            model.endpoint(),
            "--document-acp",
            "vera",
            "--shared",
        ],
    )?;
    let account = initialized["transport_group"]["account"]
        .as_str()
        .context("account DID")?;
    let group = initialized["transport_group"]["group"]
        .as_str()
        .context("device group")?;
    let active_home = Path::new(initialized["home"].as_str().context("active home path")?);
    let active_data = gents_store::local::home::default_data_dir(active_home);
    let (serving, port, _) = spawn_server_with_ready_json_recovering(
        active.path(),
        allocate_port()?,
        &[],
        &[("RUST_LOG", "error,gents_host::http::router::status=warn")],
    )?;
    let graphql = graphql_url(port);
    wait_for_runtime_state_graphql(
        active.path(),
        &graphql,
        gents_store::test_support::STALL_CEILING,
    )
    .await?;
    let invitation = serving
        .capturing(async {
            let url = gents::client_runtime::runtime_status_url(&graphql)?;
            let status: Value = reqwest::get(url).await?.error_for_status()?.json().await?;
            Ok(status["enrollment"]["token"]
                .as_str()
                .with_context(|| {
                    format!(
                        "the live runtime has no invitation: {}",
                        status["enrollment"]
                    )
                })?
                .to_owned())
        })
        .await?;
    let listen = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let backup_home = backup.path().join("backup");
    let (observed, request) = tokio::sync::oneshot::channel();
    let join_options = JoinSharedHome {
        home: backup_home.clone(),
        invitation,
        account: account.to_owned(),
        listen: listen.into(),
        node_name: "Backup".into(),
        client_identity: None,
        store_key_custody: StoreKeyCustodyChoice::File,
    };
    let joining = tokio::spawn(join_shared_home(join_options.clone(), move |record| {
        let _ = observed.send(record.clone());
    }));
    let request = tokio::time::timeout(gents_store::test_support::STALL_CEILING, request)
        .await
        .context("the backup did not submit its request")?
        .context("the backup stopped before submitting its request")?;

    let approved = run_cli_json(
        active.path(),
        &[
            "runtime",
            "p2p",
            "enrollment",
            "pair-device",
            &request.request_id,
            "--device",
            &request.candidate_did,
            "--graphql",
            &graphql,
        ],
    )?;
    assert_eq!(approved["request_id"], request.request_id);
    let joined = tokio::time::timeout(gents_store::test_support::STALL_CEILING, joining)
        .await
        .context("the backup did not install the approval")???;
    assert_eq!(joined.node_did, request.candidate_did);
    assert_eq!(joined.role, "backup");
    assert!(recorded_devices(&active_data)?
        .iter()
        .any(|device| device.node == joined.node_did));

    // Reproduce a restart after the store rename but before clearing the init marker.
    gents_service::home_state::mark_init_pending(&backup_home)?;
    let resumed = join_shared_home(join_options, |_| {
        panic!("a published backup does not request admission again")
    })
    .await?;
    assert_eq!(resumed.node_did, joined.node_did);
    assert_eq!(resumed.request_id, request.request_id);
    assert!(gents_service::home_state::read_finished_init_config(&backup_home)?.is_some());

    let home_arg = backup_home.to_str().context("backup home path")?;
    let (backup_server, backup_port, backup_status) = spawn_paired_server_awaiting_configuration(
        backup.path(),
        allocate_port()?,
        &["--home", home_arg],
    )?;
    assert_eq!(backup_status["node_did"], joined.node_did);
    let backup_graphql = graphql_url(backup_port);
    let backup_status_url = gents::client_runtime::runtime_status_url(&backup_graphql)?;
    let backup_status: Value = reqwest::get(backup_status_url)
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(backup_status["agent_configuration_required"], true);
    assert_eq!(backup_status["lifecycle"], "awaiting_agent_configuration");
    let control = gents_service::runtime_control::control(
        &reqwest::Client::new(),
        &reqwest::Url::parse(&backup_graphql)?,
        &joined.node_did,
        gents_protocol::serve_lifecycle::control::RuntimeOperation::Observe,
        None,
    )
    .await?
    .context("the verified backup did not sign its service phase")?;
    assert_eq!(
        control.lifecycle,
        gents_protocol::serve_lifecycle::ServeLifecycle::AwaitingAgentConfiguration,
    );
    let account_endpoint = gents_service::home_state::resolve_graphql_endpoint(
        Some(&backup_graphql),
        Some(active_home),
    )
    .await?;
    let account_access =
        gents_store::config_client::ConfigAccess::Graphql(account_endpoint.clone());
    let own_node = account_access
        .read_view(&gents_documents::views::config::NodeList::new(&joined.node_did).limit(2))
        .await?;
    assert_eq!(
        own_node.len(),
        1,
        "the account can read the registered backup Node before agent setup"
    );
    let agent = configure_shared_home_agent(
        active_home,
        &backup_graphql,
        &joined.node_did,
        model.endpoint(),
    )
    .await?;
    assert_ne!(agent_did_from_init(&initialized)?, agent);
    let configured = wait_for_runtime_state_graphql(
        &backup_home,
        &backup_graphql,
        gents_store::test_support::STALL_CEILING,
    )
    .await?;
    assert_eq!(configured["default_agent_did"], agent);
    let backup_data = gents_store::local::home::default_data_dir(&backup_home);
    assert_eq!(
        recorded_shared_device_part(&backup_data)?,
        Some(DevicePart::Backup)
    );
    if verify_role_changes {
        let original_did = node_did_from_init(&initialized)?;
        stop(serving)
            .await
            .context("stopping the original active device for handover")?;
        assert_eq!(
            recorded_shared_device_part(&active_data)?,
            Some(DevicePart::Backup)
        );
        assert_eq!(
            recorded_shared_device_part(&backup_data)?,
            Some(DevicePart::Active)
        );

        let (original_server, original_graphql) = served(active.path())
            .await
            .context("restarting the original active device as a backup")?;
        let after_handover = configure_shared_home_agent(
            active_home,
            &original_graphql,
            &original_did,
            model.endpoint(),
        )
        .await
        .context("writing through the restarted backup after handover")?;
        assert_ne!(after_handover, agent_did_from_init(&initialized)?);
        assert_eq!(
            recorded_shared_device_part(&active_data)?,
            Some(DevicePart::Backup)
        );

        let mut lost = backup_server;
        lost.child
            .kill()
            .context("simulating loss of the current active device")?;
        let status = lost.child.wait()?;
        anyhow::ensure!(!status.success(), "the lost active device exited cleanly");
        let recovered = run_cli_json(
            active.path(),
            &[
                "runtime",
                "p2p",
                "recover-device",
                "--confirm-data-loss",
                "--graphql",
                &original_graphql,
            ],
        )?;
        assert_eq!(recovered["active"], true);
        assert_eq!(
            recorded_shared_device_part(&active_data)?,
            Some(DevicePart::Active)
        );
        let after_recovery = configure_shared_home_agent(
            active_home,
            &original_graphql,
            &original_did,
            model.endpoint(),
        )
        .await
        .context("writing on the new active device after account recovery")?;
        assert_ne!(after_recovery, after_handover);
        return stop(original_server).await;
    }
    stop(backup_server).await?;

    run_cli_json(
        active.path(),
        &[
            "runtime",
            "p2p",
            "enrollment",
            "remove-device",
            group,
            &joined.node_did,
        ],
    )?;
    assert!(recorded_devices(&active_data)?
        .iter()
        .all(|device| device.node != joined.node_did));
    let history = gents_service::enrollment_admin::load_enrollment_query(
        active_home,
        &graphql,
        gents_protocol::enrollment::EnrollmentOperatorQuery::History,
    )
    .await?;
    assert!(history["history"]
        .as_array()
        .context("enrollment history")?
        .iter()
        .any(|entry| entry["request_id"] == request.request_id && entry["state"] == "revoked"));
    stop(serving).await
}

#[cfg(feature = "vera")]
async fn configure_shared_home_agent(
    account_home: &Path,
    graphql: &str,
    node_did: &str,
    model_endpoint: &str,
) -> Result<String> {
    let account_endpoint =
        gents_service::home_state::resolve_graphql_endpoint(Some(graphql), Some(account_home))
            .await?;
    let mut provision_url = reqwest::Url::parse(graphql)?;
    provision_url.set_path(gents_protocol::agent_identity::AGENT_IDENTITY_PATH);
    let client = reqwest::Client::new();
    let binding: gents_protocol::agent_identity::AgentIdentityBinding = account_endpoint
        .authorize_runtime(client.post(provision_url).json(
            &gents_protocol::agent_identity::ProvisionAgentIdentityRequest {
                node_did: node_did.to_owned(),
            },
        ))
        .await?
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let config_root = tempfile::tempdir()?;
    write_json_file(
        &config_root.path().join("pack_config.json"),
        &serde_json::json!({
            "node": {"node_did": node_did, "enabled": true},
            "default_agent_selection": {"node_did": node_did, "default_agent_did": binding.agent_did},
            "agents": [{
                "agent_did": binding.agent_did,
                "creation_nonce": binding.creation_nonce,
                "context_id": "backup-context",
                "inference_profile_id": "backup-profile",
                "enabled": true
            }],
            "contexts": [{
                "context_id": "backup-context",
                "system_prompt": "Keep responses short.",
                "tools_id": "backup-tools"
            }],
            "tools": [{"tools_id": "backup-tools"}],
            "inference_backends": [{
                "backend_id": "backup-backend",
                "name": "Backup backend",
                "provider_kind": "OpenAiCompatible",
                "endpoint": model_endpoint,
                "auth": {"kind": "unauthenticated"}
            }],
            "inference_profiles": [{
                "profile_id": "backup-profile",
                "backend_id": "backup-backend",
                "model_name": "shared-home-pairing"
            }]
        }),
    )?;
    let applied = run_cli_json(
        account_home,
        &[
            "config",
            "apply",
            "--home",
            account_home.to_str().context("account home")?,
            "--root",
            config_root.path().to_str().context("agent config root")?,
            "--graphql",
            graphql,
        ],
    )?;
    assert_eq!(applied["ok"], true, "{applied}");
    Ok(binding.agent_did)
}
