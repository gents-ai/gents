use acp::{DocumentPermission, Identity};
use gents_store::identity::NodeIdentity;
use identity::Did;

#[nuclei::test]
async fn live_agent_session_and_delegation_access_match_the_model() -> anyhow::Result<()> {
    use crate::support::agent_requests::{canonical_now, RequestActors, RequestSeed};
    use crate::support::{self, ManagedAgentFixture};

    let db = support::trial_store("live-agent-access-conformance").await;
    let fixture = support::managed_agent_fixture(&db).await;
    let (sibling_agent, sibling_binding) =
        support::install_managed_agent(&db, &fixture.access, &fixture.user, "Sibling").await;
    let sibling_fixture = ManagedAgentFixture {
        user: support::managed_fixture_user(&db).await,
        access: fixture.access.clone(),
        agent: sibling_agent,
        binding: sibling_binding,
    };
    let caller = RequestActors::from_fixture(&db, fixture).await;
    let sibling = RequestActors::from_fixture(&db, sibling_fixture).await;
    let now = canonical_now();
    let own_session = caller.session("general-session", &now).await;
    let sibling_session = sibling.session("sibling-session", &now).await;
    let request = sibling
        .create_request(RequestSeed::new("remote-request", "sibling-session", &now))
        .await;
    let caller_did = Did::new(caller.agent_did())?;
    caller
        .fixture
        .access
        .add_actor_relationship("Agent", &sibling.agent_doc, "session_writer", &caller_did)
        .await?;

    for case in gents_lean_vocab::families::household_live_session_update::cases() {
        let doc = match case.input.id.as_str() {
            "general-session" => &own_session,
            "sibling-session" => &sibling_session,
            other => anyhow::bail!("unknown modeled session {other}"),
        };
        let update = format!(
            "mutation {{ update_AgentSession(docID: \"{}\", input: {{tags:[\"updated\"]}}) {{_docID}} }}",
            gents_store::graphql::escape_graphql_string(doc),
        );
        let changed = match caller
            .agent_access
            .write("test.live_session.update", &update)
            .await
        {
            Ok(response) => {
                gents_protocol::graphql::extract_mutation_doc_id(&response, "AgentSession")
                    .is_ok_and(|actual| actual == *doc)
            }
            Err(error) if error.is_graphql_rejection() => false,
            Err(error) => return Err(error.into()),
        };
        case.check(Some(changed));
    }

    caller
        .fixture
        .access
        .delete_actor_relationship("Agent", &sibling.agent_doc, "session_writer", &caller_did)
        .await?;
    let invoke = gents_store::config_client::ConfigAccess::local_as(
        db.node.clone(),
        Did::new(caller.fixture.user.did())?,
    )
    .transact_readonly("test.live_agent.invoke", |txn| {
        let (target, actor) = (&sibling.agent_doc, &caller_did);
        Box::pin(async move {
            txn.observe_document_access(
                actor,
                "Agent",
                std::slice::from_ref(target),
                gents::defra_node::DocumentAccessMode::Named {
                    permission: "invoke".into(),
                    node_permission: gents_store::config_client::NodePermission::DocumentUpdate,
                },
            )
            .await
            .map_err(anyhow::Error::from)
        })
    })
    .await?;
    for case in gents_lean_vocab::families::household_agent_manager_invoke_live::cases() {
        case.check(matches!(
            invoke.as_slice(),
            [gents::defra_node::DocumentAccessDecision::Visible]
        ));
    }

    let node = caller
        .fixture
        .access
        .execute(&format!(
            "{{ Node(filter: {{node_did: {{_eq: \"{}\"}}}}) {{_docID}} }}",
            gents_store::graphql::escape_graphql_string(db.node_identity.did()),
        ))
        .await?;
    let node_doc = node["data"]["Node"][0]["_docID"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("Node not visible"))?;
    caller
        .fixture
        .access
        .add_actor_relationship("Node", node_doc, "administrator", &caller_did)
        .await?;
    for case in gents_lean_vocab::families::household_live_administrator_read::cases() {
        let (collection, doc) = match case.input.resource.as_str() {
            "sessions" => ("AgentSession", &sibling_session),
            "delivered_requests" => ("AgentRequest", &request),
            other => anyhow::bail!("unknown modeled resource {other}"),
        };
        let response = caller
            .agent_access
            .execute(&format!(
                "{{ {collection}(filter: {{_docID: {{_eq: \"{}\"}}}}) {{_docID}} }}",
                gents_store::graphql::escape_graphql_string(doc),
            ))
            .await?;
        let visible = response["data"][collection]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["_docID"] == doc.as_str()));
        case.check(Some(visible));
    }
    db.node.shutdown().await?;
    Ok(())
}

#[nuclei::test]
async fn modeled_configuration_grants_use_authenticated_native_relations() -> anyhow::Result<()> {
    for trace in gents_lean_vocab::families::household_configuration_grant_trace::cases() {
        replay_configuration_grant_trace(&trace).await?;
    }
    replay_configuration_atomic().await
}

async fn replay_configuration_grant_trace(
    trace: &gents_lean_vocab::family::Case<
        gents_lean_vocab::families::household_configuration_grant_trace::PolicyTraceInput,
        Vec<Option<bool>>,
    >,
) -> anyhow::Result<()> {
    use gents_documents::apply_desired_state_plan;
    use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
    use gents_store::config_client::NodePermission;
    use gents_store::graphql::{created_doc_id, escape_graphql_string};
    use gents_store::identity::NodeIdentity;

    let role = |modeled: &str| -> anyhow::Result<&str> {
        trace
            .input
            .roles
            .iter()
            .find(|role| role.actor == modeled)
            .map(|role| role.role.as_str())
            .ok_or_else(|| anyhow::anyhow!("unknown modeled actor {modeled}"))
    };
    let db = crate::support::trial_store("modeled-configuration-native").await;
    let fixture = crate::support::managed_agent_fixture(&db).await;
    let node = db.node.clone();
    let node_did = db.node_identity.did();
    let user_access = fixture.access.clone();
    let agent_access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        Did::new(fixture.agent.did())?,
        fixture.agent.as_ref(),
    )?;
    let sibling_binding = gents_store::identity::provision_agent_identity_authorized(
        &node,
        db.node_identity.as_ref(),
        &Did::new(fixture.user.did())?,
    )
    .await?;
    let sibling_signer =
        gents_store::identity::resolve_agent_identity(db.node_identity.as_ref(), &sibling_binding)?;
    let sibling_access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        Did::new(sibling_signer.did())?,
        sibling_signer.as_ref(),
    )?;
    let runtime_access =
        gents_store::config_client::ConfigAccess::local_as(node.clone(), Did::new(node_did)?);
    for actual in [
        fixture.user.did(),
        fixture.agent.did(),
        sibling_signer.did(),
    ] {
        for permission in [
            NodePermission::DocumentRead,
            NodePermission::DocumentUpdate,
            NodePermission::CollectionGet,
            NodePermission::DacRelationAdd,
            NodePermission::DacRelationDelete,
        ] {
            runtime_access
                .grant_node_permission(&Did::new(actual)?, permission)
                .await?;
        }
    }
    let actual_actor = |modeled: &str| -> anyhow::Result<Did> {
        let actual = match role(modeled)? {
            "user" => fixture.user.did(),
            "agent" => fixture.agent.did(),
            "sibling" => sibling_signer.did(),
            "runtime" => node_did,
            other => anyhow::bail!("unmodeled configuration actor {other}"),
        };
        Ok(Did::new(actual)?)
    };
    let access_for = |modeled: &str| -> anyhow::Result<gents_store::config_client::ConfigAccess> {
        match role(modeled)? {
            "user" => Ok(user_access.clone()),
            "agent" => Ok(agent_access.clone()),
            "sibling" => Ok(sibling_access.clone()),
            "runtime" => Ok(runtime_access.clone()),
            other => anyhow::bail!("unmodeled configuration actor {other}"),
        }
    };
    let selected =
        serde_json::json!({"node_did":node_did,"tools_id":"selected", "display_name":"initial"});
    let plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
        collection: gents_store::collection::Collection::Tools,
        add: selected.clone(),
        update: selected,
    }])?;
    user_access
        .transact_write("test.configuration.selected", |txn| {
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
        .await?;
    let query = |id: &str| {
        format!(
        "{{ Tools(filter: {{node_did: {{_eq: \"{}\"}}, tools_id: {{_eq: \"{}\"}}}}) {{_docID display_name}} }}",
        escape_graphql_string(node_did), escape_graphql_string(id),
    )
    };
    let selected_doc = user_access.execute(&query("selected")).await?["data"]["Tools"][0]["_docID"]
        .as_str()
        .expect("selected Tools physical ID")
        .to_owned();
    let created = agent_access.write("test.configuration.agent_owned", &format!(
        "mutation {{ create_Tools(input: {{node_did: \"{}\", tools_id: \"agent-created\", display_name: \"initial\"}}) {{_docID}} }}",
        escape_graphql_string(node_did),
    )).await?;
    let agent_doc = created_doc_id(&created, "Tools")?;
    let node_doc = user_access
        .transact_readonly("test.configuration.node", |txn| {
            Box::pin(async move {
                Ok::<_, anyhow::Error>(
                    gents_documents::read_desired_state_record_in_txn(
                        txn,
                        gents_store::collection::Collection::Node,
                        node_did,
                        node_did,
                    )
                    .await?
                    .expect("Node physical ID")
                    .0,
                )
            })
        })
        .await?;
    agent_access
        .add_resource_relationship("Tools", &agent_doc, "parent", "nodes", &node_doc)
        .await?;

    let mut outcomes = Vec::new();
    for (step, action) in trace.input.steps.iter().enumerate() {
        let outcome = match (action.action.as_str(), action.permission.as_deref()) {
            ("grant" | "revoke", _) => {
                let relation = action.relation.as_ref().expect("relationship step");
                let actor =
                    relation.subject.actor.as_deref().ok_or_else(|| {
                        anyhow::anyhow!("configuration relation must name an actor")
                    })?;
                let actual = actual_actor(actor)?;
                if action.action == "grant" {
                    user_access
                        .add_actor_relationship("Tools", &selected_doc, &relation.relation, &actual)
                        .await?;
                    if relation.relation == "reader" {
                        assert!(agent_access
                            .add_actor_relationship("Tools", &selected_doc, "writer", &actual)
                            .await
                            .is_err());
                    }
                } else {
                    user_access
                        .delete_actor_relationship(
                            "Tools",
                            &selected_doc,
                            &relation.relation,
                            &actual,
                        )
                        .await?;
                }
                None
            }
            ("check", Some("read")) => {
                let actor = action.actor.as_deref().expect("checking actor");
                let id = action.id.as_deref().expect("checked document");
                let response = access_for(actor)?.execute(&query(id)).await?;
                Some(!response["data"]["Tools"].as_array().unwrap().is_empty())
            }
            ("check", Some("update")) => {
                let actor = action.actor.as_deref().expect("checking actor");
                let id = action.id.as_deref().expect("checked document");
                let access = access_for(actor)?;
                let doc_id = if id == "selected" {
                    &selected_doc
                } else {
                    &agent_doc
                };
                let before = user_access.execute(&query(id)).await?["data"]["Tools"][0]
                    ["display_name"]
                    .clone();
                let value = format!("update-{step}");
                let updated = if role(actor)? == "user" {
                    let document =
                        serde_json::json!({"node_did":node_did,"tools_id":id,"display_name":value});
                    let plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
                        collection: gents_store::collection::Collection::Tools,
                        add: document.clone(),
                        update: document,
                    }])?;
                    access
                        .transact_write("test.configuration.update", |txn| {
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
                        .is_ok()
                } else {
                    match access.write("test.configuration.update", &format!(
                        "mutation {{ update_Tools(docID: \"{}\", input: {{display_name: \"{}\"}}) {{_docID}} }}",
                        escape_graphql_string(doc_id), escape_graphql_string(&value),
                    )).await {
                        Ok(response) => !response["data"]["update_Tools"].as_array().expect("update rows").is_empty(),
                        Err(error) if error.is_graphql_rejection() => false,
                        Err(error) => return Err(error.into()),
                    }
                };
                let after = user_access.execute(&query(id)).await?["data"]["Tools"][0]
                    ["display_name"]
                    .clone();
                assert_eq!(
                    after,
                    if updated {
                        serde_json::json!(value)
                    } else {
                        before
                    },
                    "modeled {actor} update effect on {id}"
                );
                Some(updated)
            }
            ("check", Some("delete")) => {
                let actor = action.actor.as_deref().expect("checking actor");
                let id = action.id.as_deref().expect("checked document");
                let doc_id = if id == "selected" {
                    &selected_doc
                } else {
                    &agent_doc
                };
                Some(
                    node.document_acp()
                        .check_doc_access(
                            &Identity::Authenticated(actual_actor(actor)?),
                            DocumentPermission::Delete,
                            gents_protocol::schemas::HomePolicyIds::node_store()
                                .id(gents_protocol::schemas::BuiltInPolicy::Household),
                            "configuration",
                            doc_id,
                        )
                        .await?,
                )
            }
            other => anyhow::bail!("unmodeled configuration step {other:?}"),
        };
        outcomes.push(outcome);
    }
    trace.check(outcomes);
    node.shutdown().await?;
    Ok(())
}

async fn replay_configuration_atomic() -> anyhow::Result<()> {
    use gents_documents::apply_desired_state_plan;
    use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
    use gents_store::config_client::NodePermission;
    use gents_store::graphql::escape_graphql_string;
    use gents_store::identity::NodeIdentity;

    let db = crate::support::trial_store("modeled-configuration-atomic").await;
    let fixture = crate::support::managed_agent_fixture(&db).await;
    let node = db.node.clone();
    let node_did = db.node_identity.did();
    let user_access = fixture.access.clone();
    let agent_access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        Did::new(fixture.agent.did())?,
        fixture.agent.as_ref(),
    )?;
    let sibling_binding = gents_store::identity::provision_agent_identity_authorized(
        &node,
        db.node_identity.as_ref(),
        &Did::new(fixture.user.did())?,
    )
    .await?;
    let sibling_signer =
        gents_store::identity::resolve_agent_identity(db.node_identity.as_ref(), &sibling_binding)?;
    let sibling_access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        Did::new(sibling_signer.did())?,
        sibling_signer.as_ref(),
    )?;
    let runtime_access =
        gents_store::config_client::ConfigAccess::local_as(node.clone(), Did::new(node_did)?);
    for actual in [
        fixture.user.did(),
        fixture.agent.did(),
        sibling_signer.did(),
    ] {
        for permission in [
            NodePermission::DocumentRead,
            NodePermission::DocumentUpdate,
            NodePermission::CollectionGet,
            NodePermission::DacRelationAdd,
            NodePermission::DacRelationDelete,
        ] {
            runtime_access
                .grant_node_permission(&Did::new(actual)?, permission)
                .await?;
        }
    }
    let query = |id: &str| {
        format!(
            "{{ Tools(filter: {{node_did: {{_eq: \"{}\"}}, tools_id: {{_eq: \"{}\"}}}}) {{_docID display_name}} }}",
            escape_graphql_string(node_did),
            escape_graphql_string(id),
        )
    };
    let actual_agent = Did::new(fixture.agent.did())?;
    for observation in gents_lean_vocab::families::household_configuration_atomic::cases() {
        let commit = observation.input.commit;
        let document = serde_json::json!({"node_did":node_did,"tools_id":"atomic"});
        let plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
            collection: gents_store::collection::Collection::Tools,
            add: document.clone(),
            update: document,
        }])?;
        let result = user_access
            .transact_write("test.configuration.atomic", |txn| {
                let plan = &plan;
                let actual_agent = &actual_agent;
                Box::pin(async move {
                    apply_desired_state_plan(
                        txn,
                        plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await?;
                    let (doc, _) = gents_documents::read_desired_state_record_in_txn(
                        txn,
                        gents_store::collection::Collection::Tools,
                        node_did,
                        "atomic",
                    )
                    .await?
                    .expect("atomic Tools physical ID");
                    txn.add_actor_relationship("Tools", &doc, "reader", actual_agent)
                        .await?;
                    if !commit {
                        anyhow::bail!("modeled abort");
                    }
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await;
        assert_eq!(
            result.is_ok(),
            commit,
            "modeled transaction outcome: {result:?}"
        );
        let reads = |access: &gents_store::config_client::ConfigAccess| {
            let access = access.clone();
            let query = query("atomic");
            async move {
                let rows = access.execute(&query).await?;
                Ok::<_, anyhow::Error>(!rows["data"]["Tools"].as_array().unwrap().is_empty())
            }
        };
        observation.check(
            gents_lean_vocab::families::household_configuration_atomic::AtomicReads {
                owner_read: reads(&user_access).await?,
                agent_read: reads(&agent_access).await?,
                sibling_read: reads(&sibling_access).await?,
            },
        );
    }
    node.shutdown().await?;
    Ok(())
}

#[nuclei::test]
async fn modeled_self_config_grants_use_authenticated_native_relations() -> anyhow::Result<()> {
    let mut replay_lookup = true;
    for trace in gents_lean_vocab::families::household_self_config_trace::cases() {
        replay_self_config_trace(&trace, replay_lookup).await?;
        replay_lookup = false;
    }
    Ok(())
}

async fn replay_self_config_trace(
    trace: &gents_lean_vocab::family::Case<
        gents_lean_vocab::families::household_self_config_trace::PolicyTraceInput,
        Vec<Option<bool>>,
    >,
    replay_lookup: bool,
) -> anyhow::Result<()> {
    use anyhow::Context;
    use gents_store::config_client::AgentSelfConfigPermission;
    use gents_store::identity::NodeIdentity;

    let db = crate::support::trial_store("modeled-self-config-native").await;
    let node = db.node.clone();
    let runtime = db.node_identity.clone();
    let fixture = crate::support::managed_agent_fixture(&db).await;
    let user = &fixture.user;
    let user_access = fixture.access.clone();
    let agent = &fixture.binding;
    let agent_signer = fixture.agent.clone();
    let sibling = gents_store::identity::provision_agent_identity_authorized(
        &node,
        runtime.as_ref(),
        &Did::new(user.did())?,
    )
    .await?;
    let sibling_signer = gents_store::identity::resolve_agent_identity(runtime.as_ref(), &sibling)?;
    let node_admin =
        gents_store::config_client::ConfigAccess::local_as(node.clone(), Did::new(runtime.did())?);
    for actor in [user.did(), agent_signer.did(), sibling_signer.did()] {
        for permission in [
            gents_store::config_client::NodePermission::DocumentRead,
            gents_store::config_client::NodePermission::DocumentUpdate,
            gents_store::config_client::NodePermission::CollectionGet,
            gents_store::config_client::NodePermission::DacRelationAdd,
            gents_store::config_client::NodePermission::DacRelationDelete,
        ] {
            node_admin
                .grant_node_permission(&Did::new(actor)?, permission)
                .await?;
        }
    }
    let agent_access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        Did::new(agent_signer.did())?,
        agent_signer.as_ref(),
    )?;
    let sibling_access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        Did::new(sibling_signer.did())?,
        sibling_signer.as_ref(),
    )?;
    let (agent_doc, agent_value) = user_access
        .transact_readonly("test.self_config.agent", |txn| {
            let runtime = &runtime;
            Box::pin(async move {
                gents_documents::read_desired_state_record_in_txn(
                    txn,
                    gents_store::collection::Collection::Agent,
                    runtime.did(),
                    &agent.agent_did,
                )
                .await?
                .context("modeled Agent is unavailable")
            })
        })
        .await?;
    let access_for = |did: &str| -> anyhow::Result<gents_store::config_client::ConfigAccess> {
        if did == user.did() {
            Ok(user_access.clone())
        } else if did == agent_signer.did() {
            Ok(agent_access.clone())
        } else if did == sibling_signer.did() {
            Ok(sibling_access.clone())
        } else {
            anyhow::bail!("unknown native household actor {did}")
        }
    };
    let actor = |modeled: &str| -> anyhow::Result<Did> {
        let role = trace
            .input
            .roles
            .iter()
            .find(|role| role.actor == modeled)
            .map(|role| role.role.as_str());
        let did = match role {
            Some("user") => user.did(),
            Some("agent") => &agent.agent_did,
            Some("sibling") => &sibling.agent_did,
            _ => anyhow::bail!("unknown modeled actor {modeled}"),
        };
        Ok(Did::new(did)?)
    };
    if replay_lookup {
        for observation in gents_lean_vocab::families::household_self_config_lookup::cases() {
            let attempt = &observation.input;
            let (caller, requested): (&str, &str) =
                match (attempt.present, attempt.visible, attempt.native_allows) {
                    (false, false, _) => (user.did(), &sibling.agent_did),
                    (true, false, _) => (&sibling.agent_did, &agent.agent_did),
                    (true, true, false) => (&agent.agent_did, &agent.agent_did),
                    (true, true, true) => (user.did(), &agent.agent_did),
                    _ => anyhow::bail!("unrepresentable modeled lookup case {}", attempt.name),
                };
            let access = access_for(caller)?;
            let outcome = match access
                .set_agent_self_config_permission(
                    runtime.did(),
                    requested,
                    AgentSelfConfigPermission::Grant,
                )
                .await
            {
                Ok(()) => "applied",
                Err(
                    gents_store::config_client::AgentSelfConfigPermissionError::AgentUnavailable,
                ) => "unavailable",
                Err(gents_store::config_client::AgentSelfConfigPermissionError::Access(
                    gents_store::config_client::ConfigClientError::DocumentRelationshipStatus {
                        status,
                        ..
                    },
                )) if status.is_client_error() => "denied",
                Err(gents_store::config_client::AgentSelfConfigPermissionError::Access(error))
                    if error.is_permission_denied() =>
                {
                    "denied"
                }
                Err(error) => return Err(error.into()),
            };
            if outcome == "applied" {
                access
                    .set_agent_self_config_permission(
                        runtime.did(),
                        requested,
                        AgentSelfConfigPermission::Revoke,
                    )
                    .await?;
            }
            observation.check(outcome.to_owned());
        }
    }
    let mut outcomes = Vec::new();
    for action in &trace.input.steps {
        let modeled = action.actor.as_deref().unwrap_or_default();
        let outcome = match action.action.as_str() {
            "grant_as" | "revoke_as" => {
                let access = access_for(actor(modeled)?.as_str())?;
                let permission = if action.action == "grant_as" {
                    AgentSelfConfigPermission::Grant
                } else {
                    AgentSelfConfigPermission::Revoke
                };
                let result = access
                    .set_agent_self_config_permission(runtime.did(), &agent.agent_did, permission)
                    .await;
                result.is_ok()
            }
            "check" => {
                let allowed = node
                    .document_acp()
                    .check_doc_access(
                        &Identity::Authenticated(actor(modeled)?),
                        DocumentPermission::Update,
                        gents_protocol::schemas::HomePolicyIds::node_store()
                            .id(gents_protocol::schemas::BuiltInPolicy::Household),
                        "agents",
                        &agent_doc,
                    )
                    .await?;
                let access = access_for(actor(modeled)?.as_str())?;
                let response = if actor(modeled)?.as_str() == user.did() {
                    let mut updated = agent_value.clone();
                    updated["description"] = serde_json::json!("configured");
                    let plan = gents_documents::DesiredStateApplyPlan::new(vec![
                        gents_documents::DesiredStateApplyDocument {
                            collection: gents_store::collection::Collection::Agent,
                            add: agent_value.clone(),
                            update: updated,
                        },
                    ])?;
                    access
                        .transact_write("test.self_config.update", |txn| {
                            let plan = &plan;
                            Box::pin(async move {
                                gents_documents::apply_desired_state_plan(
                                    txn,
                                    plan,
                                    &gents_inference::resolved::ProviderProfilePolicy,
                                )
                                .await
                            })
                        })
                        .await
                        .map(|_| true)
                } else {
                    access.write("test.self_config.update", &format!(
                        "mutation {{ update_Agent(docID: \"{}\", input: {{description: \"configured\"}}) {{ _docID }} }}",
                        gents_protocol::graphql::escape_graphql_string(&agent_doc),
                    )).await.map(|value| {
                        value.pointer("/data/update_Agent").is_some_and(|rows| {
                            rows.as_array().is_some_and(|rows| !rows.is_empty()) || rows.is_object()
                        })
                    }).map_err(anyhow::Error::from)
                };
                let changed = response.as_ref().is_ok_and(|changed| *changed);
                assert_eq!(
                    changed, allowed,
                    "native update decision {action:?}: {response:?}"
                );
                allowed
            }
            _ => anyhow::bail!("unexpected self-config action {action:?}"),
        };
        outcomes.push(Some(outcome));
    }
    trace.check(outcomes);
    node.shutdown().await.expect("node shutdown");
    Ok(())
}
