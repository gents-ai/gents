use super::support::*;
use super::*;

const READINESS_DEADLOCK_GUARD: Duration = Duration::from_secs(30);

async fn wait_for_agent_state(
    node: &defra_node::Node,
    node_did: &str,
    agent_did: &str,
    state: AgentReadinessState,
    reason: Option<AgentReadinessUnavailableReason>,
) -> NodeReadinessSnapshot {
    gents_store::test_support::read_when_changed(
        node,
        "NodeReadiness",
        &format!("{agent_did} reaching {state:?}/{reason:?}"),
        async || {
            let readiness = fetch_node_readiness(node, node_did).await;
            if readiness.agents.iter().any(|entry| {
                entry.agent_did == agent_did && entry.state == state && entry.reason == reason
            }) {
                Ok(readiness)
            } else {
                Err(format!("{readiness:?}"))
            }
        },
    )
    .await
}

pub(super) fn install_fixture_plugin(
    plugin_home: &std::path::Path,
) -> gents_pack::pack::PackIdentity {
    let (_pack_guard, pack_root) =
        gents_pack::test_support::fixture_pack_copy("bind_plugin_fixture", &serde_json::json!({}));
    let (pack_bytes, _) = gents_pack::pack::archive::pack_dir(&pack_root).unwrap();
    let archive = gents_pack::pack::archive::PackArchive::from_bytes(&pack_bytes).unwrap();
    let installed = gents_pack::plugin::install::install_pack_plugins(
        plugin_home,
        archive.manifest(),
        archive.digest(),
        |path| archive.asset(path),
        false,
    )
    .unwrap();
    gents_pack::pack::PackIdentity::new(
        archive.manifest(),
        archive.digest(),
        installed
            .iter()
            .map(|plugin| gents_pack::pack::InstalledPackPlugin {
                name: plugin.name.clone(),
                digest: plugin.digest.clone(),
            })
            .collect(),
    )
}

#[nuclei::test]
async fn missing_and_removed_plugins_demote_then_readmit_the_agent() {
    let endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder("default")
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Refuse)
            .start()
            .unwrap();
    let fixture = AgentRuntimeHome::start(
        "plugin-readmission",
        None,
        endpoint.endpoint(),
        1,
        "healthy",
    )
    .await;
    let node = fixture.home.node.clone();
    let identity = fixture.home.node_identity.clone();
    let plugin_home = tempfile::tempdir().unwrap();
    let agent = crate::Gents::from_default_agent_documents(
        node.clone(),
        identity.clone(),
        crate::runtime::agent::DocumentRuntimeOptions {
            backend_admission: Some(fixture.home.backend_admission()),
            tool_ceiling: ToolCeiling::meta_only(),
            plugin_home: Some(plugin_home.path().to_path_buf()),
            retry_policy: crate::runtime::agent::retry::RetryPolicy {
                max_retries: 3,
                base_delay_ms: 5,
                max_delay_ms: 10,
            },
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let node_did = identity.did().to_string();
    let agent_did = agent.default_agent_did().to_string();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let run = nuclei::spawn(agent.run(shutdown_rx));
    wait_for_runtime_process_state(node.as_ref(), &node_did, "ready").await;

    let tools: Tools = serde_json::from_value(serde_json::json!({
        "tools_id": format!("{agent_did}:tools"),
        "node_did": node_did,
        "integrations": {"plugins": [{"plugin": "fixture/list_files"}]},
    }))
    .unwrap();
    gents_documents::write_tools_document(
        &fixture.home.user_access,
        &tools,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .unwrap();
    let demoted = wait_for_agent_state(
        node.as_ref(),
        &node_did,
        &agent_did,
        AgentReadinessState::Unavailable,
        Some(AgentReadinessUnavailableReason::ToolSurfaceUnavailable),
    )
    .await;
    assert_eq!(
        demoted.process_state,
        NodeReadinessProcessState::Ready,
        "a demoted Agent degrades readiness without stopping the process"
    );

    let pack = install_fixture_plugin(plugin_home.path());
    record_plugin_change(&fixture, plugin_home.path(), &pack.coordinate, Some(&pack)).await;

    let readmitted = wait_for_agent_state(
        node.as_ref(),
        &node_did,
        &agent_did,
        AgentReadinessState::Ready,
        None,
    )
    .await;
    assert!(
        readmitted.active_generation >= 3,
        "the Tools write and the install each applied a generation: {readmitted:?}"
    );

    gents_pack::plugin::store::remove_record(plugin_home.path(), "fixture", "list_files").unwrap();
    record_plugin_change(&fixture, plugin_home.path(), &pack.coordinate, None).await;
    let removed = wait_for_agent_state(
        node.as_ref(),
        &node_did,
        &agent_did,
        AgentReadinessState::Unavailable,
        Some(AgentReadinessUnavailableReason::ToolSurfaceUnavailable),
    )
    .await;
    assert_eq!(removed.process_state, NodeReadinessProcessState::Ready);
    assert!(removed.active_generation > readmitted.active_generation);

    let pack = install_fixture_plugin(plugin_home.path());
    record_plugin_change(&fixture, plugin_home.path(), &pack.coordinate, Some(&pack)).await;
    let restored = wait_for_agent_state(
        node.as_ref(),
        &node_did,
        &agent_did,
        AgentReadinessState::Ready,
        None,
    )
    .await;
    assert!(restored.active_generation > removed.active_generation);

    let _ = shutdown_tx.send(true);
    nuclei::time::timeout(READINESS_DEADLOCK_GUARD, run)
        .await
        .expect("agent task should join")
        .expect("agent run should return ok");
}
