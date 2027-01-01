use super::session_filing_tests::sdl_of;
use super::{load_document_runtime_view, observation_config_changed, trigger_config_changed};
use crate::test_support::running_runtime::AgentRuntimeHome;
use gents_inference::test_support::scripted_backend::ScriptedBackend;
use gents_store::config_client::ConfigAccess;
use gents_store::identity::{GrantSet, KeyIdentity, NodeIdentity as _};
use rapidhash::RapidHashSet;
use serde_json::{json, Value};

async fn home(name: &str) -> (AgentRuntimeHome, ScriptedBackend) {
    let backend = ScriptedBackend::start("default", vec![]).unwrap();
    let home = AgentRuntimeHome::start(
        name,
        None,
        backend.endpoint(),
        4,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
    )
    .await;
    (home, backend)
}

async fn doc(access: &ConfigAccess, collection: &str) -> String {
    doc_where(access, collection, "{}").await
}

async fn doc_where(access: &ConfigAccess, collection: &str, filter: &str) -> String {
    let rows = access
        .execute(&format!(
            "{{ {collection}(filter: {filter}) {{ _docID }} }}"
        ))
        .await
        .unwrap();
    rows["data"][collection][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn file(
    (access, signs_as_client): (&ConfigAccess, bool),
    collection: &'static str,
    input: Value,
    parent: impl Into<Option<(&'static str, &'static str, String)>>,
) -> String {
    let parent = parent.into();
    let sdl = signs_as_client.then(|| sdl_of(collection).unwrap());
    access
        .transact_write("test.configuration", |txn| {
            let vars = json!({"input": input.clone()});
            let parent = parent.clone();
            Box::pin(async move {
                let mutation = format!("mutation($input: {collection}MutationInputArg!) {{ create_{collection}(input: $input) {{ _docID }} }}");
                let created = match sdl {
                    Some(sdl) => {
                        txn.execute_client_signed_create(&mutation, &vars, sdl)
                            .await?
                    }
                    None => txn.execute_with_variables(&mutation, &vars).await?,
                };
                let doc = gents_store::graphql::created_doc_id(&created, collection)?;
                if let Some((relation, resource, parent)) = parent {
                    txn.add_resource_relationship(collection, &doc, relation, resource, &parent)
                        .await?;
                }
                Ok::<_, anyhow::Error>(doc)
            })
        })
        .await
        .unwrap()
}

/// An actor who may create documents and holds nothing on the Node.
async fn unrelated(home: &AgentRuntimeHome) -> (ConfigAccess, String) {
    let unrelated = nuclei::task::spawn_blocking(|| {
        KeyIdentity::load_or_create(
            std::env::temp_dir().join(format!(
                "configuration-unrelated-{}.key",
                uuid::Uuid::new_v4()
            )),
            None,
        )
        .unwrap()
    })
    .await;
    GrantSet::AgentBaseline
        .grant(&home.home.node_access(), &unrelated.did().parse().unwrap())
        .await
        .unwrap();
    let access = home.home.client_access(&unrelated);
    let node = own_node(&access, unrelated.did()).await;
    access
        .add_actor_relationship(
            "Node",
            &node,
            "runtime_reader",
            &home.home.node_did().parse().unwrap(),
        )
        .await
        .unwrap();
    (access, node)
}

/// A Node the actor of `access` publishes for itself and lets the served Node
/// read.
async fn own_node(access: &ConfigAccess, node_did: &str) -> String {
    let created = access
        .transact_write("test.configuration.own_node", |txn| {
            Box::pin(async move {
                txn.execute_client_signed_create(
                    "mutation($input: NodeMutationInputArg!) { create_Node(input: $input) { _docID } }",
                    &json!({"input": {"node_did": node_did}}),
                    gents_protocol::schemas::NODE,
                )
                .await
            })
        })
        .await
        .unwrap();
    gents_store::graphql::created_doc_id(&created, "Node").unwrap()
}

/// A backend the User configured whose observation is gone.
async fn unobserved_backend(home: &AgentRuntimeHome, backend_id: &str) {
    let access = &home.home.user_access;
    let backend = serde_json::from_value(json!({
        "node_did": home.home.node_did(), "backend_id": backend_id, "name": backend_id,
        "provider_kind": "OpenAiCompatible", "endpoint": "http://127.0.0.1:9/v1",
        "auth": {"kind": "unauthenticated"}, "max_concurrent": 1, "max_queue_depth": 1,
        "enabled": true,
    }))
    .unwrap();
    gents_documents::write_inference_backend_document(
        access,
        &backend,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .unwrap();
    let observation = doc_where(
        access,
        "InferenceBackendObservation",
        &format!(r#"{{backend_id: {{_eq: "{backend_id}"}}}}"#),
    )
    .await;
    access
        .transact_write("test.configuration.unobserved", |txn| {
            let observation = observation.clone();
            Box::pin(async move {
                txn.delete_configuration_document("InferenceBackendObservation", &observation)
                    .await
            })
        })
        .await
        .unwrap();
}

#[nuclei::test]
async fn rows_of_an_actor_without_standing_have_no_effect() {
    let (home, _backend) = home("configuration-unrelated").await;
    let node_did = home.home.node_did().to_owned();
    let node_access = home.home.node_access();
    let node_doc = doc(&node_access, "Node").await;
    let (access, own_node) = unrelated(&home).await;
    let access = (&access, true);
    let node = || ("parent", "nodes", node_doc.clone());
    let before = load_document_runtime_view(&home.home.node, &node_did)
        .await
        .unwrap();

    let trigger = file(
        access,
        "Trigger",
        json!({"trigger_id": "foreign", "node_did": node_did, "tenant_id": "", "task_id": "foreign", "source": {"kind": "unreadable"}, "enabled": true}),
        node(),
    )
    .await;
    file(
        access,
        "Schedule",
        json!({"schedule_id": "foreign", "node_did": node_did, "tenant_id": "", "cadence": {"kind": "unreadable"}}),
        node(),
    )
    .await;
    file(
        access,
        "ToolServiceRegistry",
        json!({"service_id": "foreign", "node_did": node_did, "enabled": true}),
        node(),
    )
    .await;
    let tenant = file(
        access,
        "Tenant",
        json!({"_nodeID": own_node, "tenant_id": "foreign", "node_did": node_did}),
        None,
    )
    .await;
    access
        .0
        .add_actor_relationship("Tenant", &tenant, "member", &node_did.parse().unwrap())
        .await
        .unwrap();
    file(
        access,
        "TenantRegistration",
        json!({"_nodeID": own_node, "tenant_id": "foreign", "node_did": node_did, "tenant_doc_id": tenant, "status": "active"}),
        None,
    )
    .await;
    for collection in ["Tenant", "TenantRegistration"] {
        doc_where(&node_access, collection, r#"{tenant_id: {_eq: "foreign"}}"#).await;
    }
    for tenant_id in ["", "foreign", "unregistered"] {
        file(
            access,
            "Skill",
            json!({"skill_id": "foreign", "node_did": node_did, "tenant_id": tenant_id, "name": "foreign", "description": "foreign", "instructions": "foreign", "enabled": true}),
            node(),
        )
        .await;
    }

    let view = load_document_runtime_view(&home.home.node, &node_did)
        .await
        .unwrap();
    assert!(view.triggers.iter().all(|((_, id), _)| id != "foreign"));
    assert!(view.schedules.iter().all(|((_, id), _)| id != "foreign"));
    assert!(view.skills.iter().all(|((_, id), _)| id != "foreign"));
    assert!(!view.tool_services.contains_key("foreign"));
    assert_eq!(view.default_agent_did(), before.default_agent_did());
    assert_eq!(view.agents.len(), before.agents.len());
    assert_eq!(view.backends.len(), before.backends.len());
    assert!(!trigger_config_changed(
        &home.home.node,
        &node_did,
        &node_did,
        &RapidHashSet::from_iter([trigger]),
        &view,
    )
    .await
    .unwrap());
}

#[nuclei::test]
async fn an_agent_configures_the_node_without_stopping_it() {
    let (home, _backend) = home("configuration-agent").await;
    let node_did = home.home.node_did().to_owned();
    let node_doc = doc(&home.home.node_access(), "Node").await;
    let (_, agent) = home.add_agent_with_tools(json!({})).await;
    let access = home.access_for_agent(agent.as_ref());
    let access = (&access, false);
    let node = || ("parent", "nodes", node_doc.clone());
    file(
        access,
        "Skill",
        json!({"skill_id": "from-agent", "node_did": node_did, "tenant_id": "", "name": "from-agent", "description": "from-agent", "instructions": "from-agent", "enabled": true}),
        node(),
    )
    .await;
    file(
        access,
        "Schedule",
        json!({"schedule_id": "from-agent", "node_did": node_did, "tenant_id": "", "cadence": {"kind": "unreadable"}}),
        node(),
    )
    .await;
    file(
        access,
        "Task",
        json!({"task_id": "from-agent", "node_did": node_did, "tenant_id": "", "agent_did": agent.did(), "command": {"program": "true"}, "enabled": true}),
        node(),
    )
    .await;

    let view = load_document_runtime_view(&home.home.node, &node_did)
        .await
        .unwrap();
    assert!(view.skills.contains_key("from-agent"));
    assert!(!view.schedules.contains_key("from-agent"));
    assert!(!view.tasks.contains_key("from-agent"));
}

#[nuclei::test]
async fn an_observation_counts_only_for_the_backend_its_author_wrote() {
    let (home, _backend) = home("configuration-observation").await;
    let node_did = home.home.node_did().to_owned();
    let node_access = home.home.node_access();
    let node_doc = doc(&node_access, "Node").await;
    let node = || ("parent", "nodes", node_doc.clone());
    let (_, agent) = home.add_agent_with_tools(json!({})).await;
    let agent = home.access_for_agent(agent.as_ref());
    let agent = (&agent, false);
    let (unrelated, _) = unrelated(&home).await;
    let unrelated = (&unrelated, true);
    for backend_id in [
        "watched-by-unrelated",
        "watched-by-agent",
        "misfiled-by-agent",
    ] {
        unobserved_backend(&home, backend_id).await;
    }
    let of = |backend_id: &str| {
        let access = node_access.clone();
        let filter = format!(r#"{{backend_id: {{_eq: "{backend_id}"}}}}"#);
        async move { doc_where(&access, "InferenceBackendMetadata", &filter).await }
    };
    for (access, backend_id, metadata_doc_id) in [
        (unrelated, "watched-by-unrelated", "elsewhere".to_owned()),
        (agent, "watched-by-agent", of("watched-by-agent").await),
        (agent, "misfiled-by-agent", of("watched-by-agent").await),
    ] {
        file(
            access,
            "InferenceBackendObservation",
            json!({"node_did": node_did, "backend_id": backend_id, "metadata_doc_id": metadata_doc_id, "probe_status": "healthy"}),
            node(),
        )
        .await;
    }

    let view = load_document_runtime_view(&home.home.node, &node_did)
        .await
        .unwrap();
    for backend_id in [
        "watched-by-unrelated",
        "watched-by-agent",
        "misfiled-by-agent",
    ] {
        assert!(view.backends.contains_key(backend_id), "{backend_id}");
        assert!(
            !view.backend_observations.contains_key(backend_id),
            "{backend_id}"
        );
    }
    assert!(!view.backend_observations.is_empty());
    assert!(
        !observation_config_changed(&home.home.node, &node_did, &node_did, &view)
            .await
            .unwrap(),
        "refused observations must not reload the configuration"
    );
}

#[nuclei::test]
async fn a_contained_backend_returns_when_its_unreadable_observation_goes() {
    let (home, _backend) = home("configuration-left-out").await;
    let node_did = home.home.node_did().to_owned();
    let node_access = home.home.node_access();
    let node_doc = doc(&node_access, "Node").await;
    let node = || ("parent", "nodes", node_doc.clone());
    let (_, agent) = home.add_agent_with_tools(json!({})).await;
    let agent_did: identity::Did = agent.did().parse().unwrap();
    let agent = home.access_for_agent(agent.as_ref());
    let user_access = &home.home.user_access;
    user_access
        .add_actor_relationship("Node", &node_doc, "administrator", &agent_did)
        .await
        .unwrap();
    let metadata = file(
        (&agent, false),
        "InferenceBackendMetadata",
        json!({"_nodeID": node_doc, "node_did": node_did, "backend_id": "from-agent", "name": "from-agent", "provider_kind": "OpenAiCompatible", "endpoint": "http://127.0.0.1:9/v1", "auth_kind": "unauthenticated", "max_concurrent": 1, "max_queue_depth": 1, "enabled": true}),
        None,
    )
    .await;
    // The Agent's backend is contained once the Agent is no administrator.
    user_access
        .transact_write("test.configuration.demote", |txn| {
            let (node_doc, agent_did) = (node_doc.clone(), agent_did.clone());
            Box::pin(async move {
                txn.delete_actor_relationship("Node", &node_doc, "administrator", &agent_did)
                    .await
            })
        })
        .await
        .unwrap();
    let observation = file(
        (&node_access, false),
        "InferenceBackendObservation",
        json!({"node_did": node_did, "backend_id": "from-agent", "metadata_doc_id": metadata, "probe_status": "healthy"}),
        node(),
    )
    .await;
    let readable = load_document_runtime_view(&home.home.node, &node_did)
        .await
        .unwrap();
    assert!(readable.backends.contains_key("from-agent"));
    assert!(readable.backend_observations.contains_key("from-agent"));

    node_access
        .transact_write("test.configuration.elsewhere", |txn| {
            let observation = observation.clone();
            Box::pin(async move {
                txn.execute_with_variables(
                    "mutation($id: [ID!], $input: InferenceBackendObservationMutationInputArg!) { update_InferenceBackendObservation(docID: $id, input: $input) { _docID } }",
                    &json!({"id": [observation], "input": {"metadata_doc_id": "elsewhere"}}),
                )
                .await
                .map(|_| ())
            })
        })
        .await
        .unwrap();
    assert!(
        observation_config_changed(&home.home.node, &node_did, &node_did, &readable)
            .await
            .unwrap(),
        "an observation that stops binding its backend must reload the configuration"
    );
    let left_out = load_document_runtime_view(&home.home.node, &node_did)
        .await
        .unwrap();
    assert!(!left_out.backends.contains_key("from-agent"));
    assert!(
        !observation_config_changed(&home.home.node, &node_did, &node_did, &left_out)
            .await
            .unwrap(),
        "a view that already left the backend out must report no change"
    );

    node_access
        .transact_write("test.configuration.drop_observation", |txn| {
            let observation = observation.clone();
            Box::pin(async move {
                txn.delete_configuration_document("InferenceBackendObservation", &observation)
                    .await
            })
        })
        .await
        .unwrap();
    assert!(
        observation_config_changed(&home.home.node, &node_did, &node_did, &left_out)
            .await
            .unwrap(),
        "deleting the unreadable observation must reload the configuration"
    );
    let restored = load_document_runtime_view(&home.home.node, &node_did)
        .await
        .unwrap();
    assert!(restored.backends.contains_key("from-agent"));
}

#[nuclei::test]
async fn an_account_of_an_actor_without_standing_does_not_stop_the_view() {
    let (home, _backend) = home("configuration-account").await;
    let node_did = home.home.node_did().to_owned();
    let (access, own_node) = unrelated(&home).await;
    let account = file(
        (&access, true),
        "OAuthCredential",
        json!({"_nodeID": own_node, "credential_id": "foreign", "node_did": node_did, "provider": "xai-oauth", "enabled": true}),
        None,
    )
    .await;
    access
        .add_actor_relationship(
            "OAuthCredential",
            &account,
            "runtime_writer",
            &node_did.parse().unwrap(),
        )
        .await
        .unwrap();
    doc_where(
        &home.home.node_access(),
        "OAuthCredential",
        r#"{credential_id: {_eq: "foreign"}}"#,
    )
    .await;
    load_document_runtime_view(&home.home.node, &node_did)
        .await
        .unwrap();
}

/// The Node's configuration is the rows its own authors filed. Rows of other
/// authors that name the Node are not decoded and select no default Agent.
#[nuclei::test]
async fn rows_filed_elsewhere_neither_stop_the_runtime_nor_choose_its_configuration() {
    let (home, _backend) = home("configuration-elsewhere").await;
    let node_did = home.home.node_did().to_owned();
    let node_access = home.home.node_access();
    let node_doc = doc(&node_access, "Node").await;
    let node = || ("parent", "nodes", node_doc.clone());
    let (_, agent) = home.add_agent_with_tools(json!({})).await;
    let ordinary = home.access_for_agent(agent.as_ref());
    let (participant, _) = unrelated(&home).await;
    let selection = doc(&home.home.user_access, "DefaultAgentSelection").await;
    let before = load_document_runtime_view(&home.home.node, &node_did)
        .await
        .unwrap();
    let selected = Some(home.binding.agent_did.as_str());
    assert_eq!(before.default_agent_did(), selected);

    for access in [(&ordinary, false), (&participant, true)] {
        for (collection, resource) in gents_protocol::schemas::IDENTITY_POLICY_BINDINGS {
            if !matches!(
                *resource,
                "configuration" | "agents" | "default_agent_selections"
            ) {
                continue;
            }
            let owner = match *collection {
                "CertifiedAssignmentState" | "EventSourceCursor" => "owner_did",
                "FileInventoryRequest" => continue,
                _ => "node_did",
            };
            let elsewhere = file(access, collection, json!({ owner: node_did }), node()).await;
            let seen = node_access
                .execute(&format!(
                    r#"{{ {collection}(filter: {{_docID: {{_eq: "{elsewhere}"}}}}) {{ _docID }} }}"#
                ))
                .await
                .unwrap();
            assert_eq!(seen["data"][*collection][0]["_docID"], json!(elsewhere));
        }
    }
    let view = load_document_runtime_view(&home.home.node, &node_did)
        .await
        .unwrap();
    assert_eq!(view.default_agent_did(), selected);
    assert_eq!(view.agents.len(), before.agents.len());
    let runtime = crate::test_support::running_runtime::BootedRuntime::boot(
        &home,
        crate::runtime::agent::DocumentRuntimeOptions {
            tool_ceiling: gents_tools::surface::ToolCeiling::meta_only(),
            ..Default::default()
        },
    )
    .await;
    runtime.shutdown().await.unwrap();
    home.home
        .user_access
        .transact_write("test.configuration.unselected", |txn| {
            let selection = selection.clone();
            Box::pin(async move {
                txn.delete_configuration_document("DefaultAgentSelection", &selection)
                    .await
            })
        })
        .await
        .unwrap();
    for tenant_id in ["", "elsewhere"] {
        file(
            (&participant, true),
            "DefaultAgentSelection",
            json!({"node_did": node_did, "tenant_id": tenant_id, "default_agent_did": agent.did()}),
            node(),
        )
        .await;
    }
    assert_eq!(
        gents_documents::load_default_agent_did(&home.home.node, &node_did)
            .await
            .unwrap(),
        None
    );

    let view = load_document_runtime_view(&home.home.node, &node_did)
        .await
        .unwrap();
    assert_eq!(view.default_agent_did(), None);
    assert_eq!(view.agents.len(), before.agents.len());
    let agent_did: identity::Did = agent.did().parse().unwrap();
    let facts =
        gents_store::identity::observe_agent_admission(&home.home.node, &node_did, &agent_did, &[])
            .await
            .unwrap();
    assert_eq!(facts.default_agent_did, None);
}

#[nuclei::test]
async fn a_client_applies_its_configuration_beside_a_selection_filed_elsewhere() {
    let (home, _backend) = home("configuration-elsewhere-client").await;
    let node_did = home.home.node_did().to_owned();
    let node_doc = doc(&home.home.node_access(), "Node").await;
    let (participant, _) = unrelated(&home).await;
    let selected = gents_documents::load_default_agent_did(&home.home.node, &node_did)
        .await
        .unwrap();
    assert!(selected.is_some());
    file(
        (&participant, true),
        "DefaultAgentSelection",
        json!({"node_did": node_did, "default_agent_did": "did:key:elsewhere"}),
        ("parent", "nodes", node_doc),
    )
    .await;
    assert_eq!(
        gents_documents::load_default_agent_did(&home.home.node, &node_did)
            .await
            .unwrap(),
        selected
    );
    let applied = gents_documents::DesiredStateApplyPlan::new(vec![
        gents_documents::DesiredStateApplyDocument {
            collection: gents_store::collection::Collection::Skill,
            add: skill(&node_did),
            update: skill(&node_did),
        },
    ])
    .unwrap();
    home.home
        .user_access
        .transact_write("test.configuration.apply", |txn| {
            let applied = &applied;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    applied,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
                .map(|_| ())
            })
        })
        .await
        .unwrap();
}

fn skill(node_did: &str) -> Value {
    json!({
        "node_did": node_did, "skill_id": "own", "name": "own", "description": "own",
        "instructions": "own", "enabled": true,
    })
}
