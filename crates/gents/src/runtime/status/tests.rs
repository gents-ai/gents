use gents_store::node_scope::ContextCalls as _;
use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};
use std::sync::Arc;

use serde::Deserialize;

use gents_protocol::node_readiness::AgentReadinessUnavailableReason;

use super::*;

#[derive(Debug, Deserialize)]
struct NodeRuntimeRow {
    reconcile_phase: String,
    agent_executor_capacity: i64,
    agent_executor_queue_depth: i64,
    agent_executor_status_json: String,
    last_reconcile_result: String,
    last_reconcile_error: String,
    last_reconcile_completed_at: String,
}

#[derive(Debug, Deserialize)]
struct NodeReadinessRow {
    snapshot_json: String,
    updated_at: String,
}

async fn test_node() -> gents_store::test_support::TestStore {
    let db = gents_store::test_support::TestStore::start(
        "status",
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let did = db.node_identity.did();
    let access = gents_store::config_client::ConfigAccess::local_as(
        db.node.clone(),
        identity::Did::new(did).unwrap(),
    );
    access
        .write(
            "test.status.node",
            &format!(
                r#"mutation {{ create_Node(input: {{node_did: "{}"}}) {{_docID}} }}"#,
                escape_graphql_string(did),
            ),
        )
        .await
        .unwrap();
    db
}

#[nuclei::test]
async fn runtime_status_publication_preserves_native_ownership_and_revocation() -> anyhow::Result<()>
{
    use gents_store::config_client::{ConfigAccess, GraphqlEndpoint, NodePermission};
    use gents_store::identity::NodeIdentity;

    let dir = tempfile::tempdir()?;
    let user = gents_store::identity::KeyIdentity::load_or_create(dir.path().join("user"), None)?;
    let runtime =
        gents_store::identity::KeyIdentity::load_or_create(dir.path().join("runtime"), None)?;
    let agent = gents_store::identity::KeyIdentity::load_or_create(dir.path().join("agent"), None)?;
    let sibling =
        gents_store::identity::KeyIdentity::load_or_create(dir.path().join("sibling"), None)?;
    let outsider =
        gents_store::identity::KeyIdentity::load_or_create(dir.path().join("outsider"), None)?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let node = Arc::new(
        defra_node::Node::builder()
            .with_node_identity_did(runtime.did())
            .with_node_acp_enabled()
            .with_http(defra_node::HttpConfig::with_listener(listener)?)
            .with_storage_backend(defra_node::StorageBackend::Regolith)
            .data_path(dir.path().join("node"))
            .build()
            .await?,
    );
    node.add_dac_policy_with_counter_as(
        &defra_core::RequestContext::default().with_identity(Some(runtime.did().to_owned())),
        gents_protocol::schemas::AGENT_OWNERSHIP_POLICY,
        0,
    )
    .await?;
    node.add_collection(
        &gents_protocol::schemas::HomePolicyIds::node_store().render(gents_protocol::schemas::NODE),
    )
    .await?;
    node.add_collection(
        &gents_protocol::schemas::HomePolicyIds::node_store()
            .render(gents_protocol::schemas::NODE_RUNTIME),
    )
    .await?;
    let access = |actor: &gents_store::identity::KeyIdentity| -> anyhow::Result<ConfigAccess> {
        Ok(ConfigAccess::Graphql(
            GraphqlEndpoint::as_principal(format!("http://{address}/api/v0/graphql"), actor.did())
                .with_client_signing_capability(actor.client_signing_capability()?)?,
        ))
    };
    let user_access = access(&user)?;
    let runtime_access = ConfigAccess::local_as(node.clone(), identity::Did::new(runtime.did())?);
    // Every actor reads as an authenticated node reader, so only document
    // ACP decides what each sees.
    for actor in [&user, &agent, &sibling, &outsider] {
        for permission in [
            NodePermission::CollectionGet,
            NodePermission::DocumentRead,
            NodePermission::DocumentUpdate,
            NodePermission::DacRelationAdd,
        ] {
            runtime_access
                .grant_node_permission(&identity::Did::new(actor.did())?, permission)
                .await?;
        }
    }
    let parent = user_access
        .write(
            "test.status.node",
            &format!(
                r#"mutation {{ create_Node(input: {{node_did: "{}"}}) {{_docID}} }}"#,
                escape_graphql_string(runtime.did()),
            ),
        )
        .await?;
    let parent = gents_protocol::graphql::extract_mutation_doc_id(&parent, "Node")?;
    user_access
        .add_actor_relationship(
            "Node",
            &parent,
            "runtime_reader",
            &identity::Did::new(runtime.did())?,
        )
        .await?;
    let mut row = RuntimeStatusRow::new(runtime.did().to_owned());
    upsert_runtime_status(&node, &row).await?;
    let visible = |response: &serde_json::Value| {
        !gents_protocol::graphql::graphql_rows_from_response(response, "NodeRuntime").is_empty()
    };
    let query = "{ NodeRuntime { _docID reconcile_phase } }";
    let user_view = user_access.execute(query).await?;
    let doc = user_view["data"]["NodeRuntime"][0]["_docID"]
        .as_str()
        .context("status not visible to Node owner")?;
    let update = format!(
        r#"mutation {{ update_NodeRuntime(docID: "{}", input: {{reconcile_phase: "applying"}}) {{_docID}} }}"#,
        escape_graphql_string(doc)
    );
    let user_updated = user_access.write("test.status.denied", &update).await;
    let runtime_updated = runtime_access.write("test.status.update", &update).await;
    let affected = |result: anyhow::Result<serde_json::Value>| {
        result.is_ok_and(|response| {
            gents_protocol::graphql::extract_mutation_doc_id(&response, "NodeRuntime").is_ok()
        })
    };
    let mut observed = vec![
        visible(&user_view),
        affected(user_updated.map_err(Into::into)),
        affected(runtime_updated.map_err(Into::into)),
        visible(&access(&agent)?.execute(query).await?),
        visible(&access(&sibling)?.execute(query).await?),
        affected(
            access(&outsider)?
                .write("test.status.outsider", &update)
                .await
                .map_err(Into::into),
        ),
    ];
    runtime_access
        .delete_resource_relationship("NodeRuntime", doc, "parent", "nodes", &parent)
        .await?;
    row.reconcile_phase = "idle".to_owned();
    let republished = upsert_runtime_status(&node, &row).await;
    observed.push(republished.is_ok());
    republished?;
    observed.push(visible(&user_access.execute(query).await?));
    let checks = gents_lean_vocab::families::household_operations_runtime_status::cases();
    anyhow::ensure!(
        checks
            .iter()
            .map(|check| (
                check.input.phase.as_str(),
                check.input.role.as_str(),
                check.input.permission.as_str()
            ))
            .eq([
                ("attached", "user", "read"),
                ("attached", "user", "update"),
                ("attached", "runtime", "update"),
                ("attached", "agent", "read"),
                ("attached", "sibling", "read"),
                ("attached", "outsider", "update"),
                ("detached", "runtime", "update"),
                ("detached", "user", "read"),
            ]),
        "runtime status observes the modeled checks in order"
    );
    for (check, allowed) in checks.iter().zip(observed) {
        check.check(allowed);
    }
    drop(user_access);
    drop(runtime_access);
    node.shutdown().await?;
    drop(node);
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let restarted = Arc::new(
        defra_node::Node::builder()
            .with_node_identity_did(runtime.did())
            .with_node_acp_enabled()
            .with_http(defra_node::HttpConfig::with_listener(listener)?)
            .with_storage_backend(defra_node::StorageBackend::Regolith)
            .data_path(dir.path().join("node"))
            .build()
            .await?,
    );
    let user_access = ConfigAccess::Graphql(
        GraphqlEndpoint::as_principal(format!("http://{address}/api/v0/graphql"), user.did())
            .with_client_signing_capability(user.client_signing_capability()?)?,
    );
    assert!(!visible(&user_access.execute(query).await?));
    row.reconcile_phase = "applying".into();
    upsert_runtime_status(&restarted, &row).await?;
    assert!(!visible(&user_access.execute(query).await?));
    restarted.shutdown().await?;
    Ok(())
}

fn status_test_request(request_id: &str) -> gents_protocol::row::AgentRequest {
    gents_protocol::row::AgentRequest {
        retry_parent_request_doc_id: None,
        purpose: gents_protocol::request_admission::RequestPurpose::Normal,
        doc_id: format!("{request_id}-doc"),
        request_id: request_id.to_string(),
        node_did: "did:test:status-test".to_string(),
        requester_did: None,
        agent_did: "general".to_string(),
        session_id: format!("{request_id}-session"),
        content: "status test".to_string(),
        max_total_tokens: None,
        max_turns: None,
        input: Default::default(),
        execution_origin: Some("interactive".to_string()),
        created_at: "2026-01-01T00:00:00Z".to_string(),
        deadline: None,
        execution_generation: None,
        execution_lease_expires_at: None,
        execution_lease_secs: None,
        request_hop: 0,
        interrupt_generation: None,
        caused_by_parent_request_id: None,
        caused_by_parent_request_doc_id: None,
        caused_by_parent_tool_call_id: None,
        caused_by_parent_tool_call_doc_id: None,
        caused_by_trigger_id: None,
        caused_by_trigger_kind: None,
        caused_by_source_doc_id: None,
        caused_by_correlation: None,
        caused_by_trigger_context: None,
        workspace_id: None,
        workspace_authority: None,
        workspace_owner_node_did: None,
        workspace_seal_hash: None,
        executed_model_name: None,
        executed_reasoning_effort: None,
        executed_service_tier: None,
        executed_inference_profile_id: None,
        executed_runtime_generation: None,
    }
}

fn unavailable_general(
) -> RapidHashMap<String, gents_automation::triggers::runtime_snapshot::UnavailableAgent> {
    RapidHashMap::from_iter([(
        "general".to_string(),
        gents_automation::triggers::runtime_snapshot::UnavailableAgent::new(
            AgentReadinessUnavailableReason::RuntimeConfigurationInvalid,
            "test runtime is not configured",
        ),
    )])
}

async fn fetch_runtime_row(node: &Arc<defra_node::Node>, node_did: &str) -> NodeRuntimeRow {
    let escaped_node_did = escape_graphql_string(node_did);
    let query = format!(
        r#"{{
            NodeRuntime(filter: {{ node_did: {{ _eq: "{escaped_node_did}" }} }}, limit: 1) {{
                reconcile_phase
                agent_executor_capacity
                agent_executor_queue_depth
                agent_executor_status_json
                last_reconcile_result
                last_reconcile_error
                last_reconcile_completed_at
            }}
        }}"#
    );
    let actor = identity::Did::new(node.node_identity_did().unwrap()).unwrap();
    let response = gents_store::config_client::ConfigAccess::local_as(node.clone(), actor)
        .execute(&query)
        .await
        .unwrap();
    let value = response
        .get("data")
        .and_then(|data| data.get("NodeRuntime"))
        .and_then(|rows| rows.as_array())
        .and_then(|rows| rows.first())
        .cloned()
        .expect("NodeRuntime row");
    serde_json::from_value(value).expect("decode NodeRuntime row")
}

async fn fetch_node_readiness_row(
    node: &Arc<defra_node::Node>,
    node_did: &str,
) -> NodeReadinessRow {
    let escaped_node_did = escape_graphql_string(node_did);
    let actor = identity::Did::new(node.node_identity_did().unwrap()).unwrap();
    let response = gents_store::config_client::ConfigAccess::local_as(node.clone(), actor)
        .execute(&format!(
            r#"{{
                NodeReadiness(
                    filter: {{ node_did: {{ _eq: "{escaped_node_did}" }} }},
                    limit: 1
                ) {{ snapshot_json updated_at }}
            }}"#
        ))
        .await
        .unwrap();
    let value = response
        .get("data")
        .and_then(|data| data.get("NodeReadiness"))
        .and_then(|rows| rows.as_array())
        .and_then(|rows| rows.first())
        .cloned()
        .expect("NodeReadiness row");
    serde_json::from_value(value).expect("decode NodeReadiness row")
}

async fn read_node_readiness_row(
    node: &Arc<defra_node::Node>,
    node_did: &str,
) -> gents_protocol::node_readiness::NodeReadinessRow {
    let row = fetch_node_readiness_row(node, node_did).await;
    gents_protocol::node_readiness::NodeReadinessRow {
        node_did: node_did.to_owned(),
        snapshot_json: row.snapshot_json,
        updated_at: row.updated_at,
    }
}

#[nuclei::test]
async fn restart_publishes_fail_closed_readiness_before_other_runtime_work() {
    let db = test_node().await;
    let node = db.node.clone();
    let node_did = node.node_identity_did().unwrap();

    let (first_owner, first) = RuntimeStatusHandle::start(
        node.clone(),
        node_did,
        crate::runtime::storage_fault::StorageFaultObservation::new(),
    );
    first.initialize_startup("general").await.unwrap();
    first
        .set_process_state_durable(ProcessLifecycleState::Ready)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<gents_protocol::node_readiness::NodeReadinessSnapshot>(
            &fetch_node_readiness_row(&node, node_did)
                .await
                .snapshot_json
        )
        .unwrap()
        .process_state,
        gents_protocol::node_readiness::NodeReadinessProcessState::Ready
    );
    first_owner.close().await.unwrap();

    let (second_owner, second) = RuntimeStatusHandle::start(
        node.clone(),
        node_did,
        crate::runtime::storage_fault::StorageFaultObservation::new(),
    );
    second.initialize_startup("general").await.unwrap();
    let restarted = serde_json::from_str::<gents_protocol::node_readiness::NodeReadinessSnapshot>(
        &fetch_node_readiness_row(&node, node_did)
            .await
            .snapshot_json,
    )
    .unwrap();
    assert_eq!(
        restarted.process_state,
        gents_protocol::node_readiness::NodeReadinessProcessState::Uninitialized,
        "a prior durable Ready must be overwritten before restart work can fail"
    );
    second_owner.close().await.unwrap();
}

fn status_test_snapshot(
    generation: u64,
    dispatcher: gents_observe::triggers::request_queue::RequestQueue,
) -> ActiveRuntimeSnapshot {
    ActiveRuntimeSnapshot {
        placement_basis: Default::default(),
        placement_bodies: Default::default(),
        generation,
        node: None,
        local_did: String::new(),
        workspace_root_revision: None,
        default_agent_did: "general".to_string(),
        agents: RapidHashMap::new(),
        tool_configs: RapidHashMap::new(),
        tool_surfaces: RapidHashMap::new(),
        backend_admission_configs: RapidHashMap::new(),
        unavailable_agents: RapidHashMap::new(),
        active_schedules: RapidHashMap::new(),
        unavailable_schedules: RapidHashSet::new(),
        active_event_triggers: RapidHashMap::new(),
        unavailable_event_triggers: RapidHashSet::new(),
        active_tasks: RapidHashMap::new(),
        dispatchers: RapidHashMap::from_iter([(
            "general".to_string(),
            gents_automation::triggers::runtime_snapshot::AgentDispatcher::single(dispatcher),
        )]),
        agent_executor_capacities: RapidHashMap::from_iter([("general".to_string(), 1)]),
    }
}

#[nuclei::test]
async fn startup_claim_demotes_a_killed_process_ready_row_before_any_runtime_work() {
    for claim in gents_lean_vocab::families::client_agent_readiness_restart_claim::cases::<
        gents_protocol::node_readiness::AgentReadinessUnavailableReason,
        gents_protocol::node_readiness::NodeReadinessProcessState,
    >() {
        replay_startup_claim_case(&claim).await;
    }
}

async fn replay_startup_claim_case(
    claim: &gents_lean_vocab::family::Case<
        gents_lean_vocab::families::client_agent_readiness_restart_claim::ReadinessInput<
            gents_protocol::node_readiness::AgentReadinessUnavailableReason,
            gents_protocol::node_readiness::NodeReadinessProcessState,
        >,
        gents_lean_vocab::families::client_agent_readiness_restart_claim::ClaimedRowOutput,
    >,
) {
    let db = test_node().await;
    let node = db.node.clone();
    let node_did = node.node_identity_did().unwrap().to_owned();
    let case = &claim.input;
    let (dispatcher, _requests) = gents_observe::triggers::request_queue::request_queue();

    let (killed_owner, killed) = RuntimeStatusHandle::start(
        node.clone(),
        node_did.clone(),
        crate::runtime::storage_fault::StorageFaultObservation::new(),
    );
    killed.initialize_startup("general").await.unwrap();
    killed
        .publish_startup_snapshot(&status_test_snapshot(case.active_generation, dispatcher))
        .await
        .unwrap();
    killed
        .publish_router_generation(case.router_generation)
        .await
        .unwrap();
    killed
        .set_process_state_durable(ProcessLifecycleState::Ready)
        .await
        .unwrap();
    drop(killed_owner);
    drop(killed);

    let row = read_node_readiness_row(&node, &node_did).await;
    assert!(
        !matches!(
            gents_protocol::node_readiness::project_node_readiness_summary(Some(&row), &node_did),
            gents_protocol::node_readiness::ProjectedNodeReadinessSummary::Unknown(_)
        ),
        "the killed process must leave a row every reader still projects as current"
    );

    crate::runtime::startup_readiness::claim_startup_readiness(&node, &node_did)
        .await
        .unwrap();

    let claimed = read_node_readiness_row(&node, &node_did).await;
    let (state, reason) = match gents_protocol::node_readiness::project_node_readiness_summary(
        Some(&claimed),
        &node_did,
    ) {
        gents_protocol::node_readiness::ProjectedNodeReadinessSummary::Observed(_) => {
            ("observed", None)
        }
        gents_protocol::node_readiness::ProjectedNodeReadinessSummary::Unknown(reason) => (
            "unknown",
            serde_json::to_value(reason)
                .unwrap()
                .as_str()
                .map(str::to_owned),
        ),
    };
    claim.check(
        gents_lean_vocab::families::client_agent_readiness_restart_claim::ClaimedRowOutput {
            state: state.to_owned(),
            reason,
        },
    );
    let snapshot =
        gents_protocol::node_readiness::decode_node_readiness_snapshot(&claimed, &node_did)
            .unwrap();
    assert_eq!(snapshot.process_state, case.process_state);
    assert_eq!(snapshot.active_generation, case.active_generation);
    assert_eq!(snapshot.router_generation, case.router_generation);
    assert_eq!(snapshot.default_agent_did, "general");
    assert!(
        snapshot
            .agents
            .iter()
            .any(|entry| entry.agent_did == "general"),
        "the claim keeps the predecessor's agent picture readable for diagnosis: {snapshot:?}"
    );
}

#[nuclei::test]
async fn runtime_status_persists_agent_executor_capacity_and_queue_depth() {
    let db = test_node().await;
    let node = db.node.clone();

    let (tx, _rx) = gents_observe::triggers::request_queue::request_queue();
    tx.send(status_test_request("queued-1")).unwrap();
    tx.send(status_test_request("queued-2")).unwrap();

    let status = RuntimeStatusHandle::new(node.clone(), node.node_identity_did().unwrap());
    status
        .publish_startup_snapshot(&ActiveRuntimeSnapshot {
            placement_basis: Default::default(),
            placement_bodies: Default::default(),
            generation: 1,
            node: None,
            local_did: String::new(),
            workspace_root_revision: None,
            default_agent_did: "general".to_string(),
            tool_configs: Default::default(),
            agents: RapidHashMap::new(),
            tool_surfaces: RapidHashMap::new(),
            backend_admission_configs: RapidHashMap::new(),
            unavailable_agents: RapidHashMap::new(),
            active_schedules: RapidHashMap::new(),
            unavailable_schedules: RapidHashSet::new(),
            active_event_triggers: RapidHashMap::new(),
            unavailable_event_triggers: RapidHashSet::new(),
            active_tasks: RapidHashMap::new(),
            dispatchers: RapidHashMap::from_iter([(
                "general".to_string(),
                gents_automation::triggers::runtime_snapshot::AgentDispatcher::single(tx),
            )]),
            agent_executor_capacities: RapidHashMap::from_iter([("general".to_string(), 3)]),
        })
        .await
        .unwrap();

    let row = fetch_runtime_row(&node, node.node_identity_did().unwrap()).await;
    assert_eq!(row.agent_executor_capacity, 3);
    assert_eq!(row.agent_executor_queue_depth, 2);

    let executor_status: serde_json::Value =
        serde_json::from_str(&row.agent_executor_status_json).unwrap();
    assert_eq!(
        executor_status,
        serde_json::json!({
            "general": {
                "worker_capacity": 3,
                "queue_depth": 2
            }
        })
    );
}

#[nuclei::test]
async fn executor_metrics_do_not_republish_unchanged_node_readiness() {
    let db = test_node().await;
    let node = db.node.clone();

    let (tx, _rx) = gents_observe::triggers::request_queue::request_queue();
    let snapshot = ActiveRuntimeSnapshot {
        placement_basis: Default::default(),
        placement_bodies: Default::default(),
        generation: 1,
        node: None,
        local_did: String::new(),
        workspace_root_revision: None,
        default_agent_did: "general".to_string(),
        tool_configs: Default::default(),
        agents: RapidHashMap::new(),
        tool_surfaces: RapidHashMap::new(),
        backend_admission_configs: RapidHashMap::new(),
        unavailable_agents: RapidHashMap::new(),
        active_schedules: RapidHashMap::new(),
        unavailable_schedules: RapidHashSet::new(),
        active_event_triggers: RapidHashMap::new(),
        unavailable_event_triggers: RapidHashSet::new(),
        active_tasks: RapidHashMap::new(),
        dispatchers: RapidHashMap::from_iter([(
            "general".to_string(),
            gents_automation::triggers::runtime_snapshot::AgentDispatcher::single(tx.clone()),
        )]),
        agent_executor_capacities: RapidHashMap::from_iter([("general".to_string(), 1)]),
    };
    let node_did = node.node_identity_did().unwrap();
    let status = RuntimeStatusHandle::new(node.clone(), node_did);
    status.publish_startup_snapshot(&snapshot).await.unwrap();
    let before = fetch_node_readiness_row(&node, node_did).await;

    tx.send(status_test_request("metric-only-change")).unwrap();
    status.publish_executor_snapshot(&snapshot).await;
    let after = fetch_node_readiness_row(&node, node_did).await;

    assert_eq!(after.snapshot_json, before.snapshot_json);
    assert_eq!(
        after.updated_at, before.updated_at,
        "executor polling must not become an incidental readiness writer"
    );
}

#[nuclei::test]
async fn runtime_status_serializes_persisted_generation_updates() {
    let db = test_node().await;
    let node = db.node.clone();

    let status = RuntimeStatusHandle::new(node.clone(), node.node_identity_did().unwrap());
    let startup = ActiveRuntimeSnapshot {
        placement_basis: Default::default(),
        placement_bodies: Default::default(),
        generation: 1,
        node: None,
        local_did: String::new(),
        workspace_root_revision: None,
        default_agent_did: "general".to_string(),
        tool_configs: Default::default(),
        agents: RapidHashMap::new(),
        tool_surfaces: RapidHashMap::new(),
        backend_admission_configs: RapidHashMap::new(),
        unavailable_agents: unavailable_general(),
        active_schedules: RapidHashMap::new(),
        unavailable_schedules: RapidHashSet::new(),
        active_event_triggers: RapidHashMap::new(),
        unavailable_event_triggers: RapidHashSet::new(),
        active_tasks: RapidHashMap::new(),
        dispatchers: RapidHashMap::new(),
        agent_executor_capacities: RapidHashMap::new(),
    };
    let applied = ActiveRuntimeSnapshot {
        placement_basis: Default::default(),
        placement_bodies: Default::default(),
        generation: 2,
        node: None,
        local_did: String::new(),
        workspace_root_revision: None,
        default_agent_did: "general".to_string(),
        tool_configs: Default::default(),
        agents: RapidHashMap::new(),
        tool_surfaces: RapidHashMap::new(),
        backend_admission_configs: RapidHashMap::new(),
        unavailable_agents: unavailable_general(),
        active_schedules: RapidHashMap::new(),
        unavailable_schedules: RapidHashSet::new(),
        active_event_triggers: RapidHashMap::new(),
        unavailable_event_triggers: RapidHashSet::new(),
        active_tasks: RapidHashMap::new(),
        dispatchers: RapidHashMap::new(),
        agent_executor_capacities: RapidHashMap::new(),
    };

    status.publish_startup_snapshot(&startup).await.unwrap();
    let status_for_snapshot = status.clone();
    let status_for_router = status.clone();
    let publish_snapshot = nuclei::spawn(async move {
        status_for_snapshot.publish_applied(&applied).await;
    });
    let publish_router = nuclei::spawn(async move {
        status_for_router
            .publish_router_generation(2)
            .await
            .unwrap();
    });
    publish_snapshot.await;
    publish_router.await;

    let row = fetch_runtime_row(&node, node.node_identity_did().unwrap()).await;
    assert_eq!(row.last_reconcile_result, "applied");
    assert!(
        !row.last_reconcile_completed_at.is_empty(),
        "applied publish must stamp last_reconcile_completed_at"
    );
    let readiness = fetch_node_readiness_row(&node, node.node_identity_did().unwrap()).await;
    let readiness: gents_protocol::node_readiness::NodeReadinessSnapshot =
        serde_json::from_str(&readiness.snapshot_json).expect("decode serialized readiness");
    assert_eq!(readiness.active_generation, 2);
    assert_eq!(readiness.router_generation, 2);
}

fn reconcile_snapshot(generation: u64) -> ActiveRuntimeSnapshot {
    ActiveRuntimeSnapshot {
        placement_basis: Default::default(),
        placement_bodies: Default::default(),
        generation,
        node: None,
        local_did: String::new(),
        workspace_root_revision: None,
        default_agent_did: "general".to_string(),
        tool_configs: Default::default(),
        agents: RapidHashMap::new(),
        tool_surfaces: RapidHashMap::new(),
        backend_admission_configs: RapidHashMap::new(),
        unavailable_agents: unavailable_general(),
        active_schedules: RapidHashMap::new(),
        unavailable_schedules: RapidHashSet::new(),
        active_event_triggers: RapidHashMap::new(),
        unavailable_event_triggers: RapidHashSet::new(),
        active_tasks: RapidHashMap::new(),
        dispatchers: RapidHashMap::new(),
        agent_executor_capacities: RapidHashMap::new(),
    }
}

async fn published_readiness(
    node: &Arc<defra_node::Node>,
) -> gents_protocol::node_readiness::NodeReadinessSnapshot {
    serde_json::from_str(
        &fetch_node_readiness_row(node, node.node_identity_did().unwrap())
            .await
            .snapshot_json,
    )
    .expect("decode published runtime contract readiness")
}

#[nuclei::test]
async fn runtime_status_generation_updates_match_lean_runtime_reconcile_cases() {
    for case in gents_lean_vocab::families::contracts_runtime_reconcile_status::cases() {
        let input = &case.input;
        let db = test_node().await;
        let node = db.node.clone();
        let status = RuntimeStatusHandle::new(node.clone(), node.node_identity_did().unwrap());
        status
            .publish_startup_snapshot(&reconcile_snapshot(input.pre_active_generation))
            .await
            .unwrap();
        status
            .publish_router_generation(input.pre_router_generation)
            .await
            .unwrap();
        let phase: ReconcilePhase =
            serde_json::from_value(serde_json::Value::String(input.pre_phase.clone())).unwrap();
        status.set_reconcile_phase(phase).await;
        match input.action.as_str() {
            "publish" => {
                status
                    .publish_applied(&reconcile_snapshot(crate::runtime::agent::next_generation(
                        input.pre_active_generation,
                    )))
                    .await;
                let row = fetch_runtime_row(&node, node.node_identity_did().unwrap()).await;
                assert_eq!(row.last_reconcile_result, "applied", "{}", input.name);
            }
            "routerObserve" => {
                let observed = published_readiness(&node).await.active_generation;
                status.publish_router_generation(observed).await.unwrap();
            }
            other => panic!("the status fixture cannot drive {other}"),
        }
        let row = fetch_runtime_row(&node, node.node_identity_did().unwrap()).await;
        let readiness = published_readiness(&node).await;
        case.check(
            gents_lean_vocab::families::contracts_runtime_reconcile_status::ReconcileStatusOutput {
                post_phase: row.reconcile_phase.clone(),
                post_active_generation: readiness.active_generation,
                post_router_generation: readiness.router_generation,
            },
        );
    }
}

#[nuclei::test]
async fn goal_settled_uses_live_runtime_status_cases() {
    let db = test_node().await;
    let node = db.node.clone();
    let node_did = db.node_identity.did().to_owned();
    let status = RuntimeStatusHandle::new(node, node_did);
    for case in gents_lean_vocab::families::identity_operations_readiness_settled::cases() {
        {
            let mut row = status.state.lock().await;
            row.reconcile_phase = if case.input.idle { "idle" } else { "applying" }.to_owned();
            row.last_reconcile_result = if !case.input.result_known {
                ""
            } else if case.input.result_error {
                "error"
            } else {
                "applied"
            }
            .to_owned();
        }
        let live = case.input.live_present.then_some(&status);
        case.check(gents_observe::goal::live_goal_reconcile_settled(live).await);
    }
}

#[nuclei::test]
async fn storage_full_readiness_write_is_retained_as_a_process_local_fault() {
    use gents_protocol::node_readiness::{
        project_node_readiness_summary, project_node_readiness_summary_with_storage,
        AgentReadinessEntry, AgentReadinessState, NodeReadinessProcessState as ProcessState,
        NodeReadinessRow as ReadinessRow, NodeReadinessSnapshot, ProjectedNodeReadinessSummary,
        RuntimeStorageObservation, NODE_READINESS_FORMAT_VERSION,
    };

    let db = test_node().await;
    let node = db.node.clone();
    let node_did = node.node_identity_did().unwrap().to_owned();
    let (owner, status) = RuntimeStatusHandle::start_with_readiness_writer(
        node.clone(),
        node_did.clone(),
        Arc::new(crate::test_support::readiness::StorageFullReadinessWriter),
        std::time::Duration::from_millis(1),
        crate::runtime::storage_fault::StorageFaultObservation::new(),
    );

    assert!(!status.storage_fault().is_unavailable());
    let error = status
        .initialize_startup("did:test:agent")
        .await
        .expect_err("a latched store cannot persist readiness");
    assert!(
        gents_store::graphql::is_storage_full(error.as_ref()),
        "{}",
        gents_protocol::error_chain::ErrorChain(error.as_ref()),
    );
    assert!(
        status.storage_fault().is_unavailable(),
        "the write that cannot be persisted must still be observable"
    );

    let stale_ready = ReadinessRow {
        node_did: node_did.clone(),
        snapshot_json: serde_json::to_string(&NodeReadinessSnapshot {
            format_version: NODE_READINESS_FORMAT_VERSION,
            process_state: ProcessState::Ready,
            active_generation: 1,
            router_generation: 1,
            default_agent_did: "did:test:agent".to_string(),
            agents: vec![AgentReadinessEntry {
                effective_inference: None,

                agent_did: "did:test:agent".to_string(),
                state: AgentReadinessState::Ready,
                reason: None,
            }],
            router_failed: false,
        })
        .unwrap(),
        updated_at: "2026-11-12T00:00:00Z".to_string(),
    };
    assert!(
        matches!(
            project_node_readiness_summary(Some(&stale_ready), &node_did),
            ProjectedNodeReadinessSummary::Observed(_)
        ),
        "the durable row alone cannot carry the fault"
    );
    assert_eq!(
        project_node_readiness_summary_with_storage(
            Some(&stale_ready),
            &node_did,
            status.storage_fault().observation(),
        ),
        ProjectedNodeReadinessSummary::Unknown(
            gents_protocol::row::AgentReadinessUnknownReason::StorageUnavailable
        ),
        "the reader must join the process-local fault with the frozen row"
    );
    assert_eq!(
        status.storage_fault().observation(),
        RuntimeStorageObservation::Unavailable
    );

    owner.close().await.ok();
    node.shutdown().await.unwrap();
}

/// A latched router failure is not erased by a later successful reconcile: the
/// runtime row keeps reporting the error until the process restarts.
#[nuclei::test]
async fn router_failure_stays_latched_through_a_later_applied_reconcile() {
    let db = test_node().await;
    let did = db.node_identity.did().to_owned();
    let (owner, status) =
        RuntimeStatusHandle::start_with_unbounded_test_clock(db.node.clone(), did.clone());
    status.initialize_startup("general").await.unwrap();

    status
        .publish_router_failed("router failed terminally after 6 consecutive failures: boom")
        .await;
    let failed = fetch_runtime_row(&db.node, &did).await;
    assert_eq!(failed.last_reconcile_result, "error");
    assert!(failed
        .last_reconcile_error
        .contains("router failed terminally"));

    status.publish_applied(&reconcile_snapshot(2)).await;
    let later = fetch_runtime_row(&db.node, &did).await;
    assert_eq!(
        later.last_reconcile_result, "error",
        "a successful reconcile must not report the router as healthy"
    );
    assert!(
        later
            .last_reconcile_error
            .contains("router failed terminally"),
        "the latched failure survives the later reconcile: {:?}",
        later.last_reconcile_error
    );

    owner.close().await.unwrap();
    db.node.shutdown().await.unwrap();
}

fn projected_summary(
    row: &gents_protocol::node_readiness::NodeReadinessRow,
    node_did: &str,
) -> gents_protocol::node_readiness::ProjectedNodeReadinessSummary {
    gents_protocol::node_readiness::project_node_readiness_summary(Some(row), node_did)
}

fn router_failed_unknown() -> gents_protocol::node_readiness::ProjectedNodeReadinessSummary {
    gents_protocol::node_readiness::ProjectedNodeReadinessSummary::Unknown(
        gents_protocol::node_readiness::AgentReadinessUnknownReason::RouterFailed,
    )
}

/// Publishes a ready node exactly as startup does: snapshot, router
/// generation aligned with it, process Ready.
async fn publish_ready_node(
    status: &RuntimeStatusHandle,
    generation: u64,
    dispatcher: gents_observe::triggers::request_queue::RequestQueue,
) {
    status.initialize_startup("general").await.unwrap();
    status
        .publish_startup_snapshot(&status_test_snapshot(generation, dispatcher))
        .await
        .unwrap();
    status.publish_router_generation(generation).await.unwrap();
    status
        .set_process_state_durable(ProcessLifecycleState::Ready)
        .await
        .unwrap();
}

fn decoded(
    row: &gents_protocol::node_readiness::NodeReadinessRow,
    node_did: &str,
) -> gents_protocol::node_readiness::NodeReadinessSnapshot {
    gents_protocol::node_readiness::decode_node_readiness_snapshot(row, node_did)
        .expect("the row decodes")
}

fn process_not_ready() -> gents_protocol::node_readiness::ProjectedNodeReadinessSummary {
    gents_protocol::node_readiness::ProjectedNodeReadinessSummary::Unknown(
        gents_protocol::node_readiness::AgentReadinessUnknownReason::ProcessNotReady,
    )
}

fn is_ready(summary: &gents_protocol::node_readiness::ProjectedNodeReadinessSummary) -> bool {
    matches!(
        summary,
        gents_protocol::node_readiness::ProjectedNodeReadinessSummary::Observed(summary)
            if summary.is_ready()
    )
}

const ROUTER_FAILED: &str = "router failed terminally after 6 consecutive failures: boom";

/// Overwrites the stored readiness row's JSON as an older build would have
/// left it, through the same update the startup claim uses.
async fn overwrite_readiness_json(node: &Arc<defra_node::Node>, node_did: &str, json: &str) {
    use anyhow::Context as _;
    use gents_protocol::document_query::{
        fields::node_readiness as readiness_fields, Filter, Input, Update,
    };
    let actor = identity::Did::new(node_did).unwrap();
    let access = gents_store::config_client::ConfigAccess::local_as(node.clone(), actor);
    access
        .transact_write("test.readiness.overwrite", |txn| {
            Box::pin(async move {
                let update = Update::matching(
                    Filter::eq(readiness_fields::NODE_DID, node_did),
                    Input::new()
                        .set(readiness_fields::SNAPSHOT_JSON, json)
                        .set(readiness_fields::UPDATED_AT, "2026-12-04T00:00:00Z"),
                )
                .render();
                let response = txn.run(&update).await?;
                gents_protocol::graphql::extract_mutation_doc_id(&response, "NodeReadiness")
                    .context("readiness row to overwrite")?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();
}

/// D2 = A: the terminal router failure reaches the readiness row (format 4
/// `router_failed`), and every reader projects the node not ready with the
/// `router_failed` reason. Read straight after the one failure write.
#[nuclei::test]
async fn router_failure_publishes_a_format_4_not_ready_row() {
    let db = test_node().await;
    let node = db.node.clone();
    let node_did = node.node_identity_did().unwrap().to_owned();
    let (dispatcher, _requests) = gents_observe::triggers::request_queue::request_queue();
    let (owner, status) =
        RuntimeStatusHandle::start_with_unbounded_test_clock(node.clone(), node_did.clone());
    publish_ready_node(&status, 2, dispatcher).await;
    let before = read_node_readiness_row(&node, &node_did).await;
    assert!(is_ready(&projected_summary(&before, &node_did)));

    status.publish_router_failed(ROUTER_FAILED).await;

    let failed = read_node_readiness_row(&node, &node_did).await;
    let snapshot = decoded(&failed, &node_did);
    assert_eq!(snapshot.format_version, 4);
    assert!(snapshot.router_failed);
    assert_eq!(
        snapshot.process_state,
        gents_protocol::node_readiness::NodeReadinessProcessState::Ready,
        "the process state itself is unchanged; router_failed carries the fault"
    );
    assert_eq!(
        projected_summary(&failed, &node_did),
        router_failed_unknown()
    );
    let projection = gents_protocol::node_readiness::project_node_readiness(
        Some(&failed),
        &node_did,
        ["general"],
        Some("general"),
    );
    assert_eq!(
        projection.agents.get("general"),
        Some(
            &gents_protocol::node_readiness::ProjectedAgentReadiness::Unknown(
                gents_protocol::node_readiness::AgentReadinessUnknownReason::RouterFailed
            )
        )
    );

    owner.close().await.unwrap();
    node.shutdown().await.unwrap();
}

/// The latch: after the one failure write, every ordinary write this process
/// goes on making keeps `router_failed`. The row is read after each write,
/// and each write is shown to have landed (the field it changes is read
/// back), so a write that dropped the flag would show at once. Nothing sets
/// the flag again in between.
#[nuclei::test]
async fn router_failure_survives_every_later_write_this_process_makes() {
    use gents_protocol::node_readiness::{NodeReadinessProcessState, ProcessAction};
    let db = test_node().await;
    let node = db.node.clone();
    let node_did = node.node_identity_did().unwrap().to_owned();
    let (dispatcher, _requests) = gents_observe::triggers::request_queue::request_queue();
    let (owner, status) =
        RuntimeStatusHandle::start_with_unbounded_test_clock(node.clone(), node_did.clone());
    publish_ready_node(&status, 2, dispatcher.clone()).await;
    status.publish_router_failed(ROUTER_FAILED).await;

    // Reads the row, checks the write landed and the flag is still there.
    let after = |write: &'static str| {
        let node = node.clone();
        let node_did = node_did.clone();
        async move {
            let row = read_node_readiness_row(&node, &node_did).await;
            let snapshot = decoded(&row, &node_did);
            assert!(snapshot.router_failed, "{write} dropped router_failed");
            assert_eq!(
                projected_summary(&row, &node_did),
                router_failed_unknown(),
                "{write} published the node as something else"
            );
            snapshot
        }
    };
    let failed = after("the failure write").await;
    assert_eq!((failed.active_generation, failed.router_generation), (2, 2));

    status
        .publish_startup_snapshot(&status_test_snapshot(3, dispatcher.clone()))
        .await
        .unwrap();
    assert_eq!(after("a new snapshot").await.active_generation, 3);

    status.publish_router_generation(3).await.unwrap();
    assert_eq!(
        after("its router acknowledgement").await.router_generation,
        3
    );

    status
        .publish_applied(&status_test_snapshot(4, dispatcher.clone()))
        .await;
    assert_eq!(after("an applied reconcile").await.active_generation, 4);

    status.publish_router_generation(4).await.unwrap();
    assert_eq!(
        after("its router acknowledgement").await.router_generation,
        4
    );

    status
        .set_process_state_durable(ProcessLifecycleState::Recovering)
        .await
        .unwrap();
    assert_eq!(
        after("a process state change").await.process_state,
        NodeReadinessProcessState::Recovering
    );

    status
        .set_process_state_durable(ProcessLifecycleState::Ready)
        .await
        .unwrap();
    assert_eq!(
        after("Ready again").await.process_state,
        NodeReadinessProcessState::Ready
    );

    assert_eq!(
        status
            .apply_process_action(ProcessAction::BeginShutdown, false, false)
            .await
            .unwrap(),
        Ok(NodeReadinessProcessState::ShuttingDown)
    );
    assert_eq!(
        after("BeginShutdown").await.process_state,
        NodeReadinessProcessState::ShuttingDown
    );

    owner.close().await.unwrap();
    node.shutdown().await.unwrap();
}

/// Starts a status handle whose readiness writer rejects the first `writes`
/// writes that carry `router_failed` (fatally, as on a full disk).
fn status_rejecting_router_failed(
    node: &Arc<defra_node::Node>,
    node_did: &str,
    writes: usize,
) -> (
    Arc<crate::test_support::readiness::RejectRouterFailedDefraWriter>,
    RuntimeStatusOwner,
    RuntimeStatusHandle,
) {
    let writer = Arc::new(
        crate::test_support::readiness::RejectRouterFailedDefraWriter::rejecting(
            node.clone(),
            writes,
        ),
    );
    let (owner, status) = RuntimeStatusHandle::start_with_readiness_writer(
        node.clone(),
        node_did.to_owned(),
        writer.clone(),
        std::time::Duration::from_millis(1),
        crate::runtime::storage_fault::StorageFaultObservation::new(),
    );
    (writer, owner, status)
}

/// The router-failure write fails, and so does every write carrying the flag,
/// until storage recovers. The flag stays latched in the publisher: a later
/// ordinary write carries it (so it is rejected too), and once writes land
/// again the row reads RouterFailed.
#[nuclei::test]
async fn a_lost_router_failure_write_is_carried_by_every_later_write() {
    use std::sync::atomic::Ordering;
    let db = test_node().await;
    let node = db.node.clone();
    let node_did = node.node_identity_did().unwrap().to_owned();
    let (dispatcher, _requests) = gents_observe::triggers::request_queue::request_queue();
    let (writer, owner, status) = status_rejecting_router_failed(&node, &node_did, usize::MAX);
    publish_ready_node(&status, 2, dispatcher).await;

    status.publish_router_failed(ROUTER_FAILED).await;
    let lost = read_node_readiness_row(&node, &node_did).await;
    assert!(
        !decoded(&lost, &node_did).router_failed,
        "every write carrying the flag is rejected, so the row is still the ready one"
    );
    assert!(is_ready(&projected_summary(&lost, &node_did)));

    // The writer rejects only snapshots that carry the flag, so this ordinary
    // write (the same router acknowledgement again) fails only if it carries it.
    let later = status.publish_router_generation(2).await;
    assert!(
        later.is_err(),
        "a later ordinary write must carry the latched flag: {later:?}"
    );

    writer.reject_router_failed.store(0, Ordering::SeqCst);
    status.publish_router_generation(2).await.unwrap();
    let published = read_node_readiness_row(&node, &node_did).await;
    assert!(decoded(&published, &node_did).router_failed);
    assert_eq!(
        projected_summary(&published, &node_did),
        router_failed_unknown(),
        "a later write must not publish the node ready after a lost failure write"
    );

    owner.close().await.unwrap();
    node.shutdown().await.unwrap();
}

/// After a terminal router failure the process may make no further readiness
/// write. A lost router-failure write is therefore retried by the publisher
/// on its own until it lands: here the first three attempts are rejected and
/// nothing else is written.
#[nuclei::test]
async fn a_lost_router_failure_write_is_retried_until_it_lands() {
    use std::sync::atomic::Ordering;
    let db = test_node().await;
    let node = db.node.clone();
    let node_did = node.node_identity_did().unwrap().to_owned();
    let (dispatcher, _requests) = gents_observe::triggers::request_queue::request_queue();
    let (writer, owner, status) = status_rejecting_router_failed(&node, &node_did, 3);
    publish_ready_node(&status, 2, dispatcher).await;

    status.publish_router_failed(ROUTER_FAILED).await;

    // No other readiness call from here on: wait for the writer to report a
    // flagged write that landed (an event, not a poll), up to 10 s.
    let landed_in_time = nuclei::time::timeout(
        std::time::Duration::from_secs(10),
        writer.router_failed_landed.notified(),
    )
    .await;
    assert!(
        landed_in_time.is_ok(),
        "the lost router-failure write was not retried: no write carrying the flag \
         landed within 10 s, after {} attempt(s) carrying it",
        writer.router_failed_attempts.load(Ordering::SeqCst)
    );
    let landed = read_node_readiness_row(&node, &node_did).await;
    assert!(decoded(&landed, &node_did).router_failed);
    assert_eq!(
        projected_summary(&landed, &node_did),
        router_failed_unknown()
    );
    assert_eq!(writer.reject_router_failed.load(Ordering::SeqCst), 0);
    assert!(
        writer.router_failed_attempts.load(Ordering::SeqCst) >= 4,
        "three rejected attempts, then the one that landed"
    );

    owner.close().await.unwrap();
    node.shutdown().await.unwrap();
}

/// Restart after a router failure in a process that did not stop cleanly
/// (its row is left Ready): the new process's claim rewrites it as format 4,
/// Recovering, with the flag cleared; the restarted process then publishes
/// a ready node.
#[nuclei::test]
async fn router_failure_clears_when_a_new_process_claims_the_row() {
    let db = test_node().await;
    let node = db.node.clone();
    let node_did = node.node_identity_did().unwrap().to_owned();
    let (dispatcher, _requests) = gents_observe::triggers::request_queue::request_queue();

    let (failed_owner, failed) = RuntimeStatusHandle::start(
        node.clone(),
        node_did.clone(),
        crate::runtime::storage_fault::StorageFaultObservation::new(),
    );
    publish_ready_node(&failed, 2, dispatcher.clone()).await;
    failed.publish_router_failed(ROUTER_FAILED).await;
    failed_owner.close().await.unwrap();
    drop(failed);
    let left_behind = read_node_readiness_row(&node, &node_did).await;
    assert_eq!(
        projected_summary(&left_behind, &node_did),
        router_failed_unknown()
    );

    crate::runtime::startup_readiness::claim_startup_readiness(&node, &node_did)
        .await
        .unwrap();
    let claimed = read_node_readiness_row(&node, &node_did).await;
    let claimed_snapshot = decoded(&claimed, &node_did);
    assert_eq!(claimed_snapshot.format_version, 4);
    assert!(!claimed_snapshot.router_failed);
    assert_eq!(projected_summary(&claimed, &node_did), process_not_ready());

    let (restarted_owner, restarted) = RuntimeStatusHandle::start(
        node.clone(),
        node_did.clone(),
        crate::runtime::storage_fault::StorageFaultObservation::new(),
    );
    publish_ready_node(&restarted, 2, dispatcher).await;
    let ready = read_node_readiness_row(&node, &node_did).await;
    assert!(
        is_ready(&projected_summary(&ready, &node_did)),
        "the restarted process publishes a ready node"
    );

    restarted_owner.close().await.unwrap();
    node.shutdown().await.unwrap();
}

/// Restart after a graceful stop (Begin/FinishShutdown) that followed a
/// router failure: the row is Shutdown with the flag. Lean `ProcessState.next`
/// refuses to claim a Shutdown row, so its state stays Shutdown, but the
/// claim still clears the stopped process's router failure.
#[nuclei::test]
async fn router_failure_clears_on_restart_after_a_graceful_stop() {
    use gents_protocol::node_readiness::{NodeReadinessProcessState, ProcessAction};
    let db = test_node().await;
    let node = db.node.clone();
    let node_did = node.node_identity_did().unwrap().to_owned();
    let (dispatcher, _requests) = gents_observe::triggers::request_queue::request_queue();

    let (failed_owner, failed) = RuntimeStatusHandle::start(
        node.clone(),
        node_did.clone(),
        crate::runtime::storage_fault::StorageFaultObservation::new(),
    );
    publish_ready_node(&failed, 2, dispatcher.clone()).await;
    failed.publish_router_failed(ROUTER_FAILED).await;
    failed
        .apply_process_action(ProcessAction::BeginShutdown, false, false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        failed
            .apply_process_action(ProcessAction::FinishShutdown, false, true)
            .await
            .unwrap(),
        Ok(NodeReadinessProcessState::Shutdown)
    );
    failed_owner.close().await.unwrap();
    drop(failed);
    let stopped = read_node_readiness_row(&node, &node_did).await;
    assert_eq!(
        decoded(&stopped, &node_did).process_state,
        NodeReadinessProcessState::Shutdown
    );
    assert!(decoded(&stopped, &node_did).router_failed);
    assert_eq!(
        projected_summary(&stopped, &node_did),
        router_failed_unknown()
    );

    crate::runtime::startup_readiness::claim_startup_readiness(&node, &node_did)
        .await
        .unwrap();
    let claimed = read_node_readiness_row(&node, &node_did).await;
    let claimed_snapshot = decoded(&claimed, &node_did);
    assert_eq!(
        claimed_snapshot.process_state,
        NodeReadinessProcessState::Shutdown,
        "a clean Shutdown row keeps its state through the claim"
    );
    assert!(
        !claimed_snapshot.router_failed,
        "the restart clears the stopped process's router failure"
    );
    assert_eq!(claimed_snapshot.format_version, 4);
    assert_eq!(projected_summary(&claimed, &node_did), process_not_ready());

    let (restarted_owner, restarted) = RuntimeStatusHandle::start(
        node.clone(),
        node_did.clone(),
        crate::runtime::storage_fault::StorageFaultObservation::new(),
    );
    publish_ready_node(&restarted, 2, dispatcher).await;
    let ready = read_node_readiness_row(&node, &node_did).await;
    assert!(is_ready(&projected_summary(&ready, &node_did)));

    restarted_owner.close().await.unwrap();
    node.shutdown().await.unwrap();
}

/// A row the claim would leave in the same process state (Recovering) is
/// still rewritten when it carries the flag: the claim acts on the flag
/// alone.
#[nuclei::test]
async fn the_claim_clears_the_flag_on_a_row_whose_state_it_keeps() {
    use gents_protocol::node_readiness::NodeReadinessProcessState;
    let db = test_node().await;
    let node = db.node.clone();
    let node_did = node.node_identity_did().unwrap().to_owned();
    let (dispatcher, _requests) = gents_observe::triggers::request_queue::request_queue();
    let (owner, status) =
        RuntimeStatusHandle::start_with_unbounded_test_clock(node.clone(), node_did.clone());
    publish_ready_node(&status, 2, dispatcher).await;
    status.publish_router_failed(ROUTER_FAILED).await;
    status
        .set_process_state_durable(ProcessLifecycleState::Recovering)
        .await
        .unwrap();
    owner.close().await.unwrap();
    drop(status);
    let left_behind = read_node_readiness_row(&node, &node_did).await;
    assert_eq!(
        decoded(&left_behind, &node_did).process_state,
        NodeReadinessProcessState::Recovering
    );
    assert!(decoded(&left_behind, &node_did).router_failed);

    crate::runtime::startup_readiness::claim_startup_readiness(&node, &node_did)
        .await
        .unwrap();
    let claimed = read_node_readiness_row(&node, &node_did).await;
    assert_eq!(
        decoded(&claimed, &node_did).process_state,
        NodeReadinessProcessState::Recovering
    );
    assert!(!decoded(&claimed, &node_did).router_failed);
    assert_eq!(projected_summary(&claimed, &node_did), process_not_ready());

    node.shutdown().await.unwrap();
}

/// Upgrade: the first start of this build claims a format 3 row an older
/// build left. The claim rewrites it as format 4; a claim that kept
/// `format_version` 3 while writing the new field would leave a malformed
/// row (a v3 row carrying `router_failed`).
#[nuclei::test]
async fn a_format_3_row_left_by_an_older_build_is_claimed_as_format_4() {
    use gents_protocol::node_readiness::NodeReadinessProcessState;
    let db = test_node().await;
    let node = db.node.clone();
    let node_did = node.node_identity_did().unwrap().to_owned();
    let (dispatcher, _requests) = gents_observe::triggers::request_queue::request_queue();
    let (owner, status) =
        RuntimeStatusHandle::start_with_unbounded_test_clock(node.clone(), node_did.clone());
    publish_ready_node(&status, 2, dispatcher).await;
    owner.close().await.unwrap();
    drop(status);
    let format_3 = r#"{"format_version":3,"process_state":"ready","active_generation":2,"router_generation":2,"default_agent_did":"general","agents":[{"agent_did":"general","state":"ready","reason":null}]}"#;
    overwrite_readiness_json(&node, &node_did, format_3).await;
    let older = read_node_readiness_row(&node, &node_did).await;
    assert_eq!(older.snapshot_json, format_3);
    assert_eq!(decoded(&older, &node_did).format_version, 3);
    assert!(is_ready(&projected_summary(&older, &node_did)));

    crate::runtime::startup_readiness::claim_startup_readiness(&node, &node_did)
        .await
        .unwrap();
    let claimed = read_node_readiness_row(&node, &node_did).await;
    let claimed_snapshot =
        gents_protocol::node_readiness::decode_node_readiness_snapshot(&claimed, &node_did)
            .unwrap_or_else(|reason| {
                panic!(
                    "the claimed row must decode, got {reason:?}: {}",
                    claimed.snapshot_json
                )
            });
    assert_eq!(claimed_snapshot.format_version, 4);
    assert!(!claimed_snapshot.router_failed);
    assert_eq!(
        claimed_snapshot.process_state,
        NodeReadinessProcessState::Recovering
    );
    assert_eq!(projected_summary(&claimed, &node_did), process_not_ready());

    node.shutdown().await.unwrap();
}

/// The embedded runtime's start-up wait reads the raw row. A node that is
/// ready in every other respect (process Ready, reconcile idle, generations
/// aligned, its agent Ready) must not pass it once its router has failed.
#[nuclei::test]
async fn the_embedded_ready_wait_refuses_a_node_whose_router_failed() {
    let db = test_node().await;
    let node = db.node.clone();
    let node_did = node.node_identity_did().unwrap().to_owned();
    let (dispatcher, _requests) = gents_observe::triggers::request_queue::request_queue();
    let (owner, status) =
        RuntimeStatusHandle::start_with_unbounded_test_clock(node.clone(), node_did.clone());
    publish_ready_node(&status, 2, dispatcher).await;
    crate::runtime::embedded::wait_for_runtime_ready_within(
        &node,
        &node_did,
        std::time::Duration::from_secs(5),
    )
    .await
    .expect("the ready node passes the wait before its router fails");

    status.publish_router_failed(ROUTER_FAILED).await;
    let failed = read_node_readiness_row(&node, &node_did).await;
    assert!(decoded(&failed, &node_did).router_failed);
    let wait = crate::runtime::embedded::wait_for_runtime_ready_within(
        &node,
        &node_did,
        std::time::Duration::from_millis(300),
    )
    .await;
    let error = wait.expect_err("a node whose router failed is not ready");
    assert!(
        format!("{error:#}").contains("did not reach ready state"),
        "{error:#}"
    );

    owner.close().await.unwrap();
    node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn publish_error_keeps_latched_router_failure() {
    let db = test_node().await;
    let node = db.node.clone();
    let node_did = node.node_identity_did().unwrap().to_owned();
    let status = RuntimeStatusHandle::new(node.clone(), node_did.clone());

    status.publish_router_failed(ROUTER_FAILED).await;
    status.publish_error("later reconcile warning").await;

    let row = fetch_runtime_row(&node, &node_did).await;
    assert_eq!(row.last_reconcile_result, "error");
    assert_eq!(row.last_reconcile_error, ROUTER_FAILED);
    node.shutdown().await.unwrap();
}
