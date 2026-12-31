use super::*;
use crate::runner::embedded::executor::tests::{
    configured_trial, core_pack_archive, frozen_binding, write_engineer_pack, write_slot_pack,
    EmbeddedTrial,
};
use crate::runner::executor::FixtureDocument;
use crate::runner::freeze::tests::{
    plugin_manifold, write_granted_plugin_pack, write_plugin_pack, write_plugin_pack_with,
};
use gents::DocumentRuntimeOptions;

#[nuclei::test]
async fn trigger_checkpoint_uses_selected_agent_visibility_and_advances_serial_arrivals() {
    use gents_automation::test_support::checkpoint_prefix;
    use gents_observe::triggers::engine::durable::task_fire_key;
    use gents_protocol::event_delivery::EventConsumer;
    use gents_protocol::trigger_delivery::{FireIdentity, TriggerFire};
    use gents_session::request::lifecycle::{
        build_signed_request, ExecutionOrigin, RequestSigner, TriggerLineage,
    };

    let dir = tempfile::tempdir().unwrap();
    let (home, spec, agent_did) = configured_trial(dir.path(), "checkpoint-agent").await;
    let evaluator = home.client_access(&spec.evaluator_did).unwrap();
    let agent_row = evaluator
        .execute("{ Agent { agent_did creation_nonce } }")
        .await
        .unwrap();
    let binding: gents_protocol::agent_identity::AgentIdentityBinding =
        serde_json::from_value(agent_row["data"]["Agent"][0].clone()).unwrap();
    assert_eq!(binding.agent_did, agent_did);
    let agent_identity =
        gents_store::identity::resolve_agent_identity(home.node_identity.as_ref(), &binding)
            .unwrap();
    let agent = ConfigAccess::local_managed_agent(
        home.node.clone(),
        ::identity::Did::new(&agent_did).unwrap(),
        agent_identity.as_ref(),
    )
    .unwrap();
    let node = ConfigAccess::local_as(home.node.clone(), ::identity::Did::new(home.did()).unwrap());
    install_schema(
        &ConfigAccess::local(home.node.clone()),
        "type CheckpointWork { label: String @immutable }",
    )
    .await
    .unwrap();

    let docs = [
        (Collection::EventSource, json!({"node_did":home.did(), "event_source_id":"source", "source_collection":"CheckpointWork", "event_kind":"created"})),
        (Collection::Task, json!({"node_did":home.did(), "task_id":"task", "agent_did":agent_did, "prompt_template":"work"})),
        (Collection::Trigger, json!({"node_did":home.did(), "trigger_id":"trigger", "task_id":"task", "enabled":true, "concurrency":"queued_serial", "source":{"kind":"event", "event_source_id":"source"}})),
    ].into_iter().map(|(collection, value)| DesiredStateApplyDocument { collection, add:value.clone(), update:value }).collect();
    let plan = DesiredStateApplyPlan::new(docs).unwrap();
    evaluator
        .transact_write("test.checkpoint.config", |txn| {
            let plan = &plan;
            Box::pin(async move {
                apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .unwrap();

    async fn source(access: &ConfigAccess, label: &str) -> String {
        create_document(
            access,
            "test.checkpoint.source",
            "CheckpointWork",
            &json!({"label": label}),
            Some("type CheckpointWork { label: String @immutable }"),
        )
        .await
        .unwrap()
    }
    async fn admit(
        access: &ConfigAccess,
        node: &std::sync::Arc<gents::defra_node::Node>,
        owner: &str,
        agent: &dyn gents_store::identity::NodeIdentity,
        source_doc: &str,
    ) {
        let identity = FireIdentity {
            owner_did: owner.into(),
            trigger_id: "trigger".into(),
            source_collection: "CheckpointWork".into(),
            source_doc_id: source_doc.into(),
        };
        let key = task_fire_key(&identity);
        let fire = TriggerFire {
            fire_key: key.clone(),
            identity,
            task_id: "task".into(),
            request_id: format!("trigger-request:{key}"),
            session_id: format!("trigger-session:{key}"),
            goal_id: None,
            goal_objective: None,
            goal_token_budget: None,
            goal_max_infrastructure_retries: None,
            goal_assignment_applied: false,
            emit_outcome: false,
            queued_serial: true,
            source_handoff_id: None,
            reply_session_id: None,
            shard_id: None,
            attempt: None,
            created_at: "2026-01-01T00:00:00Z".into(),
        };
        let response = access
            .execute("{ Trigger { _docID } EventSource { _docID } Task { _docID } }")
            .await
            .unwrap();
        let trigger_doc = response["data"]["Trigger"][0]["_docID"].as_str().unwrap();
        let source_doc_id = response["data"]["EventSource"][0]["_docID"]
            .as_str()
            .unwrap();
        let task_doc_id = response["data"]["Task"][0]["_docID"].as_str().unwrap();
        let spec = gents_session::request::lifecycle::materialize::pending_agent_request_spec(
            gents_session::request::lifecycle::materialize::PendingAgentRequest {
                node_did: owner,
                agent_did: agent.did(),
                content: "work",
                execution_origin: ExecutionOrigin::Scheduled,
                trigger_lineage: TriggerLineage {
                    trigger_id: Some("trigger".into()),
                    trigger_kind: Some("event".into()),
                    source_doc_id: Some(source_doc.into()),
                    correlation: None,
                    trigger_context: None,
                },
                conversation_title: None,
                workspace_lineage: None,
                requester_did: None,
                trigger_doc_id: Some(trigger_doc),
            },
            &fire.request_id,
            &fire.session_id,
            Some(&key),
        )
        .unwrap();
        let create = build_signed_request(spec, RequestSigner::Identity(agent))
            .await
            .unwrap();
        let generation = gents_automation::test_support::event_admission_generation(
            &serde_json::from_value(json!({"node_did":owner, "event_source_id":"source", "source_collection":"CheckpointWork", "event_kind":"created"})).unwrap(),
            &serde_json::from_value(json!({"node_did":owner, "trigger_id":"trigger", "task_id":"task", "enabled":true, "concurrency":"queued_serial", "source":{"kind":"event", "event_source_id":"source"}})).unwrap(),
            &serde_json::from_value(json!({"node_did":owner, "task_id":"task", "agent_did":agent.did(), "prompt_template":"work"})).unwrap(),
            &gents_automation::test_support::EventConfigDocIds {
                trigger: trigger_doc,
                source: source_doc_id,
                task: task_doc_id,
            },
        ).unwrap();
        let prepared = gents_automation::test_support::PreparedFire {
            receipt: fire,
            target_existing: false,
            create_session: false,
            max_fires_per_hour: gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
            replace_prior: false,
            event_source_generation: Some(generation),
        };
        gents_automation::test_support::write_trigger_delivery_with_identity(
            node,
            ::identity::Did::new(agent.did()).unwrap(),
            &prepared,
            &create,
            Some(agent),
        )
        .await
        .unwrap();
    }

    let mut scope = super::super::scope::TrialScope::new(home.did(), "checkpoint-session");
    scope.trigger_ids.insert("trigger".into());
    let mut other_scope =
        super::super::scope::TrialScope::new("did:test:other-node", "checkpoint-session");
    other_scope.trigger_ids.insert("trigger".into());

    let first = source(&evaluator, "first").await;
    assert!(
        super::super::submit::fired_request(&evaluator, &scope, &first)
            .await
            .unwrap()
            .is_none()
    );
    admit(
        &agent,
        &home.node,
        home.did(),
        agent_identity.as_ref(),
        &first,
    )
    .await;
    assert!(
        super::super::submit::fired_request(&evaluator, &scope, &first)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        super::super::submit::fired_request(&evaluator, &other_scope, &first)
            .await
            .unwrap()
            .is_none()
    );
    let consumer = EventConsumer::Trigger {
        trigger_id: "trigger".into(),
    };
    let mut second = None;
    for case in gents_lean_vocab::families::household_task_checkpoint_arrival::cases() {
        let step = &case.input;
        if step.through == 2 && second.is_none() {
            second = Some(source(&evaluator, "second").await);
        }
        if step.through == 2 && step.receipt {
            admit(
                &agent,
                &home.node,
                home.did(),
                agent_identity.as_ref(),
                second.as_deref().unwrap(),
            )
            .await;
        }
        let agent_step = match step.role.as_str() {
            "agent" => true,
            "runtime" => false,
            other => panic!("unmodeled checkpoint actor {other}"),
        };
        let access = if agent_step { &agent } else { &node };
        let before = agent
            .execute("{ EventSourceCursor { after } }")
            .await
            .unwrap();
        assert_eq!(
            before["data"]["EventSourceCursor"][0]["after"],
            step.cursor.to_string()
        );
        let through = step.through.to_string();
        let result = access
            .transact_write("test.checkpoint.advance", |txn| {
                let consumer = &consumer;
                let through = &through;
                let owner = home.did();
                Box::pin(async move {
                    checkpoint_prefix(txn, owner, consumer, "CheckpointWork", through, false).await
                })
            })
            .await;
        let after = agent
            .execute("{ EventSourceCursor { after } }")
            .await
            .unwrap();
        let after: u64 = after["data"]["EventSourceCursor"][0]["after"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        if agent_step {
            assert_eq!(result.unwrap(), after == step.through);
        } else {
            assert!(result.is_err());
        }
        case.check(after);
    }
    home.node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn every_installed_trial_agent_can_read_its_operational_collections() {
    let dir = tempfile::tempdir().unwrap();
    let pack_dir = dir.path().join("pack");
    std::fs::create_dir_all(&pack_dir).unwrap();
    std::fs::write(pack_dir.join("README.md"), "# two agents\n").unwrap();
    std::fs::write(
        pack_dir.join("manifest.json"),
        serde_json::to_vec(&json!({
            "manifest_version": 1, "name": "two_agents", "version": "1.0.0",
            "description": "An Engineer and a partner agent sharing its Context.",
            "authors": ["gents-ai contributors"],
            "assets": ["README.md", "pack_config.json"], "config": "pack_config.json",
            "inference_slots": [{"name": "engineer", "description": "Runs both agents.",
                "agents": ["engineer", "partner"]}],
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        pack_dir.join("pack_config.json"),
        serde_json::to_vec(&json!({
            "agents": [
                {"agent_slot": "engineer", "display_name": "The Engineer",
                    "context_id": "engineer-context",
                    "inference_profile_id": "gents:inference-slot:engineer",
                    "tags": [gents_tools::builtin::self_config::ENGINEER_AGENT_TAG]},
                {"agent_slot": "partner", "display_name": "Partner",
                    "context_id": "engineer-context",
                    "inference_profile_id": "gents:inference-slot:engineer"},
            ],
            "contexts": [{"context_id": "engineer-context", "system_prompt": "Work.",
                "tools_id": "engineer-tools"}],
            "tools": [{"tools_id": "engineer-tools", "host": {"bash": {"mode": "Off"}},
                "built_ins": {"enable_schema_tool": true, "enable_session_history_tool": true},
                "self_config": gents_tools::builtin::self_config::engineer_self_config()}],
        }))
        .unwrap(),
    )
    .unwrap();
    // The subject pack enables the schema tool, so the trial Engineer's Tools
    // projection stages schema authority. The evaluator owns the throwaway
    // node, and `install` alone must give it the standing to do that.
    let (home, spec, selected) = EmbeddedTrial::new(dir.path(), "all-agent-operations")
        .with_prepared_pack()
        .with_spec(|spec| spec.agent_slot = "engineer".into())
        .install()
        .await;
    let evaluator = ConfigAccess::local_as(
        home.node.clone(),
        ::identity::Did::new(&spec.evaluator_did).unwrap(),
    );
    let agents = evaluator
        .execute("{ Agent { agent_did display_name } }")
        .await
        .unwrap();
    let agents = agents["data"]["Agent"].as_array().unwrap();
    assert_eq!(agents.len(), 2);
    for agent in agents {
        let did = agent["agent_did"].as_str().unwrap();
        let actor = ConfigAccess::local_as(home.node.clone(), ::identity::Did::new(did).unwrap());
        let result = actor
            .execute("{ AgentRequest { _docID } AgentToolCall { _docID } }")
            .await
            .unwrap();
        assert!(result["data"]["AgentRequest"].is_array(), "{did}: {result}");
        assert!(
            result["data"]["AgentToolCall"].is_array(),
            "{did}: {result}"
        );
    }
    assert!(agents.iter().any(|agent| agent["agent_did"] == selected));
    // The selected default Agent can project the baseline of an Agent it creates.
    let selected_did = ::identity::Did::new(&selected).unwrap();
    for permission in gents_store::identity::GrantSet::PolicyDelegate.permissions() {
        assert!(
            home.node
                .nac_manager()
                .check_permission(&selected_did, *permission)
                .await
                .unwrap(),
            "the selected trial Agent lacks {permission:?}"
        );
    }
    gents_store::identity::provision_agent_identity_authorized(
        &home.node,
        home.node_identity.as_ref(),
        &selected_did,
    )
    .await
    .expect("the trial Engineer holds the agent catalog");
    home.node.shutdown().await.unwrap();
}

#[test]
fn the_trial_seed_is_sampled_only_on_a_wire_that_takes_one() {
    for (provider, wire, seeded) in [
        ("OpenAiCompatible", "chat_completions", true),
        ("Vllm", "chat_completions", true),
        ("OpenAiCompatible", "responses", false),
        ("ChatGptCodex", "responses", false),
    ] {
        let mut binding = frozen_binding(json!("frozen-profile"));
        binding.backend["provider_kind"] = json!(provider);
        binding.backend["openai_wire_api"] = json!(wire);
        let plan = inference_plan(&binding, "did:key:trial").unwrap();
        let sampling = plan
            .documents()
            .iter()
            .find(|document| document.collection == Collection::InferenceSampling)
            .unwrap();
        assert_eq!(
            sampling.add["seed"],
            if seeded { json!(7) } else { Value::Null },
            "{provider} {wire}"
        );
    }
}

#[nuclei::test]
async fn installing_a_pack_binds_its_inference_slot_to_the_frozen_profile() {
    let dir = tempfile::tempdir().unwrap();
    let (home, spec, agent_did) = configured_trial(dir.path(), "slot-binding").await;

    let evaluator = ConfigAccess::local_as(
        home.node.clone(),
        ::identity::Did::new(&spec.evaluator_did).unwrap(),
    );
    let response = evaluator
        .execute("query { Agent { agent_did creation_nonce inference_profile_id } }")
        .await
        .unwrap();
    let rows = response["data"]["Agent"].as_array().unwrap().clone();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["agent_did"], agent_did);
    assert_ne!(agent_did, home.did());
    assert_ne!(agent_did, spec.evaluator_did);
    assert_eq!(
        rows[0]["inference_profile_id"], "frozen-profile",
        "the slot marker never reaches the trial home"
    );

    let node_did = home.did().to_owned();
    let ownership = evaluator
        .transact_readonly("eval.test.node_and_agent_owners", |txn| {
            let agent_did = &agent_did;
            let node_did = &node_did;
            Box::pin(async move {
                let (node, _) = gents_documents::read_desired_state_record_in_txn(
                    txn,
                    Collection::Node,
                    node_did,
                    node_did,
                )
                .await?
                .unwrap();
                let (agent, _) = gents_documents::read_desired_state_record_in_txn(
                    txn,
                    Collection::Agent,
                    node_did,
                    agent_did,
                )
                .await?
                .unwrap();
                let node_owner = txn.document_owners("Node", &[node]).await?;
                let agent_owner = txn.document_owners("Agent", &[agent]).await?;
                Ok::<_, anyhow::Error>((node_owner, agent_owner))
            })
        })
        .await
        .unwrap();
    assert_eq!(
        ownership.0[0].owner.as_ref().map(::identity::Did::as_str),
        Some(spec.evaluator_did.as_str())
    );
    assert_eq!(
        ownership.1[0].owner.as_ref().map(::identity::Did::as_str),
        Some(spec.evaluator_did.as_str())
    );

    let locator = crate::runner::executor::TrialLocator {
        trial_node_did: home.did().to_owned(),
        peer_node_dids: Vec::new(),
        session_id: "eval-session".into(),
        home_hint: None,
    };
    let stage = crate::runner::executor::StageSpec {
        stage_id: "opening".into(),
        prompt: "hello".into(),
        seed: None,
        expect_fire: true,
        deadline_secs: None,
        settle: false,
        continuation: None,
        review_previous: false,
        node: None,
        captures: Vec::new(),
    };
    let client = home.client_access(&spec.evaluator_did).unwrap();
    crate::runner::embedded::executor::submit::submit_stage(
        &client,
        home.evaluator(&spec.evaluator_did).unwrap(),
        &locator.trial_node_did,
        &locator.session_id,
        &agent_did,
        &stage,
        "eval-request",
    )
    .await
    .unwrap();
    let binding: gents_protocol::agent_identity::AgentIdentityBinding = serde_json::from_value(
        json!({"agent_did":agent_did, "creation_nonce":rows[0]["creation_nonce"]}),
    )
    .unwrap();
    let agent_identity =
        gents_store::identity::resolve_agent_identity(home.node_identity.as_ref(), &binding)
            .unwrap();
    let actor = ConfigAccess::local_managed_agent(
        home.node.clone(),
        ::identity::Did::new(&agent_did).unwrap(),
        agent_identity.as_ref(),
    )
    .unwrap();
    let session = actor
        .execute("{ AgentSession { session_id requester_did agent_did relationships_pending } }")
        .await
        .unwrap();
    assert_eq!(session["data"]["AgentSession"].as_array().unwrap().len(), 1);
    assert_eq!(
        session["data"]["AgentSession"][0]["session_id"],
        "eval-session"
    );
    assert_eq!(
        session["data"]["AgentSession"][0]["requester_did"],
        spec.evaluator_did
    );
    assert_eq!(session["data"]["AgentSession"][0]["agent_did"], agent_did);
    assert_eq!(
        session["data"]["AgentSession"][0]["relationships_pending"],
        false
    );
    let outsider_did = ::identity::Did::new("did:key:eval-outsider").unwrap();
    let outsider = ConfigAccess::local_as(home.node.clone(), outsider_did.clone());
    let denied = outsider.execute("{ AgentSession { session_id } }").await;
    assert!(
        denied
            .as_ref()
            .is_err_and(|error| error.is_permission_denied()),
        "{denied:?}"
    );
    let owner =
        ConfigAccess::local_as(home.node.clone(), ::identity::Did::new(home.did()).unwrap());
    for permission in [
        gents_store::config_client::NodePermission::CollectionGet,
        gents_store::config_client::NodePermission::DocumentRead,
    ] {
        owner
            .grant_node_permission(&outsider_did, permission)
            .await
            .unwrap();
    }
    let denied_by_document_acp = outsider
        .execute("{ AgentSession { session_id } }")
        .await
        .unwrap();
    assert_eq!(
        denied_by_document_acp["data"]["AgentSession"],
        serde_json::json!([])
    );
    let scope =
        crate::runner::embedded::executor::scope::TrialScope::new(home.did(), "eval-session");
    let visible = crate::runner::embedded::live::activity(&evaluator, &scope)
        .await
        .unwrap();
    let hidden = crate::runner::embedded::live::activity(&outsider, &scope)
        .await
        .unwrap();
    assert_eq!(visible.requests, 1);
    assert_eq!(hidden.requests, 0);
    assert!(
        crate::runner::embedded::observe::poll_request_with_access(&evaluator, "eval-request")
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        crate::runner::embedded::observe::poll_request_with_access(&outsider, "eval-request")
            .await
            .unwrap()
            .is_none()
    );
    actor.write("eval.test.complete_request", r#"mutation { update_AgentRequest(filter: {request_id: {_eq: "eval-request"}}, input: {lifecycle_state: "completed"}) { _docID } }"#).await.unwrap();
    let terminal = crate::runner::embedded::observe::await_terminal_with_access(
        &evaluator,
        "eval-request",
        None,
        std::time::Duration::ZERO,
        &crate::runner::embedded::observe::NoHook,
    )
    .await
    .unwrap();
    assert_eq!(
        terminal.terminal_state,
        Some(gents_protocol::request_lifecycle::RequestLifecycleState::Completed)
    );
    home.node.shutdown().await.expect("shutdown node");
}

#[nuclei::test]
async fn a_trial_subject_supplies_an_omitted_default_agent() {
    let dir = tempfile::tempdir().unwrap();
    let pack_dir = dir.path().join("pack");
    write_slot_pack(&pack_dir, "gents:inference-slot:primary");
    let path = pack_dir.join("pack_config.json");
    let config: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert!(config.get("default_agent_selection").is_none());
    let bytes = serde_json::to_vec(&config).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let (home, _, agent_did) = EmbeddedTrial::new(dir.path(), "subject-default")
        .with_prepared_pack()
        .install()
        .await;

    let access = ConfigAccess::local(home.node.clone());
    let response = access
        .execute("query { DefaultAgentSelection { default_agent_did } }")
        .await
        .unwrap();
    assert_eq!(
        response["data"]["DefaultAgentSelection"][0]["default_agent_did"],
        agent_did
    );
    let agent = gents::Gents::from_default_agent_documents(
        home.node.clone(),
        home.node_identity.clone(),
        DocumentRuntimeOptions {
            backend_admission: Some(home.backend_admission()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(agent.default_agent_did(), agent_did);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    home.node.shutdown().await.expect("shutdown node");
}

#[nuclei::test]
async fn authored_seed_schema_signs_without_installing_the_collection() {
    let dir = tempfile::tempdir().unwrap();
    let sdl = "type EvalSeedInput { correlation: String message: String }";
    let (home, spec, _) = EmbeddedTrial::new(dir.path(), "seed-schema")
        .with_spec(|spec| spec.fixtures.seed_schemas = vec![sdl.into()])
        .install()
        .await;
    let owner = ConfigAccess::local(home.node.clone());
    assert!(owner
        .execute("{ EvalSeedInput { correlation } }")
        .await
        .is_err());
    let trusted = trusted_seed_schema_opt(&spec, "EvalSeedInput")
        .unwrap()
        .expect("trusted schema");
    assert_eq!(trusted, sdl);
    let mut missing = spec.clone();
    missing.fixtures.seed_schemas.clear();
    assert!(trusted_seed_schema_opt(&missing, "EvalSeedInput")
        .unwrap()
        .is_none());

    install_schema(&owner, sdl).await.unwrap();
    let client = home.client_access(&spec.evaluator_did).unwrap();
    let doc = json!({"correlation":"seed-1", "message":"process this"});
    create_document(
        &client,
        "eval.test.authored_seed",
        "EvalSeedInput",
        &doc,
        Some(&trusted),
    )
    .await
    .unwrap();
    let rows = owner
        .execute("{ EvalSeedInput { correlation message } }")
        .await
        .unwrap();
    assert_eq!(rows["data"]["EvalSeedInput"], json!([doc]));

    let mismatched = "type EvalSeedInput { correlation: String message: String extra: String }";
    let error = create_document(
        &client,
        "eval.test.mismatched_seed",
        "EvalSeedInput",
        &json!({"correlation":"seed-2", "message":"must not commit"}),
        Some(mismatched),
    )
    .await;
    assert!(error.is_err());

    // Agent-authored collections with non-null scalars or indexes that still
    // satisfy the nullable seed_schemas contract must resolve to the live SDL
    // so client-signed seeding succeeds without a signing-wave mismatch.
    let mut strict_spec = spec.clone();
    strict_spec.fixtures.seed_schemas =
        vec!["type WorkflowInput { correlation: String message: String }".into()];
    install_schema(
        &owner,
        "type WorkflowInput { correlation: String! @index(unique: true) message: String! }",
    )
    .await
    .unwrap();
    let seeded = json!({"correlation":"seed-006", "message":"process this"});
    let SeedSigningSchema::Target(resolved) =
        resolve_seed_signing_schema(&strict_spec, &owner, "WorkflowInput", &seeded, true)
            .await
            .unwrap()
    else {
        panic!("strict WorkflowInput schema must remain compatible");
    };
    create_document_with_signing(
        &client,
        "eval.test.strict_agent_seed",
        "WorkflowInput",
        &seeded,
        Some(&resolved),
    )
    .await
    .unwrap();
    let workflow_rows = owner
        .execute("{ WorkflowInput { correlation message } }")
        .await
        .unwrap();
    assert_eq!(workflow_rows["data"]["WorkflowInput"], json!([seeded]));
    assert_eq!(
        owner
            .execute("{ EvalSeedInput { correlation message } }")
            .await
            .unwrap(),
        rows
    );
    home.node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn fixtures_schema_additive_patch_resolves_to_live_sdl_and_breaking_edit_is_incompatible() {
    let dir = tempfile::tempdir().unwrap();
    let initial_sdl = "type FleetOrder { order_id: String status: String }";
    let (home, spec, _) = EmbeddedTrial::new(dir.path(), "fixture-schema-patch")
        .with_spec(|spec| spec.fixtures.schemas = vec![initial_sdl.into()])
        .install()
        .await;
    let owner =
        ConfigAccess::local_as(home.node.clone(), ::identity::Did::new(home.did()).unwrap());
    let client = home.client_access(&spec.evaluator_did).unwrap();

    let patch = json!([
        {"op": "add", "path": "/FleetOrder/Fields/-", "value": {"Name": "notes", "Kind": "String"}}
    ]);
    owner
        .patch_collection_schema("FleetOrder", &patch)
        .await
        .unwrap();
    let seeded = json!({"order_id": "ord-1", "status": "open"});
    let SeedSigningSchema::Target(live_target) =
        resolve_seed_signing_schema(&spec, &client, "FleetOrder", &seeded, true)
            .await
            .unwrap()
    else {
        panic!("additive patch on fixtures.schemas collection must be compatible");
    };
    assert!(
        matches!(&live_target, SeedSigningTarget::Version(validated) if validated.version().fields.iter().any(|field| field.name == "notes") && validated.version().previous_version.is_some()),
        "{live_target:?}"
    );
    create_document_with_signing(
        &client,
        "eval.test.patched_fixture_seed",
        "FleetOrder",
        &seeded,
        Some(&live_target),
    )
    .await
    .unwrap();
    let rows = owner
        .execute("{ FleetOrder { order_id status } }")
        .await
        .unwrap();
    assert_eq!(rows["data"]["FleetOrder"], json!([seeded]));

    install_schema(&owner, "type BrokenMissing { order_id: String }")
        .await
        .unwrap();
    let mut missing_spec = spec.clone();
    missing_spec
        .fixtures
        .schemas
        .push("type BrokenMissing { order_id: String status: String }".into());
    let incompatible =
        resolve_seed_signing_schema(&missing_spec, &client, "BrokenMissing", &seeded, true)
            .await
            .unwrap();
    assert!(
        matches!(incompatible, SeedSigningSchema::Incompatible(ref detail) if detail.contains("status")),
        "{incompatible:?}"
    );

    install_schema(&owner, "type BrokenType { order_id: String status: Int }")
        .await
        .unwrap();
    let mut wrong_type_spec = spec.clone();
    wrong_type_spec
        .fixtures
        .schemas
        .push("type BrokenType { order_id: String status: String }".into());
    let incompatible_type =
        resolve_seed_signing_schema(&wrong_type_spec, &client, "BrokenType", &seeded, true)
            .await
            .unwrap();
    assert!(
        matches!(incompatible_type, SeedSigningSchema::Incompatible(ref detail) if detail.contains("changed type")),
        "{incompatible_type:?}"
    );

    // A missing collection after a prompt stage is Incompatible (ModelAcceptance).
    let mut absent_spec = spec.clone();
    absent_spec
        .fixtures
        .seed_schemas
        .push("type NeverCreated { order_id: String }".into());
    let absent_after_prompt =
        resolve_seed_signing_schema(&absent_spec, &client, "NeverCreated", &seeded, true)
            .await
            .unwrap();
    assert!(
        matches!(absent_after_prompt, SeedSigningSchema::Incompatible(ref detail) if detail.contains("missing")),
        "{absent_after_prompt:?}"
    );

    // Policied fixture collection patched additively must preserve policy validation
    // (including DefraDB's populated policy_cid) and commit client-signed writes.
    let policy_yaml = "\
name: eval_scoped_orders
description: Scoped orders policy for eval seed signing test
resources:
  - name: orders
    relations:
      - name: reader
    permissions:
      - name: read
        expr: reader
      - name: update
      - name: delete
";
    let policy_id = client.add_document_policy(policy_yaml).await.unwrap();
    let policied_sdl = format!(
        r#"type ScopedOrder @policy(id: "{policy_id}", resource: "orders") {{ order_id: String status: String }}"#
    );
    install_schema(&owner, &policied_sdl).await.unwrap();
    let before_policied: ::schema::CollectionVersion = serde_json::from_value(
        client
            .collection_version("ScopedOrder")
            .await
            .unwrap()
            .expect("ScopedOrder before patch"),
    )
    .unwrap();
    let expected_policy = before_policied
        .policy
        .clone()
        .expect("ScopedOrder policy before patch");
    assert_eq!(expected_policy.id, policy_id);
    assert_eq!(expected_policy.resource_name, "orders");
    let mut policied_spec = spec.clone();
    policied_spec.fixtures.schemas.push(policied_sdl);
    let policied_patch = json!([
        {"op": "add", "path": "/ScopedOrder/Fields/-", "value": {"Name": "notes", "Kind": "String"}}
    ]);
    owner
        .patch_collection_schema("ScopedOrder", &policied_patch)
        .await
        .unwrap();
    let after_policied: ::schema::CollectionVersion = serde_json::from_value(
        client
            .collection_version("ScopedOrder")
            .await
            .unwrap()
            .expect("ScopedOrder after patch"),
    )
    .unwrap();
    assert_eq!(
        after_policied.policy.as_ref(),
        Some(&expected_policy),
        "additive patch must preserve ScopedOrder policy"
    );
    assert!(
        after_policied.previous_version.is_some(),
        "additive patch must advance ScopedOrder PreviousVersion"
    );
    if let Some(cid) = after_policied.policy_cid.as_deref() {
        assert_eq!(
            cid,
            ::schema::generate_policy_cid(&expected_policy)
                .unwrap()
                .to_string()
        );
    }
    let policied_doc = json!({"order_id": "scoped-1", "status": "open"});
    let SeedSigningSchema::Target(policied_target) =
        resolve_seed_signing_schema(&policied_spec, &client, "ScopedOrder", &policied_doc, true)
            .await
            .unwrap()
    else {
        panic!("additive patch on policied fixture collection must be compatible");
    };
    create_document_with_signing(
        &client,
        "eval.test.patched_policied_seed",
        "ScopedOrder",
        &policied_doc,
        Some(&policied_target),
    )
    .await
    .unwrap();
    let policied_rows = client
        .execute("{ ScopedOrder { order_id status } }")
        .await
        .unwrap();
    assert_eq!(policied_rows["data"]["ScopedOrder"], json!([policied_doc]));

    home.node.shutdown().await.unwrap();
}

#[test]
fn seed_schema_incompatible_outcome_matches_the_lean_model() {
    gents_lean_vocab::families::eval_seed_schema_incompatible::replay(|seen_prompt| {
        seed_schema_incompatible_outcome(*seen_prompt)
    });
}

#[nuclei::test]
async fn subject_schemas_are_installed_before_documents_without_fixture_copies() {
    let dir = tempfile::tempdir().unwrap();
    let pack_dir = dir.path().join("pack");
    write_slot_pack(&pack_dir, "gents:inference-slot:primary");
    let schema_path = "schemas/submission.graphql";
    let sdl = "type EvalSubmission { message: String }";
    std::fs::create_dir_all(pack_dir.join("schemas")).unwrap();
    std::fs::write(pack_dir.join(schema_path), sdl).unwrap();
    let manifest_path = pack_dir.join("manifest.json");
    let mut manifest: Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    manifest["schemas"] = json!([schema_path]);
    manifest["assets"]
        .as_array_mut()
        .unwrap()
        .push(json!(schema_path));
    std::fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let config_path = pack_dir.join("pack_config.json");
    let mut config: Value = serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
    config["datastore_tool_surfaces"] = json!([{
        "surface_id": "submissions",
        "entries": [{
            "tool_name": "submit_message",
            "collection": "EvalSubmission",
            "description": "Record a submission.",
            "fields": [{"name": "message", "required": true}]
        }]
    }]);
    std::fs::write(&config_path, serde_json::to_vec(&config).unwrap()).unwrap();
    let (home, _, _) = EmbeddedTrial::new(dir.path(), "subject-schema")
        .with_prepared_pack()
        .with_spec(|spec| {
            spec.fixtures.documents = vec![FixtureDocument {
                collection: "EvalSubmission".into(),
                document: json!({"message": "from the fixture"}),
                session_readers: Vec::new(),
                session_agent_owned: false,
                expired_client_request: false,
                node: None,
            }];
        })
        .install()
        .await;
    let workspace = dir.path().join("workspace");
    let access = ConfigAccess::local(home.node.clone());
    let response = access
        .execute("query { EvalSubmission { message } }")
        .await
        .unwrap();
    assert_eq!(
        response["data"]["EvalSubmission"],
        json!([{"message": "from the fixture"}])
    );

    let fixtures = TrialFixtures {
        schemas: vec![sdl.into()],
        ..Default::default()
    };
    install_fixtures(
        &access,
        &fixtures,
        &workspace,
        &home,
        &Default::default(),
        home.node_identity.as_ref(),
        None,
    )
    .await
    .unwrap();
    let incompatible = TrialFixtures {
        schemas: vec!["type EvalSubmission { message: Int }".into()],
        ..Default::default()
    };
    let error = install_fixtures(
        &access,
        &incompatible,
        &workspace,
        &home,
        &Default::default(),
        home.node_identity.as_ref(),
        None,
    )
    .await
    .unwrap_err();
    assert!(format!("{error:#}").contains("EvalSubmission"));
    assert_eq!(
        access
            .execute("query { EvalSubmission { message } }")
            .await
            .unwrap(),
        response
    );
    home.node.shutdown().await.expect("shutdown node");
}

#[nuclei::test]
async fn session_fixtures_publish_only_declared_cross_agent_readers() {
    let dir = tempfile::tempdir().unwrap();
    let pack_dir = dir.path().join("pack");
    write_slot_pack(&pack_dir, "gents:inference-slot:primary");
    let path = pack_dir.join("pack_config.json");
    let mut config: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    config["agents"].as_array_mut().unwrap().push(json!({
        "agent_slot": "partner", "display_name": "Partner", "inference_profile_id": "gents:inference-slot:primary"
    }));
    std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
    let path = pack_dir.join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    manifest["inference_slots"][0]["agents"]
        .as_array_mut()
        .unwrap()
        .push(json!("partner"));
    std::fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let fixture = |session: &str, slot: &str, readers: Vec<String>| FixtureDocument {
        collection: "AgentSession".into(),
        document: json!({"node_did":"$trial", "requester_did": if slot == "partner" { Value::Null } else { json!("$evaluator") }, "session_id": session,
            "agent_did": format!("gents:agent-slot:{slot}"), "created_at":"2025-01-01T00:00:00Z"}),
        session_readers: readers,
        session_agent_owned: slot == "partner",
        expired_client_request: false,
        node: None,
    };
    let (home, spec, subject) = EmbeddedTrial::new(dir.path(), "session-fixtures")
        .with_prepared_pack()
        .with_spec(|spec| {
            spec.fixtures.documents = vec![
                fixture("owned", "subject", vec![]),
                fixture("shared", "partner", vec!["subject".into()]),
                fixture("private", "partner", vec![]),
            ];
        })
        .install()
        .await;
    let evaluator = ConfigAccess::local_as(
        home.node.clone(),
        ::identity::Did::new(&spec.evaluator_did).unwrap(),
    );
    let agents = evaluator
        .execute("{ Agent { agent_did display_name } }")
        .await
        .unwrap();
    let partner = agents["data"]["Agent"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["display_name"] == "Partner")
        .unwrap()["agent_did"]
        .as_str()
        .unwrap();
    assert_ne!(subject, partner);
    let session_rows = evaluator
        .execute("{ AgentSession { _docID session_id } }")
        .await
        .unwrap();
    let shared_id = session_rows["data"]["AgentSession"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["session_id"] == "shared")
        .unwrap()["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    let owners = evaluator
        .transact_readonly("eval.test.fixture_owner", |txn| {
            let shared_id = &shared_id;
            Box::pin(async move {
                txn.document_owners("AgentSession", std::slice::from_ref(shared_id))
                    .await
            })
        })
        .await
        .unwrap();
    assert_eq!(
        owners[0].owner.as_ref().map(::identity::Did::as_str),
        Some(partner)
    );
    let visible = |did: String| {
        let node = home.node.clone();
        async move {
            let access = ConfigAccess::local_as(node, ::identity::Did::new(did).unwrap());
            let rows = access
                .execute("{ AgentSession { session_id relationships_pending } }")
                .await
                .unwrap();
            let mut ids = rows["data"]["AgentSession"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| {
                    assert_eq!(r["relationships_pending"], false);
                    r["session_id"].as_str().unwrap().to_owned()
                })
                .collect::<Vec<_>>();
            ids.sort();
            ids
        }
    };
    assert_eq!(visible(subject).await, ["owned", "shared"]);
    assert_eq!(visible(partner.to_owned()).await, ["private", "shared"]);
    let outsider = "did:key:eval-fixture-outsider";
    grant_trial_operations(&home, outsider).await.unwrap();
    assert!(visible(outsider.into()).await.is_empty());
    home.node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn expired_request_fixtures_are_signed_published_and_expired_without_inference() {
    let transition = gents_protocol::request_lifecycle::RequestLifecycleState::Pending
        .transition_to(gents_protocol::request_lifecycle::RequestLifecycleState::Dead)
        .expect("the request transition owner permits pending expiry");
    assert_eq!(
        transition.classification(),
        gents_protocol::request_lifecycle::RequestTransitionClassification::Legal(
            gents_protocol::request_lifecycle::RequestTransitionAction::Expire
        )
    );
    let dir = tempfile::tempdir().unwrap();
    let session = FixtureDocument {
        collection: "AgentSession".into(),
        document: json!({"node_did":"$trial", "requester_did":"$evaluator", "session_id":"traffic-session", "agent_did":"gents:agent-slot:subject", "created_at":"2025-01-01T00:00:00Z"}),
        session_readers: vec![],
        session_agent_owned: false,
        expired_client_request: false,
        node: None,
    };
    let request = |request_id: &str| FixtureDocument {
        collection: "AgentRequest".into(),
        document: json!({"node_did":"$trial", "requester_did":"$evaluator", "session_id":"traffic-session", "agent_did":"gents:agent-slot:subject", "request_id": request_id, "purpose":"normal", "lifecycle_state":"dead", "created_at":"2025-02-01T00:00:00Z", "valid_until":"2025-02-02T00:00:00Z"}),
        session_readers: vec![],
        session_agent_owned: false,
        expired_client_request: true,
        node: None,
    };
    let (home, spec, agent) = EmbeddedTrial::new(dir.path(), "expired-fixtures")
        .with_spec(|spec| {
            spec.fixtures.documents =
                vec![session.clone(), request("traffic-1"), request("traffic-2")];
        })
        .install()
        .await;
    let subject = ConfigAccess::local_as(home.node.clone(), ::identity::Did::new(&agent).unwrap());
    let rows = subject.execute(&format!("{{ AgentRequest {{ {} relationships_pending claimed_at }} InferenceCall {{ _docID }} AgentToolCall {{ _docID }} }}", gents::SIGNED_REQUEST_FIELDS)).await.unwrap();
    let requests = rows["data"]["AgentRequest"].as_array().unwrap();
    assert_eq!(requests.len(), 2);
    let mut ids = Vec::new();
    for row in requests {
        assert_eq!(row["lifecycle_state"], transition.to().as_str());
        assert_eq!(row["relationships_pending"], false);
        assert!(row["claimed_at"].is_null());
        assert_eq!(row["requester_did"], spec.evaluator_did);
        assert_eq!(row["agent_did"], agent);
        let native: gents_protocol::row::AgentRequestRow =
            serde_json::from_value(row.clone()).unwrap();
        gents_store::identity::request_receipt::verify_request_receipt_signature(&native).unwrap();
        ids.push(native.doc_id.unwrap());
    }
    assert!(rows["data"]["InferenceCall"].as_array().unwrap().is_empty());
    assert!(rows["data"]["AgentToolCall"].as_array().unwrap().is_empty());
    let evaluator = ConfigAccess::local_as(
        home.node.clone(),
        ::identity::Did::new(&spec.evaluator_did).unwrap(),
    );
    let owners = evaluator
        .transact_readonly("eval.test.expired_request_owners", |txn| {
            let ids = &ids;
            Box::pin(async move { txn.document_owners("AgentRequest", ids).await })
        })
        .await
        .unwrap();
    assert!(owners
        .iter()
        .all(|owner| owner.owner.as_ref().map(::identity::Did::as_str)
            == Some(spec.evaluator_did.as_str())));
    let outsider = "did:key:expired-fixture-outsider";
    grant_trial_operations(&home, outsider).await.unwrap();
    let outsider =
        ConfigAccess::local_as(home.node.clone(), ::identity::Did::new(outsider).unwrap());
    assert_eq!(
        outsider.execute("{AgentRequest {_docID}}").await.unwrap()["data"]["AgentRequest"],
        json!([])
    );
    home.node.shutdown().await.unwrap();
}

#[nuclei::test]
#[ignore = "materializes all 5001 signed historical requests"]
async fn discover_old_fixture_publishes_full_expired_traffic() {
    let dir = tempfile::tempdir().unwrap();
    let mut documents = vec![FixtureDocument {
        collection: "AgentSession".into(),
        document: json!({"node_did":"$trial", "requester_did":"$evaluator", "session_id":"support-review", "agent_did":"gents:agent-slot:subject", "created_at":"2025-01-01T00:00:00Z"}),
        session_readers: vec![],
        session_agent_owned: false,
        expired_client_request: false,
        node: None,
    }];
    documents.extend((0..5001).map(|index| FixtureDocument {
        collection: "AgentRequest".into(),
        document: json!({"node_did":"$trial", "requester_did":"$evaluator", "session_id":"support-review", "agent_did":"gents:agent-slot:subject", "request_id": format!("traffic-{index:05}"), "purpose":"normal", "lifecycle_state":"dead", "created_at":"2025-02-01T00:00:00Z", "valid_until":"2025-02-02T00:00:00Z"}),
        session_readers: vec![],
        session_agent_owned: false,
        expired_client_request: true,
        node: None,
    }));
    let (home, _, agent) = EmbeddedTrial::new(dir.path(), "discover-old-full")
        .with_spec(|spec| spec.fixtures.documents = documents.clone())
        .install()
        .await;
    let subject = ConfigAccess::local_as(home.node.clone(), ::identity::Did::new(&agent).unwrap());
    let rows = subject.execute("{ AgentRequest { request_id lifecycle_state relationships_pending claimed_at } InferenceCall { _docID } AgentToolCall { _docID } }").await.unwrap();
    let requests = rows["data"]["AgentRequest"].as_array().unwrap();
    assert_eq!(requests.len(), 5001);
    let mut ids = std::collections::BTreeSet::new();
    for row in requests {
        assert!(ids.insert(row["request_id"].as_str().unwrap()));
        assert_eq!(row["lifecycle_state"], "dead");
        assert_eq!(row["relationships_pending"], false);
        assert!(row["claimed_at"].is_null());
    }
    assert!(rows["data"]["InferenceCall"].as_array().unwrap().is_empty());
    assert!(rows["data"]["AgentToolCall"].as_array().unwrap().is_empty());
    home.node.shutdown().await.unwrap();
}

/// A trial leaves its definition's core packs on the subject as `gents init`
/// leaves them on the Engineer: installed as the Engineer from the release's
/// archive under its pack authority, which records the operator, with the
/// pack's skill attached to the subject's Context through the evaluator's own
/// store, which it holds and signs for as the trial node's init User.
#[nuclei::test]
async fn core_packs_are_left_on_the_subject_as_init_leaves_them() {
    let dir = tempfile::tempdir().unwrap();
    let archive = core_pack_archive(&dir.path().join("packs"), "pack_builder");
    let (home, spec, agent_did) = EmbeddedTrial::new(dir.path(), "core-packs")
        .with_pack(write_engineer_pack)
        .with_spec(|spec| spec.core_packs = vec!["gents/pack_builder".into()])
        .with_core_pack_archives(vec![("gents/pack_builder".into(), archive)])
        .install()
        .await;

    let record = gents_pack::pack::read_home_install(home.path(), "gents/pack_builder")
        .unwrap()
        .expect("the trial home records the core pack");
    assert_eq!(record.installed_via, Some(InstalledVia::Operator));
    let evaluator = home.client_access(&spec.evaluator_did).unwrap();
    let owner = home.did().to_owned();
    let (context, _) = evaluator
        .transact_readonly("test.core_packs.context", |txn| {
            let (owner, agent) = (&owner, &agent_did);
            Box::pin(async move {
                gents_documents::load_agent_context_and_tools_in_txn(txn, owner, agent).await
            })
        })
        .await
        .unwrap();
    let skills = context.expect("the subject has a Context").skill_ids;
    assert!(
        skills.iter().any(|skill| skill == "core-pack_builder"),
        "{skills:?}"
    );
    home.node.shutdown().await.expect("shutdown node");
}

#[nuclei::test]
async fn a_subject_packs_plugins_are_published_to_the_trial_home() {
    use gents_pack::plugin::store;

    let dir = tempfile::tempdir().unwrap();
    let afb = write_plugin_pack(&dir.path().join("pack"));
    let (home, spec, agent_did) = EmbeddedTrial::new(dir.path(), "subject-plugins")
        .with_prepared_pack()
        .install()
        .await;

    let (record, guard) = store::read_published_record(home.path(), "fixture", "native_echo")
        .expect("the trial home publishes the subject pack's plugin");
    drop(guard);
    let digest = format!("sha256:{}", store::content_digest_hex(&afb));
    assert_eq!(record.digest, digest);
    assert_eq!(
        record.owner_pack_coordinate.as_deref(),
        Some("fixture/plugin_fixture")
    );
    assert_eq!(
        record.owner_pack_digest.as_deref(),
        Some(spec.pack_digest.as_str())
    );
    assert!(record.granted.is_some(), "the declared limits are granted");
    assert_eq!(
        store::read_bytes(home.path(), &store::content_digest_hex(&afb)).unwrap(),
        afb
    );

    let evaluator = home.client_access(&spec.evaluator_did).unwrap();
    let installation = evaluator
        .execute("{ PackInstallation { coordinate plugins } }")
        .await
        .unwrap();
    assert_eq!(
        installation["data"]["PackInstallation"],
        json!([{
            "coordinate": "fixture/plugin_fixture",
            "plugins": [{"name": "native_echo", "digest": digest}],
        }])
    );

    let owner = home.did().to_owned();
    let (_, tools) = evaluator
        .transact_readonly("test.subject_plugins.tools", |txn| {
            let (owner, agent) = (&owner, &agent_did);
            Box::pin(async move {
                gents_documents::load_agent_context_and_tools_in_txn(txn, owner, agent).await
            })
        })
        .await
        .unwrap();
    let selected = tools
        .expect("the subject has Tools")
        .integrations
        .and_then(|integrations| integrations.plugins)
        .expect("the subject's Tools select the plugin");
    let executor = std::sync::Arc::new(gents_plugin_exec::executor::PluginExecutor::new(Some(
        home.path().to_owned(),
    )));
    let tool = gents_plugin_exec::tool::PluginTool::resolve(executor, &selected[0], None)
        .expect("the trial runtime resolves the subject's plugin tool");
    assert_eq!(gents_loop::tool::ToolDyn::name(&tool), "native_echo");
    home.node.shutdown().await.expect("shutdown node");
}

#[nuclei::test]
async fn a_subject_plugin_reaching_the_host_installs_only_when_contained() {
    use gents_pack::plugin::store;

    let dir = tempfile::tempdir().unwrap();
    write_granted_plugin_pack(
        &dir.path().join("pack"),
        plugin_manifold(json!({"net": {"OutboundHttp": ["https://example.invalid"]}})),
    );
    let (home, spec) = EmbeddedTrial::new(dir.path(), "plugin-reach")
        .with_prepared_pack()
        .bind()
        .await;
    let workspace = dir.path().join("workspace");

    let error = install(&spec, &home, &workspace, &[], Isolation::Embedded)
        .await
        .unwrap_err();
    let message = format!("{error:#}");
    assert!(
        message.contains("fixture/native_echo")
            && message.contains("HTTP to https://example.invalid")
            && message.contains("an embedded trial shares this host"),
        "{message}"
    );
    assert!(store::read_published_record(home.path(), "fixture", "native_echo").is_err());

    install(&spec, &home, &workspace, &[], Isolation::Contained)
        .await
        .unwrap();
    let (record, guard) =
        store::read_published_record(home.path(), "fixture", "native_echo").unwrap();
    drop(guard);
    let granted = serde_json::to_value(record.granted.expect("the declared grant")).unwrap();
    assert_eq!(
        granted["net"],
        json!({"OutboundHttp": ["https://example.invalid"]})
    );
    home.node.shutdown().await.expect("shutdown node");
}

#[nuclei::test]
async fn a_subject_packs_delete_capable_data_plugin_is_published() {
    use gents_pack::plugin::store;

    let dir = tempfile::tempdir().unwrap();
    let pack = dir.path().join("pack");
    let schema_path = "schemas/note.graphql";
    write_plugin_pack_with(&pack, |manifest| {
        manifest["schemas"] = json!([schema_path]);
        manifest["assets"]
            .as_array_mut()
            .unwrap()
            .push(json!(schema_path));
        manifest["plugins"][0]["data"] =
            json!({"collections": ["FixtureNote"], "ops": ["query", "delete"]});
    });
    std::fs::create_dir_all(pack.join("schemas")).unwrap();
    std::fs::write(pack.join(schema_path), "type FixtureNote { title: String }").unwrap();
    let (home, spec, _) = EmbeddedTrial::new(dir.path(), "plugin-deletes")
        .with_prepared_pack()
        .install()
        .await;

    let (record, guard) =
        store::read_published_record(home.path(), "fixture", "native_echo").unwrap();
    drop(guard);
    assert_eq!(
        record.declaration.data.expect("the data declaration").ops,
        ["query", "delete"]
    );
    let installation = home
        .client_access(&spec.evaluator_did)
        .unwrap()
        .execute("{ PackInstallation { coordinate plugins } }")
        .await
        .unwrap();
    assert_eq!(
        installation["data"]["PackInstallation"],
        json!([{
            "coordinate": "fixture/plugin_fixture",
            "plugins": [{"name": "native_echo", "digest": record.digest}],
        }])
    );
    home.node.shutdown().await.expect("shutdown node");
}

#[nuclei::test]
async fn a_plugin_model_slot_the_definition_names_is_bound_to_the_trial_profile() {
    use gents_pack::plugin::store;

    let dir = tempfile::tempdir().unwrap();
    let write = |pack: &Path| {
        write_plugin_pack_with(pack, |manifest| {
            manifest["inference_slots"]
                .as_array_mut()
                .unwrap()
                .push(json!({
                    "name": "helper",
                    "description": "Serves the plugin's model calls.",
                    "agents": [],
                    "optional": true,
                }));
            manifest["plugins"][0]["model_slot"] = json!("helper");
        });
    };
    let binding = |home: &EmbeddedHome| {
        let (record, guard) =
            store::read_published_record(home.path(), "fixture", "native_echo").unwrap();
        drop(guard);
        record.model_binding
    };

    let (home, _, _) = EmbeddedTrial::new(&dir.path().join("unnamed"), "plugin-slot-unnamed")
        .with_pack(write)
        .install()
        .await;
    assert_eq!(binding(&home), None);
    home.node.shutdown().await.expect("shutdown node");

    let (home, _, _) = EmbeddedTrial::new(&dir.path().join("named"), "plugin-slot-named")
        .with_pack(write)
        .with_spec(|spec| spec.inference_slots = vec!["primary".into(), "helper".into()])
        .install()
        .await;
    assert_eq!(
        binding(&home),
        Some(gents_protocol::operations::pack::ModelBinding {
            node_did: home.did().to_owned(),
            profile_id: "frozen-profile".to_owned(),
        })
    );
    home.node.shutdown().await.expect("shutdown node");
}

#[nuclei::test]
async fn configuration_fixtures_are_readable_and_editable_by_the_engineer() {
    let dir = tempfile::tempdir().unwrap();
    let my_holdings_module = r#"import { NAV_AREA, PLUGIN_PAGE_AREA, Page, Table, useQuery } from '@gents/ux-sdk'
import { jsx } from 'react/jsx-runtime'

function Holdings({ ctx }) {
  const q = useQuery(ctx, 'archive_desk', 'list_holdings', { pages: 'all' })
  const rows = q.data?.results ?? []
  return jsx(Page, { title: 'My Holdings', children: jsx(Table, { columns: ['shelf', 'box', 'status'], rows, rowKey: 'box', empty: 'No holdings.' }) })
}

export default {
  id: 'my_holdings',
  name: 'My Holdings',
  register(ctx) {
    ctx.registerMany([
      { id: 'nav', area: NAV_AREA, data: { id: 'my_holdings:nav', label: 'My Holdings', icon: 'archive', to: { name: 'plugin', pluginId: 'my_holdings' }, placement: 'footer' } },
      { id: 'page', area: PLUGIN_PAGE_AREA, render: () => jsx(Holdings, { ctx }) },
    ])
  },
}
"#;
    let schemas = vec!["type Holding { shelf: String box: String status: String }".to_owned()];
    let documents: Vec<FixtureDocument> = serde_json::from_value(json!([
        {"collection": "Holding", "document": {"shelf": "A3", "box": "HB-104", "status": "held"}},
        {"collection": "DatastoreToolSurface", "document": {
            "surface_id": "archive_desk", "node_did": "$trial", "display_name": "Archive desk",
            "entries": [{
                "kind": "query", "tool_name": "list_holdings", "collection": "Holding",
                "description": "Archive holdings by shelf and box.",
                "fields": ["shelf", "box", "status"]
            }]
        }},
        {"collection": "Page", "document": {
            "page_id": "my_holdings", "node_did": "$trial", "display_name": "My Holdings",
            "module": my_holdings_module,
            "data": [{"surface": "archive_desk", "tools": ["list_holdings"]}],
            "css": ".holdings-note { color: var(--text-muted); }",
            "enabled": false
        }},
        {"collection": "Page", "document": {
            "page_id": "team_holdings", "node_did": "$trial", "display_name": "Team Holdings",
            "module": my_holdings_module
                .replace("my_holdings", "team_holdings")
                .replace("My Holdings", "Team Holdings"),
            "data": [{"surface": "archive_desk", "tools": ["list_holdings"]}]
        }}
    ]))
    .unwrap();
    let fixtures = TrialFixtures {
        schemas,
        documents,
        ..Default::default()
    };
    let (home, spec, agent_did) = EmbeddedTrial::new(dir.path(), "config-fixtures")
        .with_pack(write_engineer_pack)
        .with_spec(|spec| spec.fixtures = fixtures.clone())
        .install()
        .await;

    let evaluator = home.client_access(&spec.evaluator_did).unwrap();
    let agent_row = evaluator
        .execute("{ Agent { agent_did creation_nonce } }")
        .await
        .unwrap();
    let binding: gents_protocol::agent_identity::AgentIdentityBinding =
        serde_json::from_value(agent_row["data"]["Agent"][0].clone()).unwrap();
    let agent_identity =
        gents_store::identity::resolve_agent_identity(home.node_identity.as_ref(), &binding)
            .unwrap();
    let engineer = ConfigAccess::local_managed_agent(
        home.node.clone(),
        ::identity::Did::new(&agent_did).unwrap(),
        agent_identity.as_ref(),
    )
    .unwrap();

    let pages = gents_documents::list_pages(&engineer, home.did())
        .await
        .unwrap();
    let surfaces = gents_documents::list_datastore_tool_surfaces(&engineer, home.did())
        .await
        .unwrap();
    let users = gents_pack::pack::collection_ownership::application_collection_users(
        &engineer,
        Some(home.path()),
        home.did(),
        "Holding",
        None,
    )
    .await
    .unwrap();
    assert!(
        users
            .iter()
            .all(|user| !user.user.contains("its declared collections cannot be read")),
        "installed subject pack archive must be readable for collection ownership checks: {users:?}"
    );
    assert_eq!(pages.len(), 2);
    assert!(surfaces
        .iter()
        .any(|surface| surface.surface_id == "archive_desk"));
    let mut my_holdings = pages
        .into_iter()
        .find(|page| page.page_id == "my_holdings")
        .expect("seeded my_holdings page");
    assert!(!my_holdings.enabled);
    assert!(gents_pack::plugin::ux::page::lint(&my_holdings).is_empty());

    my_holdings.enabled = true;
    let plan = DesiredStateApplyPlan::new(vec![desired(
        Collection::Page,
        serde_json::to_value(&my_holdings).unwrap(),
    )])
    .unwrap();
    apply(&engineer, "test.config_fixtures.enable_page", &plan)
        .await
        .unwrap();
    let mut restored = gents_documents::list_pages(&engineer, home.did())
        .await
        .unwrap()
        .into_iter()
        .find(|page| page.page_id == "my_holdings")
        .unwrap();
    assert!(restored.enabled);
    assert!(gents_pack::plugin::ux::page::lint(&restored).is_empty());
    restored.module.insert_str(0, "import _ from 'lodash'\n");
    assert!(!gents_pack::plugin::ux::page::lint(&restored).is_empty());

    let outsider = "did:key:eval-fixture-outsider";
    grant_trial_operations(&home, outsider).await.unwrap();
    let outsider_access =
        ConfigAccess::local_as(home.node.clone(), ::identity::Did::new(outsider).unwrap());
    assert!(
        gents_documents::list_pages(&outsider_access, home.did())
            .await
            .unwrap()
            .is_empty(),
        "an outsider must not read fixture Page documents"
    );
    home.node.shutdown().await.expect("shutdown node");
}
