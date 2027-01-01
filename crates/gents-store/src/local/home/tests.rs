use gents_protocol::error_chain::ErrorChain;

#[test]
fn store_lock_contention_classifies_through_every_owner_wrapper() {
    let held = || super::StoreLockHeld {
        home: "/h".into(),
        holder_pid: Some(7),
        holder_kind: super::StoreHolderKind::Runtime,
        holder_command: None,
        releasing: false,
    };
    let held_by = |error: anyhow::Error| {
        super::store_lock_held(error.context("opening the store").as_ref())
            .and_then(|held| held.holder_pid)
    };
    assert_eq!(held_by(anyhow::anyhow!(held())), Some(7));
    assert_eq!(held_by(super::HomeError::LockHeld(held()).into()), Some(7));
    let key = crate::local::store_key::StoreKeyError::Home(super::HomeError::LockHeld(held()));
    assert_eq!(key.lock_held().and_then(|held| held.holder_pid), Some(7));
    assert_eq!(held_by(key.into()), Some(7));
    assert_eq!(held_by(super::HomeError::HomeDirUnresolved.into()), None);
}

#[test]
fn secure_enclave_homes_are_refused_before_serving() {
    let home = tempfile::tempdir().unwrap();
    super::ensure_home_identity_can_serve(home.path()).unwrap();
    let init = |backend: serde_json::Value| {
        std::fs::write(
            super::init_config_path(home.path()),
            serde_json::json!({
                "home": home.path(),
                "node_name": "a",
                "node_did": "did:key:z6Mk",
                "key_path": null,
                "identity_backend": backend,
                "tool_ceiling": "readonly",
                "tool_root": null,
            })
            .to_string(),
        )
        .unwrap();
    };
    init(serde_json::json!("macos-keychain"));
    super::ensure_home_identity_can_serve(home.path()).unwrap();
    init(serde_json::json!(super::SYSTEM_KEYCHAIN_IDENTITY_BACKEND));
    super::ensure_home_identity_can_serve(home.path()).unwrap();
    init(serde_json::json!(super::SECURE_ENCLAVE_IDENTITY_BACKEND));
    let refused = super::ensure_home_identity_can_serve(home.path())
        .unwrap_err()
        .to_string();
    assert!(refused.contains("macos-secure-enclave"), "{refused}");
    assert!(refused.contains("--identity-backend file"), "{refused}");
}

#[test]
fn system_keychain_home_names_its_backend_when_the_label_is_missing() {
    let home = tempfile::tempdir().unwrap();
    let error = match super::load_recorded_home_identity(
        home.path(),
        super::RecordedCustody {
            node_did: "did:key:z6Mk",
            key_path: None,
            identity_backend: Some(super::SYSTEM_KEYCHAIN_IDENTITY_BACKEND),
            keychain_label: None,
            secure_enclave_label: None,
        },
    ) {
        Err(error) => error,
        Ok(_) => panic!("a system keychain home needs a label"),
    };
    assert!(matches!(
        error,
        super::HomeNodeIdentityError::KeychainLabelMissing { .. }
    ));
    assert!(
        error
            .to_string()
            .contains(super::SYSTEM_KEYCHAIN_IDENTITY_BACKEND),
        "{error}"
    );
}

#[cfg(not(target_os = "macos"))]
#[test]
fn system_keychain_home_uses_the_system_keychain_loader() {
    let home = tempfile::tempdir().unwrap();
    let error = match super::load_recorded_home_identity(
        home.path(),
        super::RecordedCustody {
            node_did: "did:key:z6Mk",
            key_path: None,
            identity_backend: Some(super::SYSTEM_KEYCHAIN_IDENTITY_BACKEND),
            keychain_label: Some("fixture"),
            secure_enclave_label: None,
        },
    ) {
        Err(error) => error,
        Ok(_) => panic!("off macOS the system keychain backend is unavailable"),
    };
    assert!(matches!(
        error,
        super::HomeNodeIdentityError::LoadKeychain { ref source, .. }
            if matches!(source.as_ref(), crate::identity::IdentityError::SystemKeychainUnavailable)
    ));
}

#[cfg(unix)]
#[test]
fn a_lock_path_that_is_not_a_regular_file_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    fs::create_dir_all(&data).unwrap();
    let fifo = std::ffi::CString::new(
        temp.path()
            .join("data.lock")
            .into_os_string()
            .into_encoded_bytes(),
    )
    .unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let error = lock_store(temp.path(), &data).expect_err("a FIFO is not a lock file");
    assert!(error.to_string().contains("not a regular file"), "{error}");
}

#[cfg(unix)]
#[test]
fn a_symlinked_lock_file_is_refused_without_touching_its_target() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    fs::create_dir_all(&data).unwrap();
    let victim = temp.path().join("victim");
    fs::write(&victim, "precious").unwrap();
    std::os::unix::fs::symlink(&victim, temp.path().join("data.lock")).unwrap();

    assert!(lock_store(temp.path(), &data).is_err());
    assert_eq!(fs::read_to_string(&victim).unwrap(), "precious");
}

use std::fs;

use super::lock::{open_runtime_lock, start_runtime_startup_waiter, start_store_release_waiter};
use super::retire::{archive_preflight_with, retire_entries_with};
use super::*;

#[cfg(unix)]
#[nuclei::test]
async fn engine_release_waiter_blocks_until_the_last_snapshot_drops() {
    use std::future::Future as _;
    use std::task::{Context, Poll};

    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    fs::create_dir(&data).unwrap();
    let _store_lock = lock_store(temp.path(), &data).unwrap();
    let snapshot = nuclei::task::spawn_blocking({
        let data = data.clone();
        move || {
            let db = regolith::Db::open(&data, regolith::Options::default()).unwrap();
            db.put(b"key", b"value").unwrap();
            let snapshot = db.snapshot();
            db.close().unwrap();
            drop(db);

            let error = regolith::Db::open_read_only(&data, regolith::Options::default())
                .expect_err("the retained snapshot keeps the directory locked after close");
            assert!(
                matches!(&error, regolith::Error::Io(source) if source.kind() == std::io::ErrorKind::AlreadyExists),
                "{error}"
            );
            snapshot
        }
    })
    .join().await
    .unwrap();

    let mut waiter = Box::pin(wait_for_engine_release(&data));
    let waker = futures::task::noop_waker();
    let mut cx = Context::from_waker(&waker);
    assert!(
        matches!(waiter.as_mut().poll(&mut cx), Poll::Pending),
        "the snapshot still holds the engine directory lock"
    );

    drop(snapshot);
    waiter
        .await
        .expect("engine release waiter resolves after lock drops");
    nuclei::task::spawn_blocking(move || {
        let reopened = regolith::Db::open_read_only(&data, regolith::Options::default())
            .expect("the directory reopens as soon as the engine release waiter resolves");
        assert_eq!(
            reopened.get(b"key").unwrap().as_deref(),
            Some(&b"value"[..])
        );
    })
    .join()
    .await
    .unwrap();
}

#[nuclei::test]
async fn store_release_waiter_blocks_until_the_owner_releases_the_lock() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    fs::create_dir_all(&data).unwrap();
    let held = lock_store(temp.path(), &data).unwrap();

    let mut waiter = nuclei::spawn({
        let home = temp.path().to_path_buf();
        let data = data.clone();
        async move { wait_for_store_release(&home, &data).await }
    });
    assert!(
        nuclei::time::timeout(std::time::Duration::from_millis(30), &mut waiter)
            .await
            .is_err()
    );

    drop(held);
    nuclei::time::timeout(std::time::Duration::from_secs(2), waiter)
        .await
        .expect("waiter completes after the store lock is released")
        .unwrap();
}

#[nuclei::test]
async fn cancelling_store_release_wait_does_not_keep_the_eventual_lock() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    fs::create_dir_all(&data).unwrap();
    let held = lock_store(temp.path(), &data).unwrap();

    let (mut receive, worker) = start_store_release_waiter(temp.path(), &data).unwrap();
    assert!(
        nuclei::time::timeout(std::time::Duration::from_millis(30), &mut receive)
            .await
            .is_err()
    );
    drop(receive);
    drop(held);

    nuclei::task::spawn_blocking(move || worker.join())
        .join()
        .await
        .expect("joining store release waiter")
        .expect("store release waiter thread completes");
    let reservation =
        lock_store(temp.path(), &data).expect("cancelled waiter's eventual acquisition is dropped");
    drop(reservation);
}

#[nuclei::test]
async fn runtime_startup_reservation_excludes_a_second_preparer_until_ready() {
    let home = tempfile::tempdir().unwrap();
    let first = reserve_runtime_startup(home.path()).await.unwrap();
    let (mut receive, worker) = start_runtime_startup_waiter(home.path()).unwrap();
    assert!(
        nuclei::time::timeout(std::time::Duration::from_millis(30), &mut receive)
            .await
            .is_err()
    );
    drop(first);
    let second = nuclei::time::timeout(std::time::Duration::from_secs(2), receive)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    nuclei::task::spawn_blocking(move || worker.join())
        .join()
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        open_runtime_lock(&home.path().join(RUNTIME_STARTUP_LOCK_FILE_NAME))
            .unwrap()
            .try_lock(),
        Err(fs::TryLockError::WouldBlock)
    ));
    drop(second);
    reserve_runtime_startup(home.path()).await.unwrap();
}

#[nuclei::test]
async fn cancelled_runtime_startup_reservation_releases_its_eventual_acquisition() {
    let home = tempfile::tempdir().unwrap();
    let first = reserve_runtime_startup(home.path()).await.unwrap();
    let (mut receive, worker) = start_runtime_startup_waiter(home.path()).unwrap();
    assert!(
        nuclei::time::timeout(std::time::Duration::from_millis(30), &mut receive)
            .await
            .is_err()
    );
    drop(receive);
    drop(first);
    nuclei::task::spawn_blocking(move || worker.join())
        .join()
        .await
        .unwrap()
        .unwrap();
    reserve_runtime_startup(home.path()).await.unwrap();
}

#[cfg(unix)]
#[nuclei::test]
async fn runtime_startup_refuses_a_planted_lock_symlink_without_changing_history() {
    let home = tempfile::tempdir().unwrap();
    let history = home.path().join("history");
    fs::write(&history, "saved history").unwrap();
    std::os::unix::fs::symlink(&history, home.path().join(RUNTIME_STARTUP_LOCK_FILE_NAME)).unwrap();
    assert!(reserve_runtime_startup(home.path()).await.is_err());
    assert_eq!(fs::read_to_string(history).unwrap(), "saved history");
}

fn write(path: &Path, contents: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

#[cfg(unix)]
mod retirement {
    use super::*;

    #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Role {
        Inventory,
        Reservation,
        Lock,
        Maintenance,
        Foreign,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Reference {
        Unreferenced,
        OtherHome,
        Exclusion,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Presence {
        File,
        Directory,
        Link,
        Vanished,
        Uninspectable,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Disposition {
        Archive,
        ArchiveOntoBackup,
        Delete,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Outcome {
        Retired,
        RolledBack,
        Refused,
        Stopped,
    }

    use gents_lean_vocab::families::home_retirement_retire as family;

    type RetirementScenario = family::Scenario<Disposition, Presence, Reference, Role>;
    type RetirementResult = family::Retirement<Outcome>;

    fn retire_scenario(scenario: &RetirementScenario) -> RetirementResult {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let (home, outside, backup) =
            (root.join("home"), root.join("outside"), root.join("backup"));
        let reservation = [BOOTSTRAP_CONSUMED_FILE_NAME];
        let mut inventory: Vec<&str> = RUNTIME_HOME_ENTRIES
            .iter()
            .copied()
            .filter(|name| !reservation.contains(name))
            .collect();
        inventory.sort_unstable();
        let mut names = [
            inventory.iter(),
            RUNTIME_HOME_LOCK_FILES.iter(),
            RUNTIME_HOME_RETAINED_ENTRIES.iter(),
            reservation.iter(),
        ];
        let mut exclude = Vec::new();
        let mut kept = Vec::new();
        let paths: Vec<PathBuf> = scenario
            .items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let path = match item.role {
                    Role::Inventory => home.join(names[0].next().unwrap()),
                    Role::Lock => home.join(names[1].next().unwrap()),
                    Role::Maintenance => home.join(names[2].next().unwrap()),
                    Role::Reservation => home.join(names[3].next().unwrap()),
                    Role::Foreign => home.join(format!("notes-{index}.md")),
                };
                let inside = match item.presence {
                    Presence::Directory => {
                        write(&path.join("child"), "child");
                        path.join("child")
                    }
                    Presence::Link => {
                        let target = outside.join(index.to_string());
                        write(&target.join("keep.txt"), "keep");
                        kept.push(target.join("keep.txt"));
                        fs::create_dir_all(&home).unwrap();
                        std::os::unix::fs::symlink(&target, &path).unwrap();
                        path.join("keep.txt")
                    }
                    Presence::File | Presence::Vanished | Presence::Uninspectable => {
                        write(&path, "entry");
                        path.clone()
                    }
                };
                match item.reference {
                    Reference::Unreferenced => {}
                    Reference::Exclusion => exclude.push(inside),
                    Reference::OtherHome => {
                        let other = home.join(format!("other-home-{index}"));
                        let field = ["key_path", "tool_root"][index % 2];
                        write(
                            &other.join("init.json"),
                            &serde_json::json!({"home": other, field: inside}).to_string(),
                        );
                    }
                }
                path
            })
            .collect();

        let entries = home_entries(&home, &exclude).unwrap();
        for path in &paths {
            assert_ne!(
                entries.owned.contains(path),
                entries.retained.contains(path),
                "{} is listed once",
                path.display()
            );
        }
        let flags = |listed: &[PathBuf]| paths.iter().map(|path| listed.contains(path)).collect();
        let owned: Vec<bool> = flags(&entries.owned);

        let mut denied = Vec::new();
        for (item, path) in scenario.items.iter().zip(&paths) {
            match item.presence {
                Presence::Vanished => fs::remove_file(path).unwrap(),
                Presence::Uninspectable => denied.push(path.clone()),
                _ => {}
            }
        }
        let inspect = |path: &Path| {
            if denied.iter().any(|denied| denied == path) {
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            } else {
                fs::symlink_metadata(path).map(|metadata| metadata.is_dir())
            }
        };
        let first = entries.owned.len().min(1);
        let split = match scenario.passes {
            1 => vec![&entries.owned[..]],
            _ => vec![&entries.owned[..first], &entries.owned[first..]],
        };
        let groups: Vec<RetireGroup<'_>> = split
            .into_iter()
            .map(|entries| RetireGroup {
                name: "home",
                entries,
            })
            .collect();
        let disposition = match scenario.disposition {
            Disposition::Delete => RetireDisposition::Delete,
            Disposition::Archive => RetireDisposition::Archive { backup: &backup },
            Disposition::ArchiveOntoBackup => {
                fs::create_dir(&backup).unwrap();
                RetireDisposition::Archive { backup: &backup }
            }
        };
        let (outcome, reported) = match retire_entries_with(&groups, disposition, inspect) {
            Ok(reported) => (Outcome::Retired, reported),
            Err(HomeError::ArchiveRolledBack { .. }) => (Outcome::RolledBack, Vec::new()),
            Err(HomeError::CreateBackup { .. }) => (Outcome::Refused, Vec::new()),
            Err(HomeError::DeleteStopped { removed, .. }) => (
                Outcome::Stopped,
                removed
                    .split(", ")
                    .filter(|path| !path.is_empty())
                    .map(PathBuf::from)
                    .collect(),
            ),
            Err(error) => panic!("{}", ErrorChain(&error)),
        };

        use std::os::unix::fs::PermissionsExt;
        let mode =
            |path: &Path| u64::from(fs::metadata(path).unwrap().permissions().mode() & 0o777);
        let archived = |path: &PathBuf| {
            fs::symlink_metadata(backup.join("home").join(path.file_name().unwrap())).is_ok()
        };
        RetirementResult {
            outcome,
            owned,
            reported: flags(&reported),
            in_home: paths
                .iter()
                .map(|path| fs::symlink_metadata(path).is_ok())
                .collect(),
            archived: paths.iter().map(archived).collect(),
            backup: backup.exists(),
            backup_mode: (outcome == Outcome::Retired && backup.exists()).then(|| {
                assert_eq!(mode(&backup), mode(&backup.join("home")));
                mode(&backup)
            }),
            outside_intact: kept.iter().all(|path| path.is_file()),
        }
    }

    #[test]
    fn retirement_matches_the_lean_model() {
        for case in family::cases::<Disposition, Outcome, Presence, Reference, Role>() {
            case.check(retire_scenario(&case.input));
        }
    }
}

#[test]
fn runtime_writers_name_home_entries_only_from_the_inventory() {
    const NOT_GENTS_HOMES: &[&str] = &["fixture-domain-plugin"];
    let crates = crate::test_support::manifest_dir().join("..");
    let receiver = r"\b(?:home|home_dir|agent_home|gents_home|home_path)\s*\.join\(\s*";
    let literal = regex::Regex::new(&format!(r#"{receiver}"([^"]+)""#)).unwrap();
    let constant =
        regex::Regex::new(&format!(r"{receiver}((?:[a-z_]+::)*[A-Z][A-Z0-9_]*)\s*\)")).unwrap();
    let computed = regex::Regex::new(&format!(r"{receiver}format!")).unwrap();
    let const_def = regex::Regex::new(
            r#"const\s+([A-Z][A-Z0-9_]*)\s*:\s*&str\s*=\s*(?:"([^"]*)"|(?:[a-z_]+::)*([A-Z][A-Z0-9_]*))\s*;"#,
        )
        .unwrap();

    let mut sources = Vec::new();
    for krate in fs::read_dir(&crates).unwrap() {
        let krate = krate.unwrap().path();
        let name = krate.file_name().unwrap().to_string_lossy().into_owned();
        if NOT_GENTS_HOMES.contains(&name.as_str()) {
            continue;
        }
        let mut pending = vec![krate.join("src")];
        while let Some(dir) = pending.pop() {
            let Ok(listing) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in listing {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    if path.file_name().is_some_and(|name| name != "tests") {
                        pending.push(path);
                    }
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    sources.push(path);
                }
            }
        }
    }

    let mut values = rapidhash::RapidHashMap::<String, String>::default();
    let mut aliases = rapidhash::RapidHashMap::<String, String>::default();
    for path in &sources {
        let text = fs::read_to_string(path).unwrap();
        for capture in const_def.captures_iter(&text) {
            match (capture.get(2), capture.get(3)) {
                (Some(value), _) => {
                    values.insert(capture[1].to_string(), value.as_str().to_string());
                }
                (None, Some(target)) => {
                    aliases.insert(capture[1].to_string(), target.as_str().to_string());
                }
                _ => {}
            }
        }
    }
    let resolve = |name: &str| -> Option<String> {
        let name = name.rsplit("::").next().unwrap_or(name);
        values.get(name).cloned().or_else(|| {
            aliases
                .get(name)
                .and_then(|target| values.get(target).cloned())
        })
    };

    let mut unlisted = Vec::new();
    for path in &sources {
        let file = path.file_name().unwrap().to_string_lossy();
        if file.contains("test") {
            continue;
        }
        let text = fs::read_to_string(path).unwrap();
        for (line_number, line) in text.lines().enumerate() {
            if line.contains("#[cfg(test)]") {
                break;
            }
            let at = || format!("{}:{}", path.display(), line_number + 1);
            for capture in literal.captures_iter(line) {
                let top = capture[1].split('/').next().unwrap_or_default();
                if !RUNTIME_HOME_ENTRIES.contains(&top)
                    && !RUNTIME_HOME_LOCK_FILES.contains(&top)
                    && !RUNTIME_HOME_RETAINED_ENTRIES.contains(&top)
                {
                    unlisted.push(format!("{}: {top}", at()));
                }
            }
            for capture in constant.captures_iter(line) {
                match resolve(&capture[1]) {
                    Some(value)
                        if RUNTIME_HOME_ENTRIES.contains(&value.as_str())
                            || RUNTIME_HOME_LOCK_FILES.contains(&value.as_str())
                            || RUNTIME_HOME_RETAINED_ENTRIES.contains(&value.as_str()) => {}
                    Some(value) => unlisted.push(format!("{}: {} = {value}", at(), &capture[1])),
                    None => unlisted.push(format!("{}: unresolved {}", at(), &capture[1])),
                }
            }
            if computed.is_match(line) {
                unlisted.push(format!("{}: computed name", at()));
            }
        }
    }
    assert!(
        unlisted.is_empty(),
        "home entries written outside the home inventories: {unlisted:#?}"
    );
}

#[test]
fn a_failed_archive_moves_everything_back() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    write(&home.join("data/MANIFEST"), "store");
    let entries = vec![
        home.join("data"),
        temp.path().join("absent"),
        PathBuf::from("/"),
    ];
    let backup = temp.path().join("backup");

    let error = retire_entries(
        &[RetireGroup {
            name: "home",
            entries: &entries,
        }],
        RetireDisposition::Archive { backup: &backup },
    )
    .unwrap_err();

    assert!(
        ErrorChain(&error).to_string().contains("rolled back"),
        "{}",
        ErrorChain(&error)
    );
    assert_eq!(
        fs::read_to_string(home.join("data/MANIFEST")).unwrap(),
        "store"
    );
    assert!(!backup.exists());
}

#[test]
fn an_uninspectable_entry_stops_retirement_with_an_account() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    write(&home.join("data/MANIFEST"), "store");
    write(&home.join("runtime.json"), "{}");
    let entries = vec![home.join("data"), home.join("runtime.json")];
    let denied = home.join("runtime.json");
    let inspect = |path: &Path| {
        if path == denied {
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        } else {
            fs::symlink_metadata(path).map(|metadata| metadata.is_dir())
        }
    };
    let groups = [RetireGroup {
        name: "home",
        entries: &entries,
    }];

    let backup = temp.path().join("backup");
    let error = retire_entries_with(
        &groups,
        RetireDisposition::Archive { backup: &backup },
        inspect,
    )
    .unwrap_err();
    assert!(
        ErrorChain(&error).to_string().contains("rolled back"),
        "{}",
        ErrorChain(&error)
    );
    assert!(home.join("data/MANIFEST").is_file());
    assert!(!backup.exists());

    let error = retire_entries_with(&groups, RetireDisposition::Delete, inspect).unwrap_err();
    let message = ErrorChain(&error).to_string();
    assert!(message.contains("after deleting ["), "{message}");
    assert!(
        message.contains(&home.join("data").display().to_string()),
        "{message}"
    );
    assert!(
        home.join("runtime.json").is_file(),
        "the uninspectable entry stays"
    );
}

#[test]
fn archive_preflight_refuses_a_cross_filesystem_rename_before_anything_moves() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    write(&home.join("data/MANIFEST"), "store");
    let entries = vec![home.join("data"), home.join("absent")];
    let backup = temp.path().join("backup");
    let groups = [RetireGroup {
        name: "home",
        entries: &entries,
    }];
    archive_preflight_with(&groups, &backup, |_| Ok(1)).unwrap();
    let error = archive_preflight_with(&groups, &backup, |path| {
        if path == home.join("data") {
            Ok(2)
        } else if path == home.join("absent") {
            Err(std::io::Error::from(std::io::ErrorKind::NotFound))
        } else {
            Ok(1)
        }
    })
    .unwrap_err();
    assert!(
        error.to_string().contains("different filesystem"),
        "{error}"
    );
    assert!(home.join("data/MANIFEST").is_file());
}

fn plant_remembered(config_dir: &std::path::Path, contents: &str) -> std::path::PathBuf {
    let remembered = config_dir.join("gents/home");
    std::fs::create_dir_all(remembered.parent().unwrap()).unwrap();
    std::fs::write(&remembered, contents).unwrap();
    remembered
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Remembered {
    Absent,
    Unreadable,
    NewlineOnly,
    Empty,
    Relative,
    MultiLine,
    CarriageReturn,
    Absolute,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Resolution {
    FromRemembered,
    DotGents,
    Unreadable,
    Invalid,
    Unresolved,
}

const REMEMBERED_HOME: &str = "/srv/remembered";

fn resolve_in_temp(remembered: Remembered, config_dir: bool, user_home: bool) -> Resolution {
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("config");
    let user = temp.path().join("user");
    fs::create_dir_all(&config).unwrap();
    fs::create_dir_all(&user).unwrap();
    let contents = match remembered {
        Remembered::Absent => None,
        Remembered::Unreadable => {
            fs::create_dir_all(config.join("gents/home")).unwrap();
            None
        }
        Remembered::NewlineOnly => Some("\n"),
        Remembered::Empty => Some(""),
        Remembered::Relative => Some("relative/home\n"),
        Remembered::MultiLine => Some("/a\n/b\n"),
        Remembered::CarriageReturn => Some("/a\r\n"),
        Remembered::Absolute => Some("/srv/remembered\n"),
    };
    if let Some(contents) = contents {
        plant_remembered(&config, contents);
    }
    let resolved = super::default_home_from(
        config_dir.then_some(config.as_path()),
        user_home.then_some(user.as_path()),
    );
    match resolved {
        Ok(home) if home.as_path() == Path::new(REMEMBERED_HOME) => Resolution::FromRemembered,
        Ok(home) if home == user.join(".gents") => Resolution::DotGents,
        Ok(home) => panic!("unexpected home {}", home.display()),
        Err(super::HomeError::RememberedHomeRead { .. }) => Resolution::Unreadable,
        Err(super::HomeError::RememberedHomeInvalid { .. }) => Resolution::Invalid,
        Err(super::HomeError::HomeDirUnresolved) => Resolution::Unresolved,
        Err(error) => panic!("{}", ErrorChain(&error)),
    }
}

#[test]
fn home_resolution_matches_the_lean_model() {
    gents_lean_vocab::families::home_resolution_resolve::replay::<Remembered, Resolution>(|i| {
        resolve_in_temp(i.remembered, i.config_dir, i.user_home)
    });
}

#[test]
fn a_directory_at_the_file_path_is_a_read_error() {
    let config = tempfile::tempdir().unwrap();
    let user = tempfile::tempdir().unwrap();
    let remembered = config.path().join("gents/home");
    std::fs::create_dir_all(&remembered).unwrap();

    let error = super::default_home_from(Some(config.path()), Some(user.path())).unwrap_err();

    assert!(
        matches!(&error, super::HomeError::RememberedHomeRead { path, .. } if *path == remembered),
        "{error:?}"
    );
    assert!(error.to_string().contains(&*remembered.to_string_lossy()));
}

#[test]
fn empty_or_relative_contents_are_invalid() {
    let user = tempfile::tempdir().unwrap();
    for contents in ["", "\n", "relative/home\n", "/a\n/b\n", "/a\r\n"] {
        let config = tempfile::tempdir().unwrap();
        let remembered = plant_remembered(config.path(), contents);

        let error = super::default_home_from(Some(config.path()), Some(user.path())).unwrap_err();

        assert!(
            matches!(&error, super::HomeError::RememberedHomeInvalid { path } if *path == remembered),
            "{contents:?}: {error:?}"
        );
        assert!(error.to_string().contains(&*remembered.to_string_lossy()));
    }
}

#[test]
fn path_with_spaces_round_trips() {
    let config = tempfile::tempdir().unwrap();
    let user = tempfile::tempdir().unwrap();
    let chosen = std::path::Path::new("/srv/my gents home ");

    super::remember_home_in(config.path(), user.path(), chosen).unwrap();
    let resolved = super::default_home_from(Some(config.path()), Some(user.path()));

    assert_eq!(resolved.unwrap(), chosen);
}

#[test]
fn remember_writes_the_absolute_path_at_gents_slash_home() {
    let config = tempfile::tempdir().unwrap();
    let user = tempfile::tempdir().unwrap();
    let remembered = config.path().join("gents/home");

    super::remember_home_in(
        config.path(),
        user.path(),
        std::path::Path::new("/srv/gents"),
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(&remembered).unwrap(),
        "/srv/gents\n"
    );

    super::remember_home_in(config.path(), user.path(), std::path::Path::new("relative")).unwrap();
    assert_eq!(
        std::fs::read_to_string(&remembered).unwrap(),
        format!(
            "{}\n",
            std::env::current_dir().unwrap().join("relative").display()
        )
    );
}

#[test]
fn remember_refuses_a_path_with_a_line_break() {
    let config = tempfile::tempdir().unwrap();
    let user = tempfile::tempdir().unwrap();
    for chosen in ["/srv/a\nb", "/srv/a\rb", "/srv/a\n"] {
        let error =
            super::remember_home_in(config.path(), user.path(), std::path::Path::new(chosen))
                .unwrap_err();
        assert!(
            matches!(error, super::HomeError::RememberedHomeWrite { .. }),
            "{chosen:?}: {error:?}"
        );
    }
    assert!(!config.path().join("gents/home").exists());
}

#[test]
fn remembering_dot_gents_removes_the_file() {
    let config = tempfile::tempdir().unwrap();
    let user = tempfile::tempdir().unwrap();
    let dot_gents = user.path().join(".gents");
    let remembered = plant_remembered(config.path(), "/srv/remembered\n");

    super::remember_home_in(config.path(), user.path(), &dot_gents).unwrap();
    assert!(!remembered.exists());

    super::remember_home_in(config.path(), user.path(), &dot_gents)
        .expect("nothing remembered is already the wanted state");
}

use std::sync::{Mutex, MutexGuard};

static FORK_EXCLUSION: Mutex<()> = Mutex::new(());

fn exclusive() -> MutexGuard<'static, ()> {
    FORK_EXCLUSION
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[test]
fn a_second_holder_cannot_lock_a_store() {
    let _exclusive = exclusive();
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let data = default_data_dir(&home);
    fs::create_dir_all(&data).unwrap();

    let held = lock_store(&home, &data).expect("the first holder locks the store");
    let error = lock_store(&home, &data)
        .expect_err("a second holder must not open the same store")
        .to_string();
    assert!(error.contains("already using"), "{error}");
    assert!(
        error.contains(&format!("process {}", std::process::id())),
        "{error}"
    );
    assert!(
        error.contains("gents runtime service stop --home"),
        "{error}"
    );

    drop(held);
    lock_store(&home, &data).expect("the lock is released with its holder");
}

#[test]
fn a_held_store_lock_is_classified_with_its_home_and_holder() {
    let _guard = exclusive();
    let home = tempfile::tempdir().unwrap();
    let data = home.path().join("data");
    std::fs::create_dir_all(&data).unwrap();

    let _held = lock_store(home.path(), &data).unwrap();
    let error = lock_store(home.path(), &data).unwrap_err();

    let held = error
        .lock_held()
        .expect("a contended store lock is classified, not just described");
    assert_eq!(held.home, home.path());
    assert_eq!(held.holder_pid, Some(std::process::id()));
}

#[cfg(unix)]
#[test]
fn every_alias_of_a_store_takes_the_same_lock() {
    let _exclusive = exclusive();
    let temp = tempfile::tempdir().unwrap();
    let real = temp.path().join("real-data");
    fs::create_dir_all(&real).unwrap();
    let link = temp.path().join("link-data");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    let held = lock_store(temp.path(), &real).unwrap();
    assert!(
        lock_store(temp.path(), &link).is_err(),
        "a symlinked data directory is the same store"
    );
    assert!(
        lock_store(temp.path(), &real.join("..").join("real-data")).is_err(),
        "a non-canonical path is the same store"
    );
    drop(held);

    let current = lock_store(temp.path(), &real.join(".")).unwrap();
    assert_eq!(
        current.path(),
        fs::canonicalize(temp.path())
            .unwrap()
            .join("real-data.lock")
    );
}

#[test]
fn a_home_lock_without_a_store_excludes_the_store_created_later() {
    let _exclusive = exclusive();
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join(".gents");
    fs::create_dir_all(&home).unwrap();
    let held = lock_home_store(&home).unwrap();
    assert!(
        !default_data_dir(&home).exists(),
        "locking creates no store"
    );

    fs::create_dir(default_data_dir(&home)).unwrap();
    assert!(
        lock_store(&home, &default_data_dir(&home)).is_err(),
        "an opener that creates the store meets the same lock"
    );
    assert_eq!(
        held.path(),
        fs::canonicalize(&home).unwrap().join("data.lock")
    );
    drop(held);
    lock_store(&home, &default_data_dir(&home)).unwrap();
}

#[cfg(unix)]
struct BlockedChild {
    pid: libc::pid_t,
    release: libc::c_int,
}

#[cfg(unix)]
impl BlockedChild {
    fn release(mut self) -> libc::c_int {
        self.release_and_reap()
    }

    fn release_and_reap(&mut self) -> libc::c_int {
        let mut status = 0;
        if self.release >= 0 {
            unsafe { libc::close(self.release) };
            self.release = -1;
            while unsafe { libc::waitpid(self.pid, &mut status, 0) } == -1
                && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
            {
            }
        }
        status
    }
}

#[cfg(unix)]
impl Drop for BlockedChild {
    fn drop(&mut self) {
        self.release_and_reap();
    }
}

#[test]
fn a_store_outside_the_home_does_not_exclude_the_home_default_store() {
    let _exclusive = exclusive();
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join(".gents");
    fs::create_dir_all(&home).unwrap();
    let outside = temp.path().join("elsewhere-data");
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(default_data_dir(&home)).unwrap();

    let held = lock_store(&home, &outside).unwrap();
    assert_eq!(
        held.path(),
        fs::canonicalize(temp.path())
            .unwrap()
            .join("elsewhere-data.lock")
    );
    let home_store = lock_store(&home, &default_data_dir(&home))
        .expect("a store outside the home leaves the home store free");
    assert_ne!(held.path(), home_store.path());
}

#[cfg(unix)]
#[test]
fn dropping_the_store_lock_releases_it_even_before_a_forked_child_execs() {
    use std::ffi::CString;

    let _exclusive = exclusive();
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    fs::create_dir_all(&data).unwrap();
    let held = lock_store(temp.path(), &data).unwrap();

    // The child can make only async-signal-safe calls between fork and exec.
    let program = CString::new("/usr/bin/true").unwrap();
    let argv = [program.as_ptr(), std::ptr::null()];
    let mut go = [0; 2];
    assert_eq!(unsafe { libc::pipe(go.as_mut_ptr()) }, 0);
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        unsafe {
            libc::close(go[1]);
            let mut byte = 0u8;
            while libc::read(go[0], (&mut byte as *mut u8).cast(), 1) == -1
                && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
            {
            }
            libc::execv(program.as_ptr(), argv.as_ptr());
            libc::_exit(127);
        }
    }
    unsafe { libc::close(go[0]) };
    if pid < 0 {
        unsafe { libc::close(go[1]) };
        panic!("fork failed: {}", std::io::Error::last_os_error());
    }
    let child = BlockedChild {
        pid,
        release: go[1],
    };

    let error = lock_store(temp.path(), &data)
        .expect_err("the parent still holds the lock")
        .to_string();
    assert!(
        error.contains(&format!("process {}", std::process::id())),
        "the holder is recorded as this process: {error}"
    );

    drop(held);
    let reacquired = lock_store(temp.path(), &data)
        .expect("the child cannot retain a lock its parent explicitly released");
    let status = child.release();
    assert!(
        libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
        "the child exec'd: {status}"
    );
    assert!(
        lock_store(temp.path(), &data).is_err(),
        "child exec must not release the new owner's lock"
    );
    drop(reacquired);
    lock_store(temp.path(), &data).expect("the new owner released its lock");
}

#[test]
fn archive_moves_the_bootstrap_reservation_with_the_store() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    write(&home.join("data/MANIFEST"), "store");
    write(&home.join("init.json"), "{}");
    write(&home.join(BOOTSTRAP_CONSUMED_FILE_NAME), "");
    write(&home.join(SERVICE_UPDATES_DIR_NAME).join("receipt"), "kept");
    write(&home.join("data.lock"), "");
    let entries = home_entries(&home, &[]).unwrap();
    assert!(
        entries
            .owned
            .contains(&home.join(BOOTSTRAP_CONSUMED_FILE_NAME)),
        "{:#?}",
        entries
    );

    let backup = temp.path().join("home-backup");
    retire_entries(
        &[RetireGroup {
            name: "home",
            entries: &entries.owned,
        }],
        RetireDisposition::Archive { backup: &backup },
    )
    .unwrap();

    assert!(backup
        .join("home")
        .join(BOOTSTRAP_CONSUMED_FILE_NAME)
        .exists());
    assert!(!home.join(BOOTSTRAP_CONSUMED_FILE_NAME).exists());
    assert!(home.join(SERVICE_UPDATES_DIR_NAME).join("receipt").exists());
    assert!(home.join("data.lock").exists());
}

#[nuclei::test]
async fn an_opener_waits_for_a_declared_release_and_refuses_a_serving_holder() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    fs::create_dir_all(&data).unwrap();
    let held = lock_store(temp.path(), &data).unwrap();

    let refused = acquire_store(temp.path(), &data, std::time::Duration::from_secs(30))
        .await
        .unwrap_err();
    let HomeError::LockHeld(refused) = refused else {
        panic!("a serving holder is refused: {refused:?}");
    };
    assert!(!refused.releasing);
    assert_eq!(refused.holder_pid, Some(std::process::id()));
    assert!(refused.to_string().contains("is already using"));

    held.declare_releasing().unwrap();
    assert!(matches!(
        try_store(temp.path(), &data).unwrap(),
        StoreAttempt::Wait(_)
    ));
    let released = held.release_notice();
    let opener = nuclei::spawn({
        let home = temp.path().to_path_buf();
        let data = data.clone();
        async move { acquire_store(&home, &data, std::time::Duration::from_secs(30)).await }
    });
    drop(held);
    released.released().await;
    let reopened = opener.join().await.unwrap().unwrap();
    assert!(matches!(
        try_store(temp.path(), &data).unwrap(),
        StoreAttempt::Refused(_)
    ));
    drop(reopened);
}

#[nuclei::test]
async fn a_holder_still_releasing_at_the_openers_deadline_is_reported_as_shutting_down() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    fs::create_dir_all(&data).unwrap();
    let held = lock_store(temp.path(), &data).unwrap();
    held.declare_releasing().unwrap();
    let past_deadline = acquire_store(temp.path(), &data, std::time::Duration::ZERO)
        .await
        .unwrap_err();
    let HomeError::LockHeld(past_deadline) = past_deadline else {
        panic!("a holder still releasing at the deadline is reported: {past_deadline:?}");
    };
    assert!(past_deadline.releasing);
    assert_eq!(past_deadline.holder_pid, Some(std::process::id()));
    assert!(past_deadline.to_string().contains("still shutting down"));
    drop(held);
}

#[nuclei::test]
async fn a_release_notice_resolves_only_after_the_lock_is_free() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    fs::create_dir_all(&data).unwrap();
    let held = lock_store(temp.path(), &data).unwrap();
    let released = held.release_notice();
    let observed = nuclei::spawn({
        let home = temp.path().to_path_buf();
        let data = data.clone();
        async move {
            released.released().await;
            lock_store(&home, &data).map(drop)
        }
    });
    drop(held);
    observed.join().await.unwrap().unwrap();
}

const HOLDER_CHILD: &str = "GENTS_STORE_HANDOFF_HOLDER_CHILD";

/// A holder that dies without releasing (killed while it serves) never
/// excludes the next opener: the kernel drops the OS lock with the process.
#[nuclei::test]
async fn a_holder_that_dies_without_releasing_leaves_the_store_free() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    fs::create_dir_all(&data).unwrap();
    let mut child = nuclei::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "local::home::tests::store_handoff_holder_child",
            "--nocapture",
            "--include-ignored",
        ])
        .env(HOLDER_CHILD, temp.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = nuclei::io::AsyncBufReadExt::lines(nuclei::io::BufReader::new(
        child.stdout.take().unwrap(),
    ));
    while let Some(line) = lines.next_line().await.unwrap() {
        if line == "holding" {
            break;
        }
    }
    let StoreAttempt::Refused(held) = try_store(temp.path(), &data).unwrap() else {
        panic!("the child serves the store");
    };
    assert_eq!(held.holder_pid, Some(child.id()));
    child.kill().await.unwrap();
    drop(lock_store(temp.path(), &data).expect("a dead holder keeps nothing"));
}

#[test]
#[ignore = "the holder process of a_holder_that_dies_without_releasing_leaves_the_store_free"]
fn store_handoff_holder_child() {
    use std::io::{BufRead as _, Write as _};
    let Some(home) = std::env::var_os(HOLDER_CHILD) else {
        return;
    };
    let home = std::path::PathBuf::from(home);
    let _held = lock_store(&home, &home.join("data")).unwrap();
    println!("holding");
    std::io::stdout().flush().unwrap();
    let mut line = String::new();
    let _ = std::io::stdin().lock().read_line(&mut line);
}

/// Lean `StoreHandoff.decide`, replayed against real lock files: a free store,
/// one held by a serving or releasing runtime, one held by an active or
/// releasing CLI command, and one whose header is empty/unpublished (`unknown`).
#[test]
fn generated_store_handoff_decisions_match_the_lock_owner() {
    gents_lean_vocab::families::store_handoff_decisions::replay::<String, String>(|i| {
        use std::io::Write as _;
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        fs::create_dir_all(&data).unwrap();
        let (held, raw_unknown) = if !i.held {
            (None, None)
        } else if i.holder_kind == "unknown" {
            let lock_path = temp.path().join("data.lock");
            let file = open_runtime_lock(&lock_path).unwrap();
            let mut raw = crate::local::file_lock::FileLock::exclusive(file).unwrap();
            raw.file_mut().set_len(0).unwrap();
            if i.releasing {
                raw.file_mut().write_all(b"\nreleasing\n").unwrap();
                raw.file_mut().flush().unwrap();
            }
            (None, Some(raw))
        } else {
            let holder = match i.holder_kind.as_str() {
                "runtime" => StoreHolder::runtime(),
                "cli" => StoreHolder::cli(Some("gents utils debug request show".to_owned())),
                other => panic!("unexpected holder kind: {other}"),
            };
            let lock = lock_store_as(temp.path(), &data, &holder).unwrap();
            if i.releasing {
                lock.declare_releasing().unwrap();
            }
            (Some(lock), None)
        };
        let decision = match try_store(temp.path(), &data).unwrap() {
            StoreAttempt::Acquired(_) => "acquire",
            StoreAttempt::Wait(_) => "wait",
            StoreAttempt::Refused(_) => "refuse",
        };
        drop(held);
        drop(raw_unknown);
        decision.to_owned()
    });
}

/// Lean `StoreHandoff.decideHeld`, replayed against `decide_held`.
#[test]
fn generated_store_handoff_decide_held_matches_lean() {
    gents_lean_vocab::families::store_handoff_decide_held::replay::<String, String>(|i| {
        let kind = match i.kind.as_str() {
            "runtime" => StoreHolderKind::Runtime,
            "cli" => StoreHolderKind::Cli,
            "unknown" => StoreHolderKind::Unknown,
            other => panic!("unexpected holder kind: {other}"),
        };
        match super::lock::decide_held(kind, i.releasing) {
            super::lock::HeldDecision::Wait => "wait".to_owned(),
            super::lock::HeldDecision::Refuse => "refuse".to_owned(),
        }
    });
}

#[test]
fn holder_command_sanitization_strips_controls_and_bounds_multibyte_utf8() {
    let newline_injected = StoreHolder::cli(Some("gents\tutils\ndebug\rshow".to_owned()));
    assert_eq!(newline_injected.kind(), StoreHolderKind::Cli);
    assert_eq!(newline_injected.command(), Some("gents utils debug show"));

    let oversized = StoreHolder::cli(Some("é".repeat(100)));
    let truncated = oversized.command().expect("non-empty UTF-8 command");
    assert!(truncated.len() <= 128);
    assert!(truncated.chars().all(|c| c == 'é'));
}

#[test]
fn leftover_trailing_bytes_after_newline_do_not_count_as_releasing() {
    use std::io::Write as _;
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    fs::create_dir_all(&data).unwrap();
    let lock_path = temp.path().join("data.lock");
    let file = open_runtime_lock(&lock_path).unwrap();
    let mut raw = crate::local::file_lock::FileLock::exclusive(file).unwrap();
    raw.file_mut().set_len(0).unwrap();
    write!(
        raw.file_mut(),
        "{} runtime\nleftover-trailing-bytes",
        std::process::id()
    )
    .unwrap();
    raw.file_mut().flush().unwrap();

    let StoreAttempt::Refused(held) = try_store(temp.path(), &data).unwrap() else {
        panic!("leftover trailing bytes must not turn a serving runtime into releasing");
    };
    assert_eq!(held.holder_kind, StoreHolderKind::Runtime);
    assert!(!held.releasing);
    drop(raw);
}

#[cfg(unix)]
#[test]
fn a_stale_dead_pid_runtime_header_is_classified_as_unknown_and_waits() {
    use std::io::Write as _;
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    fs::create_dir_all(&data).unwrap();

    // Spawn and reap a short-lived child so we have a guaranteed-dead PID.
    let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
    let dead_pid = child.id();
    assert!(child.wait().unwrap().success());

    let lock_path = temp.path().join("data.lock");
    let file = open_runtime_lock(&lock_path).unwrap();
    let mut raw = crate::local::file_lock::FileLock::exclusive(file).unwrap();
    raw.file_mut().set_len(0).unwrap();
    writeln!(raw.file_mut(), "{dead_pid} runtime").unwrap();
    raw.file_mut().flush().unwrap();

    let StoreAttempt::Wait(held) = try_store(temp.path(), &data).unwrap() else {
        panic!("a dead-PID runtime header must wait instead of refusing");
    };
    assert_eq!(held.holder_kind, StoreHolderKind::Unknown);
    assert_eq!(held.holder_pid, Some(dead_pid));
    drop(raw);
}

#[nuclei::test]
async fn a_runtime_opener_waits_for_a_cli_holder_and_names_it_on_timeout() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    fs::create_dir_all(&data).unwrap();

    let cli_holder = StoreHolder::cli(Some("gents utils debug request show\nextra".to_owned()));
    assert_eq!(
        cli_holder.command(),
        Some("gents utils debug request show extra")
    );
    let held = lock_store_as(temp.path(), &data, &cli_holder).unwrap();
    let lock_path = held.path().to_path_buf();

    // Non-blocking lock probe names the CLI command and process, never "another Gents runtime".
    let probe_err = lock_store(temp.path(), &data).unwrap_err();
    let HomeError::LockHeld(probe_held) = probe_err else {
        panic!("expected LockHeld: {probe_err:?}");
    };
    assert_eq!(probe_held.holder_kind, StoreHolderKind::Cli);
    assert_eq!(probe_held.holder_pid, Some(std::process::id()));
    assert_eq!(
        probe_held.holder_command.as_deref(),
        Some("gents utils debug request show extra")
    );
    assert!(!probe_held.releasing);
    assert!(!probe_held.is_serving_runtime());
    let rendered = probe_held.to_string();
    assert!(rendered.contains("Gents CLI command"), "{rendered}");
    assert!(
        rendered.contains("gents utils debug request show extra"),
        "{rendered}"
    );
    assert!(rendered.contains("already using"), "{rendered}");
    assert!(!rendered.contains("another Gents runtime"), "{rendered}");

    // Zero-budget acquire returns immediately without spawning a competing waiter thread.
    let timeout_err = acquire_store(temp.path(), &data, std::time::Duration::ZERO)
        .await
        .unwrap_err();
    let HomeError::LockHeld(timed_out) = timeout_err else {
        panic!("expected LockHeld on timeout: {timeout_err:?}");
    };
    assert_eq!(timed_out.holder_kind, StoreHolderKind::Cli);
    assert!(
        timed_out.to_string().contains("Gents CLI command"),
        "{timed_out}"
    );

    // A runtime opener with budget waits until the CLI holder releases and wins the store.
    let released = held.release_notice();
    let opener = nuclei::spawn({
        let home = temp.path().to_path_buf();
        let data = data.clone();
        async move { acquire_store(&home, &data, crate::test_support::UNREACHED_DEADLINE).await }
    });
    drop(held);
    released.released().await;
    let runtime_lock = opener.join().await.unwrap().unwrap();
    let second = lock_store(temp.path(), &data).unwrap_err();
    let HomeError::LockHeld(runtime_held) = second else {
        panic!("expected runtime LockHeld: {second:?}");
    };
    assert_eq!(runtime_held.holder_kind, StoreHolderKind::Runtime);
    assert!(runtime_held.is_serving_runtime());
    assert!(
        runtime_held.to_string().contains("another Gents runtime"),
        "{runtime_held}"
    );
    // Dropping cleanly clears the header so no stale `runtime` bytes remain.
    drop(runtime_lock);
    assert_eq!(fs::read(&lock_path).unwrap(), b"");
}

#[nuclei::test]
async fn runtime_startup_probe_and_wait_follow_exclusive_reservation() {
    use std::future::Future as _;
    use std::task::{Context, Poll};

    let home = tempfile::tempdir().unwrap();
    assert!(
        !is_runtime_startup_reserved(home.path()).unwrap(),
        "an unreserved home has no startup reservation"
    );
    assert!(
        !home.path().join(RUNTIME_STARTUP_LOCK_FILE_NAME).exists(),
        "probing must not create runtime-startup.lock"
    );

    let reservation = reserve_runtime_startup(home.path()).await.unwrap();
    assert!(is_runtime_startup_reserved(home.path()).unwrap());

    let mut waiter = Box::pin(wait_for_runtime_startup(home.path()));
    let waker = futures::task::noop_waker();
    let mut cx = Context::from_waker(&waker);
    assert!(
        matches!(waiter.as_mut().poll(&mut cx), Poll::Pending),
        "wait_for_runtime_startup must stay pending while the reservation is held"
    );

    drop(reservation);
    waiter
        .await
        .expect("wait_for_runtime_startup resolves once reservation drops");
    assert!(!is_runtime_startup_reserved(home.path()).unwrap());
}

/// Lean `StoreHandoff.mayRelease`, replayed against real lock files: a store
/// lock dropped while a storage engine holds the data directory's own lock
/// stays held, declared releasing, until that engine lets go, and only then
/// is the store free and its release notice resolved.
#[nuclei::test]
async fn generated_store_handoff_release_waits_for_the_engine_directory() {
    let mut observed = Vec::new();
    for directory_held in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        fs::create_dir_all(&data).unwrap();
        let engine = directory_held.then(|| {
            let file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(data.join("LOCK"))
                .unwrap();
            crate::local::file_lock::FileLock::exclusive(file).unwrap()
        });
        let held = lock_store(temp.path(), &data).unwrap();
        let released = held.release_notice();
        drop(held);
        let attempt = try_store(temp.path(), &data).unwrap();
        observed.push((directory_held, matches!(attempt, StoreAttempt::Acquired(_))));
        if engine.is_some() {
            assert!(
                matches!(attempt, StoreAttempt::Wait(_)),
                "a store held for its engine is declared releasing: {attempt:?}"
            );
        }
        drop(attempt);
        drop(engine);
        released.released().await;
        drop(lock_store(temp.path(), &data).expect("a released store is free"));
    }
    gents_lean_vocab::families::store_handoff_release::replay(|i| {
        observed
            .iter()
            .find(|(held, _)| *held == i.directory_held)
            .map(|(_, free)| *free)
            .expect("every modeled directory state was observed")
    });
}

#[cfg(unix)]
fn engine_lock(data: &std::path::Path) -> std::fs::File {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(data.join("LOCK"))
        .unwrap()
}

#[cfg(unix)]
fn compiled_queries_lock(data: &std::path::Path) -> std::fs::File {
    let cache_dir = db::compiled_queries::cache_dir_in(data);
    fs::create_dir_all(&cache_dir).unwrap();
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(cache_dir.join(".sgax.lock"))
        .unwrap()
}

/// While `<data>/LOCK` is already free, a still-held compiled-query cache lock
/// (`<data>/compiled-queries/.sgax.lock`) blocks a real `defra_node` open with
/// "cache directory is locked by another process". `wait_for_engine_release`
/// must wait until `.sgax.lock` drops as well (`tla/StoreDirectoryLocks.tla`).
#[cfg(unix)]
#[nuclei::test]
async fn engine_release_waiter_blocks_until_compiled_queries_lock_drops() {
    use std::future::Future as _;
    use std::task::{Context, Poll};

    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    fs::create_dir(&data).unwrap();
    let _store_lock = lock_store(temp.path(), &data).unwrap();

    // Evidences the external premise: holding `.sgax.lock` while `LOCK` is free
    // makes `defra_node::Node::builder().data_path(&data).build()` fail with the
    // exact compiled-queries lock error.
    let cache_lock =
        crate::local::file_lock::FileLock::exclusive(compiled_queries_lock(&data)).unwrap();
    let refused = defra_node::Node::builder()
        .data_path(&data)
        .with_storage_backend(defra_node::StorageBackend::Regolith)
        .build()
        .await
        .err()
        .expect("a held compiled-queries lock must refuse a new node build");
    assert!(
        refused
            .to_string()
            .contains("cache directory is locked by another process"),
        "{refused}"
    );

    let mut waiter = Box::pin(wait_for_engine_release(&data));
    let waker = futures::task::noop_waker();
    let mut cx = Context::from_waker(&waker);
    assert!(
        matches!(waiter.as_mut().poll(&mut cx), Poll::Pending),
        "wait_for_engine_release must block while compiled-queries/.sgax.lock is held"
    );

    drop(cache_lock);
    waiter
        .await
        .expect("engine release waiter resolves after compiled-queries lock drops");
    let node = defra_node::Node::builder()
        .data_path(&data)
        .with_storage_backend(defra_node::StorageBackend::Regolith)
        .build()
        .await
        .expect("node opens as soon as wait_for_engine_release resolves");
    node.shutdown().await.unwrap();
    drop(node);
    wait_for_engine_release(&data).await.unwrap();
}

/// Dropping `StoreLock` while `<data>/LOCK` is free but
/// `<data>/compiled-queries/.sgax.lock` is still held keeps the store lock
/// held and declared releasing until the compiled-query cache lock drops
/// (`StoreHandoff.mayRelease`, `tla/StoreDirectoryLocks.tla`).
#[cfg(unix)]
#[nuclei::test]
async fn store_lock_release_waits_for_compiled_queries_lock() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    fs::create_dir_all(&data).unwrap();
    let cache_lock =
        crate::local::file_lock::FileLock::exclusive(compiled_queries_lock(&data)).unwrap();
    let held = lock_store(temp.path(), &data).unwrap();
    let released = held.release_notice();
    drop(held);

    let attempt = try_store(temp.path(), &data).unwrap();
    assert!(
        matches!(attempt, StoreAttempt::Wait(_)),
        "a store held for its compiled-queries cache must stay declared releasing: {attempt:?}"
    );
    drop(attempt);
    drop(cache_lock);
    released.released().await;
    drop(lock_store(temp.path(), &data).expect("a released store is free"));
}

/// An expired build waiting on `.sgax.lock` leaves an abandoned waiter that
/// both a retry and `StoreLock::drop` join before observing or releasing.
#[cfg(unix)]
#[nuclei::test]
async fn build_retry_and_store_release_join_abandoned_compiled_queries_waiter() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    fs::create_dir_all(&data).unwrap();
    let held = lock_store(temp.path(), &data).unwrap();
    let cache_lock =
        crate::local::file_lock::FileLock::exclusive(compiled_queries_lock(&data)).unwrap();
    let abandoned =
        super::lock::wait_for_engine_release_within(&data, std::time::Duration::from_millis(20))
            .await;
    assert!(
        matches!(abandoned, Err(super::HomeError::EngineStillOpen { .. })),
        "{abandoned:?}"
    );
    assert!(super::lock::has_release_waiter(&data));
    drop(cache_lock);
    super::lock::wait_for_engine_release_within(&data, std::time::Duration::from_secs(30))
        .await
        .expect("the retry joins the abandoned compiled-queries waiter");
    assert!(!super::lock::has_release_waiter(&data));

    let cache_lock =
        crate::local::file_lock::FileLock::exclusive(compiled_queries_lock(&data)).unwrap();
    let abandoned =
        super::lock::wait_for_engine_release_within(&data, std::time::Duration::from_millis(20))
            .await;
    assert!(
        matches!(abandoned, Err(super::HomeError::EngineStillOpen { .. })),
        "{abandoned:?}"
    );
    let released = held.release_notice();
    drop(held);
    drop(cache_lock);
    released.released().await;
    assert!(!super::lock::has_release_waiter(&data));
    drop(lock_store(temp.path(), &data).expect("a released store is free"));
}

/// An expired build leaves its waiter blocked on the engine's lock. The next
/// build joins that waiter before it observes the directory, so it never
/// starts a second waiter and never opens over one that still holds the lock.
#[cfg(unix)]
#[nuclei::test]
async fn a_build_retry_joins_the_release_waiter_a_deadline_abandoned() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    fs::create_dir_all(&data).unwrap();
    let engine = crate::local::file_lock::FileLock::exclusive(engine_lock(&data)).unwrap();
    let abandoned =
        super::lock::wait_for_engine_release_within(&data, std::time::Duration::from_millis(20))
            .await;
    assert!(
        matches!(abandoned, Err(super::HomeError::EngineStillOpen { .. })),
        "{abandoned:?}"
    );
    assert!(super::lock::has_release_waiter(&data));
    drop(engine);
    super::lock::wait_for_engine_release_within(&data, std::time::Duration::from_secs(30))
        .await
        .expect("the retry joins the abandoned waiter");
    assert!(!super::lock::has_release_waiter(&data));
    crate::local::file_lock::FileLock::try_exclusive(engine_lock(&data))
        .expect("the joined waiter holds nothing");
}

/// The store lock's release joins the waiter an expired build abandoned before
/// it lets go, so the next holder never races a waiter of this one.
#[cfg(unix)]
#[nuclei::test]
async fn a_store_release_joins_the_release_waiter_a_deadline_abandoned() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    fs::create_dir_all(&data).unwrap();
    let held = lock_store(temp.path(), &data).unwrap();
    let engine = crate::local::file_lock::FileLock::exclusive(engine_lock(&data)).unwrap();
    let abandoned =
        super::lock::wait_for_engine_release_within(&data, std::time::Duration::from_millis(20))
            .await;
    assert!(
        matches!(abandoned, Err(super::HomeError::EngineStillOpen { .. })),
        "{abandoned:?}"
    );
    let released = held.release_notice();
    drop(held);
    drop(engine);
    released.released().await;
    assert!(
        !super::lock::has_release_waiter(&data),
        "the release joined the abandoned waiter"
    );
    drop(lock_store(temp.path(), &data).expect("a released store is free"));
}

/// Regression for `MCStoreReopenCancelLosesWaiter`: cancelling a retry that is
/// joining an abandoned waiter must leave that waiter registered so a later
/// open or `StoreLock::drop` still joins it.
#[cfg(unix)]
#[nuclei::test]
async fn cancelling_an_abandoned_waiter_join_keeps_the_waiter_registered() {
    use std::future::Future as _;
    use std::task::{Context, Poll};

    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    fs::create_dir_all(&data).unwrap();
    let engine = crate::local::file_lock::FileLock::exclusive(engine_lock(&data)).unwrap();
    let abandoned =
        super::lock::wait_for_engine_release_within(&data, std::time::Duration::ZERO).await;
    assert!(
        matches!(abandoned, Err(super::HomeError::EngineStillOpen { .. })),
        "{abandoned:?}"
    );
    assert!(super::lock::has_release_waiter(&data));

    {
        let mut joining = Box::pin(super::lock::wait_for_engine_release_within(
            &data,
            crate::test_support::UNREACHED_DEADLINE,
        ));
        let waker = futures::task::noop_waker();
        let mut cx = Context::from_waker(&waker);
        assert!(
            matches!(joining.as_mut().poll(&mut cx), Poll::Pending),
            "joining an abandoned waiter must block while LOCK is held"
        );
    }

    assert!(
        super::lock::has_release_waiter(&data),
        "cancelling the join must not remove the live waiter from release_waiters()"
    );
    drop(engine);
    super::lock::wait_for_engine_release_within(&data, crate::test_support::UNREACHED_DEADLINE)
        .await
        .expect("a later retry still joins the registered abandoned waiter");
    assert!(!super::lock::has_release_waiter(&data));
}

/// Guards attached via `StoreLock::hold_until_released` (such as a fixture's
/// `TempDir` and `TemplateLease`) stay alive until every held directory lock
/// has released and drop before `release_notice` resolves.
#[cfg(unix)]
#[nuclei::test]
async fn store_lock_release_guards_wait_for_directory_locks() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    struct DropFlag(Arc<AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    fs::create_dir_all(&data).unwrap();
    let engine = crate::local::file_lock::FileLock::exclusive(engine_lock(&data)).unwrap();
    let mut held = lock_store(temp.path(), &data).unwrap();
    let released_guard = Arc::new(AtomicBool::new(false));
    held.hold_until_released(DropFlag(Arc::clone(&released_guard)));
    let notice = held.release_notice();
    drop(held);

    assert!(
        !released_guard.load(Ordering::Acquire),
        "release guard must not drop while directory LOCK is still held"
    );
    drop(engine);
    notice.released().await;
    assert!(
        released_guard.load(Ordering::Acquire),
        "release guard must drop before StoreRelease resolves"
    );
}

#[test]
fn home_entries_retires_peer_key_staging_tmp_and_retains_locks() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let p2p_tmp = home.join(format!(
        "{P2P_SECRET_KEY_FILE_NAME}.0123456789abcdef0123456789abcdef.tmp"
    ));
    let hub_tmp = home.join(format!(
        "{HUB_SECRET_KEY_FILE_NAME}.fedcba9876543210fedcba9876543210.tmp"
    ));
    let p2p_lock = home.join(P2P_SECRET_KEY_LOCK_FILE_NAME);
    let hub_lock = home.join(HUB_SECRET_KEY_LOCK_FILE_NAME);
    let unrelated = home.join("p2p-secret-key.notes.tmp");
    for path in [&p2p_tmp, &hub_tmp, &p2p_lock, &hub_lock, &unrelated] {
        fs::write(path, b"fixture").unwrap();
    }
    let entries = home_entries(home, &[]).unwrap();
    assert!(entries.owned.contains(&p2p_tmp));
    assert!(entries.owned.contains(&hub_tmp));
    assert!(entries.retained.contains(&p2p_lock));
    assert!(entries.retained.contains(&hub_lock));
    assert!(entries.retained.contains(&unrelated));
}

#[test]
fn store_compatibility_refuses_legacy_32_byte_peer_keys_without_modifying_them() {
    use crate::local::store_compat::{store_compatibility_from_files, StoreCompatibility};
    use gents_protocol::operations::install_repair::{IncompatibleStore, IncompatibleStoreKind};

    for name in [P2P_SECRET_KEY_FILE_NAME, HUB_SECRET_KEY_FILE_NAME] {
        let temp = tempfile::tempdir().unwrap();
        let key = temp.path().join(name);
        let original = [0x2a_u8; 32];
        fs::write(&key, original).unwrap();
        assert_eq!(
            store_compatibility_from_files(temp.path()).unwrap(),
            Some(StoreCompatibility::Refused(IncompatibleStore {
                kind: IncompatibleStoreKind::LegacyPeerKey,
                data_path: key.clone(),
            }))
        );
        assert_eq!(fs::read(&key).unwrap(), original);

        fs::write(&key, [0x2a_u8; 64]).unwrap();
        assert_eq!(
            store_compatibility_from_files(temp.path()).unwrap(),
            Some(StoreCompatibility::Absent)
        );
    }
}

#[nuclei::test(threads = 2)]
async fn foreign_version_store_takes_precedence_over_legacy_peer_key() {
    use crate::local::store_compat::{check_home_store, StoreCompatibility};
    use gents_protocol::operations::install_repair::{IncompatibleStore, IncompatibleStoreKind};

    let temp = tempfile::tempdir().unwrap();
    let data = default_data_dir(temp.path());
    fs::create_dir_all(&data).unwrap();
    fs::write(data.join("MANIFEST"), b"REGOMAN").unwrap();
    fs::write(
        data.join(format!(
            "{}{}",
            crate::local::store_migration::MARKER_PREFIX,
            crate::local::store_migration::LINEAGE_VERSION + 1
        )),
        b"",
    )
    .unwrap();
    fs::write(temp.path().join(P2P_SECRET_KEY_FILE_NAME), [0x2a_u8; 32]).unwrap();

    assert_eq!(
        check_home_store(temp.path()).await.unwrap(),
        StoreCompatibility::Refused(IncompatibleStore {
            kind: IncompatibleStoreKind::ForeignVersion,
            data_path: data,
        })
    );
}
