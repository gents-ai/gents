use super::*;

#[test]
fn listener_binding_rejects_redirects_other_hosts_and_public_wildcards() {
    let settings = NetworkSettings {
        http_port: Some(9191),
        ..Default::default()
    };
    assert!(execute::endpoint("http://127.0.0.1:9191/api/v0/graphql", &settings).is_ok());
    for raw in [
        "http://localhost:9191/api/v0/graphql",
        "http://127.0.0.1:9191/api/v0/graphql?x=1",
        "http://127.0.0.1:9192/api/v0/graphql",
        "http://192.0.2.7:9191/api/v0/graphql",
        "http://user@127.0.0.1:9191/api/v0/graphql",
        "http://0.0.0.0:9191/api/v0/graphql",
    ] {
        assert!(execute::endpoint(raw, &settings).is_err(), "{raw}");
    }
    let settings = NetworkSettings {
        http_addr: Some("192.0.2.7".parse().unwrap()),
        http_port: Some(9191),
        ..Default::default()
    };
    assert!(execute::endpoint("http://192.0.2.7:9191/api/v0/graphql", &settings).is_ok());
}

#[nuclei::test]
async fn durable_receipts_enforce_acknowledgement_and_backup_order() {
    let dir = tempfile::tempdir().unwrap();
    let mut receipt = Receipt {
        operation_id: uuid::Uuid::new_v4(),
        node_did: "node".into(),
        phase: Phase::Staged,
        message: String::new(),
        updated_at: String::new(),
        directory: dir.path().into(),
    };
    files::write_json(&dir.path().join("receipt.json"), &receipt).unwrap();
    assert!(receipt
        .transition(Action::Retire(true), "unsafe")
        .await
        .is_err());
    receipt
        .transition(Action::Register(true), "registered")
        .await
        .unwrap();
    assert!(receipt
        .transition(Action::Retire(true), "unsafe")
        .await
        .is_err());
    receipt
        .transition(Action::Acknowledge, "accepted")
        .await
        .unwrap();
    receipt
        .transition(Action::Retire(true), "idle")
        .await
        .unwrap();
    assert!(receipt
        .transition(Action::Install(true), "unsafe")
        .await
        .is_err());
    let saved: Receipt = files::read_json(&dir.path().join("receipt.json")).unwrap();
    assert_eq!(saved.phase, Phase::Retired);
}

#[nuclei::test]
async fn stale_acknowledgement_cannot_resurrect_a_failed_operation() {
    let dir = tempfile::tempdir().unwrap();
    let mut receipt = Receipt {
        operation_id: uuid::Uuid::new_v4(),
        node_did: "node".into(),
        phase: Phase::Registered,
        message: String::new(),
        updated_at: String::new(),
        directory: dir.path().into(),
    };
    files::write_json(&dir.path().join("receipt.json"), &receipt).unwrap();
    let mut stale = receipt.clone();
    receipt
        .transition(Action::Fail, "acknowledgement expired")
        .await
        .unwrap();
    assert!(stale
        .transition(Action::Acknowledge, "accepted")
        .await
        .is_err());
    assert_eq!(stale.phase, Phase::Registered);
    let saved: Receipt = files::read_json(&dir.path().join("receipt.json")).unwrap();
    assert_eq!(saved.phase, Phase::Failed);
    assert_eq!(saved.message, "acknowledgement expired");
}

/// A spawn on another thread of this test binary holds a copy of every open
/// descriptor until its child execs (see `files::copy_executable`), and with it
/// the lock this test releases, so the release is observed in a process of its
/// own.
#[test]
fn operation_lock_survives_receipt_replacement_and_excludes_duplicates() {
    const CHILD: &str = "GENTS_UPDATE_OPERATION_LOCK_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "service_update::tests::operation_lock_survives_receipt_replacement_and_excludes_duplicates",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("helper.lock");
    let first = files::lock(&path).unwrap();
    assert!(files::lock(&path).is_err());
    files::write_json(
        &dir.path().join("receipt.json"),
        &serde_json::json!({"phase":"accepted"}),
    )
    .unwrap();
    assert!(files::lock(&path).is_err());
    drop(first);
    assert!(files::lock(&path).is_ok());
}

#[cfg(unix)]
#[test]
fn cold_copy_preserves_key_permissions_and_does_not_follow_symlinks() {
    use std::os::unix::fs::{symlink, PermissionsExt as _};
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(source.join("key"), b"retained key").unwrap();
    std::fs::set_permissions(source.join("key"), std::fs::Permissions::from_mode(0o600)).unwrap();
    symlink("/outside/key", source.join("external")).unwrap();
    let backup = dir.path().join("backup");
    files::copy_tree(&source, &backup).unwrap();
    assert_eq!(std::fs::read(backup.join("key")).unwrap(), b"retained key");
    assert_eq!(
        std::fs::metadata(backup.join("key"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::read_link(backup.join("external")).unwrap(),
        PathBuf::from("/outside/key")
    );
    assert!(std::fs::symlink_metadata(source.join("key"))
        .unwrap()
        .is_file());
}

#[nuclei::test]
async fn broken_acknowledgement_cannot_release_the_updater() {
    let dir = tempfile::tempdir().unwrap();
    let mut receipt = Receipt {
        operation_id: uuid::Uuid::new_v4(),
        node_did: "node".into(),
        phase: Phase::Registered,
        message: "registered".into(),
        updated_at: String::new(),
        directory: dir.path().into(),
    };
    files::write_json(&dir.path().join("receipt.json"), &receipt).unwrap();
    let (mut writer, reader) = nuclei::io::duplex(1024);
    drop(reader);
    assert!(acknowledge(&mut receipt, &mut writer).await.is_err());
    assert_eq!(
        files::read_json::<Receipt>(&dir.path().join("receipt.json"))
            .unwrap()
            .phase,
        Phase::Registered
    );
    let (mut writer, mut reader) = nuclei::io::duplex(4096);
    acknowledge(&mut receipt, &mut writer).await.unwrap();
    drop(writer);
    use nuclei::io::AsyncReadExt as _;
    let mut output = Vec::new();
    reader.read_to_end(&mut output).await.unwrap();
    let returned: Receipt = serde_json::from_slice(&output).unwrap();
    assert_eq!(returned.phase, Phase::Accepted);
    assert_eq!(
        files::read_json::<Receipt>(&dir.path().join("receipt.json"))
            .unwrap()
            .phase,
        Phase::Accepted
    );
}

#[test]
fn candidate_preflight_rejects_scripts_before_execution() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("gents");
    std::fs::write(&script, b"#!/bin/sh\necho fake managed update metadata\n").unwrap();
    assert!(files::validate_native_executable(&script).is_err());
    if cfg!(any(target_os = "macos", target_os = "linux")) {
        assert!(files::validate_native_executable(&std::env::current_exe().unwrap()).is_ok());
    }
}

fn fixture_plan(home: &Path) -> Plan {
    let _ = gents_store::test_support::test_edge();
    let id = uuid::Uuid::new_v4();
    let directory = operation_dir(home, id);
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("gents"), b"fixture").unwrap();
    Plan {
        version: 1,
        id,
        home: home.into(),
        node_did: "fixture-node".into(),
        endpoint: "http://127.0.0.1:9191/api/v0/graphql".into(),
        prior_build: "0".repeat(64),
        intent: Intent {
            digest: files::digest(&directory.join("gents")).unwrap(),
            executable_update: false,
            network: Default::default(),
            environment: None,
            drain_timeout_secs: 1,
        },
        prior_network: Default::default(),
        prior_definition: b"prior".to_vec(),
        next_definition: b"next".to_vec(),
        enabled: false,
        accepted_deadline: (chrono::Utc::now() - chrono::Duration::seconds(1)).to_rfc3339(),
        p2p_enabled: false,
        target_p2p_transport: Some(crate::args::P2pTransportArg::None),
        prior_peer_id: None,
        service_config_dir: home.join("missing-service"),
        user_home: home.into(),
    }
}
fn initialize_fixture_identity(plan: &mut Plan) {
    use gents_store::identity::NodeIdentity as _;
    let key = plan.home.join("fixture.key");
    let identity = gents_store::identity::KeyIdentity::load_or_create(&key, None).unwrap();
    plan.node_did = identity.did().to_owned();
    crate::home_state::write_init_config(
        &plan.home,
        &crate::state::StoredInitConfig {
            home: plan.home.to_string_lossy().into_owned(),
            node_name: "fixture".into(),
            node_did: plan.node_did.clone(),
            key_path: Some(key.to_string_lossy().into_owned()),
            identity_backend: Some("file".into()),
            keychain_label: None,
            secure_enclave_label: None,
            tool_package: None,
            tool_ceiling: crate::args::ToolCeilingArg::Readwrite,
            tool_root: Some(plan.home.to_string_lossy().into_owned()),
            store_encryption: None,
            document_acp: Default::default(),
            client_identity: None,
            registry: None,
        },
    )
    .unwrap();
}

fn fixture_receipt(plan: &Plan, phase: Phase) -> Receipt {
    Receipt {
        operation_id: plan.id,
        node_did: plan.node_did.clone(),
        phase,
        message: String::new(),
        updated_at: String::new(),
        directory: operation_dir(&plan.home, plan.id),
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[nuclei::test]
async fn startup_failure_retains_cold_backup_and_session_outcome_without_resetting_data() {
    let home = tempfile::tempdir().unwrap();
    let home = std::fs::canonicalize(home.path()).unwrap();
    let mut plan = fixture_plan(&home);
    initialize_fixture_identity(&mut plan);
    let directory = operation_dir(&home, plan.id);
    let executable = directory.join("gents");
    plan.prior_definition = if cfg!(target_os = "macos") {
        format!(r#"<?xml version="1.0"?><plist version="1.0"><dict><key>Label</key><string>{}</string><key>ProgramArguments</key><array><string>{}</string><string>server</string><string>--home</string><string>{}</string></array></dict></plist>"#, crate::native_service::SERVICE_LABEL, executable.display(), home.display()).into_bytes()
    } else {
        format!(
            "[Service]\nExecStart=\"{}\" \"server\" \"--home\" \"{}\"\n",
            executable.display(),
            home.display()
        )
        .into_bytes()
    };
    plan.next_definition = plan.prior_definition.clone();

    std::fs::create_dir_all(directory.join("backup/data")).unwrap();
    std::fs::write(directory.join("backup/data/retained"), b"cold store").unwrap();
    std::fs::create_dir(home.join("data")).unwrap();
    std::fs::write(home.join("data/retained"), b"live store").unwrap();
    files::write_json(&directory.join("plan.json"), &plan).unwrap();
    files::write_json(
        &directory.join("receipt.json"),
        &fixture_receipt(&plan, Phase::Installed),
    )
    .unwrap();
    run(home.clone(), plan.id).await.unwrap();
    let outcome: Receipt = files::read_json(&directory.join("receipt.json")).unwrap();
    assert_eq!(outcome.phase, Phase::Failed);
    assert!(outcome.message.contains("No data reset"));
    assert!(!outcome.message.contains("initialized home missing"));
    assert!(
        outcome
            .message
            .contains("reading installed service definition before startup"),
        "{}",
        outcome.message
    );
    assert!(directory.join("startup-attempted.json").is_file());
    assert_eq!(
        std::fs::read(home.join("data/retained")).unwrap(),
        b"live store"
    );
    assert_eq!(
        std::fs::read(directory.join("backup/data/retained")).unwrap(),
        b"cold store"
    );
    run(home, plan.id).await.unwrap();
    assert_eq!(
        files::read_json::<Receipt>(&directory.join("receipt.json"))
            .unwrap()
            .updated_at,
        outcome.updated_at
    );
}

#[nuclei::test]
async fn missing_acknowledgement_expires_without_retirement_or_store_access() {
    let home = tempfile::tempdir().unwrap();
    let home = std::fs::canonicalize(home.path()).unwrap();
    let plan = fixture_plan(&home);
    let directory = operation_dir(&home, plan.id);
    files::write_json(&directory.join("plan.json"), &plan).unwrap();
    files::write_json(
        &directory.join("receipt.json"),
        &fixture_receipt(&plan, Phase::Registered),
    )
    .unwrap();
    run(home.clone(), plan.id).await.unwrap();
    assert_eq!(
        files::read_json::<Receipt>(&directory.join("receipt.json"))
            .unwrap()
            .phase,
        Phase::Failed
    );
    assert!(!home.join("data").exists());
    assert!(!directory.join("backup").exists());
}

#[nuclei::test]
async fn helper_recovery_cannot_extend_a_busy_or_unhealthy_operation_forever() {
    let dir = tempfile::tempdir().unwrap();
    let first = execute::deadline(dir.path(), "drain", 1).await.unwrap();
    assert_eq!(
        first,
        execute::deadline(dir.path(), "drain", 3600).await.unwrap()
    );
    let expired = chrono::Utc::now() - chrono::Duration::seconds(1);
    files::write_json(
        &dir.path().join("health-deadline.json"),
        &expired.to_rfc3339(),
    )
    .unwrap();
    assert!(execute::deadline(dir.path(), "health", 120).await.unwrap() < chrono::Utc::now());
}

#[nuclei::test]
async fn replacement_cannot_back_up_or_install_over_a_claimed_store() {
    let home = tempfile::tempdir().unwrap();
    let home = std::fs::canonicalize(home.path()).unwrap();
    let mut plan = fixture_plan(&home);
    initialize_fixture_identity(&mut plan);
    let directory = operation_dir(&home, plan.id);
    std::fs::create_dir(home.join("data")).unwrap();
    let _store = gents_store::local::home::lock_home_store(&home).unwrap();
    files::write_json(&directory.join("plan.json"), &plan).unwrap();
    files::write_json(
        &directory.join("receipt.json"),
        &fixture_receipt(&plan, Phase::Released),
    )
    .unwrap();
    run(home, plan.id).await.unwrap();
    let outcome: Receipt = files::read_json(&directory.join("receipt.json")).unwrap();
    assert_eq!(outcome.phase, Phase::Failed);
    assert!(
        outcome.message.contains("already using"),
        "{}",
        outcome.message
    );
    assert!(
        outcome
            .message
            .contains(&format!("process {}", std::process::id())),
        "{}",
        outcome.message
    );
    assert!(!outcome.message.contains("initialized home missing"));
    assert!(!directory.join("backup").exists());
    assert!(!plan.service_config_dir.exists());
}

#[cfg(unix)]
#[test]
fn cold_backup_copies_the_claimed_store_even_when_its_directory_is_a_symlink() {
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    std::fs::write(data.path().join("retained"), b"actual store bytes").unwrap();
    std::os::unix::fs::symlink(data.path(), home.path().join("data")).unwrap();
    let plan = fixture_plan(home.path());
    let directory = operation_dir(home.path(), plan.id);
    let _store = gents_store::local::home::lock_home_store(home.path()).unwrap();
    files::cold_backup(&plan, &directory).unwrap();
    assert!(std::fs::symlink_metadata(directory.join("backup/data"))
        .unwrap()
        .is_dir());
    assert_eq!(
        std::fs::read(directory.join("backup/data/retained")).unwrap(),
        b"actual store bytes"
    );
    assert_eq!(
        std::fs::read(data.path().join("retained")).unwrap(),
        b"actual store bytes"
    );
}

#[cfg(unix)]
#[test]
fn cold_backup_keeps_device_voter_seed_private_for_same_device_restore() {
    use std::os::unix::fs::PermissionsExt as _;

    let home = tempfile::tempdir().unwrap();
    let relative = std::path::Path::new("data/vera/node/mldsa65-voters/voter.seed");
    let seed = home.path().join(relative);
    std::fs::create_dir_all(seed.parent().unwrap()).unwrap();
    std::fs::write(&seed, [0x42; 32]).unwrap();
    std::fs::set_permissions(&seed, std::fs::Permissions::from_mode(0o600)).unwrap();
    let plan = fixture_plan(home.path());
    let directory = operation_dir(home.path(), plan.id);
    let _store = gents_store::local::home::lock_home_store(home.path()).unwrap();
    files::cold_backup(&plan, &directory).unwrap();

    let snapshot = directory.join("backup");
    assert_eq!(
        std::fs::metadata(&snapshot).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let retained = snapshot.join(relative);
    assert_eq!(
        std::fs::metadata(&retained).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(std::fs::read(retained).unwrap(), [0x42; 32]);
    assert_eq!(std::fs::read(seed).unwrap(), [0x42; 32]);
}

#[cfg(unix)]
#[test]
fn cold_backup_omits_transient_plugin_workers_without_touching_other_state() {
    use std::os::unix::fs::symlink;

    let home = tempfile::tempdir().unwrap();
    let data = home.path().join("data");
    let services = home.path().join("plugin-services");
    let worker = services.join("run-worker");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("retained"), b"store").unwrap();
    std::fs::create_dir_all(worker.join("profile")).unwrap();
    symlink("missing-target", worker.join("profile/SingletonLock")).unwrap();
    std::fs::create_dir_all(services.join("persistent/run-nested")).unwrap();
    std::fs::write(services.join("persistent/run-nested/state"), b"keep").unwrap();
    std::fs::write(services.join("run-file"), b"keep file").unwrap();
    let plan = fixture_plan(home.path());
    let directory = operation_dir(home.path(), plan.id);
    let _store = gents_store::local::home::lock_home_store(home.path()).unwrap();
    files::cold_backup(&plan, &directory).unwrap();
    let backup = directory.join("backup");
    assert_eq!(
        std::fs::read(backup.join("data/retained")).unwrap(),
        b"store"
    );
    assert!(!backup.join("plugin-services/run-worker").exists());
    assert_eq!(
        std::fs::read(backup.join("plugin-services/persistent/run-nested/state")).unwrap(),
        b"keep"
    );
    assert_eq!(
        std::fs::read(backup.join("plugin-services/run-file")).unwrap(),
        b"keep file"
    );
    assert!(std::fs::symlink_metadata(worker.join("profile/SingletonLock")).is_ok());
    let restored = home.path().join("restored");
    files::copy_tree(&backup.join("plugin-services"), &restored).unwrap();
    assert_eq!(
        std::fs::read(restored.join("persistent/run-nested/state")).unwrap(),
        b"keep"
    );
    assert!(!restored.join("run-worker").exists());
}

#[cfg(unix)]
#[test]
fn cold_backup_omits_ephemeral_artifact_directories_without_touching_persistent_state() {
    let home = tempfile::tempdir().unwrap();
    let data = home.path().join("data");
    let pack_installs = home.path().join("pack-installs/core");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("retained"), b"store").unwrap();
    std::fs::create_dir_all(&pack_installs).unwrap();
    std::fs::write(pack_installs.join("pack.json"), b"{}").unwrap();
    for excluded in gents_store::local::home::COLD_BACKUP_EXCLUDED_ENTRIES {
        let dir = home.path().join(excluded);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("artifact.bin"), b"ephemeral").unwrap();
    }

    let inventory = files::backup_inventory(home.path()).unwrap();
    for excluded in gents_store::local::home::COLD_BACKUP_EXCLUDED_ENTRIES {
        assert!(
            !inventory.contains(&home.path().join(excluded)),
            "backup_inventory must exclude {excluded}"
        );
    }
    assert!(inventory.contains(&data));
    assert!(inventory.contains(&home.path().join("pack-installs")));

    let plan = fixture_plan(home.path());
    let directory = operation_dir(home.path(), plan.id);
    let _store = gents_store::local::home::lock_home_store(home.path()).unwrap();
    files::cold_backup(&plan, &directory).unwrap();
    let backup = directory.join("backup");
    assert_eq!(
        std::fs::read(backup.join("data/retained")).unwrap(),
        b"store"
    );
    assert_eq!(
        std::fs::read(backup.join("pack-installs/core/pack.json")).unwrap(),
        b"{}"
    );
    for excluded in gents_store::local::home::COLD_BACKUP_EXCLUDED_ENTRIES {
        assert!(
            !backup.join(excluded).exists(),
            "cold backup must omit {excluded}"
        );
        assert!(
            home.path().join(excluded).join("artifact.bin").is_file(),
            "live {excluded} must remain untouched"
        );
    }
}

#[nuclei::test]
async fn same_build_reconfiguration_transitions_from_released_to_installed_without_backup() {
    let dir = tempfile::tempdir().unwrap();
    let mut receipt = Receipt {
        operation_id: uuid::Uuid::new_v4(),
        node_did: "node".into(),
        phase: Phase::Released,
        message: String::new(),
        updated_at: String::new(),
        directory: dir.path().into(),
    };
    files::write_json(&dir.path().join("receipt.json"), &receipt).unwrap();
    assert!(
        receipt
            .transition(Action::Install(true), "binary install without backup")
            .await
            .is_err(),
        "binary install must still require a cold backup"
    );
    receipt
        .transition(
            Action::InstallSameBuild(true),
            "same-build settings installed",
        )
        .await
        .unwrap();
    assert_eq!(receipt.phase, Phase::Installed);
}

#[test]
fn prune_finished_updates_removes_old_terminal_dirs_while_preserving_in_use_and_active() {
    let root = tempfile::tempdir().unwrap();
    let now = chrono::Utc::now();
    let make_op = |phase: Phase, age_secs: i64| -> PathBuf {
        let id = uuid::Uuid::new_v4();
        let dir = root.path().join(id.to_string());
        std::fs::create_dir_all(dir.join("backup")).unwrap();
        let stamp = (now - chrono::Duration::seconds(age_secs)).to_rfc3339();
        let receipt = Receipt {
            operation_id: id,
            node_did: "node".into(),
            phase,
            message: String::new(),
            updated_at: stamp,
            directory: dir.clone(),
        };
        files::write_json(&dir.join("receipt.json"), &receipt).unwrap();
        std::fs::write(dir.join("plan.json"), b"{\"version\":1}").unwrap();
        std::fs::write(dir.join("gents"), b"bin").unwrap();
        let mtime =
            std::time::SystemTime::now() - std::time::Duration::from_secs(age_secs.max(0) as u64);
        let times = std::fs::FileTimes::new().set_modified(mtime);
        std::fs::File::open(&dir).unwrap().set_times(times).unwrap();
        dir
    };
    let oldest_in_use = make_op(Phase::Healthy, 500);
    let old_failed = make_op(Phase::Failed, 400);
    let old_healthy = make_op(Phase::Healthy, 300);
    // Pre-acceptance Registered past grace -> abandonedUnlocked -> marked Failed & pruned.
    let abandoned_pre_acceptance = make_op(Phase::Registered, 3 * 24 * 3600);
    std::fs::write(abandoned_pre_acceptance.join("helper-ready.json"), b"{}").unwrap();
    // Resumable post-acceptance Released even if old -> stays Active -> NEVER pruned!
    let resumable_released = make_op(Phase::Released, 3 * 24 * 3600);
    let active = make_op(Phase::Installed, 200);
    let recent_a = make_op(Phase::Healthy, 100);
    let recent_b = make_op(Phase::Healthy, 50);

    // Fail closed when installed_program is None OR NotFound: nothing is pruned.
    assert_eq!(
        prune_finished_updates(root.path(), Some(&recent_b), None).unwrap(),
        0
    );
    assert_eq!(
        prune_finished_updates(
            root.path(),
            Some(&recent_b),
            Some(&root.path().join("does-not-exist"))
        )
        .unwrap(),
        0
    );
    assert!(old_failed.join("backup").is_dir());

    let pruned = prune_finished_updates(
        root.path(),
        Some(&recent_b),
        Some(&oldest_in_use.join("gents")),
    )
    .unwrap();
    assert_eq!(pruned, 3);
    assert!(
        oldest_in_use.join("backup").is_dir() && oldest_in_use.join("gents").is_file(),
        "in_use update dir payloads must be kept"
    );
    assert!(
        active.join("backup").is_dir() && active.join("gents").is_file(),
        "active unfinished update dir must be kept"
    );
    assert!(
        resumable_released.join("backup").is_dir() && resumable_released.join("gents").is_file(),
        "resumable post-acceptance update dir must NEVER be pruned"
    );
    assert!(
        recent_a.join("backup").is_dir(),
        "newest finished dirs within limit kept"
    );
    assert!(
        recent_b.join("backup").is_dir(),
        "current update dir must be kept"
    );
    for dir in [&old_failed, &old_healthy, &abandoned_pre_acceptance] {
        assert!(
            !dir.join("backup").exists(),
            "heavy backup payload must be pruned"
        );
        assert!(
            !dir.join("gents").exists(),
            "staged binary payload must be pruned"
        );
        assert!(
            dir.join("receipt.json").is_file() && dir.join("plan.json").is_file(),
            "plan.json and receipt.json must survive pruning for CLI idempotency"
        );
    }
    assert!(
        !abandoned_pre_acceptance.join("helper-ready.json").exists(),
        "helper-ready.json must be removed on pruned pre-acceptance op"
    );
    assert_eq!(
        files::read_json::<Receipt>(&abandoned_pre_acceptance.join("receipt.json"))
            .unwrap()
            .phase,
        Phase::Failed,
        "pruned expired pre-acceptance op must be transitioned to Failed under receipt.lock"
    );

    // Consecutive sweeps must be idempotent and never wipe recent_a / recent_b
    // even though pruning updated directory mtimes on pruned dirs.
    assert_eq!(
        prune_finished_updates(root.path(), None, Some(&oldest_in_use.join("gents"))).unwrap(),
        0
    );
    assert!(recent_a.join("backup").is_dir());
    assert!(recent_b.join("backup").is_dir());
}

#[test]
fn unavailable_peer_status_cannot_report_a_healthy_isolated_node() {
    assert!(!execute::peers_reconnected(
        &[],
        Err(anyhow::anyhow!("peer API unavailable"))
    ));
    assert!(execute::peers_reconnected(&[], Ok(Vec::new())));
    assert!(!execute::peers_reconnected(
        &["expected".into()],
        Ok(Vec::new())
    ));
    assert!(execute::peers_reconnected(
        &["expected".into()],
        Ok(vec!["expected".into()])
    ));
}

#[nuclei::test]
async fn acceptance_requires_the_registered_helper_to_acknowledge_startup() {
    let home = tempfile::tempdir().unwrap();
    let plan = fixture_plan(home.path());
    assert!(wait_for_helper(&plan, Duration::from_millis(1))
        .await
        .is_err());
    let directory = operation_dir(home.path(), plan.id);
    files::write_json(
        &directory.join("helper-ready.json"),
        &HelperReady {
            operation_id: uuid::Uuid::new_v4(),
            pid: 1,
        },
    )
    .unwrap();
    assert!(wait_for_helper(&plan, Duration::from_secs(1))
        .await
        .is_err());
    files::write_json(
        &directory.join("helper-ready.json"),
        &HelperReady {
            operation_id: plan.id,
            pid: 1,
        },
    )
    .unwrap();
    wait_for_helper(&plan, Duration::from_secs(1))
        .await
        .unwrap();
    assert!(!home.path().join("data").exists());
}

#[test]
fn abandoned_unpublished_staging_does_not_block_updates() {
    let root = tempfile::tempdir().unwrap();
    let orphan = root.path().join("stage-unpublished");
    std::fs::create_dir(&orphan).unwrap();
    std::fs::write(orphan.join("receipt.json"), "invalid partial JSON").unwrap();
    stage::reject_pending(root.path()).unwrap();
}

#[test]
fn abandoned_pre_acceptance_expires_but_accepted_operations_remain_owned() {
    let home = tempfile::tempdir().unwrap();
    let plan = fixture_plan(home.path());
    let directory = operation_dir(home.path(), plan.id);
    files::write_json(&directory.join("plan.json"), &plan).unwrap();
    files::write_json(
        &directory.join("receipt.json"),
        &fixture_receipt(&plan, Phase::Registered),
    )
    .unwrap();
    let root = directory.parent().unwrap();
    stage::reject_pending(root).unwrap();
    assert_eq!(
        files::read_json::<Receipt>(&directory.join("receipt.json"))
            .unwrap()
            .phase,
        Phase::Failed
    );
    files::write_json(
        &directory.join("receipt.json"),
        &fixture_receipt(&plan, Phase::Accepted),
    )
    .unwrap();
    assert!(stage::reject_pending(root).is_err());
    assert_eq!(
        files::read_json::<Receipt>(&directory.join("receipt.json"))
            .unwrap()
            .phase,
        Phase::Accepted
    );
}

#[nuclei::test]
async fn recovery_refuses_any_candidate_start_attempt_even_without_readiness() {
    let home = tempfile::tempdir().unwrap();
    let plan = fixture_plan(home.path());
    let directory = operation_dir(home.path(), plan.id);
    files::write_json(&directory.join("startup-attempted.json"), &true).unwrap();
    let mut reservation = Some(
        gents_store::local::home::reserve_runtime_startup(home.path())
            .await
            .unwrap(),
    );
    assert!(
        !recovery::restore_unstarted(&plan, Phase::Installed, &mut reservation)
            .await
            .unwrap()
    );
    assert!(reservation.is_some());
    assert!(!plan.service_config_dir.exists());
}

#[nuclei::test]
async fn file_notifications_observe_atomic_receipt_replacement() {
    let root = tempfile::tempdir().unwrap();
    let mut changes = files::Changes::watch(root.path()).await.unwrap();
    files::write_json(&root.path().join("receipt.json"), &true).unwrap();
    nuclei::time::timeout(Duration::from_secs(2), changes.changed())
        .await
        .unwrap()
        .unwrap();
}

#[nuclei::test]
async fn exposed_candidate_is_a_rollback_fence_even_without_a_startup_marker() {
    let home = tempfile::tempdir().unwrap();
    let mut plan = fixture_plan(home.path());
    plan.intent.executable_update = true;
    let directory = operation_dir(home.path(), plan.id);
    files::write_json(&directory.join("candidate-exposed.json"), &true).unwrap();
    let mut reservation = Some(
        gents_store::local::home::reserve_runtime_startup(home.path())
            .await
            .unwrap(),
    );
    assert!(
        !recovery::restore_unstarted(&plan, Phase::BackedUp, &mut reservation)
            .await
            .unwrap()
    );
    assert!(reservation.is_some());
    assert!(!plan.service_config_dir.exists());
}

#[nuclei::test]
async fn health_resume_gets_one_durable_bounded_grace_not_an_unbounded_extension() {
    let directory = tempfile::tempdir().unwrap();
    let expired = (chrono::Utc::now() - chrono::Duration::seconds(1)).to_rfc3339();
    files::write_json(&directory.path().join("health-deadline.json"), &expired).unwrap();
    assert!(
        execute::health_deadline(directory.path(), false)
            .await
            .unwrap()
            < chrono::Utc::now()
    );
    let first = execute::health_deadline(directory.path(), true)
        .await
        .unwrap();
    assert!(first > chrono::Utc::now());
    assert_eq!(
        first,
        execute::health_deadline(directory.path(), true)
            .await
            .unwrap()
    );
    files::write_json(
        &directory.path().join("health-resume-deadline.json"),
        &expired,
    )
    .unwrap();
    assert!(
        execute::health_deadline(directory.path(), true)
            .await
            .unwrap()
            < chrono::Utc::now()
    );
}

#[test]
fn legacy_runtime_cannot_begin_an_unfenced_managed_handoff() {
    let mut capabilities = gents_protocol::serve_lifecycle::control::current_capabilities();
    execute::require_startup_fence(&capabilities).unwrap();
    capabilities.remove(gents_protocol::serve_lifecycle::control::NATIVE_STARTUP_FENCE_CAPABILITY);
    let error = execute::require_startup_fence(&capabilities).unwrap_err();
    assert!(error.to_string().contains("external administration"));
    capabilities.insert(
        gents_protocol::serve_lifecycle::control::NATIVE_STARTUP_FENCE_CAPABILITY.into(),
        2,
    );
    assert!(execute::require_startup_fence(&capabilities).is_err());
}

fn write_receipt(directory: &Path, phase: Phase) -> Receipt {
    let receipt = Receipt {
        operation_id: uuid::Uuid::new_v4(),
        node_did: "node".into(),
        phase,
        message: String::new(),
        updated_at: String::new(),
        directory: directory.into(),
    };
    files::write_json(&directory.join("receipt.json"), &receipt).unwrap();
    receipt
}

#[test]
fn helper_registration_matches_lean() {
    gents_lean_vocab::families::runtime_reconcile_update_handoff_helper_registration::replay(|i| {
        let dir = tempfile::tempdir().unwrap();
        write_receipt(dir.path(), i.phase);
        let _running =
            (!i.lock_taken).then(|| files::lock(&dir.path().join("helper.lock")).unwrap());
        let mut registered = false;
        let decision = register_unless_helper_runs(dir.path(), i.caller, || {
            registered = true;
            Ok(())
        })
        .unwrap();
        assert_eq!(
            registered,
            decision == HelperRegistration::Register,
            "{i:?}"
        );
        decision
    });
    gents_lean_vocab::families::runtime_reconcile_update_handoff_status_takes_lock::replay(|i| {
        status_takes_lock(i.phase)
    });
}

#[test]
fn an_unopenable_helper_lock_is_an_error_not_a_running_helper() {
    let dir = tempfile::tempdir().unwrap();
    let mut registered = false;
    let result =
        register_unless_helper_runs(&dir.path().join("missing"), Registrant::Status, || {
            registered = true;
            Ok(())
        });
    assert!(
        matches!(result, Err(HelperRegistrationError::Lock(_))),
        "{result:?}"
    );
    assert!(!registered);
}

#[cfg(target_os = "macos")]
fn write_runtime_app_fixture(app_dir: &Path, bundle_exec: &str, binary_name: &str) -> PathBuf {
    let contents = app_dir.join("Contents");
    let macos = contents.join("MacOS");
    std::fs::create_dir_all(&macos).unwrap();
    let info = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key>
    <string>{bundle_exec}</string>
    <key>CFBundleIdentifier</key>
    <string>com.example.runtime</string>
</dict>
</plist>
"#
    );
    std::fs::write(contents.join("Info.plist"), info).unwrap();
    std::fs::write(contents.join("embedded.provisionprofile"), b"profile-bytes").unwrap();
    let exec = macos.join(binary_name);
    std::fs::write(&exec, b"fixture-binary").unwrap();
    exec
}

#[cfg(target_os = "macos")]
#[test]
fn staging_preserves_enclosing_macos_runtime_app_bundle_and_resolves_symlink() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().unwrap();
    let source_app = dir.path().join("GentsRuntime.app");
    let inner_exec = write_runtime_app_fixture(&source_app, "gents", "gents");
    // Include an internal relative symlink and a read-only directory to verify
    // both survive staging cleanly and remain removable afterwards.
    let resources = source_app.join("Contents/Resources/v1");
    std::fs::create_dir_all(&resources).unwrap();
    std::fs::write(resources.join("data.txt"), b"ok").unwrap();
    std::os::unix::fs::symlink("v1/data.txt", source_app.join("Contents/Resources/current"))
        .unwrap();
    std::fs::set_permissions(&resources, std::fs::Permissions::from_mode(0o555)).unwrap();
    let symlink = dir.path().join("gents");
    std::os::unix::fs::symlink("GentsRuntime.app/Contents/MacOS/gents", &symlink).unwrap();

    let stage_dir = dir.path().join("stage");
    std::fs::create_dir(&stage_dir).unwrap();
    let staged = files::stage_executable(&symlink, &stage_dir, "gents").unwrap();
    // Restore write bit on source fixture before tempdir drop.
    std::fs::set_permissions(&resources, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(staged, stage_dir.join("gents.app/Contents/MacOS/gents"));
    assert_eq!(
        files::staged_executable_path(&stage_dir, "gents").unwrap(),
        staged
    );
    assert_eq!(
        std::fs::read(stage_dir.join("gents.app/Contents/embedded.provisionprofile")).unwrap(),
        b"profile-bytes"
    );
    assert_eq!(
        std::fs::read(stage_dir.join("gents.app/Contents/Resources/current")).unwrap(),
        b"ok"
    );
    assert_eq!(
        files::digest(&staged).unwrap(),
        files::digest(&inner_exec).unwrap()
    );
}

#[cfg(target_os = "macos")]
#[test]
fn staging_does_not_copy_desktop_app_for_sidecar_binary() {
    let dir = tempfile::tempdir().unwrap();
    let desktop_app = dir.path().join("Gents.app");
    let sidecar = write_runtime_app_fixture(&desktop_app, "gents-desktop-tauri", "gents");
    let stage_dir = dir.path().join("stage");
    std::fs::create_dir(&stage_dir).unwrap();

    let staged = files::stage_executable(&sidecar, &stage_dir, "gents").unwrap();
    assert_eq!(staged, stage_dir.join("gents"));
    assert!(!stage_dir.join("gents.app").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn staging_rejects_app_bundle_with_escaping_symlinks_and_leaves_no_residue() {
    let dir = tempfile::tempdir().unwrap();
    let outside = dir.path().join("secret");
    std::fs::write(&outside, b"outside").unwrap();
    for (name, target, expected) in [
        (
            "abs",
            outside.to_string_lossy().into_owned(),
            "escapes bundle root",
        ),
        (
            "rel",
            "../../../../secret".to_owned(),
            "escapes bundle root",
        ),
        ("dangling", "../../missing".to_owned(), "resolving symlink"),
    ] {
        let source_app = dir.path().join(format!("Evil-{name}.app"));
        let inner_exec = write_runtime_app_fixture(&source_app, "gents", "gents");
        std::os::unix::fs::symlink(&target, source_app.join("Contents/escape")).unwrap();

        let stage_dir = dir.path().join(format!("stage-{name}"));
        std::fs::create_dir(&stage_dir).unwrap();
        let error = files::stage_executable(&inner_exec, &stage_dir, "gents").unwrap_err();
        assert!(error.to_string().contains(expected), "{name}: {error:#}");
        assert!(
            !stage_dir.join("gents.app").exists(),
            "{name}: failed staging must not leave gents.app behind"
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn staged_executable_path_fails_closed_on_corrupt_bundle() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("gents.app/Contents/MacOS")).unwrap();
    assert!(files::staged_executable_path(dir.path(), "gents").is_err());
}

#[cfg(target_os = "macos")]
#[test]
fn staged_signed_macos_app_bundle_passes_codesign_verify() {
    let dir = tempfile::tempdir().unwrap();
    let source_app = dir.path().join("GentsRuntime.app");
    let contents = source_app.join("Contents");
    let macos = contents.join("MacOS");
    std::fs::create_dir_all(&macos).unwrap();
    std::fs::write(
        contents.join("Info.plist"),
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key>
    <string>gents</string>
    <key>CFBundleIdentifier</key>
    <string>com.example.gents.runtime.test</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
</dict>
</plist>
"#,
    )
    .unwrap();
    let inner_exec = macos.join("gents");
    files::copy_executable(&std::env::current_exe().unwrap(), &inner_exec).unwrap();

    let sign = std::process::Command::new("codesign")
        .args(["--force", "--sign", "-", "--options", "runtime"])
        .arg(&source_app)
        .output()
        .unwrap();
    assert!(
        sign.status.success(),
        "codesign failed: {}",
        String::from_utf8_lossy(&sign.stderr)
    );

    let stage_dir = dir.path().join("stage");
    std::fs::create_dir(&stage_dir).unwrap();
    let staged = files::stage_executable(&inner_exec, &stage_dir, "gents").unwrap();
    let verify = std::process::Command::new("codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(stage_dir.join("gents.app"))
        .output()
        .unwrap();
    assert!(
        verify.status.success(),
        "staged codesign verify failed: {}",
        String::from_utf8_lossy(&verify.stderr)
    );
    assert_eq!(
        files::digest(&staged).unwrap(),
        files::digest(&inner_exec).unwrap()
    );
}

#[cfg(target_os = "macos")]
#[test]
fn repair_backup_preserves_app_bundle_and_retains_in_use_bundle_during_prune() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("service-updates");
    std::fs::create_dir(&root).unwrap();
    let source_app = dir.path().join("GentsRuntime.app");
    let inner_exec = write_runtime_app_fixture(&source_app, "gents", "gents");

    let oldest = root.join("repair-0");
    std::fs::create_dir(&oldest).unwrap();
    let saved = repair_backups::save_program(&root, &oldest, &inner_exec).unwrap();
    assert_eq!(saved, oldest.join("prior-gents.app/Contents/MacOS/gents"));
    assert!(oldest
        .join("prior-gents.app/Contents/embedded.provisionprofile")
        .is_file());

    // Create KEPT + 1 newer repair backups so non-in-use older backups are
    // pruned while `oldest` is retained via `in_use`.
    let mut latest = oldest.clone();
    for idx in 1..=(repair_backups::KEPT + 1) {
        let next = root.join(format!("repair-{idx}"));
        std::fs::create_dir(&next).unwrap();
        latest = next;
    }
    repair_backups::prune(&root, &latest, &saved).unwrap();
    assert!(
        oldest.is_dir(),
        "in-use .app repair backup must be retained"
    );
    let remaining = std::fs::read_dir(&root).unwrap().count();
    assert_eq!(
        remaining,
        repair_backups::KEPT + 1,
        "prune must drop excess non-in-use backups while retaining KEPT newest plus in-use"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn stage_repair_executable_preserves_and_heals_enclosing_macos_app_bundle() {
    let dir = tempfile::tempdir().unwrap();
    let source_app = dir.path().join("GentsRuntime.app");
    let inner_exec = write_runtime_app_fixture(&source_app, "gents", "gents");
    files::copy_executable(&std::env::current_exe().unwrap(), &inner_exec).unwrap();
    let symlink = dir.path().join("gents");
    std::os::unix::fs::symlink("GentsRuntime.app/Contents/MacOS/gents", &symlink).unwrap();

    let desktop_root = dir.path().join("desktop");
    let first = stage_repair_executable(&symlink, &desktop_root).unwrap();
    assert!(
        first.ends_with("gents.app/Contents/MacOS/gents"),
        "expected staged .app executable, got {}",
        first.display()
    );
    let plist_path = first.parent().unwrap().parent().unwrap().join("Info.plist");
    assert!(first
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("embedded.provisionprofile")
        .is_file());
    assert_eq!(
        files::digest(&first).unwrap(),
        files::digest(&inner_exec).unwrap()
    );
    // Idempotent second call hits the verified fast path.
    let second = stage_repair_executable(&symlink, &desktop_root).unwrap();
    assert_eq!(second, first);

    // Corrupting the cached bundle (removing Info.plist) forces re-staging instead of cache reuse.
    std::fs::remove_file(&plist_path).unwrap();
    let healed = stage_repair_executable(&symlink, &desktop_root).unwrap();
    assert_eq!(healed, first);
    assert!(plist_path.is_file());
}

#[test]
fn verify_p2p_transition_handles_all_four_transport_transitions() {
    use crate::args::P2pTransportArg;
    use crate::state::StoredRuntimeState;

    let state = |transport: &str, peer_id: Option<&str>| StoredRuntimeState {
        home: "/tmp/home".into(),
        graphql: "http://127.0.0.1:9191/api/v0/graphql".into(),
        node_name: "node".into(),
        node_did: "did:key:node".into(),
        default_agent_did: "did:key:agent".into(),
        p2p_transport: transport.into(),
        p2p_peer_id: peer_id.map(ToOwned::to_owned),
        p2p_listen_addresses: Vec::new(),
        p2p_admission: None,
        p2p_hub_count: 0,
    };

    execute::verify_p2p_transition(
        true,
        Some("peer-1"),
        Some(P2pTransportArg::Pinc),
        &state("pinc", Some("peer-1")),
    )
    .unwrap();
    assert!(execute::verify_p2p_transition(
        true,
        Some("peer-1"),
        Some(P2pTransportArg::Pinc),
        &state("pinc", Some("peer-2")),
    )
    .is_err());
    assert!(execute::verify_p2p_transition(
        true,
        None,
        Some(P2pTransportArg::Pinc),
        &state("pinc", None),
    )
    .is_err());

    execute::verify_p2p_transition(
        true,
        Some("peer-1"),
        Some(P2pTransportArg::None),
        &state("none", None),
    )
    .unwrap();
    assert!(execute::verify_p2p_transition(
        true,
        Some("peer-1"),
        Some(P2pTransportArg::None),
        &state("none", Some("peer-1")),
    )
    .is_err());

    execute::verify_p2p_transition(
        false,
        None,
        Some(P2pTransportArg::Pinc),
        &state("pinc", Some("peer-1")),
    )
    .unwrap();
    assert!(execute::verify_p2p_transition(
        false,
        None,
        Some(P2pTransportArg::Pinc),
        &state("pinc", None),
    )
    .is_err());

    execute::verify_p2p_transition(
        false,
        None,
        Some(P2pTransportArg::None),
        &state("none", None),
    )
    .unwrap();
    assert!(execute::verify_p2p_transition(
        false,
        None,
        Some(P2pTransportArg::None),
        &state("pinc", Some("peer-1")),
    )
    .is_err());

    execute::verify_p2p_transition(true, Some("peer-1"), None, &state("none", None)).unwrap();
    execute::verify_p2p_transition(true, Some("peer-1"), None, &state("pinc", Some("peer-1")))
        .unwrap();
    assert!(execute::verify_p2p_transition(
        true,
        Some("peer-1"),
        None,
        &state("pinc", Some("peer-2"))
    )
    .is_err());
}

#[test]
fn service_definition_env_overrides_network_settings_for_target_transport() {
    use crate::args::P2pTransportArg;
    use crate::native_service::{
        DefinitionEnvValue, NativeServiceConfig, NativeServiceManager, NativeServicePlatform,
        ProcessCommandRunner,
    };
    use std::collections::BTreeMap;

    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let mut config = NativeServiceConfig::new(home.clone(), temp.path().join("gents")).unwrap();
    config.service_config_dir = temp.path().join("svc");
    config.user_home = temp.path().to_path_buf();

    let mac_manager = NativeServiceManager::with_runner(
        config.clone(),
        NativeServicePlatform::Macos,
        ProcessCommandRunner,
    );
    let mac_base = crate::native_service::render(NativeServicePlatform::Macos, &config).unwrap();
    let mac_env = BTreeMap::from([("GENTS_P2P_TRANSPORT".to_owned(), "pinc".to_owned())]);
    let mac_updated = mac_manager
        .update_definition(mac_base.as_bytes(), Some(&mac_env))
        .unwrap();
    let env_val = mac_manager
        .definition_env_value(&mac_updated, "GENTS_P2P_TRANSPORT")
        .unwrap();
    assert_eq!(env_val, DefinitionEnvValue::Set("pinc".to_owned()));
    let DefinitionEnvValue::Set(raw) = env_val else {
        unreachable!();
    };
    let env_transport = P2pTransportArg::parse_strict(&raw).unwrap();
    assert_eq!(
        crate::network_settings::resolve_p2p_transport(
            None,
            Some(env_transport),
            Some(P2pTransportArg::None),
            None,
        ),
        P2pTransportArg::Pinc
    );

    let linux_manager = NativeServiceManager::with_runner(
        config.clone(),
        NativeServicePlatform::Linux,
        ProcessCommandRunner,
    );
    let linux_base = crate::native_service::render(NativeServicePlatform::Linux, &config).unwrap();
    let linux_env = BTreeMap::from([("GENTS_P2P_TRANSPORT".to_owned(), "none".to_owned())]);
    let linux_updated = linux_manager
        .update_definition(linux_base.as_bytes(), Some(&linux_env))
        .unwrap();
    assert_eq!(
        linux_manager
            .definition_env_value(&linux_updated, "GENTS_P2P_TRANSPORT")
            .unwrap(),
        DefinitionEnvValue::Set("none".to_owned())
    );

    let with_nonmatching_unset = String::from_utf8(linux_updated.clone()).unwrap().replacen(
        "[Service]\n",
        "[Service]\nUnsetEnvironment=GENTS_P2P_TRANSPORT=pinc\n",
        1,
    );
    assert_eq!(
        linux_manager
            .definition_env_value(with_nonmatching_unset.as_bytes(), "GENTS_P2P_TRANSPORT")
            .unwrap(),
        DefinitionEnvValue::Set("none".to_owned())
    );

    let with_matching_unset = String::from_utf8(linux_updated.clone()).unwrap().replacen(
        "[Service]\n",
        "[Service]\nUnsetEnvironment=GENTS_P2P_TRANSPORT=none\n",
        1,
    );
    assert_eq!(
        linux_manager
            .definition_env_value(with_matching_unset.as_bytes(), "GENTS_P2P_TRANSPORT")
            .unwrap(),
        DefinitionEnvValue::Unset
    );

    let with_env_file = String::from_utf8(linux_updated.clone()).unwrap().replacen(
        "[Service]\n",
        "[Service]\nEnvironmentFile=/etc/gents.env\n",
        1,
    );
    assert_eq!(
        linux_manager
            .definition_env_value(with_env_file.as_bytes(), "GENTS_P2P_TRANSPORT")
            .unwrap(),
        DefinitionEnvValue::External
    );

    let with_commented_continuation = linux_base.replacen(
        "[Service]\n",
        "[Service]\nEnvironment=FOO=1 \\\n# GENTS_P2P_TRANSPORT=none\nBAR=2\n",
        1,
    );
    assert_eq!(
        linux_manager
            .definition_env_value(
                with_commented_continuation.as_bytes(),
                "GENTS_P2P_TRANSPORT"
            )
            .unwrap(),
        DefinitionEnvValue::Unset
    );

    let with_tight_continuation = linux_base.replacen(
        "[Service]\n",
        "[Service]\nEnvironment=FOO=1\\\nGENTS_P2P_TRANSPORT=none\n",
        1,
    );
    assert_eq!(
        linux_manager
            .definition_env_value(with_tight_continuation.as_bytes(), "GENTS_P2P_TRANSPORT")
            .unwrap(),
        DefinitionEnvValue::Set("none".to_owned())
    );

    let with_unrelated_pass_env = linux_base.replacen(
        "[Service]\n",
        "[Service]\nPassEnvironment=UNRELATED_VAR\n",
        1,
    );
    assert_eq!(
        linux_manager
            .definition_env_value(with_unrelated_pass_env.as_bytes(), "GENTS_P2P_TRANSPORT")
            .unwrap(),
        DefinitionEnvValue::Unset
    );

    let with_matching_pass_env = linux_base.replacen(
        "[Service]\n",
        "[Service]\nPassEnvironment=GENTS_P2P_TRANSPORT\n",
        1,
    );
    assert_eq!(
        linux_manager
            .definition_env_value(with_matching_pass_env.as_bytes(), "GENTS_P2P_TRANSPORT")
            .unwrap(),
        DefinitionEnvValue::External
    );

    let with_reset_pass_env = linux_base.replacen(
        "[Service]\n",
        "[Service]\nPassEnvironment=GENTS_P2P_TRANSPORT\nPassEnvironment=\n",
        1,
    );
    assert_eq!(
        linux_manager
            .definition_env_value(with_reset_pass_env.as_bytes(), "GENTS_P2P_TRANSPORT")
            .unwrap(),
        DefinitionEnvValue::Unset
    );

    let bad_env_file = temp.path().join("bad-env.json");
    std::fs::write(&bad_env_file, r#"{"GENTS_P2P_TRANSPORT": " none "}"#).unwrap();
    assert!(crate::native_service::read_environment_file(&bad_env_file).is_err());
}
