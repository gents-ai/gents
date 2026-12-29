use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;
use gents_store::identity::NodeIdentity;
use gents_store::node_scope::ContextCalls as _;
use std::sync::Arc;

#[nuclei::test]
async fn modeled_task_receipt_shares_native_session_permissions() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let root = gents_store::identity::KeyIdentity::load_or_create(
        directory.path().join("node.key"),
        None,
    )?;
    let agent_binding = gents_store::identity::provision_agent_identity(&root)?;
    let sibling_binding = gents_store::identity::provision_agent_identity(&root)?;
    let agent = gents_store::identity::resolve_agent_identity(&root, &agent_binding)?;
    let sibling = gents_store::identity::resolve_agent_identity(&root, &sibling_binding)?;
    let supervisor_binding = gents_store::identity::provision_agent_identity(&root)?;
    let supervisor_identity =
        gents_store::identity::resolve_agent_identity(&root, &supervisor_binding)?;
    let node = Arc::new(
        defra_node::Node::builder()
            .with_node_identity_did(root.did())
            .build()
            .await?,
    );
    let owner_did = escape_graphql_string(root.did());
    let user = ConfigAccess::local_as(node.clone(), identity::Did::new(root.did())?);
    let worker = ConfigAccess::local_managed_agent(
        node.clone(),
        identity::Did::new(agent.did())?,
        agent.as_ref(),
    )?;
    let other = ConfigAccess::local_managed_agent(
        node.clone(),
        identity::Did::new(sibling.did())?,
        sibling.as_ref(),
    )?;
    let ctx = defra_core::RequestContext::default().with_identity(Some(root.did().to_owned()));
    let policy = node
        .add_dac_policy_with_counter_as(&ctx, gents_protocol::schemas::AGENT_OWNERSHIP_POLICY, 0)
        .await?;
    assert_eq!(
        policy,
        gents_protocol::schemas::HomePolicyIds::node_store()
            .id(gents_protocol::schemas::BuiltInPolicy::Household)
    );
    for schema in [
        gents_protocol::schemas::NODE,
        gents_protocol::schemas::AGENT,
        gents_protocol::schemas::AGENT_SESSION,
    ] {
        user.add_collection(&gents_protocol::schemas::HomePolicyIds::node_store().render(schema))
            .await?;
    }
    for schema in [
        gents_protocol::schemas::TRIGGER_FIRE,
        gents_protocol::schemas::FIRE_OUTCOME,
    ] {
        user.add_collection(&gents_protocol::schemas::HomePolicyIds::node_store().render(schema))
            .await?;
    }
    let node_row = user
        .write(
            "test.receipt.node",
            &format!(
                "mutation {{create_Node(input:{{node_did:\"{}\"}}){{_docID}}}}",
                escape_graphql_string(root.did())
            ),
        )
        .await?;
    let node_doc = gents_store::graphql::created_doc_id(&node_row, "Node")?;
    let agent_row = user.write("test.receipt.agent", &format!("mutation {{create_Agent(input:{{node_did:\"{}\",agent_did:\"{}\",creation_nonce:\"{}\"}}){{_docID}}}}", escape_graphql_string(root.did()), escape_graphql_string(agent.did()), escape_graphql_string(&agent_binding.creation_nonce))).await?;
    let agent_doc = gents_store::graphql::created_doc_id(&agent_row, "Agent")?;
    user.add_resource_relationship("Agent", &agent_doc, "parent", "nodes", &node_doc)
        .await?;
    user.add_actor_relationship(
        "Agent",
        &agent_doc,
        "executor",
        &identity::Did::new(agent.did())?,
    )
    .await?;
    let session_row = user.write("test.receipt.session", &gents_store::test_support::filed_rows_as(&user, &format!("mutation {{create_AgentSession(input:{{node_did:\"{}\",session_id:\"session\",agent_did:\"{}\"}}){{_docID}}}}", escape_graphql_string(root.did()), escape_graphql_string(agent.did()))).await).await?;
    let session_doc = gents_store::graphql::created_doc_id(&session_row, "AgentSession")?;
    user.add_resource_relationship("AgentSession", &session_doc, "parent", "agents", &agent_doc)
        .await?;
    user.add_actor_relationship(
        "AgentSession",
        &session_doc,
        "working_agent",
        &identity::Did::new(agent.did())?,
    )
    .await?;
    let mut receipts = std::collections::BTreeMap::new();
    for (key, access) in [("manual", &user), ("triggered", &worker)] {
        let doc = access.transact_write("test.receipt.publish", |txn| {
            let session_doc = &session_doc;
            let agent = &agent;
            let owner_did = &owner_did;
            Box::pin(async move {
                let response = txn.execute( &gents_store::test_support::filed_rows_in_txn(txn, &format!("mutation {{create_TriggerFire(input:{{fire_key:\"{}\",owner_did:\"{owner_did}\",session_id:\"session\"}}){{_docID}}}}", escape_graphql_string(key))).await).await?;
                let doc = gents_store::graphql::created_doc_id(&response, "TriggerFire")?;
                txn.add_resource_relationship("TriggerFire", &doc, "parent", "sessions", session_doc).await?;
                txn.add_actor_relationship("TriggerFire", &doc, "working_agent", &identity::Did::new(agent.did())?).await?;
                Ok::<_, anyhow::Error>(doc)
            })
        }).await?;
        receipts.insert(key, doc);
    }
    let outcome_doc = worker.transact_write("test.outcome.publish", |txn| {
        let session_doc = &session_doc;
        let agent = &agent;
        let owner_did = &owner_did;
        Box::pin(async move {
            let response = txn.execute( &gents_store::test_support::filed_rows_in_txn(txn, &format!("mutation {{create_FireOutcome(input:{{handoff_id:\"outcome\",owner_did:\"{owner_did}\",session_id:\"session\"}}){{_docID}}}}")).await).await?;
            let doc = gents_store::graphql::created_doc_id(&response, "FireOutcome")?;
            txn.add_resource_relationship("FireOutcome", &doc, "parent", "sessions", session_doc).await?;
            txn.add_actor_relationship("FireOutcome", &doc, "working_agent", &identity::Did::new(agent.did())?).await?;
            Ok::<_, anyhow::Error>(doc)
        })
    }).await?;
    assert!(other
        .execute(&format!(
            "{{FireOutcome(filter:{{_docID:{{_eq:\"{}\"}}}}){{_docID}}}}",
            escape_graphql_string(&outcome_doc)
        ))
        .await?["data"]["FireOutcome"]
        .as_array()
        .unwrap()
        .is_empty());
    // Lean `Identity.Automation.publishOutcome`: the worker publishes an
    // outcome whose Task declares the supervisor as its outcome reader. The
    // checks cover every actor's read and the declared reader's update.
    let supervisor = ConfigAccess::local_managed_agent(
        node.clone(),
        identity::Did::new(supervisor_identity.did())?,
        supervisor_identity.as_ref(),
    )?;
    let requested_doc = worker.transact_write("test.outcome.requested", |txn| {
        let session_doc = &session_doc;
        let agent = &agent;
        let owner_did = &owner_did;
        let reader = supervisor_identity.did();
        Box::pin(async move {
            let response = txn.execute( &gents_store::test_support::filed_rows_in_txn(txn, &format!("mutation {{create_FireOutcome(input:{{handoff_id:\"requested\",owner_did:\"{owner_did}\",session_id:\"session\"}}){{_docID}}}}")).await).await?;
            let doc = gents_store::graphql::created_doc_id(&response, "FireOutcome")?;
            crate::triggers::engine::durable::stage_session_child_relationships(txn, "FireOutcome", &doc, session_doc, agent.did()).await?;
            crate::triggers::engine::durable::stage_outcome_reader(txn, &doc, reader).await?;
            Ok::<_, anyhow::Error>(doc)
        })
    }).await?;
    for case in gents_lean_vocab::families::household_outcome_reader_access::cases() {
        let (access, did) = match case.input.actor.as_str() {
            "user" => (&user, root.did()),
            "agent" => (&worker, agent.did()),
            "supervisor" => (&supervisor, supervisor_identity.did()),
            "sibling" => (&other, sibling.did()),
            actor => panic!("unmodeled outcome actor {actor}"),
        };
        let (collection, doc) = match (case.input.resource.as_str(), case.input.id.as_str()) {
            ("children", "outcome") => ("FireOutcome", &requested_doc),
            ("children", "other-outcome") => ("FireOutcome", &outcome_doc),
            ("sessions", "session") => ("AgentSession", &session_doc),
            ("agents", "agent-doc") => ("Agent", &agent_doc),
            ("nodes", "node") => ("Node", &node_doc),
            document => panic!("unmodeled outcome document {document:?}"),
        };
        let permission = match case.input.permission.as_str() {
            "read" => defra_node::DocumentPermission::Read,
            "update" => defra_node::DocumentPermission::Update,
            "delete" => defra_node::DocumentPermission::Delete,
            permission => panic!("unmodeled outcome permission {permission}"),
        };
        let allowed = node
            .document_acp()
            .check_doc_access(
                &defra_node::AcpIdentity::Authenticated(did.parse()?),
                permission,
                gents_protocol::schemas::HomePolicyIds::node_store()
                    .id(gents_protocol::schemas::BuiltInPolicy::Household),
                &case.input.resource,
                doc,
            )
            .await?;
        if case.input.permission == "read" {
            let visible = !access
                .execute(&format!(
                    "{{{collection}(filter:{{_docID:{{_eq:\"{}\"}}}}){{_docID}}}}",
                    escape_graphql_string(doc)
                ))
                .await?["data"][collection]
                .as_array()
                .unwrap()
                .is_empty();
            assert_eq!(visible, allowed, "{:?}", case.input);
        }
        case.check(allowed);
    }
    let mut shared = false;
    for observation in gents_lean_vocab::families::household_task_receipt_session::cases() {
        if observation.input.producer_reader && !shared {
            user.add_actor_relationship(
                "Agent",
                &agent_doc,
                "reader",
                &identity::Did::new(sibling.did())?,
            )
            .await?;
            shared = true;
        }
        let doc = &receipts[if observation.input.creator_role == "user" {
            "manual"
        } else {
            "triggered"
        }];
        let access = match observation.input.role.as_str() {
            "user" => &user,
            "agent" => &worker,
            _ => &other,
        };
        let allowed = match observation.input.permission.as_str() {
            "read" => !access.execute(&format!("{{TriggerFire(filter:{{_docID:{{_eq:\"{}\"}}}}){{_docID}}}}", escape_graphql_string(doc))).await?["data"]["TriggerFire"].as_array().unwrap().is_empty(),
            "update" => match access.write("test.receipt.update", &format!("mutation {{update_TriggerFire(docID:\"{}\",input:{{goal_assignment_applied:true}}){{_docID}}}}", escape_graphql_string(doc))).await {
                Ok(response) => !response["data"]["update_TriggerFire"].as_array().unwrap().is_empty(),
                Err(error) if error.is_graphql_rejection() => false,
                Err(error) => return Err(error.into()),
            },
            _ => unreachable!(),
        };
        observation.check(allowed);
    }
    assert_eq!(
        other
            .execute(&format!(
                "{{FireOutcome(filter:{{_docID:{{_eq:\"{}\"}}}}){{_docID}}}}",
                escape_graphql_string(&outcome_doc)
            ))
            .await?["data"]["FireOutcome"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    node.shutdown().await?;
    Ok(())
}

#[nuclei::test]
async fn recover_outcomes_paginates_keyset_and_skips_published_and_non_terminal(
) -> anyhow::Result<()> {
    let signed_home = gents_documents::test_support::SignedHome::start(
        "recover-outcomes-keyset",
        crate::lifecycle_hooks::composition(),
    )
    .await;
    let agent_binding = gents_inference::test_support::default_agent(&signed_home).await;
    let (store, _user, user_access) = signed_home.into_parts();
    let node = store.node.clone();
    let owner = store.node_identity.did().to_owned();
    let owner_did = identity::Did::new(&owner)?;
    let agent_identity = gents_store::identity::resolve_agent_identity(
        store.node_identity.as_ref(),
        &agent_binding,
    )?;
    let agent_access = ConfigAccess::local_managed_agent(
        node.clone(),
        identity::Did::new(&agent_binding.agent_did)?,
        agent_identity.as_ref(),
    )?;

    let mut fires = Vec::new();
    let mut outcomes = Vec::new();
    let mut requests = Vec::new();
    let mut sessions = Vec::new();
    for i in 0..68usize {
        let id = gents_protocol::trigger_delivery::FireIdentity::schedule(
            &owner,
            "trig-recover",
            &format!("occ-{i:03}"),
        );
        let ts = format!("2026-10-01T00:{:02}:{:02}Z", i / 60, i % 60);
        fires.push(serde_json::json!({
            "fire_key": id.fire_key(),
            "owner_did": owner,
            "trigger_id": id.trigger_id,
            "source_collection": id.source_collection,
            "source_doc_id": id.source_doc_id,
            "task_id": "task-1",
            "request_id": id.request_id(),
            "session_id": id.session_id(),
            "goal_assignment_applied": false,
            "emit_outcome": true,
            "queued_serial": false,
            "source_handoff_id": format!("src-{i:03}"),
            "created_at": ts,
        }));
        if i < 65 {
            outcomes.push(serde_json::json!({
                "handoff_id": id.outcome_id(),
                "fire_key": id.fire_key(),
                "owner_did": owner,
                "trigger_id": id.trigger_id,
                "source_collection": id.source_collection,
                "source_doc_id": id.source_doc_id,
                "request_id": id.request_id(),
                "session_id": id.session_id(),
                "terminal_state": "completed",
                "reason": "already published",
                "source_handoff_id": format!("src-{i:03}"),
                "created_at": ts,
            }));
        } else {
            sessions.push(serde_json::json!({
                "session_id": id.session_id(),
                "node_did": owner,
                "agent_did": agent_binding.agent_did,
                "created_at": ts,
            }));
            let state = if i == 65 { "processing" } else { "completed" };
            requests.push(serde_json::json!({
                "request_id": id.request_id(),
                "session_id": id.session_id(),
                "node_did": owner,
                "agent_did": agent_binding.agent_did,
                "execution_origin": "scheduled",
                "lifecycle_state": state,
                "created_at": ts,
            }));
        }
    }
    let fires_lit =
        gents_protocol::graphql::graphql_input_literal(&serde_json::Value::Array(fires))?;
    let outcomes_lit =
        gents_protocol::graphql::graphql_input_literal(&serde_json::Value::Array(outcomes))?;
    let sessions_lit =
        gents_protocol::graphql::graphql_input_literal(&serde_json::Value::Array(sessions))?;
    let requests_lit =
        gents_protocol::graphql::graphql_input_literal(&serde_json::Value::Array(requests))?;
    agent_access
        .write(
            "test.seed_recover_sessions",
            &gents_store::test_support::filed_rows_as(
                &agent_access,
                &format!("mutation {{ create_AgentSession(input: {sessions_lit}) {{ _docID }} }}"),
            )
            .await,
        )
        .await?;
    agent_access
        .write(
            "test.seed_recover_fires",
            &gents_store::test_support::filed_rows_as(
                &agent_access,
                &format!("mutation {{ create_TriggerFire(input: {fires_lit}) {{ _docID }} }}"),
            )
            .await,
        )
        .await?;
    agent_access
        .write(
            "test.seed_recover_outcomes",
            &gents_store::test_support::filed_rows_as(
                &agent_access,
                &format!("mutation {{ create_FireOutcome(input: {outcomes_lit}) {{ _docID }} }}"),
            )
            .await,
        )
        .await?;
    agent_access
        .write(
            "test.seed_recover_requests",
            &gents_store::test_support::filed_rows_as(
                &agent_access,
                &format!("mutation {{ create_AgentRequest(input: {requests_lit}) {{ _docID }} }}"),
            )
            .await,
        )
        .await?;

    let unpublished =
        gents_protocol::trigger_delivery::FireIdentity::schedule(&owner, "trig-recover", "occ-066");
    for (kind, row) in [
        (
            ("TriggerFire", gents_protocol::schemas::TRIGGER_FIRE),
            serde_json::json!({
                "fire_key": "undecodable", "owner_did": owner, "emit_outcome": true,
                "request_id": unpublished.request_id(), "session_id": unpublished.session_id(),
                "created_at": "2026-10-01T00:00:00Z",
            }),
        ),
        (
            ("AgentRequest", gents_protocol::schemas::AGENT_REQUEST),
            serde_json::json!({
                "request_id": unpublished.request_id(), "session_id": unpublished.session_id(),
                "retry_key": "foreign", "purpose": "normal", "node_did": owner,
                "agent_did": agent_binding.agent_did, "content": "foreign",
                "lifecycle_state": "processing", "created_at": "2026-10-01T00:00:00Z",
            }),
        ),
    ] {
        gents_session::test_support::file_row(
            &user_access,
            &owner,
            "foreign-session",
            &agent_binding.agent_did,
            kind,
            row,
        )
        .await;
    }

    let recovered = super::recovery::recover_outcomes_with_access(
        &agent_access,
        &owner,
        &agent_binding.agent_did,
    )
    .await?;
    assert_eq!(
        recovered, 2,
        "must publish only the 2 terminal unpublished fires across keyset pages"
    );

    let all_outcomes = agent_access
        .execute("{ FireOutcome { handoff_id terminal_state } }")
        .await?;
    let rows = all_outcomes["data"]["FireOutcome"].as_array().unwrap();
    assert_eq!(
        rows.len(),
        67,
        "65 pre-existing + 2 recovered = 67 outcomes"
    );

    let second = super::recovery::recover_outcomes_with_access(
        &agent_access,
        &owner,
        &agent_binding.agent_did,
    )
    .await?;
    assert_eq!(second, 0, "idempotent second pass writes zero outcomes");

    gents_session::test_support::file_row(
        &agent_access,
        &owner,
        unpublished.session_id().as_str(),
        &agent_binding.agent_did,
        ("TriggerFire", gents_protocol::schemas::TRIGGER_FIRE),
        serde_json::json!({
            "fire_key": "undecodable", "owner_did": "did:key:elsewhere", "emit_outcome": true,
            "request_id": unpublished.request_id(), "session_id": unpublished.session_id(),
            "goal_id": "goal", "created_at": "2026-10-01T00:00:00Z",
        }),
    )
    .await;
    agent_access
        .transact_write("test.outcomes_of_one_owner", |txn| {
            let (owner, fire) = (&owner, &unpublished);
            Box::pin(async move {
                let (session, now) = (fire.session_id(), "2026-10-01T00:00:00Z");
                super::publish_request_outcome(
                    txn,
                    owner,
                    &session,
                    &fire.request_id(),
                    gents_protocol::request_lifecycle::RequestLifecycleState::Completed,
                    "completed",
                    now,
                )
                .await?;
                super::publish_goal_outcomes(txn, owner, &session, "goal", "completed", now).await
            })
        })
        .await?;

    let _ = owner_did;
    node.shutdown().await?;
    Ok(())
}
