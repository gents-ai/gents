use super::observe_until;
use std::time::Duration;

const CEILING: Duration = Duration::from_secs(10);

/// A collection another actor writes every second, read through a query
/// whose answer never satisfies the wait (the rows its reader cannot see):
/// the writes wake the wait, and it still fails at the ceiling with the
/// answer it last saw.
#[nuclei::test(start_paused = true)]
async fn a_wait_whose_answer_never_changes_fails_at_the_ceiling_despite_writes() {
    let mut writes = nuclei::time::interval(Duration::from_secs(1));
    let mut reads = 0u32;
    let outcome = observe_until(
        CEILING,
        async || {
            writes.tick().await;
        },
        async || {
            reads += 1;
            Err::<(), _>("AgentRequest: []")
        },
    )
    .await;
    assert_eq!(outcome, Err("AgentRequest: []".to_owned()));
    assert!(
        reads > 2,
        "the periodic writes woke the wait: {reads} reads"
    );
}

/// A wait whose answer keeps changing makes progress, so it outlives the
/// ceiling and resolves once the answer satisfies it.
#[nuclei::test(start_paused = true)]
async fn a_wait_whose_answer_changes_outlives_the_ceiling() {
    let mut writes = nuclei::time::interval(Duration::from_secs(1));
    let mut step = 0u64;
    let finish = 3 * CEILING.as_secs();
    let outcome = observe_until(
        CEILING,
        async || {
            writes.tick().await;
        },
        async || {
            step += 1;
            if step > finish {
                Ok(step)
            } else {
                Err(step)
            }
        },
    )
    .await;
    assert_eq!(outcome, Ok(finish + 1));
}

#[nuclei::test]
async fn database_timing_counts_only_the_observed_node() {
    use crate::config_client::ConfigAccess;
    use crate::database_timing::DatabaseTiming;
    use crate::node_extension::Extensions;

    let first = super::TestStore::start("timing-a", Extensions::none()).await;
    let second = super::TestStore::start("timing-b", Extensions::none()).await;
    let timing = DatabaseTiming::for_node(&first.node);
    let other = DatabaseTiming::for_node(&second.node);
    let access =
        ConfigAccess::local_as(first.node.clone(), identity::Did::new(first.did()).unwrap());
    access.execute("{ NodeRuntime { _docID } }").await.unwrap();
    let after_read = timing.elapsed();
    assert!(!after_read.is_zero());
    access.write(
        "test.database_timing",
        &format!(
            r#"mutation {{ create_NodeRuntime(input: {{ node_did: "{}", reconcile_phase: "idle" }}) {{ _docID }} }}"#,
            gents_protocol::graphql::escape_graphql_string(first.did())
        ),
    ).await.unwrap();
    assert!(timing.elapsed() > after_read);
    assert!(other.elapsed().is_zero());
    first.node.shutdown().await.unwrap();
    second.node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn template_cloned_test_stores_stay_isolated_and_survive_crash_reopen() {
    use crate::config_client::ConfigAccess;
    use crate::node_extension::Extensions;

    let mut first = super::TestStore::start("template-iso-a", Extensions::none()).await;
    let second = super::TestStore::start("template-iso-b", Extensions::none()).await;
    assert_ne!(
        first.did(),
        second.did(),
        "concurrently live stores must not share a node DID"
    );
    assert_ne!(first.path(), second.path());
    assert_ne!(first.graphql_endpoint(), second.graphql_endpoint());

    let access =
        ConfigAccess::local_as(first.node.clone(), identity::Did::new(first.did()).unwrap());
    access
        .write(
            "test.template_crash_write",
            &format!(
                r#"mutation {{ create_NodeRuntime(input: {{ node_did: "{}", reconcile_phase: "idle" }}) {{ _docID }} }}"#,
                gents_protocol::graphql::escape_graphql_string(first.did())
            ),
        )
        .await
        .unwrap();
    drop(access);

    first.simulate_process_crash().await.unwrap();
    let after_crash = ConfigAccess::local_as(
        first.node.clone(),
        identity::Did::new(first.did()).unwrap(),
    )
    .execute(&format!(
        r#"{{ NodeRuntime(filter: {{ node_did: {{ _eq: "{}" }} }}) {{ _docID reconcile_phase }} }}"#,
        gents_protocol::graphql::escape_graphql_string(first.did())
    ))
    .await
    .unwrap();
    assert_eq!(
        gents_protocol::graphql::graphql_rows_from_response(&after_crash, "NodeRuntime").len(),
        1,
        "committed write must survive simulate_process_crash on a template-cloned store"
    );

    let first_did = first.did().to_owned();
    first.node.shutdown().await.unwrap();
    drop(first);

    let third = super::TestStore::start("template-iso-c", Extensions::none()).await;
    assert_ne!(third.did(), second.did());
    let third_rows =
        ConfigAccess::local_as(third.node.clone(), identity::Did::new(third.did()).unwrap())
            .execute(&format!(
                r#"{{ NodeRuntime(filter: {{ node_did: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
                gents_protocol::graphql::escape_graphql_string(&first_did)
            ))
            .await
            .unwrap();
    assert!(
        gents_protocol::graphql::graphql_rows_from_response(&third_rows, "NodeRuntime").is_empty(),
        "reused template slot must never leak documents from a dropped store"
    );

    second.node.shutdown().await.unwrap();
    third.node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn clone_template_home_skips_store_and_compiled_query_locks_and_keeps_regolith_lock() {
    let src = tempfile::tempdir().unwrap();
    let dst = tempfile::tempdir().unwrap();
    let data = src.path().join("data");
    let cache = db::compiled_queries::cache_dir_in(&data);
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(src.path().join("data.lock"), "1\n").unwrap();
    std::fs::write(data.join("LOCK"), "").unwrap();
    std::fs::write(data.join("MANIFEST"), "manifest").unwrap();
    std::fs::write(cache.join(".sgax.lock"), "").unwrap();
    std::fs::write(cache.join("segment.sgax"), "plan").unwrap();

    super::template_pool::clone_template_home(src.path(), dst.path()).unwrap();

    assert!(!dst.path().join("data.lock").exists());
    assert!(dst.path().join("data/LOCK").is_file());
    assert!(
        !db::compiled_queries::cache_dir_in(&dst.path().join("data"))
            .join(".sgax.lock")
            .exists()
    );
    assert_eq!(
        std::fs::read_to_string(dst.path().join("data/MANIFEST")).unwrap(),
        "manifest"
    );
    assert_eq!(
        std::fs::read_to_string(
            db::compiled_queries::cache_dir_in(&dst.path().join("data")).join("segment.sgax")
        )
        .unwrap(),
        "plan"
    );
}

#[nuclei::test]
async fn concurrent_template_stores_open_and_reopen_without_compiled_queries_lock_contention() {
    use crate::node_extension::Extensions;

    let mut tasks = Vec::new();
    for index in 0..8 {
        tasks.push(nuclei::spawn(async move {
            let mut store = super::TestStore::start(
                &format!("template-contention-{index}"),
                Extensions::none(),
            )
            .await;
            store.simulate_process_crash().await.unwrap();
            store.node.shutdown().await.unwrap();
            drop(store);
        }));
    }
    for task in tasks {
        task.join().await.unwrap();
    }
}

#[nuclei::test]
async fn high_contention_mixed_test_stores_open_reopen_and_drop_without_engine_still_open() {
    use crate::identity::{KeyIdentity, NodeIdentity as _};
    use crate::node_extension::Extensions;

    let mut tasks = Vec::new();
    for index in 0..16 {
        tasks.push(nuclei::spawn(async move {
            if index % 3 == 0 {
                let id_dir = tempfile::tempdir().unwrap();
                let identity =
                    KeyIdentity::load_or_create(id_dir.path().join("node.key"), None).unwrap();
                let store = super::TestStore::start_as(
                    &format!("contention-as-{index}"),
                    identity.did(),
                    Extensions::none(),
                )
                .await;
                drop(store);
            } else {
                let mut store =
                    super::TestStore::start(&format!("contention-tpl-{index}"), Extensions::none())
                        .await;
                if index % 2 == 0 {
                    store.simulate_process_crash().await.unwrap();
                    store.node.shutdown().await.unwrap();
                }
                drop(store);
            }
        }));
    }
    for task in tasks {
        task.join().await.unwrap();
    }
}

#[nuclei::test(start_paused = true)]
async fn test_store_opens_and_reopens_under_paused_clock() {
    use crate::node_extension::Extensions;

    let mut store = super::TestStore::start("paused-clock-reopen", Extensions::none()).await;
    store.simulate_process_crash().await.unwrap();
    store.node.shutdown().await.unwrap();
}

use super::template_pool::{template_home, TemplateHomePool};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

fn fixture_pool(root: &Path) -> TemplateHomePool<String> {
    TemplateHomePool::rooted_at(root.to_path_buf(), "pool-fixture")
}

async fn on_blocking_pool<T, F>(work: F) -> T
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    nuclei::task::spawn_blocking(work)
        .join()
        .await
        .expect("blocking test step")
}

fn write_fixture_home(slot: &Path) {
    let home = template_home(slot);
    std::fs::create_dir_all(home.join("data")).unwrap();
    std::fs::write(home.join("data.lock"), "1\n").unwrap();
    std::fs::write(home.join("data/MANIFEST"), "manifest").unwrap();
    std::fs::write(home.join("node.key"), "key").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(
            home.join("node.key"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
    }
}

async fn build_fixture_slot(slot: PathBuf, builds: &AtomicUsize) -> String {
    on_blocking_pool(move || write_fixture_home(&slot)).await;
    let build = builds.fetch_add(1, Ordering::SeqCst);
    format!("build-{build}")
}

fn names_in(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

fn staging_leftovers(templates: &Path) -> Vec<String> {
    names_in(templates)
        .into_iter()
        .filter(|name| name.contains(".staging."))
        .collect()
}

fn published_slots(root: &Path) -> Vec<PathBuf> {
    names_in(root)
        .into_iter()
        .map(|templates| root.join(templates))
        .filter(|templates| templates.is_dir())
        .flat_map(|templates| {
            names_in(&templates)
                .into_iter()
                .map(move |slot| templates.join(slot))
        })
        .filter(|slot| slot.join("READY").exists())
        .collect()
}

#[nuclei::test]
async fn concurrent_checkouts_in_one_process_take_distinct_template_slots() {
    let root = tempfile::tempdir().unwrap();
    let pool = fixture_pool(root.path());
    let builds = AtomicUsize::new(0);

    let (first_lease, first_dir, first) = pool
        .checkout(|slot| build_fixture_slot(slot, &builds))
        .await;
    let (_second_lease, second_dir, second) = pool
        .checkout(|slot| build_fixture_slot(slot, &builds))
        .await;
    assert!(first_dir.ends_with("slot-0"));
    assert!(second_dir.ends_with("slot-1"));
    assert_ne!(first, second);

    drop(first_lease);
    let (_third_lease, third_dir, third) = pool
        .checkout(|slot| build_fixture_slot(slot, &builds))
        .await;
    assert_eq!(third_dir, first_dir);
    assert_eq!(third, first);
    assert_eq!(builds.load(Ordering::SeqCst), 2);
}

#[nuclei::test]
async fn a_published_template_slot_is_read_by_another_pool_without_building() {
    let root = tempfile::tempdir().unwrap();
    let builds = AtomicUsize::new(0);

    let (_lease, dir, metadata) = fixture_pool(root.path())
        .checkout(|slot| build_fixture_slot(slot, &builds))
        .await;
    let (slot, published) = (dir.clone(), metadata.clone());
    on_blocking_pool(move || {
        assert!(slot.join("READY").is_file());
        assert_eq!(
            serde_json::from_slice::<String>(&std::fs::read(slot.join("metadata.json")).unwrap())
                .unwrap(),
            published
        );
        let home = template_home(&slot);
        assert!(!home.join("data.lock").exists());
        assert_eq!(
            std::fs::read_to_string(home.join("data/MANIFEST")).unwrap(),
            "manifest"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(home.join("node.key"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert_eq!(
            staging_leftovers(slot.parent().unwrap()),
            Vec::<String>::new()
        );
    })
    .await;

    let (_other_lease, other_dir, other) = fixture_pool(root.path())
        .checkout(|slot| build_fixture_slot(slot, &builds))
        .await;
    assert_eq!(other_dir, dir);
    assert_eq!(other, metadata);
    assert_eq!(builds.load(Ordering::SeqCst), 1);
}

#[nuclei::test]
async fn pools_racing_for_a_cold_template_slot_build_it_once() {
    let root = tempfile::tempdir().unwrap();
    let builds = std::sync::Arc::new(AtomicUsize::new(0));

    let mut tasks = Vec::new();
    for _ in 0..4 {
        let (root, builds) = (root.path().to_path_buf(), builds.clone());
        tasks.push(nuclei::spawn(async move {
            let pool = fixture_pool(&root);
            let (_lease, dir, metadata) = pool
                .checkout(|slot| build_fixture_slot(slot, &builds))
                .await;
            (dir, metadata)
        }));
    }
    let mut checkouts = Vec::new();
    for task in tasks {
        checkouts.push(task.join().await.unwrap());
    }

    assert_eq!(builds.load(Ordering::SeqCst), 1);
    assert!(checkouts.iter().all(|checkout| *checkout == checkouts[0]));
    assert_eq!(checkouts[0].1, "build-0");
}

#[nuclei::test]
async fn a_builder_collects_only_unheld_slots_of_a_replaced_executable() {
    let root = tempfile::tempdir().unwrap();
    let builds = AtomicUsize::new(0);
    let fixture_root = root.path().to_path_buf();
    let held = on_blocking_pool(move || {
        let replaced = serde_json::json!({
            "path": fixture_root.join("replaced-executable"),
            "len": 0,
            "modified_nanos": 0,
        })
        .to_string();
        for name in ["unheld", "held"] {
            std::fs::create_dir_all(fixture_root.join(name).join("slot-0")).unwrap();
            std::fs::write(fixture_root.join(name).join("owner.json"), &replaced).unwrap();
            std::fs::write(fixture_root.join(name).join("live"), []).unwrap();
        }
        std::fs::create_dir_all(fixture_root.join("ownerless/slot-0")).unwrap();
        let held = std::fs::File::open(fixture_root.join("held/live")).unwrap();
        held.lock_shared().unwrap();
        held
    })
    .await;
    let current = {
        let other =
            TemplateHomePool::<String>::rooted_at(root.path().to_path_buf(), "pool-fixture-other");
        let (_lease, dir, _metadata) = other
            .checkout(|slot| build_fixture_slot(slot, &builds))
            .await;
        dir
    };

    let (_lease, dir, _metadata) = fixture_pool(root.path())
        .checkout(|slot| build_fixture_slot(slot, &builds))
        .await;

    let fixture_root = root.path().to_path_buf();
    on_blocking_pool(move || {
        assert!(dir.join("READY").is_file());
        assert!(!fixture_root.join("unheld").exists());
        assert!(!fixture_root.join("ownerless").exists());
        assert!(fixture_root.join("held/slot-0").is_dir());
        assert!(current.join("READY").is_file());
        drop(held);
    })
    .await;
}

#[nuclei::test]
async fn a_panicking_create_publishes_nothing_and_the_next_checkout_builds_the_slot() {
    let root = tempfile::tempdir().unwrap();
    let builds = AtomicUsize::new(0);

    let pool_root = root.path().to_path_buf();
    let panicked = nuclei::spawn(async move {
        fixture_pool(&pool_root)
            .checkout(|slot| async move {
                on_blocking_pool(move || write_fixture_home(&slot)).await;
                panic!("the template build fails")
            })
            .await
    })
    .join()
    .await;
    assert!(panicked.is_err());
    let scanned = root.path().to_path_buf();
    assert_eq!(
        on_blocking_pool(move || published_slots(&scanned)).await,
        Vec::<PathBuf>::new()
    );

    let (_lease, dir, metadata) = fixture_pool(root.path())
        .checkout(|slot| build_fixture_slot(slot, &builds))
        .await;

    assert_eq!(metadata, "build-0");
    on_blocking_pool(move || {
        assert!(dir.join("READY").is_file());
        assert!(template_home(&dir).join("data/MANIFEST").is_file());
        assert_eq!(
            staging_leftovers(dir.parent().unwrap()),
            Vec::<String>::new()
        );
    })
    .await;
}

#[nuclei::test]
async fn a_staging_directory_left_by_a_dead_builder_is_removed_by_the_next_builder() {
    let root = tempfile::tempdir().unwrap();
    let pool = fixture_pool(root.path());
    let builds = AtomicUsize::new(0);

    let (_first_lease, first_dir, _first) = pool
        .checkout(|slot| build_fixture_slot(slot, &builds))
        .await;
    let templates = first_dir.parent().unwrap().to_path_buf();
    let dead = templates.join("slot-1.staging.0.dead");
    let left = dead.clone();
    on_blocking_pool(move || write_fixture_home(&left)).await;

    let (_second_lease, second_dir, _second) = pool
        .checkout(|slot| build_fixture_slot(slot, &builds))
        .await;

    on_blocking_pool(move || {
        assert!(second_dir.ends_with("slot-1"));
        assert!(second_dir.join("READY").is_file());
        assert!(!dead.exists());
        assert_eq!(staging_leftovers(&templates), Vec::<String>::new());
    })
    .await;
}

#[nuclei::test]
async fn a_published_slot_that_cannot_be_read_fails_the_checkout_and_stays_in_place() {
    let root = tempfile::tempdir().unwrap();
    let builds = std::sync::Arc::new(AtomicUsize::new(0));

    let (_lease, dir, _metadata) = fixture_pool(root.path())
        .checkout(|slot| build_fixture_slot(slot, &builds))
        .await;
    let corrupted = dir.join("metadata.json");
    on_blocking_pool(move || std::fs::write(corrupted, "not metadata").unwrap()).await;

    let (pool_root, rebuilds) = (root.path().to_path_buf(), builds.clone());
    let refused = nuclei::spawn(async move {
        fixture_pool(&pool_root)
            .checkout(|slot| build_fixture_slot(slot, &rebuilds))
            .await
    })
    .join()
    .await;

    assert!(refused.is_err());
    assert_eq!(builds.load(Ordering::SeqCst), 1);
    on_blocking_pool(move || {
        assert!(dir.join("READY").is_file());
        assert!(template_home(&dir).join("data/MANIFEST").is_file());
    })
    .await;
}
