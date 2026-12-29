use super::*;
use gents_automation::triggers::engine::goal_source::GoalSource;
use gents_automation::triggers::engine::TriggerSource as _;
use gents_automation::triggers::runtime_snapshot::ActiveRuntimeSnapshot;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::row::{AgentRequest, AgentRequestRow};

use gents_session::request::lifecycle::test_support::{
    expire_observed_execution, output_segment_snapshot, request_row,
};
use gents_session::request::lifecycle::RequestLifecycle;
use gents_store::identity::NodeIdentity;
use std::sync::Arc;

#[nuclei::test]
async fn expired_execution_recovers_one_goal_successor_that_reopens_existing_workspace_changes() {
    let dir = tempfile::tempdir().unwrap();
    let db = gents_store::test_support::TestStore::start(
        "workspace-recovery-successor",
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let node = db.node.clone();
    let identity = Arc::new(gents_store::test_support::held_runtime_identity(
        db.node_identity.did(),
    ));
    let did = identity.did();
    let binding = gents_store::identity::provision_agent_identity(identity.as_ref()).unwrap();
    let admin = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(did).unwrap(),
    );
    gents_documents::test_support::bootstrap_signed_test_node(&admin, did).await;
    gents_inference::test_support::install_test_agent_binding_with_access(
        did,
        "workspace recovery",
        &binding,
        &admin,
    )
    .await;
    let agent = gents_store::identity::resolve_agent_identity(identity.as_ref(), &binding).unwrap();
    let agent_did = agent.did();
    let access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        identity::Did::new(agent_did).unwrap(),
        agent.as_ref(),
    )
    .unwrap();
    access
        .transact_write("test.workspace_recovery_session", |txn| {
            Box::pin(async move {
                gents_session::session::ensure_session_in_txn(
                    txn,
                    gents_session::session::NewAgentSession {
                        session_id: "workspace-recovery-session",
                        node_did: did,
                        agent_did,
                        requester_did: Some(agent_did),
                        title: None,
                        provenance: None,
                        created_at: "2026-09-01T00:00:00Z",
                    },
                )
                .await
                .map(|_| ())
            })
        })
        .await
        .unwrap();
    // The session's creator publishes its relationships, as client and goal
    // sessions do, before runtime successors may target it.
    let (session_doc, agent_doc) = access
        .transact_readonly("test.workspace_recovery_targets", |txn| {
            Box::pin(async move {
                let session =
                    gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
                        txn,
                        did,
                        "workspace-recovery-session",
                    )
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("fixture session is missing"))?
                    .doc_id;
                let (agent_doc, _) = gents_documents::read_desired_state_record_in_txn(
                    txn,
                    gents_store::collection::Collection::Agent,
                    did,
                    agent_did,
                )
                .await?
                .ok_or_else(|| anyhow::anyhow!("fixture Agent is missing"))?;
                Ok::<_, anyhow::Error>((session, agent_doc))
            })
        })
        .await
        .unwrap();
    gents_session::session::grant_created_session_relationships(
        &access,
        &session_doc,
        &agent_doc,
        agent_did,
    )
    .await
    .unwrap();
    let workspace_path = dir.path().join("existing-workspace");
    std::fs::create_dir(&workspace_path).unwrap();
    std::fs::write(
        workspace_path.join("unfinished.txt"),
        "existing durable work\n",
    )
    .unwrap();
    let workspace = gents_session::workspace::IsolatedWorkspaceDoc {
        path_capability: gents_session::workspace::WorkspacePathCapability::exact_paths(vec![])
            .unwrap(),
        workspace_id: "recovery-workspace".into(),
        work_unit_id: "work-unit".into(),
        repository_id: "repository".into(),
        base_sha: "base".into(),
        branch: "existing-branch".into(),
        creation_policy: "git_worktree_diff".into(),
        adapter: "git_worktree".into(),
        owner_node_did: did.into(),
        writer_principal: agent_did.into(),
        integrator_principal: agent_did.into(),
        instruction_manifest: "{}".into(),
        seal_hash: None,
        lifecycle_state: "ready".into(),
        caused_by_invocation_id: "invocation".into(),
        caused_by_correlation: "correlation".into(),
        route: Default::default(),
    };
    let placement = gents_session::workspace::WorkspacePlacementDoc {
        workspace_id: workspace.workspace_id.clone(),
        owner_node_did: did.into(),
        host_path: workspace_path.to_string_lossy().into_owned(),
        repository_placement_id: "repository-placement".into(),
        adapter: "git_worktree".into(),
        adapter_version: "1".into(),
        dirty_base: false,
        dirty_base_summary: String::new(),
        provisioning_state: "ready".into(),
        observed_tree_hash: String::new(),
    };
    fn upserted_doc_id(response: &serde_json::Value, field: &str) -> anyhow::Result<String> {
        let rows = gents_store::graphql::mutation_documents(response, field)?
            .ok_or_else(|| anyhow::anyhow!("{field} omitted its document"))?;
        anyhow::ensure!(rows.len() == 1, "{field} affected {} documents", rows.len());
        Ok(rows[0]["_docID"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("{field} omitted _docID"))?
            .to_owned())
    }
    // The selected Agent publishes and reads its workspace and local placement.
    access
        .transact_write("test.workspace_recovery_workspace", |txn| {
            let workspace = &workspace;
            let placement = &placement;
            Box::pin(async move {
                let response = txn
                    .execute(
                        &gents_session::workspace::isolated_workspace_upsert_mutation(workspace),
                    )
                    .await?;
                let workspace_doc = upserted_doc_id(&response, "upsert_IsolatedWorkspace")?;
                txn.add_actor_relationship(
                    "IsolatedWorkspace",
                    &workspace_doc,
                    "writer",
                    &workspace.writer_principal.parse()?,
                )
                .await?;
                let response = txn
                    .execute(
                        &gents_session::workspace::workspace_placement_upsert_mutation(
                            placement,
                            "2026-09-01T00:00:00Z",
                        ),
                    )
                    .await?;
                let placement_doc = upserted_doc_id(&response, "upsert_WorkspacePlacement")?;
                txn.add_resource_relationship(
                    "WorkspacePlacement",
                    &placement_doc,
                    "parent",
                    "workspaces",
                    &workspace_doc,
                )
                .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();
    let mut create = gents_protocol::request_admission::AgentRequestCreate::base(
        gents_protocol::request_admission::RequestPurpose::Normal,
        "workspace-recovery-parent",
        gents_protocol::request_admission::RequestScope::new(
            did,
            agent_did,
            agent_did,
            "workspace-recovery-session",
        ),
        "resume durable work",
        "interactive",
        "2026-09-01T00:00:00Z",
        gents_protocol::request_admission::AgentRequestAdmissionRecord::local_self(agent_did),
    );
    create.workspace_id = Some(workspace.workspace_id.clone());
    create.workspace_authority = Some("readOnly".into());
    create.workspace_owner_node_did = Some(did.into());
    create.request_hop = 2;
    create.caused_by_parent_request_id = Some("grandparent-request".into());
    create.caused_by_parent_request_doc_id = Some("grandparent-request-doc".into());
    create.caused_by_parent_tool_call_id = Some("grandparent-tool".into());
    create.caused_by_parent_tool_call_doc_id = Some("grandparent-tool-doc".into());
    gents_session::request::admission::sign_agent_request_create(agent.as_ref(), &mut create)
        .await
        .unwrap();
    access
        .write(
            "test.workspace_recovery_parent",
            &gents_store::test_support::filed_rows_as(&access, &create.graphql_mutation().unwrap())
                .await,
        )
        .await
        .unwrap();
    async fn requests(
        access: &gents_store::config_client::ConfigAccess,
        owner: &str,
        requester: &str,
    ) -> Vec<AgentRequest> {
        let scope = gents_protocol::session::session_scope_filter(
            owner,
            "workspace-recovery-session",
            Some(requester),
        );
        let response = access
            .execute(&format!(
                "{{AgentRequest(filter: {{{scope}}}) {{{}}}}}",
                gents_protocol::request_admission::SIGNED_REQUEST_FIELDS
            ))
            .await
            .expect("AgentRequest read as its Agent");
        serde_json::from_value::<Vec<AgentRequestRow>>(response["data"]["AgentRequest"].clone())
            .unwrap()
            .into_iter()
            .map(|row| AgentRequest::try_from(row).unwrap())
            .collect()
    }
    let parent = requests(&access, did, agent_did).await.remove(0);
    let mut owner = RequestLifecycle::new_with_node_did(node.clone(), parent, 60);
    owner.bind_managed_agent(agent.as_ref()).unwrap();
    owner.claim().await.unwrap();
    let writer = gents_session::request::streaming::DefraStreamWriter::new_managed(
        node.clone(),
        agent.as_ref(),
        Duration::ZERO,
    )
    .unwrap();
    owner.begin_owned_execution(&writer).await.unwrap();
    let response_id = owner.request().doc_id.clone();
    writer
        .start_provider_attempt(&response_id, 0, 0, "inference.1".parse().unwrap())
        .await;
    writer
        .flush_native_partial(
            &owner,
            &gents_protocol::message::Message::assistant("partial durable response"),
        )
        .await
        .unwrap();
    let parent = owner.request().clone();
    let parent_overlay = gents_session::workspace::resolve_request_workspace_overlay_with_identity(
        &node,
        agent.as_ref(),
        &parent,
        owner.execution_generation().unwrap(),
        false,
        Some(dir.path()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(parent_overlay.cwd.join("unfinished.txt")).unwrap(),
        "existing durable work\n"
    );
    gents_observe::goal::seed_goal_from_access(
        &access,
        did,
        &parent.session_id,
        Some("Finish existing work"),
        Some(gents_protocol::goal_status::GoalStatus::Active),
        None,
        None,
    )
    .await
    .unwrap();
    expire_observed_execution(&access, &parent.doc_id).await;
    assert_eq!(
        RequestLifecycle::recover_all_with_identities(&node, did, std::slice::from_ref(&agent))
            .await
            .unwrap()
            .requests_recovered,
        1
    );
    assert_eq!(
        request_row(&access, &parent.doc_id).await.lifecycle_state,
        Some(RequestLifecycleState::Failed)
    );
    let refused = gents_session::workspace::resolve_request_workspace_overlay_with_identity(
        &node,
        agent.as_ref(),
        &parent,
        owner.execution_generation().unwrap(),
        false,
        Some(dir.path()),
    )
    .await
    .expect_err("an ended request is given no workspace");
    assert!(
        gents_session::request::lifecycle::ExecutionOwnershipLost::occurs_in(&refused),
        "{refused:#}"
    );
    let recovered_output = output_segment_snapshot(&access, &parent.doc_id).await;
    assert!(recovered_output
        .to_string()
        .contains("partial durable response"));
    let runtime_node = Arc::new(gents_store::identity::RuntimeNode {
        node_did: did.to_owned(),
        identity: identity.clone(),
        default_agent_did: agent_did.to_owned(),
        display_name: None,
        enabled: true,
    });
    let resolved_agent = Arc::new(gents_inference::resolved::ResolvedAgent {
        agent_did: agent_did.to_owned(),
        display_name: None,
        node: runtime_node.clone(),
        agent_identity: agent.clone(),
        configuration: gents_inference::resolved::ResolvedConfiguration::Static,
        backend_id: None,
        backend_provider_kind:
            gents_inference::backends::provider::BackendProviderKind::OpenAiCompatible,
        openai_wire_api: gents_loop::openai_wire::OpenAiWireApi::ChatCompletions,
        backend_endpoint: String::new(),
        backend_auth: gents_documents::BackendAuth::Unauthenticated,
        claude_platform: None,
        client_version: None,
        model_name: "fixture".into(),
        profile_id: None,
        service_tier: None,
        replay_plaintext_reasoning: false,
        resolved_reasoning_efforts: None,
        context_window: 8192,
        max_output_tokens: 1024,
        max_turns: 2,
        max_turns_provenance: gents_inference::resolved::MaxTurnsProvenance::Default,
        message_time_mode: Default::default(),
        system_prompt: String::new(),
        compaction: None,
        compaction_inference: None,
        max_total_tokens: None,
        max_invalid_tool_calls: gents_loop::loop_stream::DEFAULT_MAX_INVALID_TOOL_CALLS,
        repeated_tool_failure_limit: gents_loop::loop_stream::DEFAULT_REPEATED_TOOL_FAILURE_LIMIT,
        max_request_retries: gents_documents::inference_defaults::DEFAULT_REQUEST_MAX_RETRIES,
        request_workers: None,
        wait_cap: None,
        stream_batch_ms: 0,
        stream_liveness_timeout: Duration::from_secs(60),
        title_timeout: Duration::from_secs(gents_inference::resolved::DEFAULT_TITLE_TIMEOUT_SECS),
        provider_idle_timeout: Duration::from_secs(60),
        deadline_duration: Duration::from_secs(60),
        completion_retry: Default::default(),
        sampling: Default::default(),
        skills: Vec::new(),
        oauth_pool: Vec::new(),
    });
    let (dispatcher, _executor) = gents_observe::triggers::request_queue::request_queue();
    let snapshot = Arc::new(ActiveRuntimeSnapshot {
        placement_basis: Default::default(),
        placement_bodies: Default::default(),
        generation: 1,
        node: Some(runtime_node),
        local_did: did.into(),
        workspace_root_revision: None,
        default_agent_did: agent_did.into(),
        agents: std::iter::once((agent_did.to_owned(), resolved_agent)).collect(),
        tool_configs: std::iter::once((
            agent_did.to_owned(),
            Arc::new(gents_tools::surface::AgentToolSurfaceConfig::default()),
        ))
        .collect(),
        tool_surfaces: Default::default(),
        backend_admission_configs: Default::default(),
        unavailable_agents: Default::default(),
        active_schedules: Default::default(),
        unavailable_schedules: Default::default(),
        active_event_triggers: Default::default(),
        unavailable_event_triggers: Default::default(),
        active_tasks: Default::default(),
        dispatchers: std::iter::once((
            agent_did.to_owned(),
            gents_automation::triggers::runtime_snapshot::AgentDispatcher::single(dispatcher),
        ))
        .collect(),
        agent_executor_capacities: Default::default(),
    });
    let readiness = gents_protocol::row::project_node_readiness_source(
        gents_protocol::row::NodeReadinessProcessState::Ready,
        1,
        1,
        agent_did,
        [gents_protocol::row::AgentReadinessSourceEntry {
            agent_did: agent_did.into(),
            dispatcher_present: true,
            unavailable_reason: None,
            startup_demoted: false,
            effective_inference: None,
        }],
    )
    .unwrap();
    crate::runtime::node_readiness_publisher::upsert_node_readiness(
        &node,
        did,
        &readiness,
        &chrono::Utc::now().to_rfc3339(),
    )
    .await
    .unwrap();
    let (_tx, rx) = nuclei::sync::watch::channel(snapshot);
    let mut source = GoalSource::new(
        rx.clone(),
        node.clone(),
        nuclei::sync::CancellationToken::new(),
    )
    .with_rescan_interval(Duration::from_millis(20));
    nuclei::time::timeout(Duration::from_secs(3), source.next_fire())
        .await
        .unwrap()
        .unwrap();
    let children: Vec<_> = requests(&access, did, agent_did)
        .await
        .into_iter()
        .filter(|request| request.request_id != parent.request_id)
        .collect();
    assert_eq!(children.len(), 1);
    let child = &children[0];
    assert_eq!(child.session_id, parent.session_id);
    assert!(child.content.contains("Finish existing work"));
    assert_eq!(child.workspace_id, parent.workspace_id);
    assert_eq!(child.workspace_authority, parent.workspace_authority);
    assert_eq!(
        child.workspace_owner_node_did,
        parent.workspace_owner_node_did
    );
    assert_eq!(child.request_hop, parent.request_hop);
    assert_eq!(
        child.caused_by_parent_request_id.as_deref(),
        Some(parent.request_id.as_str())
    );
    assert_eq!(
        child.caused_by_parent_request_doc_id.as_deref(),
        Some(parent.doc_id.as_str())
    );
    let overlay = gents_session::workspace::resolve_request_workspace_overlay_with_identity(
        &node,
        agent.as_ref(),
        child,
        "",
        false,
        Some(dir.path()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(overlay.root, parent_overlay.root);
    assert_eq!(
        std::fs::read_to_string(overlay.cwd.join("unfinished.txt")).unwrap(),
        "existing durable work\n"
    );
    drop(source);
    for _ in 0..2 {
        assert_eq!(
            RequestLifecycle::recover_all_with_identities(&node, did, std::slice::from_ref(&agent))
                .await
                .unwrap()
                .requests_recovered,
            0
        );
        let mut restarted = GoalSource::new(
            rx.clone(),
            node.clone(),
            nuclei::sync::CancellationToken::new(),
        )
        .with_rescan_interval(Duration::from_millis(20));
        assert!(
            nuclei::time::timeout(Duration::from_millis(200), restarted.next_fire())
                .await
                .is_err()
        );
        let remaining: Vec<_> = requests(&access, did, agent_did)
            .await
            .into_iter()
            .filter(|request| request.request_id != parent.request_id)
            .collect();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].doc_id, child.doc_id);
        assert_eq!(
            std::fs::read_to_string(overlay.cwd.join("unfinished.txt")).unwrap(),
            "existing durable work\n"
        );
    }
}
