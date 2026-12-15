use super::control_watcher::{WatchedAgent, TEST_CONTROL_WATCHER_TIMING};
use super::support::*;
use super::*;
use gents_store::test_support::STALL_CEILING;

async fn publication_home(
    name: &str,
) -> (
    gents_inference::test_support::scripted_backend::ScriptedBackend,
    AgentRuntimeHome,
) {
    let endpoint = gents_inference::test_support::scripted_backend::ScriptedBackend::start(
        "default",
        Vec::new(),
    )
    .unwrap();
    let fixture = AgentRuntimeHome::start(name, None, endpoint.endpoint(), 1, "healthy").await;
    (endpoint, fixture)
}

async fn configured_publication_agent(
    fixture: &AgentRuntimeHome,
    home: &std::path::Path,
) -> WatchedAgent {
    super::plugin_readmission::install_fixture_plugin(home);
    let record = gents_pack::plugin::store::read_record(home, "fixture", "list_files").unwrap();
    let tools: gents_documents::Tools = serde_json::from_value(serde_json::json!({
        "tools_id": format!("{}:tools", fixture.binding.agent_did),
        "node_did": fixture.home.node_did(),
        "integrations": {"plugins": [{"plugin": "fixture/list_files", "digest": record.digest}]}
    }))
    .unwrap();
    gents_documents::write_tools_document(
        &fixture.home.user_access,
        &tools,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .unwrap();
    WatchedAgent::start(fixture, ToolCeiling::meta_only(), Some(home)).await
}

const FAST_DEBOUNCE: ControlWatcherTiming = ControlWatcherTiming {
    debounce: Duration::from_millis(1),
    local_debounce: Duration::from_millis(1),
    ..TEST_CONTROL_WATCHER_TIMING
};

enum PublicationChange {
    None,
    RevokePlugin,
}

/// The watcher meets an installer that never releases inside the epoch: the
/// change waits out the epoch, then publishes with only the busy plugin agent
/// demoted, and a revocation applies while the store is still held. Once the
/// installer releases, the demoted agent comes back without another event.
async fn bounded_publication_case(change: PublicationChange) {
    let (_endpoint, fixture) = publication_home("publication-epoch").await;
    let home = tempfile::tempdir().unwrap();
    let watched = configured_publication_agent(&fixture, home.path()).await;
    let node_did = fixture.home.node_did().to_owned();
    let agent_did = watched.agent.default_agent_did().to_owned();
    let installer = gents_pack::plugin::store::lock_store(home.path()).unwrap();
    let mut watcher = watched.spawn(
        watched.subscribe(),
        ControlWatcherTiming {
            publication_wait: Duration::from_millis(50),
            debounce: Duration::from_millis(1),
            local_debounce: Duration::from_millis(1),
            settle_retry: Duration::from_millis(5),
            settle_window: Duration::from_millis(1),
            idle_sleep: Duration::from_secs(3600),
        },
        None,
    );
    if matches!(change, PublicationChange::RevokePlugin) {
        merge_fixture_document(
            &fixture.home.user_access,
            "test.publication.revoke_plugin",
            gents_store::collection::Collection::Tools,
            &node_did,
            &format!("{agent_did}:tools"),
            serde_json::json!({"integrations": {"plugins": null}}),
        )
        .await;
    }
    watcher.health.send(()).await.unwrap();
    let published = watcher
        .next_proposal("the held store deferred the change past its epoch")
        .await;
    assert!(
        gents_pack::plugin::store::try_lock_store_shared(home.path()).is_err(),
        "the change published while the installer still held the store"
    );
    match change {
        PublicationChange::RevokePlugin => {
            assert!(published.agents.contains_key(&agent_did));
            assert!(published.tool_surfaces[&agent_did]
                .plugin_resolutions()
                .is_empty());
            watcher.stop().await;
            drop(installer);
            return;
        }
        PublicationChange::None => {}
    }
    let demoted = &published.unavailable_agents[&agent_did];
    assert!(demoted.publication_busy, "{demoted:?}");
    assert!(
        demoted.diagnostic.contains("plugin store is busy"),
        "{}",
        demoted.diagnostic
    );
    drop(installer);
    let recovered = watcher
        .next_proposal("the demoted agent was stranded after the installer released")
        .await;
    assert!(recovered.agents.contains_key(&agent_did));
    assert!(!recovered.unavailable_agents.contains_key(&agent_did));
    watcher.stop().await;
}

#[nuclei::test]
async fn a_held_store_demotes_only_after_its_epoch_and_recovers_on_release() {
    bounded_publication_case(PublicationChange::None).await;
}

#[nuclei::test]
async fn a_held_store_cannot_defer_a_tools_revocation_past_its_epoch() {
    bounded_publication_case(PublicationChange::RevokePlugin).await;
}

#[nuclei::test]
async fn a_watcher_whose_home_is_replaced_stops_without_writing_into_it() {
    let (_endpoint, fixture) = publication_home("publication-replaced-home").await;
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let watched = configured_publication_agent(&fixture, &home).await;
    std::fs::rename(&home, root.path().join("retired")).unwrap();
    std::fs::create_dir(&home).unwrap();
    let mut watcher = watched.spawn(watched.subscribe(), FAST_DEBOUNCE, None);
    watcher.health.send(()).await.unwrap();
    nuclei::time::timeout(STALL_CEILING, &mut watcher.task)
        .await
        .expect("the watcher kept running over a replaced home")
        .unwrap();
    assert!(watcher.proposals.try_recv().is_err());
    assert_eq!(std::fs::read_dir(&home).unwrap().count(), 0);
}

/// The runtime started before its plugin store existed; setup then creates
/// the store's directory and, later, its lock file. The watcher reconciles
/// through each stage and never stops, since nothing it captured is gone.
#[nuclei::test]
async fn a_store_created_after_the_watcher_started_never_stops_it() {
    let (_endpoint, fixture) = publication_home("publication-created-store").await;
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let watched =
        WatchedAgent::start(&fixture, ToolCeiling::meta_only(), Some(home.as_path())).await;
    let store_dir = home.join(gents_store::local::home::PLUGINS_DIR_NAME);
    assert!(!store_dir.exists(), "the runtime created its store itself");
    let mut watcher = watched.spawn(watched.subscribe(), FAST_DEBOUNCE, None);
    let stages: [&dyn Fn(); 3] = [
        &|| {},
        &|| std::fs::create_dir(&store_dir).unwrap(),
        &|| gents_pack::plugin::store::bootstrap_store(&home).unwrap(),
    ];
    for create in stages {
        create();
        watcher.health.send(()).await.unwrap();
        nuclei::time::timeout(STALL_CEILING, async {
            nuclei::select! {
                proposal = watcher.proposals.recv() => assert!(proposal.is_some()),
                finished = &mut watcher.task => panic!("the watcher stopped while its store was being created: {finished:?}"),
            }
        })
        .await
        .expect("the watcher proposed nothing after a health event");
    }
    watcher.stop().await;
}

/// Every agent selects a plugin and an installer holds the store through
/// startup's wait: the node starts degraded instead of failing, and the agent
/// comes back once the installer releases, with no configuration change.
#[nuclei::test]
async fn a_store_held_through_startup_starts_degraded_and_recovers_on_release() {
    let (_endpoint, fixture) = publication_home("publication-degraded-startup").await;
    let home = tempfile::tempdir().unwrap();
    let watched = configured_publication_agent(&fixture, home.path()).await;
    let agent_did = watched.agent.default_agent_did().to_owned();
    let installer = gents_pack::plugin::store::lock_store(home.path()).unwrap();
    let (subscription, started, _) = super::super::startup::resolve_startup_until(
        &watched.agent,
        &watched.tool_runtime,
        &watched.runtime_status,
        nuclei::time::Instant::now() + Duration::from_millis(20),
    )
    .await
    .expect("a held store must not abort startup");
    assert!(started.agents.is_empty());
    assert!(started.unavailable_agents[&agent_did].publication_busy);

    let mut watcher = watched.spawn(
        subscription.unwrap(),
        ControlWatcherTiming {
            publication_wait: Duration::from_secs(3600),
            debounce: Duration::from_millis(1),
            local_debounce: Duration::from_millis(1),
            settle_retry: Duration::from_millis(5),
            settle_window: Duration::from_millis(1),
            idle_sleep: Duration::from_secs(3600),
        },
        None,
    );
    drop(installer);
    let recovered = watcher
        .next_proposal("the degraded agent was stranded after the installer released")
        .await;
    assert!(recovered.agents.contains_key(&agent_did));
    assert!(!recovered.unavailable_agents.contains_key(&agent_did));
    watcher.stop().await;
}

/// A recovery requested while the configuration is unchanged still reaches
/// the supervisor: a parked slot's configuration matches the active one.
#[nuclei::test]
async fn a_recovery_request_sends_an_unchanged_configuration() {
    let (_endpoint, fixture) = publication_home("publication-recovery-wake").await;
    let home = tempfile::tempdir().unwrap();
    let watched = configured_publication_agent(&fixture, home.path()).await;
    let agent_did = watched.agent.default_agent_did().to_owned();
    let mut watcher = watched.spawn(watched.subscribe(), FAST_DEBOUNCE, None);
    watcher.health.send(()).await.unwrap();
    let first = watcher.next_proposal("the health event proposes").await;
    watched.runtime_status.request_publication_recovery();
    let again = watcher
        .next_proposal("a recovery with an unchanged configuration was deduplicated")
        .await;
    assert_eq!(
        first.configuration_fingerprint(),
        again.configuration_fingerprint()
    );
    assert!(again.agents.contains_key(&agent_did));
    watcher.stop().await;
}
