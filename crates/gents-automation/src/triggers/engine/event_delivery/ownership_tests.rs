use super::*;
use gents_store::graphql::escape_graphql_string;
use gents_store::identity::NodeIdentity;
use std::sync::Arc;

#[test]
fn modeled_event_execution_generations_match_runtime_projection() {
    let project = |value: &serde_json::Value| {
        let task: gents_documents::Task = serde_json::from_value(json!({
            "node_did":"node", "task_id":value["task_id"], "agent_did":value["agent"],
            "display_name":value["name"], "prompt_template":value["prompt"],
            "goal_objective_template":value["objective"], "goal_token_budget":value["budget"],
            "output_schema_ref":value["output"], "hooks":serde_json::from_str::<serde_json::Value>(value["hooks"].as_str().unwrap()).unwrap(),
            "emit_outcome":value["emit"]
        })).unwrap();
        let trigger: gents_documents::Trigger = serde_json::from_value(json!({
            "node_did":"node", "trigger_id":"trigger", "task_id":value["task_id"],
            "source":{"kind":"event", "event_source_id":value["source_id"]},
            "session_id_template":value["session_template"], "concurrency":value["concurrency"]
        }))
        .unwrap();
        let resolved = gents_documents::automation::ResolvedEventTrigger {
            session_id_template: trigger.session_id_template.clone(),
            create_session: false,
            max_fires_per_hour: gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
            trigger_doc_id: value["trigger_doc"].as_str().unwrap().into(),
            trigger_id: trigger.trigger_id.clone(),
            task: gents_documents::automation::resolved_task_from(&task),
            event_source_id: value["source_id"].as_str().unwrap().into(),
            event_source_doc_id: value["source_doc"].as_str().unwrap().into(),
            task_doc_id: value["task_doc"].as_str().unwrap().into(),
            source_collection: "Records".into(),
            event_kind: "created".into(),
            filter: None,
            concurrency: trigger.concurrency.unwrap_or_default(),
            fire_mode: gents_documents::automation::EventTriggerFireMode::PerDocument,
            correlation_field: None,
            expected_count: None,
            expected_count_field: None,
            group_timeout_secs: None,
            group_min_count: 1,
            workspace_authority: None,
        };
        (
            gents_documents::automation::event_execution_generation(
                &trigger,
                &task,
                &gents_documents::automation::EventConfigDocIds {
                    trigger: value["trigger_doc"].as_str().unwrap(),
                    source: value["source_doc"].as_str().unwrap(),
                    task: value["task_doc"].as_str().unwrap(),
                },
            )
            .unwrap(),
            gents_documents::automation::resolved_event_execution_generation(&resolved),
        )
    };
    gents_lean_vocab::families::household_event_execution_projection::replay(|case| {
        let observed_input = serde_json::to_value(&case.observed).unwrap();
        let current_input = serde_json::to_value(&case.current).unwrap();
        let (observed, resolved) = project(&observed_input);
        let (current, _) = project(&current_input);
        assert_eq!(observed, observed_input, "{}", case.name);
        assert_eq!(resolved, observed, "{}", case.name);
        assert_eq!(current, current_input, "{}", case.name);
        observed == current
    });
}

#[test]
fn modeled_event_source_generations_match_resolved_projection() {
    let source = |generation: &serde_json::Value| -> EventSource {
        let expected = if generation["expected_count"].is_number() {
            generation["expected_count"].clone()
        } else if generation["expected_field"].is_string() {
            json!({"source_field": generation["expected_field"]})
        } else {
            serde_json::Value::Null
        };
        let group = if generation["grouped"] == true {
            json!({"expected_count":expected,"timeout_secs":generation["timeout"],"min_count":generation["minimum"]})
        } else {
            serde_json::Value::Null
        };
        serde_json::from_value(json!({
            "node_did":"node", "event_source_id":"source", "source_collection":generation["collection"],
            "event_kind":generation["event_kind"], "filter":generation["filter"],
            "correlation_field":generation["correlation"], "group":group,
            "workspace_authority":generation["workspace_authority"],
        })).unwrap()
    };
    let resolved =
        |generation: &serde_json::Value| gents_documents::automation::ResolvedEventTrigger {
            event_source_id: "source".into(),
            event_source_doc_id: "source-doc".into(),
            task_doc_id: "task-doc".into(),
            session_id_template: None,
            create_session: false,
            max_fires_per_hour: gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
            trigger_doc_id: "trigger-doc".into(),
            trigger_id: "trigger".into(),
            task: gents_documents::automation::ResolvedTask {
                emit_outcome: false,
                task_id: "task".into(),
                name: None,
                agent_did: "agent".into(),
                prompt_template: String::new(),
                goal_objective_template: None,
                goal_token_budget: None,
                goal_max_infrastructure_retries: None,
                output_schema_ref: None,
                hooks: Default::default(),
                command: None,
            },
            source_collection: generation["collection"].as_str().unwrap().into(),
            event_kind: generation["event_kind"].as_str().unwrap().into(),
            filter: generation["filter"].as_str().map(str::to_owned),
            concurrency: gents_documents::ConcurrencyMode::Parallel,
            fire_mode: if generation["grouped"] == true {
                gents_documents::automation::EventTriggerFireMode::PerGroup
            } else {
                gents_documents::automation::EventTriggerFireMode::PerDocument
            },
            correlation_field: generation["correlation"].as_str().map(str::to_owned),
            expected_count: generation["expected_count"]
                .as_u64()
                .map(|n| usize::try_from(n).unwrap()),
            expected_count_field: generation["expected_field"].as_str().map(str::to_owned),
            group_timeout_secs: generation["timeout"].as_u64(),
            group_min_count: usize::try_from(generation["minimum"].as_u64().unwrap()).unwrap(),
            workspace_authority: generation["workspace_authority"]
                .as_str()
                .map(str::to_owned),
        };
    gents_lean_vocab::families::household_event_source_generation_projection::replay(|case| {
        let observed_input = serde_json::to_value(&case.observed).unwrap();
        let current_input = serde_json::to_value(&case.current).unwrap();
        let observed =
            gents_documents::automation::event_source_generation(&source(&observed_input)).unwrap();
        let current =
            gents_documents::automation::event_source_generation(&source(&current_input)).unwrap();
        assert_eq!(observed, observed_input, "{}", case.name);
        assert_eq!(current, current_input, "{}", case.name);
        assert_eq!(
            gents_documents::automation::resolved_event_source_generation(&resolved(
                &observed_input
            )),
            observed,
            "{}",
            case.name
        );
        observed == current
    });
}

#[nuclei::test]
async fn modeled_group_clock_is_owned_by_selected_agent() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let root = gents_store::identity::KeyIdentity::load_or_create(
        directory.path().join("node.key"),
        None,
    )?;
    let user_binding = gents_store::identity::provision_agent_identity(&root)?;
    let agent_binding = gents_store::identity::provision_agent_identity(&root)?;
    let user = gents_store::identity::resolve_agent_identity(&root, &user_binding)?;
    let agent = gents_store::identity::resolve_agent_identity(&root, &agent_binding)?;
    // The holder of the node's admin relation reads past document access control.
    let administrator = gents_store::identity::resolve_agent_identity(
        &root,
        &gents_store::identity::provision_agent_identity(&root)?,
    )?;
    let node = Arc::new(
        defra_node::Node::builder()
            .with_node_identity_did(root.did())
            .with_node_acp_owner(administrator.did())
            .with_node_acp_enabled()
            .build()
            .await?,
    );
    let owner = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        identity::Did::new(user.did())?,
        user.as_ref(),
    )?;
    let worker = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        identity::Did::new(agent.did())?,
        agent.as_ref(),
    )?;
    let runtime = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(root.did())?,
    );
    let admin = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        identity::Did::new(administrator.did())?,
        administrator.as_ref(),
    )?;
    for (granted, did) in [
        (gents_store::identity::GrantSet::OperatorUser, root.did()),
        (gents_store::identity::GrantSet::OperatorUser, user.did()),
        (gents_store::identity::GrantSet::AgentBaseline, agent.did()),
    ] {
        granted.grant(&admin, &identity::Did::new(did)?).await?;
    }
    let ctx =
        defra_core::RequestContext::default().with_identity(Some(administrator.did().to_owned()));
    node.add_dac_policy_with_counter_as(&ctx, gents_protocol::schemas::AGENT_OWNERSHIP_POLICY, 0)
        .await?;
    for schema in [
        gents_protocol::schemas::NODE,
        gents_protocol::schemas::AGENT,
        gents_protocol::schemas::EVENT_GROUP_STATE,
    ] {
        admin
            .add_collection(&gents_protocol::schemas::HomePolicyIds::node_store().render(schema))
            .await?;
    }
    let created = owner
        .write(
            "test.group.node",
            &format!(
                "mutation {{create_Node(input:{{node_did:\"{}\"}}){{_docID}}}}",
                escape_graphql_string(root.did())
            ),
        )
        .await?;
    let node_doc = gents_store::graphql::created_doc_id(&created, "Node")?;
    owner
        .add_actor_relationship(
            "Node",
            &node_doc,
            "runtime_reader",
            &identity::Did::new(root.did())?,
        )
        .await?;
    let created = owner.write("test.group.agent", &format!("mutation {{create_Agent(input:{{node_did:\"{}\",agent_did:\"{}\",creation_nonce:\"{}\",inference_profile_id:\"{}\"}}){{_docID}}}}", escape_graphql_string(root.did()), escape_graphql_string(agent.did()), escape_graphql_string(&agent_binding.creation_nonce), escape_graphql_string(&format!("{}:inference", agent.did())))).await?;
    let agent_doc = gents_store::graphql::created_doc_id(&created, "Agent")?;
    owner
        .add_resource_relationship("Agent", &agent_doc, "parent", "nodes", &node_doc)
        .await?;
    owner
        .add_actor_relationship(
            "Agent",
            &agent_doc,
            "executor",
            &identity::Did::new(agent.did())?,
        )
        .await?;
    let binding: CallbackBinding = serde_json::from_value(
        json!({"node_did":root.did(),"binding_id":"binding","agent_did":agent.did(),"callback_id":"callback","event_source_id":"source"}),
    )?;
    let source: EventSource = serde_json::from_value(
        json!({"node_did":root.did(),"event_source_id":"source","source_collection":"GroupMember","correlation_field":"batch","group":{"timeout_secs":1}}),
    )?;
    let delivery = Delivery::Callback {
        binding: &binding,
        source: &source,
    };
    let group = load_or_create_group(&worker, delivery, "batch").await?;
    for case in gents_lean_vocab::families::household_event_group_state::cases() {
        let sibling;
        let access = match case.input.role.as_str() {
            "user" => &owner,
            "agent" => &worker,
            "runtime" => &runtime,
            _ => {
                gents_store::identity::GrantSet::OperatorUser
                    .grant(&admin, &identity::Did::new(&case.input.actor)?)
                    .await?;
                sibling = gents_store::config_client::ConfigAccess::local_as(
                    node.clone(),
                    identity::Did::new(&case.input.actor)?,
                );
                &sibling
            }
        };
        let response = access.execute("{EventGroupState {_docID}}").await?;
        case.check(
            !response["data"]["EventGroupState"]
                .as_array()
                .unwrap()
                .is_empty(),
        );
    }
    quiesce_group(&worker, &group, "done").await?;
    let reloaded = load_or_create_group(&worker, delivery, "batch").await?;
    assert_eq!(reloaded.doc_id, group.doc_id);
    node.shutdown().await?;
    Ok(())
}
