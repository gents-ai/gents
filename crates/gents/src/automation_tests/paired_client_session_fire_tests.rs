use std::sync::Arc;
use std::time::Duration;

use chrono::SecondsFormat;
use gents_automation::triggers::engine::durable::PreparedFire;
use gents_automation::triggers::engine::production_materializer::ProductionMaterializer;
use gents_automation::triggers::engine::{FireMaterialization, MaterializerHandle};
use gents_automation::triggers::runtime_snapshot::{
    ActiveRuntimeSnapshot, ResolvedRuntimeSnapshot,
};
use gents_documents::automation::{ResolvedAutomation, ResolvedTask};
use gents_documents::task_delivery::TriggerKind;
use gents_inference::backends::provider::BackendProviderKind;
use gents_inference::resolved::{ResolvedAgent, SamplingConfig};
use gents_store::graphql::escape_graphql_string;
use gents_store::identity::{KeyIdentity, NodeIdentity, RuntimeNode};
use gents_tools::surface::{AgentToolSurfaceConfig, AgentWithTools};
use nuclei::sync::watch;
use rapidhash::{HashMapExt, RapidHashMap};

async fn signed_materializer_agent(
    name: &str,
) -> (
    gents_store::test_support::TestStore,
    KeyIdentity,
    gents_store::config_client::ConfigAccess,
    Arc<ResolvedAgent>,
) {
    let signed_home = gents_documents::test_support::SignedHome::start(
        name,
        gents_automation::lifecycle_hooks::composition(),
    )
    .await;
    let binding = gents_inference::test_support::default_agent(&signed_home).await;
    let (db, user, access) = signed_home.into_parts();
    let identity =
        gents_store::identity::resolve_agent_identity(db.node_identity.as_ref(), &binding)
            .expect("derive the fixture's held Agent from its runtime key");
    let principal = Arc::new(RuntimeNode {
        node_did: db.node_identity.did().to_owned(),
        identity: db.node_identity.clone(),
        default_agent_did: binding.agent_did.clone(),
        display_name: None,
        enabled: true,
    });
    let agent = Arc::new(ResolvedAgent {
        configuration: gents_inference::resolved::ResolvedConfiguration::Static,
        profile_id: None,
        skills: Vec::new(),
        oauth_pool: Vec::new(),
        agent_did: binding.agent_did,
        display_name: None,
        agent_identity: identity,
        node: principal,
        backend_id: Some("backend-it".to_string()),
        backend_provider_kind: BackendProviderKind::OpenAiCompatible,
        openai_wire_api: gents_loop::openai_wire::OpenAiWireApi::ChatCompletions,
        backend_endpoint: "http://localhost:0/v1".to_string(),
        claude_platform: None,
        client_version: None,
        backend_auth: gents_documents::BackendAuth::Unauthenticated,
        model_name: gents_inference::resolved::DEFAULT_MODEL_NAME.to_string(),
        service_tier: None,
        replay_plaintext_reasoning: false,
        resolved_reasoning_efforts: None,
        context_window: gents_inference::resolved::DEFAULT_CONTEXT_WINDOW,
        max_output_tokens: gents_inference::resolved::DEFAULT_MAX_OUTPUT_TOKENS,
        max_turns: gents_inference::resolved::DEFAULT_MAX_TURNS,
        max_turns_provenance: gents_inference::resolved::MaxTurnsProvenance::Default,
        system_prompt: String::new(),
        message_time_mode: Default::default(),
        compaction: None,
        compaction_inference: None,
        max_total_tokens: None,
        max_invalid_tool_calls: gents_loop::loop_stream::DEFAULT_MAX_INVALID_TOOL_CALLS,
        repeated_tool_failure_limit: gents_loop::loop_stream::DEFAULT_REPEATED_TOOL_FAILURE_LIMIT,
        max_request_retries: gents_documents::inference_defaults::DEFAULT_REQUEST_MAX_RETRIES,
        request_workers: None,
        wait_cap: None,
        stream_batch_ms: gents_inference::resolved::DEFAULT_STREAM_BATCH_MS,
        stream_liveness_timeout: Duration::from_secs(
            gents_documents::inference_defaults::DEFAULT_STREAM_LIVENESS_TIMEOUT_SECS,
        ),
        deadline_duration: Duration::from_secs(
            gents_documents::inference_defaults::DEFAULT_DEADLINE_DURATION_SECS,
        ),
        title_timeout: Duration::from_secs(gents_inference::resolved::DEFAULT_TITLE_TIMEOUT_SECS),
        provider_idle_timeout: Duration::from_secs(
            gents_inference::resolved::DEFAULT_PROVIDER_IDLE_TIMEOUT_SECS,
        ),
        completion_retry: gents_loop::completion_retry::CompletionRetryProfileFields::default(),
        sampling: SamplingConfig::default(),
    });
    (db, user, access, agent)
}

#[nuclei::test]
async fn production_event_fire_into_a_paired_client_session_adopts_its_requester() {
    let (db, _user, client, behavior) =
        signed_materializer_agent("paired-client-session-fire").await;
    let node = db.node.clone();
    let identity = behavior.node_identity().clone();
    let owner = behavior.node_did().to_owned();
    let agent_did = behavior.agent_did.clone();
    let agent = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        behavior.agent_did.parse().unwrap(),
        behavior.agent_identity.as_ref(),
    )
    .unwrap();
    let config: gents_documents::NodeExportConfig = serde_json::from_value(serde_json::json!({
        "node":{"node_did":owner},
        "default_agent_selection":{"node_did":owner,"default_agent_did":agent_did},
        "tasks":[{"node_did":owner,"task_id":"task-lead","agent_did":agent_did,"prompt_template":"continue the lead"}],
        "event_sources":[{"node_did":owner,"event_source_id":"outcomes","source_collection":"AgentRequest","event_kind":"created"}],
        "triggers":[{"node_did":owner,"trigger_id":"lead-outcomes","task_id":"task-lead","source":{"kind":"event","event_source_id":"outcomes"},"session_id_template":"{{ doc.session_id }}"}]
    }))
    .unwrap();
    let plan = gents_documents::DesiredStateApplyPlan::from_node_export_config(&config).unwrap();
    let trigger_doc_id = client
        .transact_write("test.trigger_config", |txn| {
            let plan = &plan;
            let owner = &owner;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await?;
                let (id, _) = gents_documents::read_desired_state_record_in_txn(
                    txn,
                    gents_store::collection::Collection::Trigger,
                    owner,
                    "lead-outcomes",
                )
                .await?
                .expect("created trigger");
                Ok::<_, anyhow::Error>(id)
            })
        })
        .await
        .unwrap();
    let desktop = KeyIdentity::load_or_create(
        std::env::temp_dir().join(format!("paired-desktop-{}.key", uuid::Uuid::new_v4())),
        None,
    )
    .unwrap();
    let session_id = "paired-client-console";
    agent
        .transact_write("test.paired_client_session", |txn| {
            let owner = &owner;
            let desktop = desktop.did();
            Box::pin(async move {
                gents_session::test_support::stage_agent_owned_session_in_txn(
                    txn,
                    owner,
                    session_id,
                    Some(desktop),
                    &chrono::Utc::now().to_rfc3339(),
                )
                .await
            })
        })
        .await
        .unwrap();
    let fire_identity = gents_protocol::trigger_delivery::FireIdentity {
        owner_did: owner.clone(),
        trigger_id: "lead-outcomes".into(),
        source_collection: "AgentRequest".into(),
        source_doc_id: "outcome-doc".into(),
    };
    let fire = gents_protocol::trigger_delivery::TriggerFire {
        request_id: fire_identity.request_id(),
        fire_key: fire_identity.fire_key(),
        identity: fire_identity,
        task_id: "task-lead".into(),
        session_id: session_id.into(),
        goal_id: None,
        goal_objective: None,
        goal_token_budget: None,
        goal_max_infrastructure_retries: None,
        goal_assignment_applied: false,
        emit_outcome: false,
        queued_serial: false,
        source_handoff_id: None,
        reply_session_id: None,
        shard_id: None,
        attempt: None,
        created_at: chrono::Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
    };
    let config_docs = client
        .execute(
            "{EventSource(filter:{event_source_id:{_eq:\"outcomes\"}}){_docID} Task(filter:{task_id:{_eq:\"task-lead\"}}){_docID}}",
        )
        .await
        .unwrap();
    let prepared = PreparedFire {
        replace_prior: false,
        receipt: fire.clone(),
        target_existing: true,
        event_source_generation: Some(
            gents_documents::automation::event_admission_generation(
                &serde_json::from_value(serde_json::json!({"node_did":owner,"event_source_id":"outcomes", "source_collection":"AgentRequest", "event_kind":"created"})).unwrap(),
                &serde_json::from_value(serde_json::json!({"node_did":owner,"trigger_id":"lead-outcomes","task_id":"task-lead","source":{"kind":"event","event_source_id":"outcomes"},"session_id_template":"{{ doc.session_id }}"})).unwrap(),
                &serde_json::from_value(serde_json::json!({"node_did":owner,"task_id":"task-lead","agent_did":agent_did,"prompt_template":"continue the lead"})).unwrap(),
                &gents_documents::automation::EventConfigDocIds {
                    trigger: &trigger_doc_id,
                    source: config_docs["data"]["EventSource"][0]["_docID"].as_str().unwrap(),
                    task: config_docs["data"]["Task"][0]["_docID"].as_str().unwrap(),
                },
            )
            .unwrap(),
        ),
        create_session: false,
        max_fires_per_hour: gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
    };
    let principal = behavior.node.clone();
    let local_did = behavior.node_did().to_string();
    let resolved = ResolvedRuntimeSnapshot::from_parts_with_admission_configs(
        behavior.agent_did.clone(),
        vec![AgentWithTools {
            agent: behavior.clone(),
            tools: Arc::new(AgentToolSurfaceConfig::default()),
        }],
        RapidHashMap::new(),
        RapidHashMap::new(),
        RapidHashMap::new(),
    )
    .with_automation(ResolvedAutomation::default())
    .with_node(principal)
    .with_local_did(local_did);
    let snapshot: Arc<ActiveRuntimeSnapshot> = Arc::new(resolved.activate(1, RapidHashMap::new()));
    let (_tx, rx) = watch::channel(snapshot);
    let materializer = ProductionMaterializer::new(node.clone(), rx);
    let task = ResolvedTask {
        emit_outcome: false,
        task_id: "task-lead".to_string(),
        name: None,
        agent_did: agent_did.clone(),
        prompt_template: "continue the lead".to_string(),
        goal_objective_template: None,
        goal_token_budget: None,
        goal_max_infrastructure_retries: None,
        output_schema_ref: None,
        hooks: Vec::new(),
        command: None,
    };
    let request_id = materializer
        .materialize(FireMaterialization {
            task: &task,
            trigger_id: Some("lead-outcomes"),
            trigger_kind: TriggerKind::Event,
            trigger_doc_id: Some(&trigger_doc_id),
            source_doc_id: Some("outcome-doc"),
            correlation: None,
            trigger_context: None,
            rendered_prompt: "continue the lead",
            rendered_goal_objective: None,
            durable_fire_key: &fire.fire_key,
            delivery: Some(&prepared),
            prepared_ids: None,
        })
        .await
        .expect("a fire into the paired client's session is delivered");
    assert_eq!(request_id, fire.request_id);
    let response = agent
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "{}" }} }}) {{ _docID requester_did session_id }} }}"#,
            escape_graphql_string(&request_id)
        ))
        .await
        .unwrap();
    let row = &response["data"]["AgentRequest"][0];
    assert_eq!(row["requester_did"], desktop.did());
    assert_eq!(row["session_id"], session_id);
    let queued = gents_session::request::admission::load_request_for_admission_test_as(
        &node,
        row["_docID"].as_str().unwrap(),
        &agent_did,
    )
    .await
    .unwrap();
    let authority = gents_store::test_support::no_enrollment_authority();
    let verified = gents_session::request::admission::AgentRequestAdmissionVerifier::new(
        node.clone(),
        identity,
        authority,
    )
    .verify_fresh(&queued, &agent_did)
    .await
    .unwrap();
    let mut lifecycle =
        gents_session::request::lifecycle::RequestLifecycle::new_with_execution_binding(
            node.clone(),
            verified.clone(),
            60,
            gents_session::request::lifecycle::ExecutionOrigin::Scheduled,
            "backend-test",
        );
    lifecycle
        .bind_managed_agent(behavior.agent_identity.as_ref())
        .unwrap();
    assert_eq!(
        lifecycle.claim_with_identity().await.unwrap(),
        gents_session::request::lifecycle::ClaimOutcome::Claimed
    );
    gents_toolcalls::call::hook::DefraSessionHook::resume_with_actor_policy(
        node.clone(),
        session_id,
        &owner,
        verified.requester_did.as_deref(),
        agent_did.parse().unwrap(),
        gents_toolcalls::call::hook::FailurePolicy::FailClosed,
    )
    .await
    .expect("the fire resumes the paired client's session");
}
