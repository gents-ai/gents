use crate::support::*;

use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;
#[cfg(unix)]
use std::time::Duration;

use anyhow::{Context, Result};
use gents_inference::test_support::scripted_backend::{ScriptedBackend, Unscripted};
use gents_service::boot_sentinel::{
    boot_sentinel_path, crash_history_path, list_recovery_bundles, read_boot_sentinel,
    record_boot_start, record_clean_shutdown, recovery_dir_path, BootPosture, RecoveryCause,
    CRASH_HISTORY_FILE_NAME,
};
use gents_service::repair::crash_loop::CRASH_LOOP_RESTARTS;
use gents_store::client_journal::principal_identity::PrincipalIdentity;
use gents_store::config_client::{ClientSigningCapability, GraphqlEndpoint};
use serde_json::{json, Value};
use uuid::Uuid;

struct InitializedRecoveryHome {
    _tempdir: tempfile::TempDir,
    home_dir: PathBuf,
    node_home: PathBuf,
    _mock: ScriptedBackend,
    port: u16,
}

impl InitializedRecoveryHome {
    fn new(label: &str) -> Result<Self> {
        let tempdir = tempfile::tempdir().context("creating recovery test tempdir")?;
        let home_dir = tempdir.path().join("home");
        fs::create_dir_all(&home_dir)?;

        let suffix = Uuid::new_v4().simple();
        let model_name = format!("mock-{label}-{suffix}");
        let mock = ScriptedBackend::builder(&model_name)
            .unscripted(Unscripted::Hold)
            .start()?;
        let port = allocate_port()?;
        let node_name = format!("cli-{label}-{suffix}");

        run_init_json(
            &home_dir,
            &[
                "--node-name",
                &node_name,
                "--model-name",
                &model_name,
                "--inference-url",
                mock.endpoint(),
            ],
        )?;

        let node_home = home_dir.join(".gents");
        Ok(Self {
            _tempdir: tempdir,
            home_dir,
            node_home,
            _mock: mock,
            port,
        })
    }

    fn status_url(&self) -> String {
        graphql_url(self.port).replace("/api/v0/graphql", "/status")
    }

    fn spawn(&self, extra_args: &[&str]) -> Result<(ServeProcess, Value)> {
        spawn_server_with_ready_json(&self.home_dir, self.port, extra_args, &[])
    }

    fn cli_endpoint(&self, url: &str) -> Result<GraphqlEndpoint> {
        let client =
            PrincipalIdentity::load_existing(&graphql::cli_client_paths(&self.home_dir, &[]))
                .context("loading CLI principal identity")?;
        GraphqlEndpoint::as_principal(url, client.did())
            .with_client_signing_capability(ClientSigningCapability::from_ed25519_key(
                client.private_key_bytes(),
            )?)
            .context("building signed CLI endpoint")
    }

    async fn fetch_status_json(&self) -> Result<Value> {
        let url = self.status_url();
        let endpoint = self.cli_endpoint(&url)?;
        let client = net::http::Client::new(gents_store::test_support::test_edge());
        let response = endpoint
            .authorize(client.get(&url))?
            .send()
            .await
            .with_context(|| format!("GET {url}"))?;
        let status = response.status();
        let body = response
            .text()
            .await
            .with_context(|| format!("reading body from {url}"))?;
        anyhow::ensure!(
            status.is_success(),
            "GET {url} returned HTTP {status}: {body}"
        );
        serde_json::from_str(&body).with_context(|| format!("parsing JSON from {url}: {body}"))
    }
}

#[cfg(unix)]
async fn stop_gracefully(mut serve: ServeProcess) -> Result<()> {
    let pid = serve.child.id();
    let status = nuclei::time::timeout(
        Duration::from_secs(30),
        nuclei::task::spawn_blocking(move || -> Result<std::process::ExitStatus> {
            let signal = Command::new("kill")
                .args(["-TERM", &pid.to_string()])
                .status()
                .context("sending SIGTERM to gents serve")?;
            anyhow::ensure!(signal.success(), "kill -TERM {pid} exited with {signal}");
            serve
                .child
                .wait()
                .context("waiting for gents serve to exit")
        }),
    )
    .await
    .with_context(|| format!("gents serve (pid {pid}) did not exit after SIGTERM within 30s"))??;
    anyhow::ensure!(
        status.success(),
        "gents serve (pid {pid}) did not stop cleanly: {status}"
    );
    Ok(())
}

#[cfg(unix)]
fn mode_bits(path: &Path) -> Result<u32> {
    Ok(fs::metadata(path)
        .with_context(|| format!("reading metadata for {}", path.display()))?
        .permissions()
        .mode()
        & 0o777)
}

#[cfg(unix)]
#[nuclei::test(threads = 2)]
async fn manual_recovery_serve_fences_subsystems_reports_status_and_writes_bundle() -> Result<()> {
    let fixture = InitializedRecoveryHome::new("recovery-manual")?;
    let (serve, _ready) = fixture.spawn(&["--recovery"])?;

    let status_body = fixture.fetch_status_json().await?;
    let recovery = status_body
        .get("recovery")
        .context("/status missing recovery field")?;
    assert_eq!(recovery["in_recovery_mode"], json!(true));
    assert_eq!(
        recovery["posture"],
        json!({ "mode": "recovery", "cause": "manual" })
    );
    assert_eq!(recovery["allow_p2p_in_recovery"], json!(false));
    assert_eq!(
        recovery["fenced_subsystems"],
        json!([
            "request_claiming",
            "automation",
            "packs_plugins_mcp",
            "p2p_sync",
            "search_indexer_and_embed",
            "voice_and_media",
        ])
    );
    assert!(
        recovery.get("latest_bundle").is_some(),
        "expected latest_bundle metadata on /status: {recovery}"
    );

    let node_home = fixture.node_home.to_string_lossy().into_owned();
    let cli_status = run_cli_json(
        &fixture.home_dir,
        &[
            "runtime", "recovery", "status", "--home", &node_home, "--output", "json",
        ],
    )?;
    assert_eq!(cli_status["in_recovery_mode"], json!(true));
    assert_eq!(
        cli_status["posture"],
        json!({ "mode": "recovery", "cause": "manual" })
    );
    assert!(cli_status["bundle_count"].as_u64().unwrap_or(0) >= 1);

    let cli_inspect = run_cli_json(
        &fixture.home_dir,
        &[
            "runtime", "recovery", "inspect", "--home", &node_home, "--output", "json",
        ],
    )?;
    assert_eq!(
        cli_inspect["bundle"]["posture"],
        json!({ "mode": "recovery", "cause": "manual" })
    );

    let bundles = list_recovery_bundles(&fixture.node_home);
    assert!(!bundles.is_empty(), "expected at least one recovery bundle");
    assert_eq!(mode_bits(&recovery_dir_path(&fixture.node_home))?, 0o700);
    assert_eq!(mode_bits(&boot_sentinel_path(&fixture.node_home))?, 0o600);
    assert_eq!(mode_bits(&bundles[0])?, 0o600);

    stop_gracefully(serve).await?;
    let sentinel = read_boot_sentinel(&fixture.node_home).context("missing boot sentinel")?;
    assert!(
        sentinel.clean_exit,
        "expected clean_exit=true after SIGTERM"
    );
    assert_eq!(
        sentinel.posture,
        BootPosture::Recovery {
            cause: RecoveryCause::Manual,
        }
    );
    Ok(())
}

#[cfg(unix)]
#[nuclei::test(threads = 2)]
async fn recovery_allow_p2p_flag_unfences_only_p2p_sync() -> Result<()> {
    let fixture = InitializedRecoveryHome::new("recovery-allow-p2p")?;
    let (serve, _ready) = fixture.spawn(&["--recovery", "--recovery-allow-p2p"])?;

    let status_body = fixture.fetch_status_json().await?;
    let recovery = status_body
        .get("recovery")
        .context("/status missing recovery field")?;
    assert_eq!(recovery["in_recovery_mode"], json!(true));
    assert_eq!(recovery["allow_p2p_in_recovery"], json!(true));
    assert_eq!(
        recovery["fenced_subsystems"],
        json!([
            "request_claiming",
            "automation",
            "packs_plugins_mcp",
            "search_indexer_and_embed",
            "voice_and_media",
        ])
    );

    stop_gracefully(serve).await?;
    Ok(())
}

#[cfg(unix)]
#[nuclei::test(threads = 2)]
async fn crash_loop_sentinel_auto_enters_recovery_and_scrubs_bundle_export() -> Result<()> {
    let fixture = InitializedRecoveryHome::new("recovery-crash-loop")?;
    let secret_bearer = "eyJsecret";
    let secret_api_key = "mySecretKey";
    let secret_key = "sk-proj-abc123";
    let secret_excerpt = format!(
        "upstream failed Authorization: Bearer {secret_bearer} \
         api_key={secret_api_key} {secret_key}"
    );

    for _ in 0..CRASH_LOOP_RESTARTS {
        record_boot_start(
            &fixture.node_home,
            "0.1.0",
            false,
            Some(secret_excerpt.clone()),
        )?;
    }

    let (serve, _ready) = fixture.spawn(&[])?;
    let status_body = fixture.fetch_status_json().await?;
    let recovery = status_body
        .get("recovery")
        .context("/status missing recovery field")?;
    assert_eq!(recovery["in_recovery_mode"], json!(true));
    assert_eq!(
        recovery["posture"],
        json!({ "mode": "recovery", "cause": "crash_loop" })
    );
    assert!(
        recovery["unclean_streak"].as_u64().unwrap_or(0) >= CRASH_LOOP_RESTARTS,
        "expected unclean_streak >= {CRASH_LOOP_RESTARTS}: {recovery}"
    );

    let node_home = fixture.node_home.to_string_lossy().into_owned();
    let export_path = fixture.home_dir.join("exports/bundle.json");
    let export_str = export_path.to_string_lossy().into_owned();
    run_cli_text(
        &fixture.home_dir,
        &[
            "runtime",
            "recovery",
            "export-bundle",
            "--home",
            &node_home,
            "--out",
            &export_str,
        ],
    )?;
    assert_eq!(mode_bits(&export_path)?, 0o600);
    let exported = fs::read_to_string(&export_path)?;
    assert!(!exported.contains(secret_api_key), "api_key leaked");
    assert!(!exported.contains(secret_bearer), "bearer token leaked");
    assert!(!exported.contains(secret_key), "prefixed token leaked");
    assert!(exported.contains("[REDACTED]"), "missing redaction marker");

    stop_gracefully(serve).await?;
    Ok(())
}

#[cfg(unix)]
#[nuclei::test(threads = 2)]
async fn promote_to_normal_trial_and_clean_soak_graduates_to_normal() -> Result<()> {
    let fixture = InitializedRecoveryHome::new("recovery-promote")?;
    let (recovery_serve, _ready) = fixture.spawn(&["--recovery"])?;
    stop_gracefully(recovery_serve).await?;

    let node_home = fixture.node_home.to_string_lossy().into_owned();
    let promoted = run_cli_json(
        &fixture.home_dir,
        &[
            "runtime", "recovery", "promote", "--home", &node_home, "--output", "json",
        ],
    )?;
    assert_eq!(promoted["promoted"], json!(true));
    assert_eq!(promoted["next_posture"], json!({ "mode": "normal_trial" }));

    let (trial_serve, _ready) = fixture.spawn(&[])?;
    let status_body = fixture.fetch_status_json().await?;
    let recovery = status_body
        .get("recovery")
        .context("/status missing recovery field")?;
    assert_eq!(recovery["in_recovery_mode"], json!(false));
    assert_eq!(recovery["posture"], json!({ "mode": "normal_trial" }));

    stop_gracefully(trial_serve).await?;
    let sentinel = read_boot_sentinel(&fixture.node_home).context("missing boot sentinel")?;
    assert!(sentinel.clean_exit, "expected clean_exit=true after trial");
    assert_eq!(sentinel.posture, BootPosture::Normal);
    Ok(())
}

#[cfg(unix)]
#[nuclei::test(threads = 2)]
async fn promote_with_corrupt_crash_history_archives_history_and_boots_trial() -> Result<()> {
    let fixture = InitializedRecoveryHome::new("recovery-corrupt-history")?;
    let boot = record_boot_start(&fixture.node_home, "0.1.0", true, None)?;
    record_clean_shutdown(&fixture.node_home, &boot.sentinel.boot_id)?;
    fs::write(crash_history_path(&fixture.node_home), "{corrupt-json")?;

    let node_home = fixture.node_home.to_string_lossy().into_owned();
    let promoted = run_cli_json(
        &fixture.home_dir,
        &[
            "runtime", "recovery", "promote", "--home", &node_home, "--output", "json",
        ],
    )?;
    assert_eq!(promoted["promoted"], json!(true));

    let archived_count = fs::read_dir(recovery_dir_path(&fixture.node_home))?
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(&format!("{CRASH_HISTORY_FILE_NAME}.corrupt."))
        })
        .count();
    assert_eq!(archived_count, 1, "expected corrupt history archive file");

    let (serve, _ready) = fixture.spawn(&[])?;
    let status_body = fixture.fetch_status_json().await?;
    let recovery = status_body
        .get("recovery")
        .context("/status missing recovery field")?;
    assert_eq!(recovery["in_recovery_mode"], json!(false));
    assert_eq!(recovery["posture"], json!({ "mode": "normal_trial" }));

    stop_gracefully(serve).await?;
    let sentinel = read_boot_sentinel(&fixture.node_home).context("missing boot sentinel")?;
    assert_eq!(sentinel.posture, BootPosture::Normal);
    Ok(())
}

#[nuclei::test(threads = 2)]
async fn quarantine_cli_round_trip_and_unquarantine_flow() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating quarantine test tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;
    let home = home_dir.to_string_lossy().into_owned();

    let added = run_cli_json(
        &home_dir,
        &[
            "runtime",
            "recovery",
            "quarantine",
            "--home",
            &home,
            "mcp",
            "example-mcp",
            "--reason",
            "flaky startup",
            "--output",
            "json",
        ],
    )?;
    assert_eq!(added["quarantine_count"], json!(1));
    assert!(
        !added["message"]
            .as_str()
            .unwrap_or_default()
            .contains("RM4"),
        "quarantine message should not reference future milestones: {added}"
    );

    let status = run_cli_json(
        &home_dir,
        &[
            "runtime", "recovery", "status", "--home", &home, "--output", "json",
        ],
    )?;
    assert_eq!(status["quarantine_count"], json!(1));

    let exported = run_cli_json(
        &home_dir,
        &["runtime", "recovery", "export-bundle", "--home", &home],
    )?;
    assert_eq!(exported["quarantine"].as_array().map(Vec::len), Some(1));
    assert_eq!(exported["quarantine"][0]["kind"], json!("mcp_server"));
    assert_eq!(exported["quarantine"][0]["id"], json!("example-mcp"));

    let removed = run_cli_json(
        &home_dir,
        &[
            "runtime",
            "recovery",
            "unquarantine",
            "--home",
            &home,
            "mcp-server",
            "example-mcp",
            "--output",
            "json",
        ],
    )?;
    assert_eq!(removed["removed"], json!(true));
    assert_eq!(removed["quarantine_count"], json!(0));
    Ok(())
}
