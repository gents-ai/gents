use super::files::{
    backup_inventory, digest, private_dir, read_json, stage_executable, validate_native_executable,
    write_json,
};
use super::*;
use std::fs::{self, File};

pub(super) fn prepare(
    home: PathBuf,
    id: uuid::Uuid,
    args: ServiceUpdateArgs,
    helper: Option<PathBuf>,
) -> Result<(Plan, Receipt, File)> {
    let root = home.join(gents_store::local::home::SERVICE_UPDATES_DIR_NAME);
    private_dir(&root)?;
    let submission_lock = super::files::submission_lock(&root.join("submission.lock"))?;
    let directory = operation_dir(&home, id);
    if directory.join("plan.json").is_file() {
        let plan: Plan = read_json(&directory.join("plan.json"))?;
        let environment = args
            .environment_file
            .as_deref()
            .map(crate::native_service::read_environment_file)
            .transpose()?;
        let digest = if args.executable.is_some() {
            args.sha256
                .as_deref()
                .context("--executable requires --sha256")?
                .to_ascii_lowercase()
        } else {
            plan.prior_build.clone()
        };
        let intent = Intent {
            digest,
            executable_update: args.executable.is_some(),
            network: plan.prior_network.apply(&args.network),
            environment,
            drain_timeout_secs: args.drain_timeout_secs,
        };
        anyhow::ensure!(
            plan.intent == intent,
            "operation ID already belongs to a different update"
        );
        return Ok((
            plan,
            read_json(&directory.join("receipt.json"))?,
            submission_lock,
        ));
    }
    let current = helper.unwrap_or(std::env::current_exe()?);
    let config = NativeServiceConfig::new(home.clone(), current.clone())?;
    let manager = NativeServiceManager::new(config.clone())?;
    let (definition, old_executable, enabled) = manager.update_snapshot()?;
    if let Err(error) = prune_finished_updates(&root, None, Some(&old_executable)) {
        tracing::warn!(error = %format!("{error:#}"), "older finished service-update backups were not pruned before staging");
    }
    if args.executable.is_some() {
        backup_inventory(&home)?;
    }
    let prior_network = NetworkSettings::read(&home)?;
    let network = prior_network.apply(&args.network);
    network.validate_change(&prior_network)?;
    let environment = args
        .environment_file
        .as_deref()
        .map(crate::native_service::read_environment_file)
        .transpose()?;
    let candidate = args.executable.as_deref().unwrap_or(&old_executable);
    let expected = digest(candidate)?;
    if args.executable.is_some() {
        let supplied = args
            .sha256
            .as_deref()
            .context("--executable requires --sha256 from a trusted source")?;
        anyhow::ensure!(
            supplied.eq_ignore_ascii_case(&expected),
            "candidate SHA-256 mismatch; runtime unchanged"
        );
        super::files::check_backup_capacity(&home, &root)?;
    }
    let intent = Intent {
        digest: expected.clone(),
        executable_update: args.executable.is_some(),
        network,
        environment,
        drain_timeout_secs: args.drain_timeout_secs,
    };
    reject_pending(&root)?;
    let init = read_init_config(&home)?.context("home is not initialized")?;
    let state = read_runtime_state(&home)?.context("runtime has no endpoint")?;
    anyhow::ensure!(
        init.node_did == state.node_did
            && fs::canonicalize(&state.home)? == home
            && fs::canonicalize(&init.home)? == home,
        "runtime and initialized home disagree"
    );
    // No hostname resolution or redirects: the signed control response binds
    // identity/build; the persisted listener binds the endpoint to this home.
    execute::endpoint(&state.graphql, &prior_network)?;
    use crate::native_service::{CommandRunner as _, ProcessCommandRunner};
    let keychain = super::preflight::keychain_custody(init.store_encryption.as_ref());
    let (temp, admitted, staged_rel) = prepare_with_preflight(
        &root,
        candidate,
        &expected,
        &home,
        keychain,
        intent.network.p2p_transport.is_some(),
        &ProcessCommandRunner,
    )?;
    let helper_exec = stage_executable(&current, temp.path(), "helper")?;
    stage_executable(&old_executable, temp.path(), "prior-gents")?;
    let helper_probe = ProcessCommandRunner.run(
        helper_exec.as_os_str(),
        &["service".into(), "update-check".into()],
    )?;
    anyhow::ensure!(
        helper_probe.success,
        "staged updater cannot execute; runtime unchanged: {}",
        gents_protocol::failure_text::bounded_text(&helper_probe.stderr)
    );
    let helper_metadata: serde_json::Value = serde_json::from_str(&helper_probe.stdout)?;
    anyhow::ensure!(
        helper_metadata["handoff_version"] == 1,
        "staged updater protocol changed; runtime unchanged"
    );
    let target = if intent.executable_update {
        directory.join(&staged_rel)
    } else {
        old_executable.clone()
    };
    let config = NativeServiceConfig::new(home.clone(), target.clone())?;
    let next_manager = NativeServiceManager::new(config.clone())?;
    let next_definition =
        next_manager.update_definition(&definition, intent.environment.as_ref())?;
    anyhow::ensure!(
        next_manager.definition_executable(&next_definition)? == target,
        "rendered service executable does not match the verified target"
    );
    let target_p2p_transport = match next_manager
        .definition_env_value(&next_definition, "GENTS_P2P_TRANSPORT")?
    {
        crate::native_service::DefinitionEnvValue::External => None,
        crate::native_service::DefinitionEnvValue::Unset => {
            Some(crate::network_settings::resolve_p2p_transport(
                None,
                None,
                intent.network.p2p_transport,
                None,
            ))
        }
        crate::native_service::DefinitionEnvValue::Set(raw) => {
            let env_transport = crate::args::P2pTransportArg::parse_strict(&raw)
                .map_err(|err| anyhow::anyhow!("service environment GENTS_P2P_TRANSPORT: {err}"))?;
            Some(crate::network_settings::resolve_p2p_transport(
                None,
                Some(env_transport),
                intent.network.p2p_transport,
                None,
            ))
        }
    };
    // The asynchronous owner verifies that the installed executable's digest
    // equals the signed live build before registering any updater.
    let plan = Plan {
        version: 1,
        service_config_dir: config.service_config_dir.clone(),
        user_home: config.user_home.clone(),
        id,
        home,
        node_did: init.node_did,
        endpoint: state.graphql,
        prior_build: digest(&old_executable)?,
        intent,
        prior_network,
        prior_definition: definition,
        next_definition,
        enabled,
        p2p_enabled: state.p2p_transport != crate::args::P2pTransportArg::None.as_str(),
        target_p2p_transport,
        prior_peer_id: state.p2p_peer_id,
        accepted_deadline: (chrono::Utc::now() + chrono::Duration::seconds(300)).to_rfc3339(),
    };
    let receipt = Receipt {
        operation_id: id,
        node_did: plan.node_did.clone(),
        phase: admitted,
        message: "Verified candidate staged; runtime unchanged".into(),
        updated_at: chrono::Utc::now().to_rfc3339(),
        directory: directory.clone(),
    };
    write_json(&temp.path().join("plan.json"), &plan)?;
    write_json(&temp.path().join("receipt.json"), &receipt)?;
    fs::rename(temp.keep(), &directory)?;
    File::open(&root)?.sync_all()?;
    Ok((plan, receipt, submission_lock))
}

/// The candidate runs only as a private, digest-verified copy, never from the
/// caller's mutable path; the copy is removed with `temp` on refusal. Only the
/// phase admitted here may initialize the operation's receipt.
pub(super) fn prepare_with_preflight(
    root: &Path,
    candidate: &Path,
    expected: &str,
    home: &Path,
    keychain: bool,
    requires_p2p_transport: bool,
    runner: &impl crate::native_service::CommandRunner,
) -> Result<(tempfile::TempDir, Phase, PathBuf)> {
    let temp = tempfile::Builder::new().prefix("stage-").tempdir_in(root)?;
    private_dir(temp.path())?;
    let executable = stage_executable(candidate, temp.path(), "gents")?;
    anyhow::ensure!(
        digest(&executable)? == expected,
        "artifact changed during staging"
    );
    validate_native_executable(&executable)?;
    let phase =
        super::preflight::probe(runner, &executable, home, keychain, requires_p2p_transport)?;
    let relative = executable
        .strip_prefix(temp.path())
        .context("staged executable lies outside stage directory")?
        .to_path_buf();
    Ok((temp, phase, relative))
}

/// Unpublished staging directories cannot own an operation. An abandoned
/// pre-acceptance operation expires under the same CAS lock as acknowledgement;
/// an accepted operation is never cleared merely because its helper is absent.
pub(super) fn reject_pending(root: &Path) -> Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let Some(id) = entry
            .file_name()
            .to_str()
            .and_then(|s| uuid::Uuid::parse_str(s).ok())
        else {
            continue;
        };
        let directory = entry.path();
        let path = directory.join("receipt.json");
        if !path.is_file() {
            continue;
        }
        let mut receipt: Receipt = read_json(&path)?;
        anyhow::ensure!(receipt.operation_id == id, "operation receipt ID mismatch");
        if matches!(receipt.phase, Phase::Staged | Phase::Registered) {
            let plan: Plan = read_json(&directory.join("plan.json"))?;
            if chrono::Utc::now() >= chrono::DateTime::parse_from_rfc3339(&plan.accepted_deadline)?
            {
                // The CAS can lose to acknowledgement. Re-read the durable
                // state; an accepted winner must continue blocking new work.
                let _ = receipt.transition_sync(
                    Action::Fail,
                    "Acceptance deadline expired before retirement; runtime unchanged",
                );
                receipt = read_json(&path)?;
            }
        }
        anyhow::ensure!(matches!(receipt.phase, Phase::Healthy | Phase::Failed), "update {} already pending; inspect service update-status before submitting another operation", receipt.operation_id);
    }
    Ok(())
}
