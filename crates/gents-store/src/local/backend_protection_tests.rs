use super::backend_protection::ProtectedBackendStore;
use super::{home, store_key::StoreKey};
use crate::identity::NodeIdentity;
use anyhow::Context;

/// A store whose signed requests and messages hold their files' bytes carries
/// the previous lineage marker. It is refused as an older home before any node
/// opens it.
#[nuclei::test]
async fn a_store_with_the_previous_lineage_marker_is_refused_unopened() -> anyhow::Result<()> {
    use super::backend_protection::{BackendProtectionError, PROVENANCE_MARKER};
    let directory = tempfile::tempdir()?;
    let home = directory.path().to_owned();
    let data = fresh_protected_store(&home).await?;
    assert!(PROVENANCE_MARKER.ends_with("-v4"));
    let manifest = data.join(super::store_migration::STORE_MANIFEST_FILE);
    let manifest_bytes = std::fs::read(&manifest)?;
    std::fs::remove_file(&manifest)?;
    std::fs::rename(
        data.join(PROVENANCE_MARKER),
        data.join(".gents-private-backend-v3"),
    )?;
    let before = store_bytes(&home)?;
    assert!(before
        .iter()
        .any(|(path, _)| path == &home.join("data.lock")));

    let refused = super::backend_protection::refuse_other_lineage(&data)
        .expect_err("the previous lineage is not this version's");
    assert!(
        matches!(refused, BackendProtectionError::MissingProvenance),
        "{refused:?}"
    );
    let message = refused.to_string();
    assert!(
        message.contains("Back up or move the home aside"),
        "{message}"
    );
    assert!(
        message.contains("cannot carry the older home's documents"),
        "{message}"
    );
    assert!(!message.contains("export it first"), "{message}");
    let store = super::storage_backend::incompatible_store(&refused, &data)
        .context("the refusal is reported as an incompatible store")?;
    assert_eq!(
        store.kind,
        gents_protocol::operations::install_repair::IncompatibleStoreKind::UnknownLineage
    );
    assert!(store.kind.made_by_older_version());
    assert_eq!(
        store_bytes(&home)?,
        before,
        "the refused home is byte-identical"
    );

    // A store with this version's marker and manifest, and one with no marker,
    // pass to the lock.
    std::fs::write(&manifest, &manifest_bytes)?;
    std::fs::rename(
        data.join(".gents-private-backend-v3"),
        data.join(PROVENANCE_MARKER),
    )?;
    super::backend_protection::refuse_other_lineage(&data)?;
    std::fs::remove_file(data.join(PROVENANCE_MARKER))?;
    super::backend_protection::refuse_other_lineage(&data)?;
    Ok(())
}

/// A fresh protected store at `home` and the lock it is held under.
struct LockedStore {
    data: std::path::PathBuf,
    lock: home::StoreLock,
    key: StoreKey,
    node: std::sync::Arc<dyn NodeIdentity>,
}

async fn locked_fresh_store(home: &std::path::Path) -> anyhow::Result<LockedStore> {
    let data = home.join("data");
    let (lock_home, lock_data) = (home.to_owned(), data.clone());
    let lock = nuclei::task::spawn_blocking(move || {
        std::fs::create_dir_all(&lock_data)?;
        Ok::<_, anyhow::Error>(home::lock_store(&lock_home, &lock_data)?)
    })
    .await?;
    let key = StoreKey::from_host(&[7; 32])?;
    let identity_path = home.join("node.key");
    let node = nuclei::task::spawn_blocking(
        move || -> anyhow::Result<std::sync::Arc<dyn NodeIdentity>> {
            Ok(std::sync::Arc::new(
                crate::identity::KeyIdentity::load_or_create(identity_path, None)?,
            ))
        },
    )
    .await?;
    let owner_path = home.join("owner.key");
    let owner = nuclei::task::spawn_blocking(move || {
        crate::identity::KeyIdentity::load_or_create(owner_path, None)
    })
    .await?;
    super::backend_protection::FreshBackendStore::observe(&data, &lock)
        .await?
        .initialize(
            &key,
            &node,
            &identity::Did::new(owner.did())?,
            super::document_acp::DocumentAcp::Local,
        )
        .await?;
    Ok(LockedStore {
        data,
        lock,
        key,
        node,
    })
}

async fn fresh_protected_store(home: &std::path::Path) -> anyhow::Result<std::path::PathBuf> {
    Ok(locked_fresh_store(home).await?.data)
}

#[cfg(any(target_vendor = "apple", target_os = "linux"))]
const IDLE_DEFAULT_POOL_CHILD: &str = "GENTS_STORE_IDLE_DEFAULT_POOL_CHILD";
#[cfg(any(target_vendor = "apple", target_os = "linux"))]
const IDLE_DEFAULT_POOL_TEST: &str =
    "local::backend_protection_tests::temporary_store_nodes_leave_no_idle_default_pool";

/// Process-wide default-pool state is what the temporary nodes leak, so the
/// observation runs in a child process where no other test can start one.
#[cfg(any(target_vendor = "apple", target_os = "linux"))]
#[nuclei::test]
async fn temporary_store_nodes_leave_no_idle_default_pool() -> anyhow::Result<()> {
    let directory = match std::env::var_os(IDLE_DEFAULT_POOL_CHILD) {
        Some(home) => {
            let store = locked_fresh_store(std::path::Path::new(&home)).await?;
            assert_no_idle_default_pool("fresh-store initialization");
            let ids = super::document_acp::recorded_policy_ids(&store.data)?;
            assert_eq!(
                super::store_compat::check_copy(&store.data, &store.key, ids).await?,
                None
            );
            assert_no_idle_default_pool("copy check");
            super::storage_backend::refuse_other_version_schema(&store.data, Some(&store.key))
                .await?;
            assert_no_idle_default_pool("other-version schema inspection");
            ProtectedBackendStore::open(&store.data, &store.key, &store.lock)
                .await?
                .preflight(
                    &store.key,
                    &store.node,
                    super::document_acp::DocumentAcp::Local,
                )
                .await?;
            assert_no_idle_default_pool("preflight");
            return Ok(());
        }
        None => tempfile::tempdir()?,
    };
    let output = nuclei::process::Command::new(std::env::current_exe()?)
        .args(["--exact", IDLE_DEFAULT_POOL_TEST, "--nocapture"])
        .env(IDLE_DEFAULT_POOL_CHILD, directory.path())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?
        .wait_with_output()
        .await?;
    assert!(
        output.status.success(),
        "child failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[cfg(target_os = "linux")]
fn idle_default_pool_threads() -> Vec<String> {
    std::fs::read_dir("/proc/self/task")
        .expect("read the process's thread directory")
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = std::fs::read(entry.path().join("comm")).ok()?;
            let name = String::from_utf8_lossy(&name).trim().to_owned();
            name.starts_with("defra-default").then_some(name)
        })
        .collect()
}

#[cfg(target_vendor = "apple")]
fn idle_default_pool_threads() -> Vec<String> {
    const PROC_PIDLISTTHREADS: libc::c_int = 6;

    let pid = libc::c_int::try_from(std::process::id()).unwrap();
    let mut task = std::mem::MaybeUninit::<libc::proc_taskinfo>::zeroed();
    let task_size = libc::c_int::try_from(std::mem::size_of::<libc::proc_taskinfo>()).unwrap();
    // SAFETY: `task` is a writable buffer of exactly `task_size` bytes, the
    // layout PROC_PIDTASKINFO fills.
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTASKINFO,
            0,
            task.as_mut_ptr().cast(),
            task_size,
        )
    };
    assert_eq!(written, task_size, "proc_pidinfo(PROC_PIDTASKINFO)");
    // SAFETY: the call above filled the whole struct.
    let count = usize::try_from(unsafe { task.assume_init() }.pti_threadnum).unwrap();

    let mut thread_ids = vec![0_u64; count.saturating_add(16)];
    let bytes = libc::c_int::try_from(std::mem::size_of_val(thread_ids.as_slice())).unwrap();
    // SAFETY: `thread_ids` is a writable buffer of exactly `bytes` bytes.
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            PROC_PIDLISTTHREADS,
            0,
            thread_ids.as_mut_ptr().cast(),
            bytes,
        )
    };
    assert!(
        written >= 0 && written <= bytes,
        "proc_pidinfo(PROC_PIDLISTTHREADS)"
    );
    thread_ids.truncate(usize::try_from(written).unwrap() / std::mem::size_of::<u64>());
    thread_ids
        .into_iter()
        .filter_map(|thread_id| {
            let mut info = std::mem::MaybeUninit::<libc::proc_threadinfo>::zeroed();
            let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_threadinfo>()).unwrap();
            // SAFETY: `info` is a writable buffer of exactly `size` bytes.
            let written = unsafe {
                libc::proc_pidinfo(
                    pid,
                    libc::PROC_PIDTHREADINFO,
                    thread_id,
                    info.as_mut_ptr().cast(),
                    size,
                )
            };
            if written != size {
                return None;
            }
            // SAFETY: the call above filled the whole struct.
            let info = unsafe { info.assume_init() };
            let bytes = info
                .pth_name
                .iter()
                .take_while(|byte| **byte != 0)
                .map(|byte| *byte as u8)
                .collect::<Vec<_>>();
            let name = String::from_utf8_lossy(&bytes).into_owned();
            name.starts_with("defra-default").then_some(name)
        })
        .collect()
}

#[cfg(any(target_vendor = "apple", target_os = "linux"))]
fn assert_no_idle_default_pool(stage: &str) {
    let threads = idle_default_pool_threads();
    assert!(
        threads.is_empty(),
        "{stage} left an idle default worker pool: {threads:?}"
    );
}

/// Notified when a node build starts waiting for a stopped node's engine.
struct EngineWait(std::sync::Arc<nuclei::sync::Notify>);

impl<S> tracing_subscriber::Layer<S> for EngineWait
where
    S: tracing::Subscriber,
{
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        let metadata = event.metadata();
        if *metadata.level() == tracing::Level::DEBUG
            && metadata.target() == "gents_store::local::home::lock"
        {
            self.0.notify_one();
        }
    }
}

/// A node the store's holder shut down keeps the data directory until its
/// engine drops with the node's last handle; here another handle of the node
/// outlives the caller's drop, as defra-node's own can. The next node
/// built over the store waits for that engine instead of failing with
/// "database directory is already locked" (`tla/StoreReopen.tla`;
/// `MCStoreReopenNoWait` is the failure).
#[nuclei::test]
async fn the_next_node_waits_for_a_stopped_nodes_engine_to_release_the_store() -> anyhow::Result<()>
{
    use tracing_subscriber::layer::SubscriberExt as _;
    let directory = tempfile::tempdir()?;
    let store = locked_fresh_store(directory.path()).await?;
    let (node, _admission) = ProtectedBackendStore::open(&store.data, &store.key, &store.lock)
        .await?
        .preflight(
            &store.key,
            &store.node,
            super::document_acp::DocumentAcp::Local,
        )
        .await?
        .start_node_with_projection(
            &store.key,
            store.node.clone(),
            std::convert::identity,
            std::sync::Arc::new(crate::test_support::NoToolSources),
            Vec::new(),
            &crate::node_extension::Extensions::none(),
        )
        .await?;
    node.shutdown().await?;
    let stopped = std::sync::Arc::clone(&node);
    drop(node);

    let waiting = std::sync::Arc::new(nuclei::sync::Notify::new());
    let _subscriber = tracing::subscriber::set_default(
        tracing_subscriber::registry().with(EngineWait(waiting.clone())),
    );
    let mut reopen = std::pin::pin!(async {
        ProtectedBackendStore::open(&store.data, &store.key, &store.lock)
            .await?
            .preflight(
                &store.key,
                &store.node,
                super::document_acp::DocumentAcp::Local,
            )
            .await
            .map(drop)
    });
    nuclei::select! {
        biased;
        reopened = &mut reopen => {
            panic!("the next node was built while the stopped node held the store: {reopened:?}")
        }
        () = waiting.notified() => {}
    }
    drop(stopped);
    reopen.await?;
    Ok(())
}

/// A store a newer release made carries a later lineage marker. It is refused
/// unopened, but never as an older home: that release may still want it.
#[nuclei::test]
async fn a_store_from_a_newer_release_is_never_reported_as_older() -> anyhow::Result<()> {
    use super::backend_protection::PROVENANCE_MARKER;
    let directory = tempfile::tempdir()?;
    let home = directory.path().to_owned();
    let data = fresh_protected_store(&home).await?;
    assert!(PROVENANCE_MARKER.ends_with("-v4"));
    std::fs::rename(
        data.join(PROVENANCE_MARKER),
        data.join(".gents-private-backend-v5"),
    )?;
    let before = store_bytes(&home)?;
    assert!(before
        .iter()
        .any(|(path, _)| path == &home.join("data.lock")));

    let refused = super::backend_protection::refuse_other_lineage(&data)
        .expect_err("a newer lineage is not this version's");
    let store = super::storage_backend::incompatible_store(&refused, &data)
        .context("the refusal is reported as an incompatible store")?;
    assert_eq!(
        store_bytes(&home)?,
        before,
        "the refused home is byte-identical"
    );
    assert!(
        !store.kind.is_older(),
        "a newer store is offered for deletion: kind {:?}, is_older {}, made_by_older_version {}",
        store.kind,
        store.kind.is_older(),
        store.kind.made_by_older_version()
    );
    Ok(())
}

#[nuclei::test]
async fn a_home_with_a_store_from_a_newer_release_is_never_reported_as_older() -> anyhow::Result<()>
{
    use super::backend_protection::PROVENANCE_MARKER;
    let directory = tempfile::tempdir()?;
    let home = directory.path().to_owned();
    let data = fresh_protected_store(&home).await?;
    std::fs::rename(
        data.join(PROVENANCE_MARKER),
        data.join(".gents-private-backend-v5"),
    )?;
    assert!(data.join("MANIFEST").is_file(), "the home holds a store");

    let kind = refused_unchanged(&home).await?;
    assert!(
        !kind.is_older(),
        "a newer store is offered for deletion: kind {kind:?}, is_older {}, made_by_older_version {}",
        kind.is_older(),
        kind.made_by_older_version()
    );
    Ok(())
}

/// What `check_home_store` refuses the home as, asserting the look leaves the
/// home byte-identical.
async fn refused_unchanged(
    home: &std::path::Path,
) -> anyhow::Result<gents_protocol::operations::install_repair::IncompatibleStoreKind> {
    use super::store_compat::{check_home_store, StoreCompatibility};
    let before = store_bytes(home)?;
    let verdict = check_home_store(home).await?;
    assert_eq!(store_bytes(home)?, before, "the home is byte-identical");
    match verdict {
        StoreCompatibility::Refused(store) => Ok(store.kind),
        verdict => anyhow::bail!("the home is refused, not {verdict:?}"),
    }
}

/// A home whose store has an earlier lineage's marker, or no marker, is
/// reported as older, and the look leaves it byte-identical.
#[nuclei::test]
async fn a_home_with_an_earlier_or_no_lineage_marker_is_reported_as_older() -> anyhow::Result<()> {
    use super::backend_protection::PROVENANCE_MARKER;
    use gents_protocol::operations::install_repair::IncompatibleStoreKind;
    let directory = tempfile::tempdir()?;
    let home = directory.path().to_owned();
    let data = fresh_protected_store(&home).await?;
    let earlier = data.join(".gents-private-backend-v3");
    std::fs::remove_file(data.join(super::store_migration::STORE_MANIFEST_FILE))?;
    std::fs::rename(data.join(PROVENANCE_MARKER), &earlier)?;
    assert_eq!(
        refused_unchanged(&home).await?,
        IncompatibleStoreKind::UnknownLineage,
        "an earlier marker"
    );
    std::fs::remove_file(&earlier)?;
    assert_eq!(
        refused_unchanged(&home).await?,
        IncompatibleStoreKind::UnknownLineage,
        "no marker"
    );
    Ok(())
}

#[test]
fn lineage_refusal_matches_the_model() {
    use super::backend_protection::{lineage_refusal, BackendProtectionError};
    use gents_lean_vocab::families::backend_preflight_lineage_refusal as family;
    family::replay(|input: &family::LineageInput| {
        lineage_refusal(input.current, &input.names, input.before_lock).map(|refusal| {
            match refusal {
                BackendProtectionError::MissingProvenance => "older",
                BackendProtectionError::NewerLineage => "newer",
                error => panic!("unexpected lineage refusal: {error}"),
            }
            .to_owned()
        })
    });
}

#[test]
fn copy_check_refusal_matches_the_model() {
    use super::backend_protection::{checked_copy, BackendProtectionError};
    use gents_lean_vocab::families::backend_preflight_copy_check as family;
    family::replay(|input: &family::CopyInput<String>| {
        let verdict = match input.result.as_str() {
            "compatible" => Ok(None),
            "incompatible" => Ok(Some(
                gents_protocol::operations::install_repair::IncompatibleStoreKind::UnknownLineage,
            )),
            "unavailable" => Err(super::store_compat::StoreCompatibilityError::Io {
                path: "copy".into(),
                source: std::io::Error::from(std::io::ErrorKind::PermissionDenied),
            }),
            value => panic!("unknown modeled copy result: {value}"),
        };
        match checked_copy(std::path::Path::new("store"), verdict) {
            Ok(()) => "open",
            Err(BackendProtectionError::Incompatible(_)) => "incompatible",
            Err(BackendProtectionError::CopyCheck(_)) => "unavailable",
            Err(error) => panic!("unexpected copy decision: {error}"),
        }
        .to_owned()
    });
}

fn store_bytes(root: &std::path::Path) -> anyhow::Result<Vec<(std::path::PathBuf, [u8; 32])>> {
    use sha2::{Digest as _, Sha256};
    let mut contents = Vec::new();
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            contents.extend(store_bytes(&entry.path())?);
        } else {
            contents.push((
                entry.path(),
                Sha256::digest(std::fs::read(entry.path())?).into(),
            ));
        }
    }
    contents.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(contents)
}

#[nuclei::test]
async fn an_uncheckable_copy_leaves_the_original_store_untouched() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let home = directory.path().to_owned();
    let data = home.join("data");
    nuclei::fs::create_dir(&data).await?;
    let (lock_home, lock_data) = (home.clone(), data.clone());
    let lock =
        nuclei::task::spawn_blocking(move || home::lock_store(&lock_home, &lock_data)).await?;
    let identity_path = home.join("node.key");
    let identity = nuclei::task::spawn_blocking(
        move || -> anyhow::Result<std::sync::Arc<dyn NodeIdentity>> {
            Ok(std::sync::Arc::new(
                crate::identity::KeyIdentity::load_or_create(identity_path, None)?,
            ))
        },
    )
    .await?;
    let owner_path = home.join("owner.key");
    let owner = nuclei::task::spawn_blocking(move || {
        crate::identity::KeyIdentity::load_or_create(owner_path, None)
            .map(|key| key.did().to_owned())
    })
    .await?;
    let key = StoreKey::from_host(&[19; 32])?;
    super::backend_protection::FreshBackendStore::observe(&data, &lock)
        .await?
        .initialize(
            &key,
            &identity,
            &identity::Did::new(owner)?,
            super::document_acp::DocumentAcp::Local,
        )
        .await?;
    ProtectedBackendStore::open(&data, &key, &lock)
        .await?
        .preflight(&key, &identity, super::document_acp::DocumentAcp::Local)
        .await?;
    nuclei::fs::remove_file(data.join(super::store_compat::COMPATIBILITY_STAMP)).await?;
    nuclei::fs::write(data.join("MANIFEST"), b"unreadable fixture manifest").await?;
    let original = data.clone();
    let before = nuclei::task::spawn_blocking(move || store_bytes(&original)).await?;
    let error = ProtectedBackendStore::open(&data, &key, &lock)
        .await?
        .preflight(&key, &identity, super::document_acp::DocumentAcp::Local)
        .await
        .err()
        .context("a failed copy must refuse the original")?;
    assert!(
        matches!(
            error,
            super::backend_protection::BackendProtectionError::CopyCheck(_)
        ),
        "{error}"
    );
    let after = nuclei::task::spawn_blocking(move || store_bytes(&data)).await?;
    assert_eq!(after, before);
    Ok(())
}

/// A store whose collection carries a schema version this build does not know
/// (another Gents release changed it) is refused by the copy check before the
/// home's own store is opened, so the refusal's "nothing in it was changed"
/// holds: every file under the home is byte-identical (#5080).
#[nuclei::test]
async fn a_store_with_another_versions_schema_is_refused_byte_identical() -> anyhow::Result<()> {
    use super::backend_protection::BackendProtectionError;
    let directory = tempfile::tempdir()?;
    let home = directory.path().to_owned();
    let store = locked_fresh_store(&home).await?;
    let builder = super::backend_protection::configure_temporary_node(
        super::store_key::persistent_builder(
            &store.data,
            &store.key,
            super::storage_backend::StoreMemory::SERVER,
        )?,
        "defra-temp-test",
    );
    super::backend_protection::with_default_pool_held(
        Box::pin(async {
            let node = builder.build().await?;
            let patch = serde_json::json!([{
                "op": "add",
                "path": "/AgentRequest/Fields/-",
                "value": {"Name": "another_release_field", "Kind": "String"}
            }])
            .to_string();
            use crate::node_scope::ContextCalls as _;
            let node_context = defra_core::RequestContext::default()
                .with_identity(Some(store.node.did().to_owned()));
            node.patch_collection_as(&node_context, &patch).await?;
            node.shutdown().await?;
            Ok::<_, anyhow::Error>(())
        }),
        anyhow::Error::from,
        |error| anyhow::anyhow!("{error}"),
    )
    .await?;
    home::wait_for_engine_release(&store.data).await?;
    // The build that made the home stamped it with its own fingerprint.
    std::fs::write(
        store.data.join(super::store_compat::COMPATIBILITY_STAMP),
        "another-release",
    )?;
    let before = store_bytes(&home)?;

    let refused = ProtectedBackendStore::open(&store.data, &store.key, &store.lock)
        .await?
        .preflight(
            &store.key,
            &store.node,
            super::document_acp::DocumentAcp::Local,
        )
        .await
        .err()
        .context("a store with another release's schema is refused")?;
    assert!(
        matches!(
            &refused,
            BackendProtectionError::Incompatible(store)
                if store.kind
                    == gents_protocol::operations::install_repair::IncompatibleStoreKind::ForeignVersion
        ),
        "{refused:?}"
    );
    assert_eq!(
        store_bytes(&home)?,
        before,
        "the refused home is byte-identical"
    );
    Ok(())
}
