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
