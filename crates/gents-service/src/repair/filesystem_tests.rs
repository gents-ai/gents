use super::home::*;
use gents_protocol::operations::install_repair::Blocker;
use std::fs;
use std::path::Path;

#[nuclei::test]
async fn set_aside_moves_everything_and_keeps_nothing_behind() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join(".gents");
    complete(&home);
    fs::create_dir(home.join("keys")).unwrap();
    fs::write(home.join("keys/user.key"), b"user key").unwrap();
    fs::write(home.join("keys/node.key"), b"node key").unwrap();
    fs::write(home.join("data/documents"), b"stored documents").unwrap();
    let to = set_aside_home(&home).await.unwrap();
    assert!(!home.exists());
    assert!(to.join("init.json").exists());
    assert!(to.join("data").is_dir());
    assert_eq!(fs::read(to.join("keys/user.key")).unwrap(), b"user key");
    assert_eq!(fs::read(to.join("keys/node.key")).unwrap(), b"node key");
    assert_eq!(
        fs::read(to.join("data/documents")).unwrap(),
        b"stored documents"
    );
}

#[nuclei::test]
async fn a_held_store_prevents_archiving_its_home() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join(".gents");
    complete(&home);
    let _held = gents_store::local::home::lock_home_store(&home).unwrap();
    assert!(matches!(
        set_aside_home(&home).await,
        Err(Blocker::HomeBusy { .. })
    ));
    assert!(home.join("init.json").is_file());
    assert!(home.join("data").is_dir());
}

#[nuclei::test]
async fn a_folder_that_cannot_be_renamed_is_left_alone() {
    use std::os::unix::fs::PermissionsExt as _;
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().join("parent");
    let home = parent.join(".gents");
    complete(&home);
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o555)).unwrap();
    let result = set_aside_home(&home).await;
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o755)).unwrap();
    match result {
        Err(Blocker::CannotSetAside { home: blocked, .. }) => assert_eq!(blocked, home),
        other => panic!("expected CannotSetAside, got {other:?}"),
    }
    assert!(home.join("init.json").exists());
    assert!(home.join("data").is_dir());
}

#[nuclei::test]
async fn a_symlinked_home_moves_the_link_not_the_data() {
    let temp = tempfile::tempdir().unwrap();
    let target = temp.path().join("drive");
    complete(&target);
    let home = temp.path().join(".gents");
    std::os::unix::fs::symlink(&target, &home).unwrap();
    let to = set_aside_home(&home).await.unwrap();
    assert!(fs::symlink_metadata(&home).is_err());
    assert!(fs::symlink_metadata(&to).unwrap().file_type().is_symlink());
    assert!(target.join("init.json").exists());
    assert!(target.join("data").is_dir());
}

fn complete(home: &Path) {
    fs::create_dir_all(home.join("data")).unwrap();
    fs::write(
        home.join("init.json"),
        serde_json::json!({
            "home": home,
            "node_name": "local",
            "node_did": "did:key:zlocal",
            "key_path": null,
            "tool_ceiling": "Readwrite",
            "tool_root": null,
        })
        .to_string(),
    )
    .unwrap();
}

/// Every entry under `root`: its path, kind, mode, length, modification time
/// and content digest.
fn checksum(root: &Path) -> Vec<String> {
    use sha2::Digest as _;
    use std::os::unix::fs::PermissionsExt as _;
    let mut entries = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let metadata = fs::symlink_metadata(&path).unwrap();
            let digest = if metadata.is_file() {
                format!("{:x}", sha2::Sha256::digest(fs::read(&path).unwrap()))
            } else {
                String::new()
            };
            if metadata.is_dir() {
                pending.push(path.clone());
            }
            entries.push(format!(
                "{} {:?} {:o} {} {:?} {digest}",
                path.strip_prefix(root).unwrap().display(),
                metadata.file_type(),
                metadata.permissions().mode(),
                metadata.len(),
                metadata.modified().unwrap(),
            ));
        }
    }
    entries.sort();
    entries
}

async fn prepare_staged(home: &Path, lock: &Path) -> super::RepairReceipt {
    use gents_protocol::operations::install_repair::{
        HomeChoice, RepairAnswer, RepairOperation, ServiceMove,
    };
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    super::prepare_with_lock(
        lock,
        None,
        &crate::server_host::ServerConfig {
            home: home.to_path_buf(),
            http_addr: std::net::Ipv4Addr::LOCALHOST.into(),
            http_port: port,
        },
        &super::RepairRequest {
            choice: &HomeChoice {
                home: home.to_path_buf(),
                explicit: false,
            },
            was_serving: false,
            program: &super::ServiceProgram::new(super::current_program),
            service_move: ServiceMove::AfterSetup,
            operation: RepairOperation::Run,
            asked: super::Asked {
                interactive: true,
                answer: RepairAnswer::SetAside,
            },
        },
        &mut Steps::default(),
    )
    .await
    .unwrap()
}

/// A home an older Gents made is refused before anything touches it, even when
/// the user answered to set it aside.
#[nuclei::test]
async fn an_older_home_is_reported_and_left_exactly_as_it_was() {
    use gents_protocol::operations::install_repair::{IncompatibleStoreKind, RepairOutcome};
    for stage in [
        |data: &Path| fs::write(data.join("MANIFEST"), b"REGOMAN older store").unwrap(),
        |data: &Path| fs::write(data.join("CURRENT"), b"MANIFEST-000001\n").unwrap(),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join(".gents");
        complete(&home);
        fs::create_dir_all(home.join("keys")).unwrap();
        fs::write(home.join("keys/local.key"), b"node key").unwrap();
        fs::set_permissions(
            home.join("keys/local.key"),
            std::os::unix::fs::PermissionsExt::from_mode(0o600),
        )
        .unwrap();
        fs::write(home.join("data/wal_000019.log"), b"wal").unwrap();
        stage(&home.join("data"));
        let before = checksum(temp.path());
        let receipt = prepare_staged(&home, &temp.path().join("repair.lock")).await;
        fs::remove_file(temp.path().join("repair.lock")).unwrap();
        assert_eq!(checksum(temp.path()), before);
        match receipt.outcome {
            RepairOutcome::Blocked(Blocker::StoreRefused { kind, message }) => {
                assert!(kind.made_by_older_version(), "{kind:?}");
                assert_ne!(kind, IncompatibleStoreKind::ForeignVersion);
                assert!(message.contains("older version of Gents"), "{message}");
                assert!(message.contains("Nothing in it was changed"), "{message}");
                let read_only = super::home::refuse_older_home(&home).await.unwrap_err();
                assert_eq!((read_only.kind, read_only.to_string()), (kind, message));
                assert_eq!(checksum(temp.path()), before);
            }
            other => panic!("expected an older-store refusal, got {other:?}"),
        }
        assert!(receipt.repaired.is_empty());
    }
}

/// A key file others can read stops the repair with the `chmod` that fixes
/// it; the home is not moved.
#[nuclei::test]
async fn a_readable_key_names_the_chmod_and_moves_nothing() {
    use gents_protocol::operations::install_repair::{IncompatibleStoreKind, RepairOutcome};
    use std::os::unix::fs::PermissionsExt as _;
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join(".gents");
    complete(&home);
    fs::create_dir_all(home.join("keys")).unwrap();
    fs::write(home.join("keys/local.key"), b"node key").unwrap();
    fs::set_permissions(
        home.join("keys/local.key"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    let before = checksum(temp.path());
    let receipt = prepare_staged(&home, &temp.path().join("repair.lock")).await;
    fs::remove_file(temp.path().join("repair.lock")).unwrap();
    assert_eq!(checksum(temp.path()), before);
    match receipt.outcome {
        RepairOutcome::Blocked(Blocker::StoreRefused { kind, message }) => {
            assert_eq!(kind, IncompatibleStoreKind::InsecureKey);
            assert!(message.contains("chmod 600"), "{message}");
            assert!(message.contains("local.key"), "{message}");
        }
        other => panic!("expected an insecure-key refusal, got {other:?}"),
    }
}

use crate::test_support::Steps;

/// The service's facts when its definition names `served`, whose node runs.
fn serving(
    served: &Path,
    chosen: gents_protocol::operations::install_repair::HomeState,
) -> super::ServiceFacts {
    use gents_protocol::operations::install_repair::{RepairOperation, ServiceMove};
    super::ServiceFacts {
        definition_home: Some(served.to_path_buf()),
        executable_present: true,
        log_current: true,
        job_loaded: true,
        job_running: true,
        job_failed: false,
        port: super::port::PortObservation::NotListening,
        home: chosen,
        was_serving: false,
        service_move: ServiceMove::BeforeSetup,
        node_version: None,
        foreign_program: false,
        managed_update: false,
        drain_supported: false,
        previous_version: None,
        served_home_present: true,
        operation: RepairOperation::Run,
        holder: crate::native_service::ServiceHolder::Another {
            home: Some(served.to_path_buf()),
            definition: None,
        },
    }
}

/// Settles with no service manager, so any change to the service fails the
/// repair instead of reaching the machine's own.
async fn settle_answered(
    home: &Path,
    facts: &super::ServiceFacts,
    answer: gents_protocol::operations::install_repair::RepairAnswer,
) -> (anyhow::Result<super::RepairReceipt>, Steps) {
    let mut steps = Steps(Vec::new());
    let receipt = super::settle(
        &gents_protocol::operations::install_repair::HomeChoice {
            home: home.to_path_buf(),
            explicit: true,
        },
        facts,
        &super::ServiceProgram::new(super::current_program),
        super::Settling {
            busy: false,
            asked: super::Asked {
                interactive: true,
                answer,
            },
            refusal: None,
            manager: None,
            serving_home: None,
        },
        &mut steps,
    )
    .await;
    (receipt, steps)
}

/// `gents --home X`, answered "Start over" on a broken X while the service
/// ran another home's node, asked the service manager to stop that node on
/// X's behalf; the manager refused and the answer never reached setup.
#[nuclei::test]
async fn starting_over_leaves_the_service_of_another_home_alone() {
    use gents_protocol::operations::install_repair::{
        HomeState, RepairAnswer, RepairOutcome, RepairStep,
    };
    let temp = tempfile::tempdir().unwrap();
    let (home, served) = (temp.path().join("chosen"), temp.path().join("served"));
    fs::create_dir_all(home.join("data")).unwrap();
    complete(&served);
    let facts = serving(&served, HomeState::MissingSettings);
    let (receipt, steps) = settle_answered(&home, &facts, RepairAnswer::SetAside).await;
    let receipt = receipt.unwrap();
    assert!(
        matches!(receipt.outcome, RepairOutcome::NeedsSetup),
        "{:?}",
        receipt.outcome
    );
    assert_eq!(steps.0, [RepairStep::SetAsideFolder]);
    assert!(!home.exists());
    assert!(served.join("init.json").is_file());
}

#[nuclei::test]
async fn continuing_a_setup_leaves_the_service_of_another_home_alone() {
    use gents_protocol::operations::install_repair::{HomeState, RepairAnswer, RepairOutcome};
    let temp = tempfile::tempdir().unwrap();
    let (home, served) = (temp.path().join("chosen"), temp.path().join("served"));
    complete(&home);
    complete(&served);
    let facts = serving(&served, HomeState::UnfinishedSetup);
    let (receipt, steps) = settle_answered(&home, &facts, RepairAnswer::ContinueSetup).await;
    let receipt = receipt.unwrap();
    assert!(
        matches!(receipt.outcome, RepairOutcome::NeedsSetup),
        "{:?}",
        receipt.outcome
    );
    assert!(steps.0.is_empty(), "{:?}", steps.0);
    assert!(home.join("init.json").is_file());
}

#[nuclei::test]
async fn stale_store_refusal_is_dropped_only_when_home_store_is_absent() {
    use crate::native_service::{
        ServiceExit, FOREIGN_STORE_EXIT_CODE, HOME_GONE_EXIT_CODE, INCOMPATIBLE_STORE_EXIT_CODE,
        INSECURE_KEY_EXIT_CODE, MISSING_STORE_KEY_EXIT_CODE,
    };
    use std::os::unix::fs::PermissionsExt as _;

    let exit_with = |code: i32| ServiceExit {
        reason: format!("exited with code {code}"),
        restarts: 0,
        clean: false,
        code: Some(code),
    };

    let temp = tempfile::tempdir().unwrap();
    let absent = temp.path().join("absent-home");
    for code in [
        INCOMPATIBLE_STORE_EXIT_CODE,
        INSECURE_KEY_EXIT_CODE,
        FOREIGN_STORE_EXIT_CODE,
        MISSING_STORE_KEY_EXIT_CODE,
    ] {
        assert_eq!(
            filter_stale_store_exit(&absent, exit_with(code)).await,
            None
        );
    }
    for code in [HOME_GONE_EXIT_CODE, 1] {
        let exit = exit_with(code);
        assert_eq!(
            filter_stale_store_exit(&absent, exit.clone()).await,
            Some(exit)
        );
    }

    let legacy = temp.path().join("legacy-home");
    fs::create_dir_all(legacy.join("data")).unwrap();
    fs::write(legacy.join("data/CURRENT"), "MANIFEST-000001\n").unwrap();
    let incompatible = exit_with(INCOMPATIBLE_STORE_EXIT_CODE);
    assert_eq!(
        filter_stale_store_exit(&legacy, incompatible.clone()).await,
        Some(incompatible.clone())
    );

    let insecure = temp.path().join("insecure-home");
    fs::create_dir_all(insecure.join("keys")).unwrap();
    fs::write(insecure.join("keys/local.key"), b"key").unwrap();
    fs::set_permissions(
        insecure.join("keys/local.key"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    let insecure_exit = exit_with(INSECURE_KEY_EXIT_CODE);
    assert_eq!(
        filter_stale_store_exit(&insecure, insecure_exit.clone()).await,
        Some(insecure_exit)
    );

    let present_store = temp.path().join("present-store");
    fs::create_dir_all(present_store.join("data")).unwrap();
    fs::write(present_store.join("data/MANIFEST"), b"REGOMAN").unwrap();
    let missing_key = exit_with(MISSING_STORE_KEY_EXIT_CODE);
    assert_eq!(
        filter_stale_store_exit(&present_store, missing_key.clone()).await,
        Some(missing_key)
    );
    assert_eq!(
        filter_stale_store_exit(&present_store, incompatible.clone()).await,
        Some(incompatible)
    );
}

/// The conformance replay of `CustomCrdts.disposition`. Whether a fresh start
/// is offered is observed from repair itself: a home whose service last exited
/// with the unregistered-CRDT code is read the way repair reads it, and the
/// offer is whether that reading sets the store aside.
#[nuclei::test]
async fn custom_crdts_disposition_matches_lean_model() {
    use crate::native_service::{ServiceExit, UNREGISTERED_STORE_CRDT_EXIT_CODE};
    use gents_lean_vocab::families;
    use gents_store::local::backend_protection::BackendProtectionError;
    use gents_store::local::crdt_extension::{unregistered_stored_crdt, StoreDisposition};

    async fn offers_fresh_start(home: &Path, exit: Option<ServiceExit>) -> bool {
        match super::home_from_files_and_exit(home, exit, false)
            .await
            .unwrap()
        {
            Ok((state, _)) => super::planning::needs_archive(state),
            Err(_) => false,
        }
    }
    fn settled_home(root: &Path) -> std::path::PathBuf {
        let home = root.join(".gents");
        complete(&home);
        fs::create_dir_all(home.join("keys")).unwrap();
        fs::write(home.join("keys/local.key"), b"node key").unwrap();
        fs::set_permissions(
            home.join("keys/local.key"),
            std::os::unix::fs::PermissionsExt::from_mode(0o600),
        )
        .unwrap();
        fs::write(home.join("data/wal_000019.log"), b"wal").unwrap();
        home
    }

    // Control: the same reading does set aside a store it finds corrupt, so
    // the observation below can come out true.
    let control = tempfile::tempdir().unwrap();
    let corrupt = settled_home(control.path());
    fs::write(corrupt.join("data/MANIFEST"), b"not a regolith manifest").unwrap();
    assert!(offers_fresh_start(&corrupt, None).await);

    for case in families::custom_crdts_disposition::cases::<StoreDisposition>() {
        let named = case.input.missing.as_ref().and_then(|name| {
            let error = anyhow::Error::new(BackendProtectionError::UnregisteredStoredCrdt {
                name: name.clone(),
            });
            unregistered_stored_crdt(error.as_ref())
        });
        let temp = tempfile::tempdir().unwrap();
        let home = settled_home(temp.path());
        let exit = case.input.missing.as_ref().map(|_| ServiceExit {
            reason: format!("exited with code {UNREGISTERED_STORE_CRDT_EXIT_CODE}"),
            restarts: 0,
            clean: false,
            code: Some(UNREGISTERED_STORE_CRDT_EXIT_CODE),
        });
        let offered = offers_fresh_start(&home, exit).await;
        case.check(families::custom_crdts_disposition::DispositionOutput {
            disposition: StoreDisposition::of(named.as_deref()),
            named,
            offers_fresh_start: offered,
        });
    }
}
