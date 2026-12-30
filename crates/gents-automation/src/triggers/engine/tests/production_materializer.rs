use super::*;

/// A materializer whose snapshot runs `trigger_ids` as event triggers of the
/// signed fixture Agent, with that Agent's managed access for its own rows.
async fn signed_trigger_materializer(
    name: &str,
    trigger_ids: &[&str],
) -> (
    gents_store::test_support::TestStore,
    Arc<ResolvedAgent>,
    gents_store::config_client::ConfigAccess,
    ProductionMaterializer,
    Arc<ActiveRuntimeSnapshot>,
) {
    let (db, _user, _client_access, agent) = signed_materializer_agent(name).await;
    let mut task = resolved_task("work");
    task.agent_did = agent.agent_did.clone();
    let triggers = trigger_ids
        .iter()
        .map(|id| {
            (
                (*id).to_owned(),
                resolved_event_trigger_with_concurrency(
                    id,
                    task.clone(),
                    ConcurrencyMode::Parallel,
                ),
            )
        })
        .collect();
    let snapshot = Arc::new(
        ResolvedRuntimeSnapshot::from_parts_with_admission_configs(
            agent.agent_did.clone(),
            vec![with_default_tools(agent.clone())],
            RapidHashMap::new(),
            RapidHashMap::new(),
            RapidHashMap::new(),
        )
        .with_automation(gents_documents::automation::ResolvedAutomation {
            event_triggers: triggers,
            ..Default::default()
        })
        .with_node(agent.node.clone())
        .with_local_did(agent.node_did().to_owned())
        .activate(1, RapidHashMap::new()),
    );
    let (_tx, rx) = watch::channel(snapshot.clone());
    let materializer = ProductionMaterializer::new(db.node.clone(), rx);
    let access = gents_store::config_client::ConfigAccess::local_managed_agent(
        db.node.clone(),
        agent.agent_did.parse().unwrap(),
        agent.agent_identity.as_ref(),
    )
    .unwrap();
    (db, agent, access, materializer, snapshot)
}

/// Deletes the session children matching `filter` as the session's
/// administrator, the operator User, and returns how many were removed.
async fn admin_delete(
    client: &gents_store::config_client::ConfigAccess,
    collection: &str,
    filter: String,
) -> usize {
    client
        .transact_write("test.admin_delete", |txn| {
            let filter = filter.clone();
            Box::pin(async move {
                let rows = txn
                    .execute(&format!(
                        "{{ {collection}(filter: {{{filter}}}) {{ _docID }} }}"
                    ))
                    .await?;
                let docs: Vec<String> = rows["data"][collection]
                    .as_array()
                    .ok_or_else(|| anyhow::anyhow!("{collection} rows"))?
                    .iter()
                    .filter_map(|row| row["_docID"].as_str().map(str::to_owned))
                    .collect();
                for doc in &docs {
                    if collection == "AgentSession" {
                        txn.delete_session_for_native_fixture(doc).await?;
                    } else {
                        txn.delete_session_child_for_native_fixture(collection, doc)
                            .await?;
                    }
                }
                Ok::<_, anyhow::Error>(docs.len())
            })
        })
        .await
        .unwrap()
}

/// Creates a TriggerFire as the Agent under its delivered session, as
/// delivery binds a receipt, so the session's administrator can remove it.
async fn create_session_fire(
    access: &gents_store::config_client::ConfigAccess,
    agent_did: &str,
    node_did: &str,
    session_id: &str,
    mutation: String,
) {
    access
        .transact_write("test.session_fire", |txn| {
            let mutation = mutation.clone();
            Box::pin(async move {
                let created = txn
                    .execute(&gents_store::test_support::filed_rows_in_txn(txn, &mutation).await)
                    .await?;
                let doc = gents_store::graphql::created_doc_id(&created, "TriggerFire")?;
                let session =
                    gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
                        txn, node_did, session_id,
                    )
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("fire session is visible to its Agent"))?;
                gents_observe::triggers::engine::durable::stage_session_child_relationships(
                    txn,
                    "TriggerFire",
                    &doc,
                    &session.doc_id,
                    agent_did,
                )
                .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();
}

#[nuclei::test]
async fn task_opening_grants_same_node_interrupt_only_with_verified_fire() {
    let (db, _user, client_access, agent) =
        signed_materializer_agent("task-opening-interrupt").await;
    let node = db.node.clone();
    let snapshot = snapshot_with_agent_and_schedules(agent.clone(), RapidHashMap::new());
    let owner = snapshot.local_did.clone();
    let (_snapshot_tx, snapshot_rx) = watch::channel(snapshot);
    let materializer = ProductionMaterializer::new(node.clone(), snapshot_rx);
    let identity = gents_protocol::trigger_delivery::FireIdentity {
        owner_did: owner.clone(),
        trigger_id: "authority-trigger".into(),
        source_collection: "Schedule".into(),
        source_doc_id: "authority-occurrence".into(),
    };
    let prepared = gents_observe::triggers::engine::durable::PreparedFire {
        receipt: gents_protocol::trigger_delivery::TriggerFire {
            fire_key: identity.fire_key(),
            request_id: identity.request_id(),
            session_id: identity.session_id(),
            identity,
            task_id: "authority-task".into(),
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
            created_at: "2030-01-01T00:00:00Z".into(),
        },
        target_existing: false,
        create_session: false,
        max_fires_per_hour: gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
        replace_prior: false,
        event_source_generation: None,
    };
    let mut task = resolved_task("work");
    task.task_id = prepared.receipt.task_id.clone();
    task.agent_did = agent.agent_did.clone();
    materializer
        .materialize(FireMaterialization {
            task: &task,
            trigger_id: Some("authority-trigger"),
            trigger_kind: TriggerKind::Schedule,
            trigger_doc_id: Some("authority-trigger-document"),
            source_doc_id: None,
            correlation: None,
            trigger_context: None,
            rendered_prompt: "work",
            rendered_goal_objective: None,
            durable_fire_key: &prepared.receipt.fire_key,
            delivery: Some(&prepared),
            prepared_ids: None,
        })
        .await
        .unwrap();
    let access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        agent.agent_did.parse().unwrap(),
        agent.agent_identity.as_ref(),
    )
    .unwrap();
    let rows = access
        .execute(&format!(
            "{{AgentRequest {{{}}}}}",
            gents_protocol::request_admission::SIGNED_REQUEST_FIELDS
        ))
        .await
        .unwrap();
    let row: gents_protocol::row::AgentRequestRow =
        serde_json::from_value(rows["data"]["AgentRequest"][0].clone()).unwrap();
    let request = gents_protocol::row::AgentRequest::try_from(row).unwrap();
    let scope = gents_protocol::session::SessionScope::of_request(&request);
    // Delivery opens the Task session with its verified provenance in the
    // same transaction as the request; replaying the opening creates nothing.
    assert!(
        gents_session::session::origin::task_triggered_opening(&access, &scope)
            .await
            .unwrap()
    );
    let session_request = request.clone();
    let reopened = access
        .transact_write("test.task_session", move |txn| {
            let request = session_request.clone();
            Box::pin(async move {
                let provenance =
                    gents_session::request::lifecycle::materialize::created_session_provenance(
                        &request,
                    );
                gents_session::session::ensure_session_in_txn(
                    txn,
                    gents_session::session::NewAgentSession {
                        session_id: &request.session_id,
                        node_did: &request.node_did,
                        agent_did: &request.agent_did,
                        requester_did: request.requester_did.as_deref(),
                        title: None,
                        provenance,
                        created_at: &request.created_at,
                    },
                )
                .await
            })
        })
        .await
        .unwrap();
    assert!(!reopened, "the delivered Task session already exists");
    // Its receipt names no starter, so no session lists it as started, and it
    // is reviewed on its own.
    let session = gents_session::session::origin::load_session(
        &access,
        &scope.node_did,
        &scope.session_id,
        scope.requester_did.as_deref(),
    )
    .await
    .unwrap()
    .unwrap();
    let receipt = session.provenance.unwrap().creation_receipt.unwrap();
    assert_eq!(
        receipt.cause,
        gents_protocol::session::SessionCreationCause::TaskTrigger
    );
    assert!(receipt.starter.is_none());
    assert!(gents_session::session::origin::started_by(&access, &scope)
        .await
        .unwrap()
        .is_none());
    let review = gents_observe::session_review::load_session_review(
        &access,
        &scope.node_did,
        &scope.session_id,
    )
    .await
    .unwrap();
    assert_eq!(review.session_id, scope.session_id);
    assert!(review.working, "its request has not run yet");
    assert!(
        gents_session::session::origin::task_triggered_opening(&access, &scope)
            .await
            .unwrap()
    );
    let caller = gents_protocol::session::SessionScope {
        session_id: "caller".into(),
        ..scope.clone()
    };
    // A same-node Agent's session interrupts the Task-opened session.
    assert!(gents_session::session::message::interrupt_refusal(
        &node,
        &agent.agent_did,
        &caller,
        &scope
    )
    .await
    .unwrap()
    .is_none());
    let mut caller_request = request.clone();
    caller_request.session_id = caller.session_id.clone();
    let tools = gents_documents::AgentToolConfig {
        enabled: true,
        targets: vec![gents_documents::AgentTargetDocument {
            target_id: "worker".into(),
            node_did: owner.clone(),
            target_node_did: owner.clone(),
            agent_did: request.agent_did.clone(),
            name: "worker".into(),
            description: None,
            tags: Vec::new(),
        }],
    };
    let listed = gents_session::session::message::agent_session_list(
        &node,
        &caller_request,
        &tools,
        &gents_session::session::message::AgentSessionListArgs::default(),
    )
    .await
    .unwrap();
    let entry = listed["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["session_id"] == scope.session_id)
        .unwrap();
    assert_eq!(entry["can_interrupt"], true);
    let wrong_requester = gents_protocol::session::SessionScope {
        requester_did: Some("did:wrong:requester".into()),
        ..scope.clone()
    };
    assert!(
        !gents_session::session::origin::task_triggered_opening(&access, &wrong_requester)
            .await
            .unwrap()
    );
    let foreign = gents_protocol::session::SessionScope {
        node_did: "did:other".into(),
        ..caller
    };
    assert!(gents_session::session::message::interrupt_refusal(
        &node,
        &agent.agent_did,
        &foreign,
        &scope
    )
    .await
    .unwrap()
    .is_some());
    create_session_fire(&access, &agent.agent_did, &owner, &scope.session_id, format!(
        r#"mutation {{create_TriggerFire(input: {{fire_key: "duplicate-fire", owner_did: "{}", request_id: "{}", session_id: "{}", trigger_id: "authority-trigger", task_id: "authority-task"}}) {{_docID}}}}"#,
        escape_graphql_string(&owner), escape_graphql_string(&request.request_id), escape_graphql_string(&scope.session_id)
    )).await;
    assert!(
        !gents_session::session::origin::task_triggered_opening(&access, &scope)
            .await
            .unwrap()
    );
    let listed = gents_session::session::message::agent_session_list(
        &node,
        &caller_request,
        &tools,
        &gents_session::session::message::AgentSessionListArgs::default(),
    )
    .await
    .unwrap();
    let entry = listed["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["session_id"] == scope.session_id)
        .unwrap();
    assert_eq!(entry["can_interrupt"], false);

    // Receipts under a session are removed by its administrator, the User.
    assert_eq!(
        admin_delete(
            &client_access,
            "TriggerFire",
            format!(
                r#"owner_did: {{_eq: "{}"}}, request_id: {{_eq: "{}"}}"#,
                escape_graphql_string(&owner),
                escape_graphql_string(&request.request_id)
            )
        )
        .await,
        2
    );
    create_session_fire(&access, &agent.agent_did, &owner, &scope.session_id, format!(
        r#"mutation {{create_TriggerFire(input: {{fire_key: "wrong-trigger-fire", owner_did: "{}", request_id: "{}", session_id: "{}", trigger_id: "other-trigger", task_id: "authority-task"}}) {{_docID}}}}"#,
        escape_graphql_string(&owner), escape_graphql_string(&request.request_id), escape_graphql_string(&scope.session_id)
    )).await;
    assert!(
        !gents_session::session::origin::task_triggered_opening(&access, &scope)
            .await
            .unwrap()
    );
    assert_eq!(
        admin_delete(
            &client_access,
            "TriggerFire",
            r#"fire_key: {_eq: "wrong-trigger-fire"}"#.to_owned()
        )
        .await,
        1
    );
    create_session_fire(&access, &agent.agent_did, &owner, &scope.session_id, format!(
        r#"mutation {{create_TriggerFire(input: {{fire_key: "{}", owner_did: "{}", request_id: "{}", session_id: "{}", trigger_id: "authority-trigger", task_id: "different-task", source_collection: "Schedule", source_doc_id: "authority-occurrence"}}) {{_docID}}}}"#,
        escape_graphql_string(&prepared.receipt.fire_key), escape_graphql_string(&owner), escape_graphql_string(&request.request_id), escape_graphql_string(&scope.session_id)
    )).await;
    assert!(
        !gents_session::session::origin::task_triggered_opening(&access, &scope)
            .await
            .unwrap()
    );
    assert_eq!(
        admin_delete(
            &client_access,
            "AgentSession",
            format!(
                r#"node_did: {{_eq: "{}"}}, session_id: {{_eq: "{}"}}"#,
                escape_graphql_string(&owner),
                escape_graphql_string(&scope.session_id)
            )
        )
        .await,
        1
    );
    let original_request = request.clone();
    access
        .transact_write("test.wrong_requester_session", move |txn| {
            let request = original_request.clone();
            Box::pin(async move {
                let provenance =
                    gents_session::request::lifecycle::materialize::created_session_provenance(
                        &request,
                    );
                gents_session::session::ensure_session_in_txn(
                    txn,
                    gents_session::session::NewAgentSession {
                        session_id: &request.session_id,
                        node_did: &request.node_did,
                        agent_did: &request.agent_did,
                        requester_did: Some("did:wrong:requester"),
                        title: None,
                        provenance,
                        created_at: &request.created_at,
                    },
                )
                .await
            })
        })
        .await
        .unwrap();
    let wrong_requester_scope = gents_protocol::session::SessionScope {
        requester_did: Some("did:wrong:requester".into()),
        ..scope.clone()
    };
    assert!(!gents_session::session::origin::task_triggered_opening(
        &access,
        &wrong_requester_scope
    )
    .await
    .unwrap());

    let mut forged = rows["data"]["AgentRequest"][0].clone();
    let fields = forged.as_object_mut().unwrap();
    fields.remove("_docID");
    fields.remove("input");
    fields.retain(|_, value| !value.is_null());
    fields.insert(
        "request_id".into(),
        serde_json::json!("forged-authority-request"),
    );
    fields.insert(
        "session_id".into(),
        serde_json::json!("forged-authority-session"),
    );
    fields.insert(
        "admission_signature".into(),
        serde_json::json!("invalid-signature"),
    );
    fields.insert(
        "retry_key".into(),
        serde_json::json!("forged-authority-retry"),
    );
    let input = gents_protocol::graphql::graphql_input_literal(&forged).unwrap();
    access
        .write(
            "test.forged_opening",
            &gents_store::test_support::filed_rows_as(
                &access,
                &format!("mutation {{create_AgentRequest(input: {input}) {{_docID}}}}"),
            )
            .await,
        )
        .await
        .unwrap();
    let forged_rows = access
        .execute(&format!(
        "{{AgentRequest(filter: {{request_id: {{_eq: \"forged-authority-request\"}}}}) {{{}}}}}",
        gents_protocol::request_admission::SIGNED_REQUEST_FIELDS,
    ))
        .await
        .unwrap();
    let forged_row: gents_protocol::row::AgentRequestRow =
        serde_json::from_value(forged_rows["data"]["AgentRequest"][0].clone()).unwrap();
    assert!(
        gents_store::identity::request_receipt::verify_request_receipt_signature(&forged_row)
            .is_err()
    );
    let forged_request = gents_protocol::row::AgentRequest::try_from(forged_row).unwrap();
    let forged_scope = gents_protocol::session::SessionScope::of_request(&forged_request);
    access.write("test.forged_fire", &gents_store::test_support::filed_rows_as(&access, &format!(
        r#"mutation {{create_TriggerFire(input: {{fire_key: "forged-fire", owner_did: "{}", request_id: "forged-authority-request", session_id: "forged-authority-session", trigger_id: "authority-trigger", task_id: "authority-task"}}) {{_docID}}}}"#,
        escape_graphql_string(&owner)
    )).await).await.unwrap();
    let missing_doc = document::DocID::new_v0_from_seed("missing-task-opening").to_string();
    for (test_session, opening, requester) in [
        (
            "forged-authority-session",
            forged_request.doc_id.clone(),
            forged_request.requester_did.clone(),
        ),
        (
            "missing-authority-session",
            missing_doc,
            forged_request.requester_did.clone(),
        ),
        (
            "wrong-requester-session",
            forged_request.doc_id.clone(),
            Some("did:wrong:requester".into()),
        ),
    ] {
        let session = test_session.to_owned();
        let node_did = owner.clone();
        let agent_did = agent.agent_did.clone();
        access
            .transact_write("test.bad_opening_session", move |txn| {
                let session = session.clone();
                let node_did = node_did.clone();
                let agent_did = agent_did.clone();
                let opening = opening.clone();
                let requester = requester.clone();
                Box::pin(async move {
                    let provenance = serde_json::json!({ "opening_request_doc_id": opening });
                    let recorded = gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
                        txn, &node_did, &session,
                    )
                    .await?;
                    if let Some(recorded) = recorded {
                        return txn.execute_with_variables(
                            &format!(
                                "mutation($input: AgentSessionMutationInputArg!) {{ update_AgentSession(docID: \"{}\", input: $input) {{ _docID }} }}",
                                escape_graphql_string(&recorded.doc_id)
                            ),
                            &serde_json::json!({ "input": { "provenance": provenance } }),
                        )
                        .await
                        .map_err(anyhow::Error::from);
                    }
                    let input = gents_store::test_support::filed_input_in_txn(
                        txn,
                        "AgentSession",
                        serde_json::json!({
                            "session_id": session, "node_did": node_did, "agent_did": agent_did,
                            "requester_did": requester, "provenance": provenance,
                            "created_at": "2030-01-01T00:00:00Z",
                        }),
                    )
                    .await;
                    txn.execute_with_variables(
                        "mutation($input: AgentSessionMutationInputArg!) { create_AgentSession(input: $input) { _docID } }",
                        &serde_json::json!({ "input": input }),
                    )
                    .await
                    .map_err(anyhow::Error::from)
                })
            })
            .await
            .unwrap();
        let bad_scope = gents_protocol::session::SessionScope {
            node_did: owner.clone(),
            session_id: test_session.into(),
            requester_did: if test_session == "wrong-requester-session" {
                Some("did:wrong:requester".into())
            } else {
                forged_scope.requester_did.clone()
            },
        };
        assert!(
            !gents_session::session::origin::task_triggered_opening(&access, &bad_scope)
                .await
                .unwrap(),
            "{test_session}"
        );
    }
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn goal_task_materialization_is_atomic_and_idempotent_for_one_durable_fire() {
    let (db, _user, client_access, behavior) =
        signed_materializer_agent("goal-task-atomic-idempotent").await;
    let node_did = behavior.node_did().to_string();
    let agent_did = behavior.agent_did.clone();
    let agent_identity = behavior.agent_identity.clone();
    let node = db.node.clone();
    let access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        agent_did.parse().unwrap(),
        agent_identity.as_ref(),
    )
    .unwrap();
    let snapshot = snapshot_with_agent_and_schedules(behavior, RapidHashMap::new());
    let (_snapshot_tx, snapshot_rx) = watch::channel(snapshot);
    let materializer = ProductionMaterializer::new(node.clone(), snapshot_rx);
    let task = ResolvedTask {
        emit_outcome: false,
        task_id: "task-goal-release".to_string(),
        name: Some("release task".to_string()),
        agent_did: agent_did.clone(),
        prompt_template: "implement release".to_string(),
        goal_objective_template: Some("ship release".to_string()),
        goal_token_budget: Some(4_096),
        goal_max_infrastructure_retries: None,
        output_schema_ref: None,
        hooks: Vec::new(),
        command: None,
    };
    let fire_key = "event:release-trigger:doc:release-42";
    let identity = gents_observe::goal::task_goal_fire_identity(&node_did, &task.task_id, fire_key);

    let invalid = materializer
        .materialize(FireMaterialization {
            task: &task,
            trigger_id: Some("release-trigger"),
            trigger_kind: TriggerKind::Event,
            trigger_doc_id: Some("release-trigger-doc"),
            source_doc_id: Some("release-42"),
            correlation: Some("batch-7"),
            trigger_context: Some(
                r#"{"version":1,"source_fields":{"requester_did":"did:key:z-requester"}}"#,
            ),
            rendered_prompt: "implement release",
            rendered_goal_objective: Some("   "),
            durable_fire_key: fire_key,
            delivery: None,
            prepared_ids: None,
        })
        .await
        .expect_err("an invalid declaration must roll back before publication");
    assert!(invalid.to_string().contains("non-empty"), "{invalid:#}");
    assert!(
        access
            .transact_readonly("test.no_invalid_task_goal", |txn| {
                Box::pin(gents_observe::goal::load_canonical_goal_in_txn(
                    txn,
                    &node_did,
                    &identity.session_id,
                ))
            })
            .await
            .unwrap()
            .is_none(),
        "failed materialization must not leave a Goal"
    );

    let (first, mutation_count) =
        gents_store::config_client::ConfigApplyTxn::assert_every_mutation_rolls_back(
            || async {
                materializer
                    .materialize(FireMaterialization {
                        task: &task,
                        trigger_id: Some("release-trigger"),
                        trigger_kind: TriggerKind::Event,
                        trigger_doc_id: Some("release-trigger-doc"),
                        source_doc_id: Some("release-42"),
                        correlation: Some("batch-7"),
                        trigger_context: Some(
                            r#"{"version":1,"source_fields":{"requester_did":"did:key:z-requester"}}"#,
                        ),
                        rendered_prompt: "implement release",
                        rendered_goal_objective: Some("ship release"),
                        durable_fire_key: fire_key,
                        delivery: None,
                        prepared_ids: None,
                    })
                    .await
            },
            || async {
                access.execute(
                        "{ AgentSession {_docID} Goal {_docID parent_linked assignment_root_request_doc_id} GoalCreationClaim {_docID parent_linked} AgentRequest {_docID input} }",
                    )
                    .await
                    .unwrap()
            },
        )
        .await;
    assert!(
        mutation_count >= 4,
        "Goal, creation claim, signed request, and physical root share one commit"
    );
    let retry = materializer
        .materialize(FireMaterialization {
            task: &task,
            trigger_id: Some("release-trigger"),
            trigger_kind: TriggerKind::Event,
            trigger_doc_id: Some("release-trigger-doc"),
            source_doc_id: Some("release-42"),
            correlation: Some("batch-7"),
            trigger_context: Some(
                r#"{"version":1,"source_fields":{"requester_did":"did:key:z-requester"}}"#,
            ),
            rendered_prompt: "implement release",
            rendered_goal_objective: Some("ship release"),
            durable_fire_key: fire_key,
            delivery: None,
            prepared_ids: None,
        })
        .await
        .expect("exact fire retry");
    assert_eq!(first, identity.request_id);
    assert_eq!(retry, identity.request_id);
    let rows = access.execute("{ AgentSession { _docID agent_did } Goal { _docID session_doc_id agent_did creator_did parent_linked assignment_root_request_doc_id } GoalCreationClaim { _docID session_doc_id agent_did creator_did parent_linked } AgentRequest { _docID } }").await.unwrap();
    let session = &rows["data"]["AgentSession"][0];
    let request = &rows["data"]["AgentRequest"][0];
    assert_eq!(session["agent_did"], agent_did);
    for case in gents_lean_vocab::families::goal_links_task_fire::cases() {
        let collection = case.input.collection.as_str();
        let row = &rows["data"][collection][0];
        assert_eq!(row["session_doc_id"], session["_docID"]);
        assert_eq!(row["agent_did"], agent_did);
        assert_eq!(row["creator_did"], agent_did);
        case.check(row["parent_linked"].as_bool().unwrap());
        let doc = row["_docID"].as_str().unwrap().to_owned();
        let owners = access
            .transact_readonly("test.task_goal_owner", |txn| {
                let doc = &doc;
                Box::pin(async move {
                    txn.document_owners(collection, std::slice::from_ref(doc))
                        .await
                })
            })
            .await
            .unwrap();
        assert_eq!(
            owners[0].owner.as_ref().map(|owner| owner.as_str()),
            Some(agent_did.as_str())
        );
    }
    assert_eq!(
        rows["data"]["Goal"][0]["assignment_root_request_doc_id"],
        request["_docID"]
    );
    assert_eq!(
        materializer
            .recover_goal_task_fire(&task, fire_key)
            .await
            .unwrap(),
        Some(identity.request_id.clone())
    );

    let goal = access
        .transact_readonly("test.task_goal", |txn| {
            Box::pin(gents_observe::goal::load_canonical_goal_in_txn(
                txn,
                &node_did,
                &identity.session_id,
            ))
        })
        .await
        .unwrap()
        .expect("Goal must commit with its first request");
    assert_eq!(goal.objective, "ship release");
    assert_eq!(goal.token_budget, Some(4_096));
    assert_eq!(goal.status, "active");

    let query = format!(
        r#"{{
            AgentRequest(filter: {{ retry_key: {{ _eq: "{}" }} }}) {{
                _docID request_id node_did session_id retry_key lifecycle_state content input
                caused_by_trigger_id caused_by_trigger_doc_id caused_by_trigger_kind
                caused_by_source_doc_id caused_by_correlation admission_kind
                runtime_source_request_id runtime_source_kind
            }}
            GoalCreationClaim(filter: {{ creation_key: {{ _eq: "{}" }} }}) {{
                node_did session_id objective token_budget
            }}
        }}"#,
        escape_graphql_string(&identity.retry_key),
        escape_graphql_string(&gents_protocol::goal::deterministic_goal_creation_key(
            &node_did,
            &identity.session_id,
        )),
    );
    let response = access.execute(&query).await.expect("query as task Agent");
    let requests = response["data"]["AgentRequest"]
        .as_array()
        .expect("AgentRequest rows");
    let claims = response["data"]["GoalCreationClaim"]
        .as_array()
        .expect("GoalCreationClaim rows");
    assert_eq!(requests.len(), 1, "retry must not duplicate requests");
    assert_eq!(claims.len(), 1, "retry must not duplicate creation claims");
    let request = &requests[0];
    assert_eq!(
        goal.assignment_root_request_doc_id.as_deref(),
        request["_docID"].as_str()
    );
    assert_eq!(request["input"]["goal_assignment"]["goal_id"], goal.goal_id);
    assert!(request["input"]["goal_assignment"]["root_request_doc_id"].is_null());
    assert_eq!(
        request["request_id"].as_str(),
        Some(identity.request_id.as_str())
    );
    assert_eq!(request["node_did"].as_str(), Some(node_did.as_str()));
    assert_eq!(
        request["session_id"].as_str(),
        Some(identity.session_id.as_str())
    );
    assert_eq!(
        request["retry_key"].as_str(),
        Some(identity.retry_key.as_str())
    );
    assert_eq!(request["lifecycle_state"].as_str(), Some("pending"));
    assert_eq!(request["content"].as_str(), Some("implement release"));
    assert_eq!(
        request["caused_by_trigger_id"].as_str(),
        Some("release-trigger")
    );
    assert_eq!(
        request["caused_by_trigger_doc_id"].as_str(),
        Some("release-trigger-doc")
    );
    assert_eq!(request["caused_by_trigger_kind"].as_str(), Some("event"));
    assert_eq!(
        request["caused_by_source_doc_id"].as_str(),
        Some("release-42")
    );
    assert_eq!(request["caused_by_correlation"].as_str(), Some("batch-7"));
    assert_eq!(request["admission_kind"].as_str(), Some("runtime-internal"));
    assert_eq!(
        request["runtime_source_request_id"].as_str(),
        Some("release-trigger")
    );
    assert_eq!(
        request["runtime_source_kind"].as_str(),
        Some("automated-trigger")
    );

    let escaped_session = escape_graphql_string(&identity.session_id);
    // Session children are removed by the session's administrator, the User.
    let session_filter = format!(r#"session_id: {{_eq: "{escaped_session}"}}"#);
    assert_eq!(
        admin_delete(&client_access, "Goal", session_filter.clone()).await,
        1
    );
    assert_eq!(
        admin_delete(&client_access, "GoalCreationClaim", session_filter).await,
        1
    );
    let remaining = access
        .execute(&format!(r#"{{ Goal(filter: {{session_id: {{_eq: "{escaped_session}"}}}}) {{_docID}} GoalCreationClaim(filter: {{session_id: {{_eq: "{escaped_session}"}}}}) {{_docID}} }}"#))
        .await
        .unwrap();
    assert!(remaining["data"]["Goal"].as_array().unwrap().is_empty());
    assert!(remaining["data"]["GoalCreationClaim"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        materializer
            .recover_goal_task_fire(&task, fire_key)
            .await
            .expect("the exact persisted request is independently checkpointable"),
        Some(identity.request_id),
        "clearing terminal controller state must not replay the Task fire"
    );

    for case in nuclei::task::spawn_blocking(
        gents_lean_vocab::families::contracts_task_goal_publication_materialized::cases::<String>,
    )
    .await
    {
        let modeled = &case.input;
        let scheduled = ResolvedTask {
            emit_outcome: false,
            task_id: modeled.task_id.clone(),
            name: Some("scheduled Goal".into()),
            agent_did: agent_did.clone(),
            prompt_template: "scheduled work".into(),
            goal_objective_template: modeled.goal_objective.clone(),
            goal_token_budget: modeled.goal_token_budget.as_ref().map(|budget| {
                budget
                    .0
                    .as_i64()
                    .expect("the materialized budget fits the Task document")
            }),
            goal_max_infrastructure_retries: modeled.goal_max_infrastructure_retries,
            output_schema_ref: None,
            hooks: Vec::new(),
            command: None,
        };
        let scheduled_identity = gents_observe::goal::task_goal_fire_identity(
            &node_did,
            &scheduled.task_id,
            &modeled.fire_key,
        );
        let published = materializer
            .materialize(FireMaterialization {
                task: &scheduled,
                trigger_id: Some("schedule-goal"),
                trigger_kind: TriggerKind::Schedule,
                trigger_doc_id: Some("schedule-goal-doc"),
                source_doc_id: None,
                correlation: None,
                trigger_context: None,
                rendered_prompt: "scheduled work",
                rendered_goal_objective: modeled.goal_objective.as_deref(),
                durable_fire_key: &modeled.fire_key,
                delivery: None,
                prepared_ids: None,
            })
            .await;
        let published_ok = published.is_ok();
        let request_id = published.unwrap();
        assert_eq!(request_id, scheduled_identity.request_id);
        let session = escape_graphql_string(&scheduled_identity.session_id);
        let rows = access.execute(&format!(r#"{{
            AgentSession(filter: {{ session_id: {{ _eq: "{session}" }} }}) {{ _docID agent_did }}
            AgentRequest(filter: {{ session_id: {{ _eq: "{session}" }} }}) {{ _docID lifecycle_state }}
            Goal(filter: {{ session_id: {{ _eq: "{session}" }} }}) {{ _docID session_doc_id creator_did parent_linked assignment_root_request_doc_id max_infrastructure_retries }}
            GoalCreationClaim(filter: {{ session_id: {{ _eq: "{session}" }} }}) {{ _docID session_doc_id creator_did parent_linked }}
        }}"#)).await.unwrap();
        let sessions = rows["data"]["AgentSession"].as_array().unwrap();
        let requests = rows["data"]["AgentRequest"].as_array().unwrap();
        let goals = rows["data"]["Goal"].as_array().unwrap();
        let claims = rows["data"]["GoalCreationClaim"].as_array().unwrap();
        case.check(
            gents_lean_vocab::families::contracts_task_goal_publication_materialized::TaskGoalPublicationMaterialized {
                mode: match (requests.is_empty(), goals.is_empty()) {
                    (false, false) => "atomic_goal_backed",
                    (false, true) => "ordinary",
                    (true, _) => "invalid",
                }
                .to_owned(),
                published: published_ok,
                runnable_request: !requests.is_empty(),
                durable_goal: !goals.is_empty(),
            },
        );
        assert_eq!(sessions.len(), 1);
        assert_eq!(requests.len(), 1);
        assert_eq!(goals.len(), 1);
        assert_eq!(claims.len(), 1);
        assert_eq!(sessions[0]["agent_did"], agent_did);
        assert_eq!(requests[0]["lifecycle_state"], "pending");
        for link in gents_lean_vocab::families::goal_links_scheduled_task_fire::cases() {
            let child = match link.input.collection.as_str() {
                "Goal" => &goals[0],
                "GoalCreationClaim" => &claims[0],
                other => panic!("unknown modeled collection {other}"),
            };
            assert_eq!(child["session_doc_id"], sessions[0]["_docID"]);
            assert_eq!(child["creator_did"], agent_did);
            link.check(child["parent_linked"].as_bool().unwrap());
        }
        assert_eq!(
            goals[0]["assignment_root_request_doc_id"],
            requests[0]["_docID"]
        );
        assert_eq!(
            goals[0]["max_infrastructure_retries"].as_i64(),
            modeled.goal_max_infrastructure_retries,
            "the Goal pins its Task's infrastructure retry limit"
        );
    }
}

#[nuclei::test]
async fn goal_task_replay_traces_match_the_lean_admission_model() {
    for case in gents_lean_vocab::families::trigger_materializer_goal_task_replay::cases::<String>()
    {
        assert!(case.input.target_existing);
        let (db, _user, _client_access, behavior) =
            signed_materializer_agent("goal-task-retained-assignment").await;
        let agent_did = behavior.agent_did.clone();
        let agent_identity = behavior.agent_identity.clone();
        let snapshot = snapshot_with_agent_and_schedules(behavior, RapidHashMap::new());
        let owner = snapshot.local_did.clone();
        let node = db.node.clone();
        let (_snapshot_tx, snapshot_rx) = watch::channel(snapshot);
        let materializer = ProductionMaterializer::new(node.clone(), snapshot_rx);
        let session = "replaced-task-goal-session";
        let access = gents_store::config_client::ConfigAccess::local_managed_agent(
            node.clone(),
            agent_did.parse().unwrap(),
            agent_identity.as_ref(),
        )
        .unwrap();
        access
            .transact_write("test.replay_session", |txn| {
                Box::pin(
                    gents_session::test_support::stage_agent_owned_session_in_txn(
                        txn,
                        &owner,
                        session,
                        Some(&agent_did),
                        "2030-01-01T00:00:00Z",
                    ),
                )
            })
            .await
            .unwrap();
        let initial = gents_protocol::goal::deterministic_goal_id(&owner, session);
        let selected = gents_observe::goal::replacement_goal_identity(
            &owner,
            session,
            &case.input.current_goal,
        );
        access.transact_write("test.replay_current_goal", |txn| {
            let selected = &selected;
            let agent_did = &agent_did;
            let owner = &owner;
            Box::pin(async move {
                let existing = gents_store::config_client::agent_session::load_agent_session_owner_in_txn(txn, owner, session)
                    .await?.expect("existing task session");
                let input = serde_json::json!({
                    "node_did": owner, "session_id": session, "session_doc_id": existing.doc_id,
                    "agent_did": agent_did, "requester_did": agent_did, "creator_did": agent_did,
                    "parent_linked": true, "goal_id": selected.goal_id, "creation_key": selected.creation_key,
                    "objective": "Finish the task", "status": "active", "created_at": "2030-01-01T00:00:00Z",
                });
                let created = txn.execute_with_variables(
                    "mutation($input: GoalMutationInputArg!) {create_Goal(input: $input) {_docID}}",
                    &gents_store::test_support::filed_under(&input, &existing.doc_id),
                ).await?;
                let doc = gents_store::graphql::created_doc_id(&created, "Goal")?;
                txn.add_resource_relationship("Goal", &doc, "parent", "sessions", &existing.doc_id).await?;
                txn.add_actor_relationship("Goal", &doc, "working_agent", &identity::Did::new(agent_did)?).await?;
                Ok::<_, anyhow::Error>(())
            })
        }).await.unwrap();
        let identity = gents_protocol::trigger_delivery::FireIdentity {
            owner_did: owner.clone(),
            trigger_id: "replay-goal-trigger".into(),
            source_collection: "Schedule".into(),
            source_doc_id: "original-due-occurrence".into(),
        };
        let prepared = gents_observe::triggers::engine::durable::PreparedFire {
            receipt: gents_protocol::trigger_delivery::TriggerFire {
                fire_key: identity.fire_key(),
                request_id: identity.request_id(),
                identity,
                task_id: "replay-goal-task".into(),
                session_id: session.into(),
                goal_id: Some(initial.clone()),
                goal_objective: Some("Finish the task".into()),
                goal_token_budget: None,
                goal_max_infrastructure_retries: None,
                goal_assignment_applied: false,
                emit_outcome: false,
                queued_serial: false,
                source_handoff_id: None,
                reply_session_id: None,
                shard_id: None,
                attempt: None,
                created_at: "2030-01-01T00:00:00Z".into(),
            },
            target_existing: case.input.target_existing,
            create_session: false,
            max_fires_per_hour: gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
            replace_prior: false,
            event_source_generation: None,
        };
        let mut task = resolved_task("Finish the task");
        task.task_id = prepared.receipt.task_id.clone();
        task.agent_did = agent_did.clone();
        task.goal_objective_template = prepared.receipt.goal_objective.clone();
        let publish = || {
            materializer.materialize(FireMaterialization {
                task: &task,
                trigger_id: Some("replay-goal-trigger"),
                trigger_kind: TriggerKind::Schedule,
                trigger_doc_id: Some("replay-goal-trigger-document"),
                source_doc_id: None,
                correlation: None,
                trigger_context: None,
                rendered_prompt: "Finish the task",
                rendered_goal_objective: Some("Finish the task"),
                durable_fire_key: &prepared.receipt.fire_key,
                delivery: Some(&prepared),
                prepared_ids: None,
            })
        };

        let query = format!(
            "{{AgentRequest {{{}}} TriggerFire {{_docID goal_id request_id}}}}",
            gents_protocol::request_admission::SIGNED_REQUEST_FIELDS
        );
        let existing_scope = gents_protocol::session::SessionScope {
            node_did: owner.clone(),
            session_id: session.to_owned(),
            requester_did: Some(agent_did.clone()),
        };
        let goal_name = |goal_id: &str| {
            if goal_id == initial {
                return "initial".to_string();
            }
            for name in ["first-replacement", "later-replacement"] {
                if gents_observe::goal::replacement_goal_identity(&owner, session, name).goal_id
                    == goal_id
                {
                    return name.to_string();
                }
            }
            goal_id.to_string()
        };
        let current_goal = || async {
            access
                .transact_readonly("test.replay_goal", |txn| {
                    Box::pin(gents_observe::goal::load_canonical_goal_in_txn(
                        txn, &owner, session,
                    ))
                })
                .await
                .unwrap()
                .unwrap()
        };
        let mut observed = Vec::new();
        for step in &case.input.steps {
            match step.action.as_str() {
                "publish" => {
                    let before = access.execute(&query).await.unwrap();
                    let outcome = match publish().await {
                        Ok(request) if request == prepared.receipt.request_id => "fired",
                        Ok(request) => panic!("published another request {request}"),
                        Err(MaterializeError::Duplicate(duplicate)) => {
                            assert_eq!(duplicate.request_id, prepared.receipt.request_id);
                            "duplicate"
                        }
                        Err(error) => panic!("publish failed: {error}"),
                    };
                    let after = access.execute(&query).await.unwrap();
                    let fire_goal = after["data"]["TriggerFire"][0]["goal_id"].as_str().unwrap();
                    let request = &after["data"]["AgentRequest"][0];
                    assert_eq!(
                        request["input"]["goal_assignment"]["goal_id"].as_str(),
                        Some(fire_goal)
                    );
                    let opened = gents_session::session::origin::task_triggered_opening(
                        &access,
                        &existing_scope,
                    )
                    .await
                    .unwrap();
                    access.write("test.later_task_is_not_creation", &format!(
                        r#"mutation {{update_AgentSession(filter: {{node_did: {{_eq: "{}"}}, session_id: {{_eq: "{}"}}}}, input: {{provenance: {{opening_request_doc_id: "{}"}}}}) {{_docID}}}}"#,
                        escape_graphql_string(&owner), escape_graphql_string(session),
                        escape_graphql_string(request["_docID"].as_str().unwrap()),
                    )).await.unwrap();
                    assert_eq!(
                        gents_session::session::origin::task_triggered_opening(
                            &access,
                            &existing_scope
                        )
                        .await
                        .unwrap(),
                        opened
                    );
                    observed.push(gents_lean_vocab::families::trigger_materializer_goal_task_replay::GoalTaskObservation {
                        outcome: Some(outcome.to_string()),
                        bound_goal: Some(goal_name(fire_goal)),
                        rows_changed: Some(before != after),
                        task_opened: Some(opened),
                        assignment_root: Some(
                            !request["input"]["goal_assignment"]["root_request_doc_id"].is_null(),
                        ),
                        current_goal: goal_name(&current_goal().await.goal_id),
                    });
                }
                "replace_goal" => {
                    let goal = current_goal().await;
                    let replacement = gents_observe::goal::replacement_goal_identity(
                        &owner,
                        session,
                        step.goal.as_deref().unwrap(),
                    );
                    access
                        .write(
                            "test.replay_later_goal",
                            &format!(
                                "mutation {{update_Goal(docID: \"{}\", input: {{goal_id: \"{}\"}}) {{_docID}}}}",
                                escape_graphql_string(&goal.doc_id),
                                escape_graphql_string(&replacement.goal_id),
                            ),
                        )
                        .await
                        .unwrap();
                    observed.push(gents_lean_vocab::families::trigger_materializer_goal_task_replay::GoalTaskObservation {
                        outcome: None,
                        bound_goal: None,
                        rows_changed: None,
                        task_opened: None,
                        assignment_root: None,
                        current_goal: goal_name(&current_goal().await.goal_id),
                    });
                }
                other => panic!("unsupported goal task action {other}"),
            }
        }
        case.check(observed);
        node.shutdown().await.expect("node shutdown");
    }
}

fn recovery_task(agent_did: &str) -> ResolvedTask {
    ResolvedTask {
        emit_outcome: false,
        task_id: "shared-task-id".to_string(),
        name: None,
        agent_did: agent_did.to_owned(),
        prompt_template: "shared prompt".to_string(),
        goal_objective_template: Some("shared objective".to_string()),
        goal_token_budget: None,
        goal_max_infrastructure_retries: None,
        output_schema_ref: None,
        hooks: Vec::new(),
        command: None,
    }
}

async fn materialize_recovery_fire(
    materializer: &ProductionMaterializer,
    task: &ResolvedTask,
    fire_key: &str,
) -> String {
    materializer
        .materialize(FireMaterialization {
            task,
            trigger_id: Some("shared-trigger"),
            trigger_kind: TriggerKind::Schedule,
            trigger_doc_id: Some("shared-trigger-doc"),
            source_doc_id: None,
            correlation: None,
            trigger_context: None,
            rendered_prompt: "shared prompt",
            rendered_goal_objective: Some("shared objective"),
            durable_fire_key: fire_key,
            delivery: None,
            prepared_ids: None,
        })
        .await
        .expect("goal Task materialization")
}

#[nuclei::test]
async fn goal_task_fire_recovery_matches_the_lean_recovery_model() {
    let fire_key = "shared-fire-key";
    let (other_db, _other_user, _other_client_access, other_behavior) =
        signed_materializer_agent("goal-task-recovery-other-node").await;
    let other_task = recovery_task(&other_behavior.agent_did);
    let other_node = other_db.node.clone();
    let (_other_tx, other_rx) = watch::channel(snapshot_with_agent_and_schedules(
        other_behavior,
        RapidHashMap::new(),
    ));
    let other_materializer = ProductionMaterializer::new(other_node.clone(), other_rx);
    let other_request = materialize_recovery_fire(&other_materializer, &other_task, fire_key).await;
    for (index, case) in
        gents_lean_vocab::families::trigger_materializer_task_fire_recovery::cases::<String>()
            .into_iter()
            .enumerate()
    {
        let (db, _user, _client_access, behavior) =
            signed_materializer_agent(&format!("goal-task-recovery-{index}")).await;
        let node_did = behavior.node_did().to_string();
        let agent_did = behavior.agent_did.clone();
        let agent_identity = behavior.agent_identity.clone();
        let node = db.node.clone();
        let access = gents_store::config_client::ConfigAccess::local_managed_agent(
            node.clone(),
            agent_did.parse().unwrap(),
            agent_identity.as_ref(),
        )
        .unwrap();
        let (_tx, rx) = watch::channel(snapshot_with_agent_and_schedules(
            behavior,
            RapidHashMap::new(),
        ));
        let materializer = ProductionMaterializer::new(node.clone(), rx);
        let task = recovery_task(&agent_did);
        let identity =
            gents_observe::goal::task_goal_fire_identity(&node_did, &task.task_id, fire_key);
        let mut materialized = None;
        match case.input.row.as_deref() {
            None => {}
            Some("materialized") => {
                materialized =
                    Some(materialize_recovery_fire(&materializer, &task, fire_key).await);
            }
            Some("foreign_node") => {
                let foreign = integration_test_agent("foreign");
                let mut create = gents_protocol::request_admission::AgentRequestCreate::base(
                    gents_protocol::request_admission::RequestPurpose::Normal,
                    &identity.request_id,
                    gents_protocol::request_admission::RequestScope::new(
                        foreign.node_did(),
                        &agent_did,
                        &agent_did,
                        &identity.session_id,
                    ),
                    "foreign collision",
                    "interactive",
                    "2026-11-04T00:00:00Z",
                    gents_protocol::request_admission::AgentRequestAdmissionRecord::local_self(
                        &agent_did,
                    ),
                );
                create.retry_key = Some(identity.retry_key.clone());
                gents_session::request::admission::sign_agent_request_create(
                    agent_identity.as_ref(),
                    &mut create,
                )
                .await
                .unwrap();
                access
                    .write(
                        "test.foreign_goal_task_collision",
                        &gents_store::test_support::filed_rows_as(
                            &access,
                            &create.graphql_mutation().unwrap(),
                        )
                        .await,
                    )
                    .await
                    .expect("seed visible foreign-scope collision as selected Agent");
            }
            Some(other) => panic!("unsupported recovery row {other}"),
        }
        let (disposition, recovered) =
            match materializer.recover_goal_task_fire(&task, fire_key).await {
                Ok(None) => ("absent".to_string(), None),
                Ok(Some(request)) => ("recovered".to_string(), Some(request)),
                Err(error) if error.to_string().contains("identity conflicts") => {
                    ("conflict".to_string(), None)
                }
                Err(error) => panic!("{error:#}"),
            };
        case.check(
            gents_lean_vocab::families::trigger_materializer_task_fire_recovery::RecoveryOutput {
                disposition,
                recovers_materialized: recovered.is_some() && recovered == materialized,
                other_node_request_differs: other_request != identity.request_id,
            },
        );
        node.shutdown().await.unwrap();
    }
    other_node.shutdown().await.unwrap();
}

/// Writes a runtime request as `access`'s Agent, which owns it.
async fn create_request(
    access: &gents_store::config_client::ConfigAccess,
    request_id: &str,
    node_did: &str,
    lifecycle_state: &str,
    trigger_id: &str,
    trigger_kind: TriggerKind,
    correlation: &str,
) {
    let request_id = escape_graphql_string(request_id);
    let node_did = escape_graphql_string(node_did);
    let agent_did = escape_graphql_string(&access.actor_did().expect("Agent access"));
    let lifecycle_state = escape_graphql_string(lifecycle_state);
    let trigger_id = escape_graphql_string(trigger_id);
    let correlation = escape_graphql_string(correlation);
    let created_at = escape_graphql_string(&Utc::now().to_rfc3339());
    let mutation = format!(
        r#"mutation {{
            create_AgentRequest(input: {{
                request_id: "{request_id}",
                purpose: "normal",
                node_did: "{node_did}",
                agent_did: "{agent_did}",
                session_id: "{request_id}",
                content: "production marker test",
                lifecycle_state: "{lifecycle_state}",
                retry_parent_request: "",
                retry_root_request: "{request_id}",
                superseded_by_request: "",
                backend_id: "",
                execution_origin: "automated-trigger",
                failure_reason: "",
                created_at: "{created_at}",
                retry_count: 0,
                caused_by_trigger_id: "{trigger_id}",
                caused_by_trigger_kind: "{trigger_kind}",
                caused_by_correlation: "{correlation}"
            }}) {{ _docID }}
        }}"#,
        trigger_kind = trigger_kind.as_str(),
    );
    access
        .write(
            "test.create_marker_request",
            &gents_store::test_support::filed_rows_as(access, &mutation).await,
        )
        .await
        .unwrap_or_else(|error| panic!("creating AgentRequest {request_id} failed: {error:#}"));
}

#[nuclei::test]
async fn group_marker_is_read_by_selected_held_agent_without_unrelated_reader_visibility() {
    use gents_store::identity::NodeIdentity;
    let (db, user, client_access, agent) = signed_materializer_agent("group-marker-agent").await;
    let binding = gents_store::identity::provision_agent_identity_authorized(
        &db.node,
        db.node_identity.as_ref(),
        &identity::Did::new(user.did()).unwrap(),
    )
    .await
    .unwrap();
    let owner = db.node_identity.did().to_owned();
    gents_inference::test_support::install_test_agent_binding_with_access(
        &owner,
        "other group Agent",
        &binding,
        &client_access,
    )
    .await;
    let mut sibling = (*agent).clone();
    sibling.agent_did = binding.agent_did.clone();
    sibling.agent_identity =
        gents_store::identity::resolve_agent_identity(db.node_identity.as_ref(), &binding).unwrap();
    let sibling = Arc::new(sibling);
    let mut task = resolved_task("work");
    task.agent_did = agent.agent_did.clone();
    let mut sibling_task = task.clone();
    sibling_task.agent_did = sibling.agent_did.clone();
    let trigger_id = "group-trigger";
    let other_trigger = "other-trigger";
    let triggers = RapidHashMap::from_iter([
        (
            trigger_id.to_owned(),
            resolved_event_trigger_with_concurrency(
                trigger_id,
                task.clone(),
                ConcurrencyMode::Parallel,
            ),
        ),
        (
            other_trigger.to_owned(),
            resolved_event_trigger_with_concurrency(
                other_trigger,
                sibling_task.clone(),
                ConcurrencyMode::Parallel,
            ),
        ),
    ]);
    let snapshot = Arc::new(
        ResolvedRuntimeSnapshot::from_parts_with_admission_configs(
            agent.agent_did.clone(),
            vec![
                with_default_tools(agent.clone()),
                with_default_tools(sibling.clone()),
            ],
            RapidHashMap::new(),
            RapidHashMap::new(),
            RapidHashMap::new(),
        )
        .with_automation(gents_documents::automation::ResolvedAutomation {
            event_triggers: triggers,
            ..Default::default()
        })
        .with_node(agent.node.clone())
        .with_local_did(agent.node_did().to_owned())
        .activate(1, RapidHashMap::new()),
    );
    let (_tx, rx) = watch::channel(snapshot);
    let materializer = ProductionMaterializer::new(db.node.clone(), rx);
    let key =
        gents_protocol::trigger_delivery::durable_fire_key("event-group", &["generation-one"]);
    let next =
        gents_protocol::trigger_delivery::durable_fire_key("event-group", &["generation-two"]);
    let request_id = materializer
        .materialize(FireMaterialization {
            task: &task,
            trigger_id: Some(trigger_id),
            trigger_kind: TriggerKind::Event,
            trigger_doc_id: Some("trigger-doc"),
            source_doc_id: Some("source-doc"),
            correlation: Some("correlation"),
            trigger_context: None,
            rendered_prompt: "work",
            rendered_goal_objective: None,
            durable_fire_key: &key,
            delivery: None,
            prepared_ids: None,
        })
        .await
        .expect("publish selected Agent's group request");
    let query = format!(
        r#"{{ AgentRequest(filter: {{request_id: {{_eq: "{}"}}}}) {{_docID}} }}"#,
        escape_graphql_string(&request_id),
    );
    let access = gents_store::config_client::ConfigAccess::local_managed_agent(
        db.node.clone(),
        agent.agent_did.parse().unwrap(),
        agent.agent_identity.as_ref(),
    )
    .unwrap();
    let own = access.execute(&query).await.unwrap();
    assert_eq!(own["data"]["AgentRequest"].as_array().unwrap().len(), 1);
    let node_view = gents_store::test_support::unrelated_document_reader(&db.node)
        .await
        .execute(&query)
        .await
        .unwrap();
    assert!(node_view["data"]["AgentRequest"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(materializer
        .has_materialized_group_request(agent.node_did(), trigger_id, &key)
        .await
        .unwrap());
    assert!(!materializer
        .has_materialized_group_request(agent.node_did(), trigger_id, &next)
        .await
        .unwrap());
    assert!(!materializer
        .has_materialized_group_request(agent.node_did(), other_trigger, &key)
        .await
        .unwrap());
    let mut grouped_source = resolved_event_trigger_with_concurrency(
        trigger_id,
        task.clone(),
        ConcurrencyMode::Parallel,
    );
    grouped_source.source_collection = "AgentRequest".into();
    grouped_source.correlation_field = Some("caused_by_correlation".into());
    grouped_source.expected_count = Some(1);
    grouped_source.fire_mode = gents_documents::automation::EventTriggerFireMode::PerGroup;
    let delivery = crate::triggers::engine::event_delivery::Delivery::Trigger {
        node_did: agent.node_did(),
        trigger: &grouped_source,
    };
    let (visible, _, _) =
        crate::triggers::engine::event_delivery::group_correlation_page(&access, delivery, None)
            .await
            .unwrap();
    assert_eq!(visible, vec!["correlation"]);
    let sibling_access = gents_store::config_client::ConfigAccess::local_managed_agent(
        db.node.clone(),
        sibling.agent_did.parse().unwrap(),
        sibling.agent_identity.as_ref(),
    )
    .unwrap();
    assert!(
        crate::triggers::engine::event_delivery::group_correlation_page(
            &sibling_access,
            delivery,
            None,
        )
        .await
        .is_err(),
        "source scan must bind its selected actor"
    );
    let mut sibling_grouped_source = grouped_source.clone();
    sibling_grouped_source.task = sibling_task.clone();
    let sibling_delivery = crate::triggers::engine::event_delivery::Delivery::Trigger {
        node_did: sibling.node_did(),
        trigger: &sibling_grouped_source,
    };
    let (hidden, _, _) = crate::triggers::engine::event_delivery::group_correlation_page(
        &sibling_access,
        sibling_delivery,
        None,
    )
    .await
    .unwrap();
    assert!(
        hidden.is_empty(),
        "a sibling Agent cannot discover the source record"
    );
    let sibling_snapshot = Arc::new(
        ResolvedRuntimeSnapshot::from_parts_with_admission_configs(
            sibling.agent_did.clone(),
            vec![with_default_tools(sibling.clone())],
            RapidHashMap::new(),
            RapidHashMap::new(),
            RapidHashMap::new(),
        )
        .with_automation(gents_documents::automation::ResolvedAutomation {
            event_triggers: RapidHashMap::from_iter([(
                trigger_id.to_owned(),
                resolved_event_trigger_with_concurrency(
                    trigger_id,
                    sibling_task,
                    ConcurrencyMode::Parallel,
                ),
            )]),
            ..Default::default()
        })
        .with_node(sibling.node.clone())
        .with_local_did(sibling.node_did().to_owned())
        .activate(1, RapidHashMap::new()),
    );
    let (_sibling_tx, sibling_rx) = watch::channel(sibling_snapshot);
    let sibling_materializer = ProductionMaterializer::new(db.node.clone(), sibling_rx);
    assert!(
        !sibling_materializer
            .has_materialized_group_request(agent.node_did(), trigger_id, &key)
            .await
            .unwrap(),
        "a different Agent cannot observe the selected Agent's marker"
    );
    assert!(materializer
        .has_materialized_group_request(agent.node_did(), "unconfigured", &key)
        .await
        .is_err());
    db.node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn group_marker_reads_match_the_lean_marker_model() {
    for (index, case) in gents_lean_vocab::families::trigger_materializer_group_marker::cases()
        .into_iter()
        .enumerate()
    {
        let quoted_trigger = "review-\"verify";
        let (_db, agent, access, materializer, _) = signed_trigger_materializer(
            &format!("durable-group-marker-{index}"),
            &[quoted_trigger, "other-trigger"],
        )
        .await;
        let owner = |name: &str| match name {
            "owner" => agent.node_did().to_owned(),
            "other-owner" => "did:key:z-other".to_owned(),
            other => panic!("unsupported owner {other}"),
        };
        let trigger = |name: &str| match name {
            "trigger" => quoted_trigger.to_owned(),
            other => other.to_owned(),
        };
        let key = |generation: &str| {
            gents_protocol::trigger_delivery::durable_fire_key(
                "event-group",
                &[&format!("{generation}-membership")],
            )
        };
        for row in &case.input.rows {
            let row_owner = owner(&row.owner);
            let request_id = match &row.goal_task {
                None => key(&row.key),
                Some(task) => {
                    gents_observe::goal::task_goal_fire_identity(&row_owner, task, &key(&row.key))
                        .request_id
                }
            };
            create_request(
                &access,
                &request_id,
                &row_owner,
                "completed",
                &trigger(&row.trigger),
                TriggerKind::Event,
                "run-\"42",
            )
            .await;
        }
        let mut observed = Vec::new();
        for query in &case.input.queries {
            observed.push(
                materializer
                    .has_materialized_group_request(
                        &owner(&query.owner),
                        &trigger(&query.trigger),
                        &key(&query.key),
                    )
                    .await
                    .unwrap(),
            );
        }
        case.check(observed);
    }
}

#[nuclei::test]
async fn workspace_fires_follow_the_lean_model() {
    let (db, _user, _client_access, behavior) = signed_materializer_agent("workspace-fire").await;
    let (foreign_db, _foreign_user, _foreign_client_access, _foreign_behavior) =
        signed_materializer_agent("workspace-fire-foreign").await;
    let node = db.node.clone();
    let executor = behavior.node_did().to_owned();
    let foreign = foreign_db.node_identity.did().to_owned();
    assert_ne!(executor, foreign);
    let did_of = |name: &str| match name {
        "executor" => executor.clone(),
        "foreign" => foreign.clone(),
        other => panic!("unknown fire node {other}"),
    };
    let node_of = |did: Option<&str>| match did {
        Some(did) if did == executor => "executor".to_string(),
        Some(did) if did == foreign => "foreign".to_string(),
        other => panic!("unexpected node DID {other:?}"),
    };
    let agent_did = behavior.agent_did.clone();
    let access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        agent_did.parse().unwrap(),
        behavior.agent_identity.as_ref(),
    )
    .unwrap();
    let snapshot = snapshot_with_agent_and_schedules(behavior, RapidHashMap::new());
    let (_snapshot_tx, snapshot_rx) = watch::channel(snapshot);
    let materializer = ProductionMaterializer::new(node.clone(), snapshot_rx);
    let cases = gents_lean_vocab::families::workspace_fire_materialize::cases::<
        gents_loop::tool_policy::WorkspaceAuthority,
        String,
        String,
        gents_protocol::request_lifecycle::RequestLifecycleState,
    >();
    for (index, case) in cases.iter().enumerate() {
        let workspace_id = format!("ws-fire-{index}");
        publish_workspace_for_agent(
            &access,
            &workspace_id,
            &did_of(&case.input.owner),
            &agent_did,
        )
        .await;
        let mut outcomes = Vec::new();
        let mut returned = Vec::new();
        let mut triggers = RapidHashMap::new();
        for (fire_index, fire) in case.input.fires.iter().enumerate() {
            let mut fields = serde_json::json!({
                "workspace_id": workspace_id,
                "workspace_authority": fire.authority,
            });
            if let Some(owner) = &fire.named_owner {
                fields["workspace_owner_node_did"] = serde_json::Value::String(did_of(owner));
            }
            let context = serde_json::json!({"version": 1, "source_fields": fields}).to_string();
            let trigger = format!("trigger-fire-{index}-{fire_index}");
            triggers.insert(trigger.clone(), fire_index as u64);
            let result = materializer
                .materialize(FireMaterialization {
                    task: &workspace_writer_task(&agent_did),
                    trigger_id: Some(&trigger),
                    trigger_kind: TriggerKind::Event,
                    trigger_doc_id: Some(&format!("{trigger}-doc")),
                    source_doc_id: Some("source"),
                    correlation: Some("corr"),
                    trigger_context: Some(&context),
                    rendered_prompt: "prompt",
                    rendered_goal_objective: None,
                    durable_fire_key: &format!("test-fire-{index}-{fire_index}"),
                    delivery: None,
                    prepared_ids: None,
                })
                .await;
            let outcome = match &result {
                Ok(_) => "published",
                Err(error)
                    if error
                        .to_string()
                        .contains(&format!("isolated workspace {workspace_id} not found")) =>
                {
                    "workspace_not_found"
                }
                Err(error)
                    if error
                        .to_string()
                        .contains("unique Active ReadWrite binding already exists") =>
                {
                    "binding_denied"
                }
                Err(error) => panic!("{:?}: {error:#}", case.input),
            };
            outcomes.push(outcome.to_string());
            returned.push(result.ok());
        }
        let response = access
            .execute(&format!(
                r#"{{ AgentRequest(filter: {{workspace_id: {{_eq: "{}"}}}}) {{request_id node_did lifecycle_state workspace_owner_node_did workspace_authority caused_by_trigger_id}} }}"#,
                escape_graphql_string(&workspace_id),
            ))
            .await
            .expect("read the held Agent's workspace requests");
        let mut rows = response["data"]["AgentRequest"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                let fire = triggers[row["caused_by_trigger_id"].as_str().unwrap()];
                gents_lean_vocab::families::workspace_fire_materialize::FireRow {
                    fire,
                    node: node_of(row["node_did"].as_str()),
                    workspace_owner: node_of(row["workspace_owner_node_did"].as_str()),
                    authority: gents_loop::tool_policy::WorkspaceAuthority::parse(
                        row["workspace_authority"].as_str().unwrap(),
                    )
                    .unwrap(),
                    state: serde_json::from_value(row["lifecycle_state"].clone()).unwrap(),
                    returned: returned[fire as usize].as_deref() == row["request_id"].as_str(),
                }
            })
            .collect::<Vec<_>>();
        rows.sort_by_key(|row| row.fire);
        case.check(
            gents_lean_vocab::families::workspace_fire_materialize::Output { outcomes, rows },
        );
    }
}

#[nuclei::test]
async fn trigger_wide_gate_traces_match_the_lean_gate_model() {
    for (index, case) in
        gents_lean_vocab::families::trigger_materializer_trigger_wide_gate::cases::<String, String>(
        )
        .into_iter()
        .enumerate()
    {
        let (_db, agent, access, materializer, _) = signed_trigger_materializer(
            &format!("trigger-wide-gate-{index}"),
            &["review-verify", "other-trigger"],
        )
        .await;
        let owner = |name: &str| match name {
            "owner" => agent.node_did().to_owned(),
            other => other.to_owned(),
        };
        let trigger = |name: &str| match name {
            "trigger" => "review-verify".to_owned(),
            other => other.to_owned(),
        };
        let mut observed = Vec::new();
        for step in &case.input {
            let (owner, trigger) = (owner(&step.owner), trigger(&step.trigger));
            match step.action.as_str() {
                "create" => {
                    let id = step.request.as_deref().unwrap();
                    create_request(
                        &access,
                        id,
                        &owner,
                        if step.active { "pending" } else { "completed" },
                        &trigger,
                        match step.kind.as_str() {
                            "schedule" => TriggerKind::Schedule,
                            "event" => TriggerKind::Event,
                            other => panic!("unsupported kind {other}"),
                        },
                        &format!("{id}-correlation"),
                    )
                    .await;
                    observed.push(gents_lean_vocab::families::trigger_materializer_trigger_wide_gate::GateObservation {
                        gated: None,
                        superseded: None,
                    });
                }
                "gate" => observed.push(gents_lean_vocab::families::trigger_materializer_trigger_wide_gate::GateObservation {
                    gated: Some(
                        materializer
                            .has_active_runtime_request_for_trigger(
                                &owner,
                                &trigger,
                                step.request.as_deref(),
                            )
                            .await
                            .unwrap(),
                    ),
                    superseded: None,
                }),
                "supersede" => observed.push(gents_lean_vocab::families::trigger_materializer_trigger_wide_gate::GateObservation {
                    gated: None,
                    superseded: Some(
                        materializer
                            .supersede_active_runtime_requests_for_trigger(
                                &owner,
                                &trigger,
                                step.request.as_deref(),
                            )
                            .await
                            .unwrap() as u64,
                    ),
                }),
                other => panic!("unsupported gate action {other}"),
            }
        }
        case.check(observed);
    }
}

fn workspace_writer_task(agent_did: &str) -> ResolvedTask {
    ResolvedTask {
        emit_outcome: false,
        task_id: "task-ws".to_string(),
        name: None,
        agent_did: agent_did.to_owned(),
        prompt_template: "patch".to_string(),
        goal_objective_template: None,
        goal_token_budget: None,
        goal_max_infrastructure_retries: None,
        output_schema_ref: None,
        hooks: Vec::new(),
        command: None,
    }
}

fn writer_context(workspace_id: &str, owner: &str) -> String {
    serde_json::json!({"version":1,"source_fields":{"workspace_id":workspace_id,"workspace_owner_node_did":owner,"workspace_authority":"readWrite"}}).to_string()
}

async fn publish_workspace_for_agent(
    access: &gents_store::config_client::ConfigAccess,
    workspace_id: &str,
    owner: &str,
    agent_did: &str,
) {
    let workspace = gents_session::workspace::IsolatedWorkspaceDoc {
        path_capability: gents_session::workspace::WorkspacePathCapability::exact_paths(vec![])
            .unwrap(),
        workspace_id: workspace_id.into(),
        work_unit_id: "unit-1".into(),
        repository_id: "repo-1".into(),
        base_sha: "abc".into(),
        branch: "topic".into(),
        creation_policy: "git_worktree_diff".into(),
        adapter: "git_worktree".into(),
        owner_node_did: owner.into(),
        writer_principal: agent_did.into(),
        integrator_principal: agent_did.into(),
        instruction_manifest: "{}".into(),
        seal_hash: None,
        lifecycle_state: "ready".into(),
        caused_by_invocation_id: "inv-1".into(),
        caused_by_correlation: "corr-1".into(),
        route: Default::default(),
    };
    access
        .transact_write("test.agent_workspace", |txn| {
            let workspace = &workspace;
            Box::pin(async move {
                let agent = txn
                    .execute(&format!(
                        r#"{{ Agent(filter: {{agent_did: {{_eq: "{}"}}}}, limit: 2) {{_docID}} }}"#,
                        escape_graphql_string(agent_did),
                    ))
                    .await?;
                let agents = agent["data"]["Agent"].as_array().unwrap();
                assert_eq!(agents.len(), 1, "held Agent has one physical document");
                let agent_doc = agents[0]["_docID"].as_str().unwrap();
                let result = txn
                    .execute(
                        &gents_session::workspace::isolated_workspace_upsert_mutation(workspace),
                    )
                    .await?;
                let rows = result["data"]["upsert_IsolatedWorkspace"]
                    .as_array()
                    .unwrap();
                assert_eq!(rows.len(), 1);
                let doc = rows[0]["_docID"].as_str().unwrap();
                txn.add_resource_relationship(
                    "IsolatedWorkspace",
                    doc,
                    "parent",
                    "agents",
                    agent_doc,
                )
                .await?;
                let actor = identity::Did::new(agent_did)?;
                txn.add_actor_relationship("IsolatedWorkspace", doc, "writer", &actor)
                    .await?;
                txn.add_actor_relationship("IsolatedWorkspace", doc, "integrator", &actor)
                    .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .expect("publish Agent-owned workspace with native parent and roles");
}

#[nuclei::test]
async fn goal_task_workspace_activation_retry_is_idempotent() {
    let (db, _user, _client_access, behavior) =
        signed_materializer_agent("workspace-goal-retry").await;
    let (foreign_db, _foreign_user, _foreign_client_access, _foreign_behavior) =
        signed_materializer_agent("workspace-goal-foreign-owner").await;
    let workspace_owner = foreign_db.node_identity.did().to_owned();
    let agent_did = behavior.agent_did.clone();
    let agent_identity = behavior.agent_identity.clone();
    let node = db.node.clone();
    let access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        agent_did.parse().unwrap(),
        agent_identity.as_ref(),
    )
    .unwrap();
    publish_workspace_for_agent(&access, "ws-goal-retry", &workspace_owner, &agent_did).await;
    let snapshot = snapshot_with_agent_and_schedules(behavior, RapidHashMap::new());
    let (_snapshot_tx, snapshot_rx) = watch::channel(snapshot);
    let materializer = ProductionMaterializer::new(node.clone(), snapshot_rx);
    let context = writer_context("ws-goal-retry", &workspace_owner);
    let mut task = workspace_writer_task(&agent_did);
    task.goal_objective_template = Some("finish workspace change".to_string());
    task.goal_token_budget = Some(2_048);
    let fire_key = "event:trigger-workspace-goal:doc:source-workspace-goal";

    let first = materializer
        .materialize(FireMaterialization {
            task: &task,
            trigger_id: Some("trigger-workspace-goal"),
            trigger_kind: TriggerKind::Event,
            trigger_doc_id: Some("trigger-workspace-goal-doc"),
            source_doc_id: Some("source-workspace-goal"),
            correlation: Some("corr-workspace-goal"),
            trigger_context: Some(&context),
            rendered_prompt: "prompt",
            rendered_goal_objective: Some("finish workspace change"),
            durable_fire_key: fire_key,
            delivery: None,
            prepared_ids: None,
        })
        .await
        .expect("first goal-backed workspace fire");
    let retry = materializer
        .materialize(FireMaterialization {
            task: &task,
            trigger_id: Some("trigger-workspace-goal"),
            trigger_kind: TriggerKind::Event,
            trigger_doc_id: Some("trigger-workspace-goal-doc"),
            source_doc_id: Some("source-workspace-goal"),
            correlation: Some("corr-workspace-goal"),
            trigger_context: Some(&context),
            rendered_prompt: "prompt",
            rendered_goal_objective: Some("finish workspace change"),
            durable_fire_key: fire_key,
            delivery: None,
            prepared_ids: None,
        })
        .await
        .expect("activation acknowledgement retry");

    assert_eq!(retry, first);
    let rows = access.execute(r#"{ AgentRequest(filter: {workspace_id: {_eq: "ws-goal-retry"}}) {_docID request_id session_id lifecycle_state workspace_owner_node_did} }"#).await.unwrap();
    let rows = rows["data"]["AgentRequest"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "retry must reuse the staged request");
    assert_eq!(
        rows[0]["workspace_owner_node_did"].as_str(),
        Some(workspace_owner.as_str())
    );
    assert_eq!(rows[0]["lifecycle_state"].as_str(), Some("pending"));
    let session = escape_graphql_string(rows[0]["session_id"].as_str().unwrap());
    let goal = access.execute(&format!(r#"{{Goal(filter: {{session_id: {{_eq: "{session}"}}}}) {{creator_did parent_linked assignment_root_request_doc_id}}}}"#)).await.unwrap();
    assert_eq!(goal["data"]["Goal"][0]["creator_did"], agent_did);
    for case in gents_lean_vocab::families::goal_links_workspace_task_fire::cases() {
        let collection = case.input.collection.as_str();
        case.check(
            goal["data"][collection][0]["parent_linked"]
                .as_bool()
                .unwrap(),
        );
    }
    assert_eq!(
        goal["data"]["Goal"][0]["assignment_root_request_doc_id"],
        rows[0]["_docID"]
    );
    node.shutdown().await.unwrap();
}

/// `WorkspaceRebinding.tla`: a schedule's occurrence delivered again after its
/// integrator released the workspace, before the request ended.
#[nuclei::test]
async fn a_repeated_delivery_leaves_the_workspace_its_request_released() {
    let (db, _user, _client_access, behavior) =
        signed_materializer_agent("workspace-repeated").await;
    let node = db.node.clone();
    let agent_did = behavior.agent_did.clone();
    let agent_identity = behavior.agent_identity.clone();
    let owner = behavior.node_did().to_owned();
    let access = agent_access(&node, &behavior);
    publish_workspace_for_agent(&access, "ws-repeated", &owner, &agent_did).await;
    access
            .write(
                "test.seal_workspace",
                r#"mutation { update_IsolatedWorkspace(filter: {workspace_id: {_eq: "ws-repeated"}}, input: {lifecycle_state: "sealed", seal_hash: "seal"}) { _docID } }"#,
            )
            .await
            .unwrap();
    let snapshot = snapshot_with_agent_and_schedules(behavior, RapidHashMap::new());
    let (_snapshot_tx, snapshot_rx) = watch::channel(snapshot);
    let materializer = ProductionMaterializer::new(node.clone(), snapshot_rx);
    let context = serde_json::json!({"version": 1, "source_fields": {
        "workspace_id": "ws-repeated",
        "workspace_owner_node_did": owner,
        "workspace_authority": "integrate",
    }})
    .to_string();
    let task = workspace_writer_task(&agent_did);
    let deliver = async || {
        materializer
            .materialize(FireMaterialization {
                task: &task,
                trigger_id: Some("trigger-repeated"),
                trigger_kind: TriggerKind::Schedule,
                trigger_doc_id: Some("trigger-repeated-doc"),
                source_doc_id: None,
                correlation: None,
                trigger_context: Some(&context),
                rendered_prompt: "prompt",
                rendered_goal_objective: None,
                durable_fire_key: "due-2030-01-01",
                delivery: None,
                prepared_ids: None,
            })
            .await
    };
    let observe = async || {
        let response = access
            .execute("{ AgentRequest { lifecycle_state } WorkspaceBinding { lifecycle_state } }")
            .await
            .unwrap();
        let states = |collection: &str| -> Vec<String> {
            response["data"][collection]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["lifecycle_state"].as_str().unwrap().to_owned())
                .collect()
        };
        (states("AgentRequest"), states("WorkspaceBinding"))
    };

    let request_id = deliver().await.unwrap();
    let response = access
        .execute(&format!(
            "{{ AgentRequest {{ {} }} }}",
            gents_protocol::request_admission::SIGNED_REQUEST_FIELDS
        ))
        .await
        .unwrap();
    let row: gents_protocol::row::AgentRequestRow =
        serde_json::from_value(response["data"]["AgentRequest"][0].clone()).unwrap();
    let mut running = gents_session::request::lifecycle::RequestLifecycle::new_with_node_did(
        node.clone(),
        row.try_into().unwrap(),
        60,
    );
    running.bind_managed_agent(agent_identity.as_ref()).unwrap();
    assert_eq!(
        running.claim().await.unwrap(),
        gents_session::request::lifecycle::ClaimOutcome::Claimed
    );
    assert_eq!(observe().await.1, ["active"]);
    gents_session::workspace::release_writer_binding(
        &node,
        agent_identity.as_ref(),
        running.request(),
    )
    .await
    .unwrap();

    let repeated = deliver().await;
    assert!(
        matches!(
            &repeated,
            Err(MaterializeError::Duplicate(duplicate)) if duplicate.request_id == request_id
        ),
        "{repeated:?}"
    );
    assert_eq!(observe().await.1, ["released"]);
    running
        .terminalize_owned(
            gents_session::request::lifecycle::RequestTerminalOutcome::Failed,
            gents_protocol::output::TerminalOutput::NoMessage,
            Some("the run ended"),
        )
        .await
        .unwrap();
    assert_eq!(
        observe().await,
        (vec!["failed".to_owned()], vec!["released".to_owned()])
    );
}

async fn claimed_trigger_request(
    node: &Arc<defra_node::Node>,
    agent: &ResolvedAgent,
    access: &gents_store::config_client::ConfigAccess,
    request_id: &str,
    node_did: &str,
) -> gents_session::request::lifecycle::RequestLifecycle {
    create_request(
        access,
        request_id,
        node_did,
        "pending",
        "latest",
        TriggerKind::Event,
        request_id,
    )
    .await;
    let result = access
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "{}" }} }}, limit: 1) {{ {} }} }}"#,
            escape_graphql_string(request_id),
            gents_protocol::row::AGENT_REQUEST_FIELDS,
        ))
        .await
        .unwrap();
    let row: gents_protocol::row::AgentRequestRow =
        serde_json::from_value(result["data"]["AgentRequest"][0].clone()).unwrap();
    let mut lifecycle = gents_session::request::lifecycle::RequestLifecycle::new_with_node_did(
        node.clone(),
        row.try_into().unwrap(),
        60,
    );
    lifecycle
        .bind_managed_agent(agent.agent_identity.as_ref())
        .unwrap();
    assert_eq!(
        lifecycle.claim().await.unwrap(),
        gents_session::request::lifecycle::ClaimOutcome::Claimed
    );
    lifecycle
}

async fn canonical_partial_streams(
    access: &gents_store::config_client::ConfigAccess,
    row: &gents_protocol::row::AgentRequestRow,
) -> (String, String) {
    use gents_protocol::output::live::reconstruct_dense_prefix;
    use gents_protocol::output::reconstruction::ObservedSegment;
    use gents_protocol::output::rows::{decode_output_segment_row, AGENT_OUTPUT_SEGMENT_FIELDS};
    use gents_protocol::output::StreamPayload;

    let doc_id = row.doc_id.as_deref().unwrap();
    let result = access
        .execute(&format!(
            r#"{{ AgentOutputSegment(filter: {{ request_doc_id: {{ _eq: "{}" }} }}) {{ {} }} }}"#,
            escape_graphql_string(doc_id),
            AGENT_OUTPUT_SEGMENT_FIELDS,
        ))
        .await
        .unwrap();
    let segments = result["data"]["AgentOutputSegment"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| decode_output_segment_row(row).map_err(anyhow::Error::from))
        .collect::<anyhow::Result<Vec<_>>>()
        .unwrap();
    let observed = segments
        .iter()
        .map(|row| ObservedSegment {
            doc_id: &row.doc_id,
            segment: &row.segment,
        })
        .collect::<Vec<_>>();
    let mut coordinates = Vec::new();
    for segment in &segments {
        let coordinate = (&segment.segment.source, &segment.segment.writer);
        if !coordinates.contains(&coordinate) {
            coordinates.push(coordinate);
        }
    }
    let mut text = String::new();
    let mut reasoning = String::new();
    for (source, writer) in coordinates {
        let prefix = reconstruct_dense_prefix(&observed, doc_id, source, writer, None)
            .expect("superseded partial remains a valid canonical prefix");
        for stream in prefix.streams {
            match stream.declaration.payload {
                StreamPayload::Text => text.push_str(&stream.text),
                StreamPayload::Reasoning | StreamPayload::ReasoningSummary => {
                    reasoning.push_str(&stream.text)
                }
                _ => {}
            }
        }
    }
    (text, reasoning)
}

#[nuclei::test]
async fn latest_only_revokes_live_execution_and_terminalizes_response_atomically() {
    let (db, agent, access, materializer, _) =
        signed_trigger_materializer("latest-only-revokes", &["latest"]).await;
    let node = db.node.clone();
    let node_did = agent.node_did();
    for state in ["claimed", "processing"] {
        let request_id = format!("live-{state}");
        let mut lifecycle =
            claimed_trigger_request(&node, &agent, &access, &request_id, node_did).await;
        let writer = gents_session::request::streaming::DefraStreamWriter::new_for_lifecycle(
            node.clone(),
            &lifecycle,
            std::time::Duration::ZERO,
        )
        .unwrap();
        if state == "processing" {
            lifecycle.begin_owned_execution(&writer).await.unwrap();
            let doc_id = lifecycle.request().doc_id.clone();
            writer
                .start_provider_attempt(&doc_id, 0, 0, "inference.1".parse().unwrap())
                .await;
            writer
                .flush_native_partial(
                    &lifecycle,
                    &gents_protocol::message::Message::Assistant {
                        request_id: None,
                        id: None,
                        content: vec![
                            gents_protocol::message::AssistantContent::Reasoning(
                                gents_protocol::message::Reasoning::new("durable reasoning"),
                            ),
                            gents_protocol::message::AssistantContent::Text(
                                gents_protocol::message::Text::from("durable partial text"),
                            ),
                        ],
                    },
                )
                .await
                .unwrap();
        }
        let before = lifecycle.request().execution_generation.clone();
        assert_eq!(
            materializer
                .supersede_active_runtime_requests_for_trigger(node_did, "latest", None)
                .await
                .unwrap(),
            1
        );
        let result = access
            .execute(&format!(
                r#"{{
            AgentRequest(filter: {{ request_id: {{ _eq: "{request_id}" }} }}) {{
                _docID request_id node_did requester_did session_id lifecycle_state
                execution_generation terminal_output terminalized_at
            }}
        }}"#
            ))
            .await
            .unwrap();
        let data = &result["data"];
        assert_eq!(data["AgentRequest"][0]["lifecycle_state"], "superseded");
        let terminal: gents_protocol::row::AgentRequestRow =
            serde_json::from_value(data["AgentRequest"][0].clone()).unwrap();
        assert_ne!(terminal.execution_generation, before);
        assert_eq!(
            terminal.terminal_output,
            Some(gents_protocol::output::TerminalOutput::NoMessage)
        );
        if state == "processing" {
            let (text, reasoning) = canonical_partial_streams(&access, &terminal).await;
            assert_eq!(text, "durable partial text");
            assert_eq!(reasoning, "durable reasoning");
        }
        assert_eq!(
            materializer
                .supersede_active_runtime_requests_for_trigger(node_did, "latest", None)
                .await
                .unwrap(),
            0
        );
    }
}

#[nuclei::test]
async fn replayed_dispatch_matches_the_lean_replay_model() {
    for (index, case) in
        gents_lean_vocab::families::trigger_materializer_dispatch::cases::<String>()
            .into_iter()
            .enumerate()
    {
        let (_db, agent, access, materializer, snapshot) =
            signed_trigger_materializer(&format!("replay-dispatch-{index}"), &["replay-trigger"])
                .await;
        let (trigger_kind, collection, document, durable_fire_key) = match case.input.kind.as_str()
        {
            "event" => (
                TriggerKind::Event,
                "ReplayWork",
                "physical-source",
                "replayed-arrival",
            ),
            "schedule" => (
                TriggerKind::Schedule,
                "Schedule",
                "persisted-due-occurrence",
                "persisted-due-occurrence",
            ),
            other => panic!("unsupported replay kind {other}"),
        };
        let identity = gents_protocol::trigger_delivery::FireIdentity {
            owner_did: snapshot.local_did.clone(),
            trigger_id: "replay-trigger".into(),
            source_collection: collection.into(),
            source_doc_id: if case.input.admitted {
                document.into()
            } else {
                "earlier-source".into()
            },
        };
        let fire = gents_protocol::trigger_delivery::TriggerFire {
            fire_key: gents_observe::triggers::engine::durable::fire_key(&identity),
            request_id: identity.request_id(),
            identity,
            task_id: "replay-task".into(),
            session_id: "original-session".into(),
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
            created_at: "2030-01-01T00:00:00Z".into(),
        };
        access.transact_write("test.seed_committed_replay", |txn| {
            let fire = fire.clone();
            let agent_did = agent.agent_did.clone();
            Box::pin(async move {
                let request = gents_store::test_support::filed_input_in_txn(txn, "AgentRequest", serde_json::json!({
                    "request_id": fire.request_id, "node_did": fire.identity.owner_did,
                    "session_id": fire.session_id, "agent_did": agent_did, "purpose": "normal",
                    "lifecycle_state": "processing", "caused_by_trigger_id": "replay-trigger",
                    "created_at": fire.created_at
                })).await;
                assert!(gents_observe::triggers::engine::durable::stage_fire_receipt(txn, &fire).await?);
                txn.execute_with_variables("mutation($input: AgentRequestMutationInputArg!) {create_AgentRequest(input: $input) {_docID}}", &serde_json::json!({"input": request})).await?;
                Ok::<_, anyhow::Error>(())
            })
        }).await.unwrap();
        let (_, rx) = watch::channel(snapshot);
        let engine = TriggerEngine::new(rx, Arc::new(materializer));
        let mut task = resolved_task(if case.input.renders {
            "work"
        } else {
            "{{ doc.field_added_after_admission }}"
        });
        task.task_id = "replay-task".into();
        task.agent_did = agent.agent_did.clone();
        let result = engine.dispatch(FireIntent {
            trigger_id: Some("replay-trigger".into()), trigger_kind,
            task, concurrency: ConcurrencyMode::LatestOnly,
            event_vars: serde_json::json!({"source_collection":"ReplayWork", "source_doc_id":"physical-source"}),
            doc_vars: None, correlation: None, group_vars: None, trigger_context: None, args_vars: None,
            durable_fire_key: durable_fire_key.into(), pre_materialized_request_id: None,
            event_source_generation: None,
            manual_command_run: None,
            on_result: Box::new(|_| {}),
        }).await;
        let outcome = match &result {
            FireResult::Duplicate { request_id } if request_id == &fire.request_id => {
                "duplicate".to_string()
            }
            FireResult::Fired { .. } => "fired".to_string(),
            FireResult::Rejected { .. } => "rejected".to_string(),
            other => format!("{other:?}"),
        };
        let response = access
            .execute(&format!(
                "{{ AgentRequest(filter: {{request_id: {{_eq: \"{}\"}}}}) {{lifecycle_state}} }}",
                escape_graphql_string(&fire.request_id)
            ))
            .await
            .unwrap();
        case.check(
            gents_lean_vocab::families::trigger_materializer_dispatch::ReplayOutput {
                outcome,
                prior_work_kept: response["data"]["AgentRequest"][0]["lifecycle_state"]
                    == "processing",
            },
        );
    }
}

#[nuclei::test]
async fn scheduled_target_admission_is_atomic_and_recovers_same_occurrence() {
    let (db, _user, _client_access, behavior) =
        signed_materializer_agent("scheduled-target-admission").await;
    let node = db.node.clone();
    let access = agent_access(&node, &behavior);
    let owner = behavior.node_did().to_string();
    let held_agent = behavior.agent_did.clone();
    for (target, agent, closed) in [
        ("captain", held_agent.as_str(), false),
        ("wrong-agent", "other", false),
        ("closed", held_agent.as_str(), true),
        ("foreign-owner", held_agent.as_str(), false),
    ] {
        let node_did = if target == "foreign-owner" {
            "did:key:foreign"
        } else {
            owner.as_str()
        };
        access
            .transact_write("test.scheduled_target_session", |txn| {
                let owner = &owner;
                let held_agent = &held_agent;
                Box::pin(async move {
                    if agent == held_agent && node_did == owner {
                        gents_session::test_support::stage_agent_owned_session_in_txn(
                            txn,
                            node_did,
                            target,
                            Some(owner.as_str()),
                            &chrono::Utc::now().to_rfc3339(),
                        )
                        .await
                        .map(|_| ())
                    } else {
                        let input = gents_store::test_support::filed_input_in_txn(
                            txn,
                            "AgentSession",
                            serde_json::json!({
                                "session_id": target, "node_did": node_did, "agent_did": agent,
                                "requester_did": owner,
                                "created_at": chrono::Utc::now().to_rfc3339(),
                            }),
                        )
                        .await;
                        txn.execute_with_variables(
                            "mutation($input: AgentSessionMutationInputArg!) { create_AgentSession(input: $input) { _docID } }",
                            &serde_json::json!({ "input": input }),
                        )
                        .await
                        .map(|_| ())
                        .map_err(anyhow::Error::from)
                    }
                })
            })
            .await
            .unwrap();
        if closed {
            gents_session::session::close_session_with_access(
                &access,
                &owner,
                target,
                Some(&owner),
            )
            .await
            .unwrap();
        }
    }
    let mut task = resolved_task("wake {{ session.session_id }}");
    task.agent_did = held_agent.clone();
    for target in [
        "captain",
        "wrong-agent",
        "closed",
        "missing",
        "foreign-owner",
    ] {
        let trigger = format!("wake-{target}");
        let mut schedule = resolved_schedule(&trigger, task.clone());
        schedule.session_id_template = Some(target.into());
        schedule.concurrency = ConcurrencyMode::QueuedSerial;
        let snapshot = snapshot_with_agent_and_schedules(
            behavior.clone(),
            RapidHashMap::from_iter([(trigger.clone(), schedule)]),
        );
        let (tx, rx) = watch::channel(snapshot);
        let materializer = Arc::new(ProductionMaterializer::new(node.clone(), rx.clone()));
        let engine = TriggerEngine::new(rx, materializer.clone());
        let identity = gents_protocol::trigger_delivery::FireIdentity {
            owner_did: owner.clone(),
            trigger_id: trigger.clone(),
            source_collection: "Schedule".into(),
            source_doc_id: "due-2030-01-01".into(),
        };
        let intent = || FireIntent {
            trigger_id: Some(trigger.clone()),
            trigger_kind: TriggerKind::Schedule,
            task: task.clone(),
            concurrency: ConcurrencyMode::QueuedSerial,
            event_vars: serde_json::json!({}),
            doc_vars: None,
            correlation: None,
            group_vars: None,
            trigger_context: None,
            args_vars: None,
            durable_fire_key: "due-2030-01-01".into(),
            pre_materialized_request_id: None,
            event_source_generation: None,
            manual_command_run: None,
            on_result: Box::new(|_| {}),
        };
        let first = engine.dispatch(intent()).await;
        if target == "captain" {
            assert!(
                matches!(first, FireResult::Fired { ref request_id } if request_id == &identity.request_id()),
                "{first:?}"
            );
            let mut queued = intent();
            queued.durable_fire_key = "due-2030-01-01-second".into();
            let queued_id = gents_protocol::trigger_delivery::FireIdentity {
                source_doc_id: queued.durable_fire_key.clone(),
                ..identity.clone()
            }
            .request_id();
            assert!(matches!(
                engine.dispatch(queued).await,
                FireResult::Fired { .. }
            ));
            let response = access
                .execute(&format!(
                    "{{ AgentRequest {{ {} }} }}",
                    gents_protocol::row::AGENT_REQUEST_FIELDS
                ))
                .await
                .unwrap();
            let rows: Vec<gents_protocol::row::AgentRequestRow> =
                serde_json::from_value(response["data"]["AgentRequest"].clone()).unwrap();
            let mut claim_owners = Vec::new();
            for case in gents_lean_vocab::families::trigger_delivery_queue_dispatch_claims::cases()
            {
                let request_id = match case.input.identity.source_doc_id.as_str() {
                    "a" => identity.request_id(),
                    "b" => queued_id.clone(),
                    other => panic!("the dispatched pair has no fire for modeled document {other}"),
                };
                let row = rows
                    .iter()
                    .find(|row| row.request_id == request_id)
                    .unwrap()
                    .clone();
                let request = gents_protocol::row::AgentRequest::try_from(row).unwrap();
                let mut lifecycle =
                    gents_session::request::lifecycle::RequestLifecycle::new_with_execution_binding(
                        node.clone(),
                        request,
                        60,
                        gents_session::request::lifecycle::ExecutionOrigin::Scheduled,
                        "test-backend",
                    );
                lifecycle
                    .bind_managed_agent(behavior.agent_identity.as_ref())
                    .unwrap();
                let now = chrono::Utc::now();
                let claimed = lifecycle
                    .claim_pending_durable_with_inputs(
                        || now,
                        || (now, uuid::Uuid::new_v4().to_string()),
                    )
                    .await
                    .unwrap()
                    .was_claimed();
                case.check(
                    gents_lean_vocab::families::trigger_delivery_queue_dispatch_claims::QueueClaimOutput {
                        can_claim: claimed,
                    },
                );
                if claimed {
                    claim_owners.push(lifecycle);
                }
            }
            tx.send(snapshot_with_agent_and_schedules(
                behavior.clone(),
                RapidHashMap::new(),
            ))
            .unwrap();
            let replay = engine.dispatch(intent()).await;
            assert!(
                matches!(&replay, FireResult::Duplicate { request_id } if request_id == &identity.request_id()),
                "{replay:?}"
            );
        } else {
            assert!(
                matches!(
                    first,
                    FireResult::Errored { .. } | FireResult::Rejected { .. }
                ),
                "{first:?}"
            );
        }
        let response = access.execute(&format!(r#"{{ TriggerFire(filter: {{fire_key: {{_eq: "{}"}}}}) {{ request_id queued_serial }} AgentRequest(filter: {{request_id: {{_eq: "{}"}}}}) {{ session_id caused_by_trigger_kind content }} }}"#,
            escape_graphql_string(&identity.fire_key()), escape_graphql_string(&identity.request_id()))).await.unwrap();
        let data = &response["data"];
        let expected = usize::from(target == "captain");
        assert_eq!(data["TriggerFire"].as_array().unwrap().len(), expected);
        assert_eq!(data["AgentRequest"].as_array().unwrap().len(), expected);
        if expected == 1 {
            let request = &data["AgentRequest"][0];
            assert_eq!(request["session_id"], "captain");
            assert_eq!(request["caused_by_trigger_kind"], "schedule");
            assert_eq!(data["TriggerFire"][0]["queued_serial"], true);
            assert_eq!(
                request["content"],
                "[scheduled trigger:wake-captain · task:t1 · at:]\n\nwake captain"
            );
        }
    }
}

/// Requests staged for one shared workspace, as a trigger fire leaves them
/// before their workspace is bound.
struct StagedWriters {
    db: gents_store::test_support::TestStore,
    behavior: Arc<ResolvedAgent>,
    access: gents_store::config_client::ConfigAccess,
    user_access: gents_store::config_client::ConfigAccess,
    lineage: gents_session::request::lifecycle::WorkspaceLineage,
    requests: Vec<gents_protocol::request_lifecycle::EnqueuedAgentRequest>,
}

impl StagedWriters {
    async fn new() -> Self {
        use gents_session::request::lifecycle::materialize::{
            write_pending_agent_request_with_identity, PendingAgentRequest, PendingRequestIdentity,
        };
        let (db, _user, user_access, behavior) =
            signed_materializer_agent("workspace-admission-race").await;
        let node = db.node.clone();
        let agent_did = behavior.agent_did.clone();
        let owner = behavior.node_did().to_owned();
        let access = agent_access(&node, &behavior);
        publish_workspace_for_agent(&access, "ws-race", &owner, &agent_did).await;
        let lineage = gents_session::request::lifecycle::WorkspaceLineage {
            workspace_id: Some("ws-race".into()),
            workspace_owner_node_did: Some(owner.clone()),
            workspace_authority: Some("readWrite".into()),
            workspace_seal_hash: None,
        };
        let mut requests = Vec::new();
        for request_id in ["writer-a", "writer-b"] {
            let written = write_pending_agent_request_with_identity(
                &node,
                agent_did.parse().unwrap(),
                PendingAgentRequest {
                    node_did: &owner,
                    agent_did: &agent_did,
                    content: "patch",
                    execution_origin: gents_session::request::lifecycle::ExecutionOrigin::Scheduled,
                    trigger_lineage: gents_session::request::lifecycle::TriggerLineage {
                        trigger_id: Some("latest".into()),
                        trigger_kind: Some("schedule".into()),
                        source_doc_id: None,
                        correlation: None,
                        trigger_context: None,
                    },
                    conversation_title: Some("writer"),
                    workspace_lineage: Some(&lineage),
                    requester_did: None,
                    trigger_doc_id: Some("latest-doc"),
                },
                PendingRequestIdentity {
                    request_id: Some(request_id),
                    ..Default::default()
                },
                Some(behavior.agent_identity.as_ref()),
            )
            .await
            .unwrap();
            requests.push(written.request);
        }
        Self {
            db,
            behavior,
            access,
            user_access,
            lineage,
            requests,
        }
    }

    async fn admit(&self, index: usize) -> anyhow::Result<bool> {
        gents_session::workspace::materialize_workspace_binding(
            &self.db.node,
            &self.requests[index].request_id,
            &self.requests[index].doc_id,
            self.behavior.agent_identity.as_ref(),
            &self.lineage,
        )
        .await
        .map(|admission| admission == gents_session::workspace::WorkspaceAdmission::Admitted)
    }

    async fn interrupt(&self, index: usize) {
        gents_session::request::interrupt::interrupt_request(
            &self.db.node,
            self.behavior.agent_identity.as_ref(),
            &self.requests[index].request_id,
        )
        .await
        .unwrap();
    }

    async fn observe(&self, index: usize) -> (String, Vec<String>) {
        let id = &self.requests[index].request_id;
        let response = self
            .access
            .execute(&format!(
                r#"{{ AgentRequest(filter: {{request_id: {{_eq: "{id}"}}}}) {{ lifecycle_state }} WorkspaceBinding(filter: {{request_id: {{_eq: "{id}"}}}}) {{ lifecycle_state }} }}"#
            ))
            .await
            .unwrap();
        let states = |collection: &str| -> Vec<String> {
            response["data"][collection]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["lifecycle_state"].as_str().unwrap().to_owned())
                .collect()
        };
        (states("AgentRequest").remove(0), states("WorkspaceBinding"))
    }

    /// Claims the first request with no binding ever made, as a request
    /// admitted without staging runs (a Goal's continuation). The caller holds
    /// the execution, whose lease is not renewed: a renewal, or the drop that
    /// gives the lease up, writes the request and would hide a missing conflict.
    async fn run_unbound(&self) -> gents_session::request::lifecycle::RequestLifecycle {
        self.access
            .write(
                "test.admit_unstaged",
                r#"mutation { update_AgentRequest(filter: {request_id: {_eq: "writer-a"}}, input: {lifecycle_state: "pending"}) { _docID } }"#,
            )
            .await
            .unwrap();
        let response = self
            .access
            .execute(&format!(
                r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ {} }} }}"#,
                self.requests[0].doc_id,
                gents_protocol::request_admission::SIGNED_REQUEST_FIELDS
            ))
            .await
            .unwrap();
        let row: gents_protocol::row::AgentRequestRow =
            serde_json::from_value(response["data"]["AgentRequest"][0].clone()).unwrap();
        let mut lifecycle = gents_session::request::lifecycle::RequestLifecycle::new_with_node_did(
            self.db.node.clone(),
            row.try_into().unwrap(),
            60,
        );
        lifecycle
            .bind_managed_agent(self.behavior.agent_identity.as_ref())
            .unwrap();
        assert_eq!(
            lifecycle.claim().await.unwrap(),
            gents_session::request::lifecycle::ClaimOutcome::Claimed
        );
        lifecycle.drop_renewal_task();
        assert_eq!(self.observe(0).await, ("claimed".to_owned(), vec![]));
        lifecycle
    }

    async fn supersede(&self) {
        let node_did = self.behavior.node_did();
        let superseded = self
            .access
            .transact_write("test.supersede", |txn| {
                Box::pin(async move {
                    gents_observe::triggers::engine::durable::supersede_trigger_requests_in_txn(
                        txn,
                        node_did,
                        "latest",
                        Some("writer-b"),
                    )
                    .await
                })
            })
            .await
            .unwrap();
        assert_eq!(superseded, 1);
    }

    async fn expire_lease(&self) {
        self.access
            .write(
                "test.expire_lease",
                r#"mutation { update_AgentRequest(filter: {request_id: {_eq: "writer-a"}}, input: {execution_lease_expires_at: "2000-01-01T00:00:00Z"}) { _docID } }"#,
            )
            .await
            .unwrap();
    }

    async fn recover_expired(&self) {
        let report =
            gents_session::request::lifecycle::RequestLifecycle::recover_all_with_identities(
                &self.db.node,
                self.behavior.node_did(),
                std::slice::from_ref(&self.behavior.agent_identity),
            )
            .await
            .unwrap();
        assert_eq!(report.requests_recovered, 1, "{report:?}");
    }
}

/// Two ReadWrite admissions of one workspace, the second committing inside the
/// first's open transaction (after its first write, before its commit): both
/// write the workspace's `binding_revision`, so the first aborts at its commit,
/// runs again over the second's binding and is refused. One writer is bound.
#[nuclei::test]
async fn concurrent_exclusive_admissions_of_one_workspace_bind_one_writer() {
    let staged = StagedWriters::new().await;
    let second = Mutex::new(None);
    let (first, paused) =
        gents_store::config_client::ConfigApplyTxn::with_concurrent_write_before_commit(
            staged.admit(0),
            async { *second.lock().unwrap() = Some(staged.admit(1).await) },
        )
        .await;
    assert!(paused, "the first admission wrote before its commit");
    second
        .into_inner()
        .unwrap()
        .expect("the second admission ran inside the first's transaction")
        .expect("the second admission commits first");
    let refused = first.expect_err("the first admission is refused over the second's binding");
    assert!(
        refused
            .to_string()
            .contains("unique Active ReadWrite binding already exists"),
        "{refused:#}"
    );
    let response = staged
        .access
        .execute(r#"{ WorkspaceBinding(filter: {workspace_id: {_eq: "ws-race"}}) { request_id authority lifecycle_state } }"#)
        .await
        .unwrap();
    let bindings = response["data"]["WorkspaceBinding"].as_array().unwrap();
    assert_eq!(bindings.len(), 1, "{bindings:?}");
    assert_eq!(bindings[0]["request_id"], "writer-b");
}

#[nuclei::test]
async fn a_stopped_staged_request_never_starts_or_takes_its_workspace() {
    for drained in [false, true] {
        let staged = StagedWriters::new().await;
        if drained {
            let session = &staged.requests[0].session_id;
            let node_did = staged.behavior.node_did();
            let requester = staged.behavior.agent_did.as_str();
            let drained = staged
                .access
                .transact_write("test.staged_drain", |txn| {
                    Box::pin(async move {
                        gents_session::request::lifecycle::queue::drain_all_pending_session_requests_in_txn(
                            txn, session, node_did, Some(requester), "session stopped",
                        )
                        .await
                    })
                })
                .await
                .unwrap();
            assert_eq!(drained, ["writer-a"]);
        } else {
            staged.interrupt(0).await;
        }
        staged.admit(0).await.unwrap();
        assert_eq!(
            staged.observe(0).await,
            ("interrupted".to_owned(), vec![]),
            "drained: {drained}"
        );

        staged.admit(1).await.unwrap();
        assert_eq!(
            staged.observe(1).await,
            ("pending".to_owned(), vec!["active".to_owned()]),
            "drained: {drained}"
        );
    }
}

/// The binding and the activation share one transaction: a failure of any
/// write leaves the request staged with no binding (`WorkspaceStaging.tla`,
/// `SplitActivation`).
#[nuclei::test]
async fn the_binding_and_the_activation_roll_back_together() {
    let staged = StagedWriters::new().await;
    let (_, mutations) =
        gents_store::config_client::ConfigApplyTxn::assert_every_mutation_rolls_back(
            || staged.admit(0),
            || staged.observe(0),
        )
        .await;
    assert!(mutations >= 2, "the binding and the activation both write");
    assert_eq!(
        staged.observe(0).await,
        ("pending".to_owned(), vec!["active".to_owned()])
    );
}

#[nuclei::test]
async fn a_user_interrupt_releases_the_workspace_of_a_bound_request() {
    let staged = StagedWriters::new().await;
    staged.admit(0).await.unwrap();
    gents_session::request::interrupt::interrupt_request_by_doc_id_with_access(
        &staged.user_access,
        &staged.requests[0].doc_id,
        staged.behavior.node_did(),
        Some(&staged.behavior.agent_did),
    )
    .await
    .unwrap();
    assert_eq!(
        staged.observe(0).await,
        ("interrupted".to_owned(), vec!["released".to_owned()])
    );
}

#[nuclei::test]
async fn a_superseded_bound_request_releases_its_workspace() {
    let staged = StagedWriters::new().await;
    staged.admit(0).await.unwrap();
    staged.supersede().await;
    assert_eq!(
        staged.observe(0).await,
        ("superseded".to_owned(), vec!["released".to_owned()])
    );
}

/// `WorkspaceStaging.tla`: whichever of the two commits inside the other's
/// open transaction, the request ends and holds no workspace.
#[nuclei::test]
async fn an_interrupt_racing_the_workspace_binding_leaves_nothing_active() {
    use gents_store::config_client::ConfigApplyTxn;

    let staged = StagedWriters::new().await;
    let (admitted, paused) =
        ConfigApplyTxn::with_concurrent_write_before_commit(staged.admit(0), staged.interrupt(0))
            .await;
    assert!(paused, "the admission wrote before its commit");
    admitted.unwrap();
    assert_eq!(staged.observe(0).await, ("interrupted".to_owned(), vec![]));

    let ((), paused) =
        ConfigApplyTxn::with_concurrent_write_before_commit(staged.interrupt(1), async {
            assert!(
                staged.admit(1).await.unwrap(),
                "the staged request is bound"
            );
        })
        .await;
    assert!(paused, "the interrupt wrote before its commit");
    assert_eq!(
        staged.observe(1).await,
        ("interrupted".to_owned(), vec!["released".to_owned()])
    );
}

/// `WorkspaceStaging.tla`, `UnfencedBinding`: a request that runs unbound is
/// bound by its own execution, and a supersession that looked for a binding
/// first still conflicts with it.
#[nuclei::test]
async fn a_supersession_racing_the_binding_of_a_running_request_leaves_nothing_active() {
    use gents_store::config_client::ConfigApplyTxn;

    let staged = StagedWriters::new().await;
    let _running = staged.run_unbound().await;
    let ((), paused) =
        ConfigApplyTxn::with_concurrent_write_before_commit(staged.supersede(), async {
            assert!(
                staged.admit(0).await.unwrap(),
                "the running request is bound"
            );
        })
        .await;
    assert!(paused, "the end wrote before its commit");
    assert_eq!(
        staged.observe(0).await,
        ("superseded".to_owned(), vec!["released".to_owned()])
    );

    let staged = StagedWriters::new().await;
    let _running = staged.run_unbound().await;
    let (admitted, paused) =
        ConfigApplyTxn::with_concurrent_write_before_commit(staged.admit(0), staged.supersede())
            .await;
    assert!(paused, "the binding wrote before its commit");
    assert!(!admitted.unwrap(), "the ended request is not bound");
    assert_eq!(staged.observe(0).await, ("superseded".to_owned(), vec![]));
}

/// `WorkspaceStaging.tla`, `UnfencedBinding`: as for a supersession, when the
/// running request's lease expired.
#[nuclei::test]
async fn a_recovery_racing_the_binding_of_a_running_request_leaves_nothing_active() {
    use gents_store::config_client::ConfigApplyTxn;

    let staged = StagedWriters::new().await;
    let _running = staged.run_unbound().await;
    staged.expire_lease().await;
    let ((), paused) =
        ConfigApplyTxn::with_concurrent_write_before_commit(staged.recover_expired(), async {
            assert!(
                staged.admit(0).await.unwrap(),
                "the running request is bound"
            );
        })
        .await;
    assert!(paused, "the end wrote before its commit");
    assert_eq!(
        staged.observe(0).await,
        ("failed".to_owned(), vec!["released".to_owned()])
    );

    let staged = StagedWriters::new().await;
    let _running = staged.run_unbound().await;
    staged.expire_lease().await;
    let (admitted, paused) = ConfigApplyTxn::with_concurrent_write_before_commit(
        staged.admit(0),
        staged.recover_expired(),
    )
    .await;
    assert!(paused, "the binding wrote before its commit");
    assert!(!admitted.unwrap(), "the ended request is not bound");
    assert_eq!(staged.observe(0).await, ("failed".to_owned(), vec![]));
}

#[nuclei::test]
async fn co_tenant_same_logical_trigger_id_persists_logical_ids_without_collision() {
    use gents_protocol::trigger_delivery::{
        scoped_automation_key, verified_task_fire, FireIdentity,
    };
    use gents_store::identity::NodeIdentity;

    let (db, user, client_access, agent_a) = signed_materializer_agent("co-tenant-trigger-a").await;
    let binding_b = gents_store::identity::provision_agent_identity_authorized(
        &db.node,
        db.node_identity.as_ref(),
        &identity::Did::new(user.did()).unwrap(),
    )
    .await
    .unwrap();
    let owner = db.node_identity.did().to_owned();
    gents_inference::test_support::install_test_agent_binding_with_access(
        &owner,
        "co-tenant-trigger-b",
        &binding_b,
        &client_access,
    )
    .await;
    let mut agent_b = (*agent_a).clone();
    agent_b.agent_did = binding_b.agent_did.clone();
    agent_b.agent_identity =
        gents_store::identity::resolve_agent_identity(db.node_identity.as_ref(), &binding_b)
            .unwrap();
    let agent_b = Arc::new(agent_b);

    let logical_trigger = "weekly-digest";
    let key_a = scoped_automation_key("tenant-a", logical_trigger);
    let key_b = scoped_automation_key("tenant-b", logical_trigger);

    let mut task_a = resolved_task("digest-task");
    task_a.task_id = "digest-task".into();
    task_a.agent_did = agent_a.agent_did.clone();
    task_a.prompt_template = "Digest for {{ event.trigger_id }}".into();
    let mut task_b = resolved_task("digest-task");
    task_b.task_id = "digest-task".into();
    task_b.agent_did = agent_b.agent_did.clone();
    task_b.prompt_template = "Digest for {{ event.trigger_id }}".into();

    let mut schedule_a = resolved_schedule_with_concurrency(
        "digest-schedule",
        task_a.clone(),
        ConcurrencyMode::Serial,
    );
    schedule_a.session_id_template = Some("tenant-a-digest-session".into());
    schedule_a.create_session = true;
    let mut schedule_b = resolved_schedule_with_concurrency(
        "digest-schedule",
        task_b.clone(),
        ConcurrencyMode::Serial,
    );
    schedule_b.session_id_template = Some("tenant-b-digest-session".into());
    schedule_b.create_session = true;

    let schedules =
        RapidHashMap::from_iter([(key_a.clone(), schedule_a), (key_b.clone(), schedule_b)]);
    let snapshot = Arc::new(
        ResolvedRuntimeSnapshot::from_parts_with_admission_configs(
            agent_a.agent_did.clone(),
            vec![
                with_default_tools(agent_a.clone()),
                with_default_tools(agent_b.clone()),
            ],
            RapidHashMap::new(),
            RapidHashMap::new(),
            RapidHashMap::new(),
        )
        .with_automation(gents_documents::automation::ResolvedAutomation {
            schedules,
            ..Default::default()
        })
        .with_node(agent_a.node.clone())
        .with_local_did(owner.clone())
        .activate(1, RapidHashMap::new()),
    );
    let (_tx, rx) = watch::channel(snapshot);
    let materializer = Arc::new(ProductionMaterializer::new(db.node.clone(), rx.clone()));
    let engine = TriggerEngine::new(rx, materializer.clone());

    let occurrence_at = "2026-12-13T05:00:00Z";
    let occ_a = gents_protocol::trigger_delivery::schedule_occurrence_key(&key_a, occurrence_at);
    let occ_b = gents_protocol::trigger_delivery::schedule_occurrence_key(&key_b, occurrence_at);
    let id_a = FireIdentity::schedule(&owner, &key_a, &occ_a);
    let id_b = FireIdentity::schedule(&owner, &key_b, &occ_b);
    assert_ne!(id_a.fire_key(), id_b.fire_key());
    assert_ne!(id_a.request_id(), id_b.request_id());
    assert_ne!(id_a.session_id(), id_b.session_id());

    let make_intent =
        |scoped_key: &str, task: gents_documents::automation::ResolvedTask, occ: &str| FireIntent {
            trigger_id: Some(scoped_key.to_owned()),
            trigger_kind: TriggerKind::Schedule,
            task,
            concurrency: ConcurrencyMode::Serial,
            event_vars: serde_json::json!({
                "fired_at": occurrence_at,
                "trigger_id": logical_trigger,
                "trigger_kind": "schedule",
            }),
            doc_vars: None,
            correlation: None,
            group_vars: None,
            trigger_context: None,
            args_vars: None,
            durable_fire_key: occ.to_owned(),
            pre_materialized_request_id: None,
            event_source_generation: None,
            manual_command_run: None,
            on_result: Box::new(|_| {}),
        };

    let (res_a, res_b) = futures::future::join(
        engine.dispatch(make_intent(&key_a, task_a, &occ_a)),
        engine.dispatch(make_intent(&key_b, task_b, &occ_b)),
    )
    .await;
    let req_a = match res_a {
        FireResult::Fired { request_id } => request_id,
        other => panic!("tenant-a fire should succeed, got {other:?}"),
    };
    let req_b = match res_b {
        FireResult::Fired { request_id } => request_id,
        other => panic!("tenant-b fire should succeed, got {other:?}"),
    };
    assert_eq!(req_a, id_a.request_id());
    assert_eq!(req_b, id_b.request_id());
    assert_ne!(req_a, req_b);

    let access_a = agent_access(&db.node, &agent_a);
    let access_b = agent_access(&db.node, &agent_b);

    for (label, access, expected_req, expected_session, expected_key, other_req, other_key) in [
        (
            "tenant-a",
            &access_a,
            req_a.as_str(),
            "tenant-a-digest-session",
            id_a.fire_key(),
            req_b.as_str(),
            id_b.fire_key(),
        ),
        (
            "tenant-b",
            &access_b,
            req_b.as_str(),
            "tenant-b-digest-session",
            id_b.fire_key(),
            req_a.as_str(),
            id_a.fire_key(),
        ),
    ] {
        let query = r#"{
            AgentRequest { request_id session_id caused_by_trigger_id caused_by_trigger_kind content }
            TriggerFire { fire_key trigger_id task_id request_id session_id source_collection source_doc_id }
        }"#;
        let data = &access.execute(query).await.unwrap()["data"];
        let requests = data["AgentRequest"].as_array().unwrap();
        let fires = data["TriggerFire"].as_array().unwrap();
        assert_eq!(
            requests.len(),
            1,
            "{label} should see only its own request: {requests:?}"
        );
        assert_eq!(
            fires.len(),
            1,
            "{label} should see only its own TriggerFire: {fires:?}"
        );

        let req = &requests[0];
        assert_eq!(req["request_id"].as_str(), Some(expected_req));
        assert_eq!(req["caused_by_trigger_id"].as_str(), Some(logical_trigger));
        let content = req["content"].as_str().unwrap();
        assert!(
            content.starts_with("[scheduled trigger:weekly-digest · task:digest-task · "),
            "{label} prompt header leaked scoped prefix: {content:?}"
        );
        assert!(
            !content.contains("tenant-a::") && !content.contains("tenant-b::"),
            "{label} prompt leaked tenant prefix: {content:?}"
        );
        let row: gents_protocol::row::AgentRequestRow =
            serde_json::from_value(req.clone()).unwrap();
        assert_eq!(
            gents_observe::triggers::engine::trigger_display_body(&row),
            Some("Digest for weekly-digest")
        );

        let fire = &fires[0];
        assert_eq!(fire["trigger_id"].as_str(), Some(logical_trigger));
        assert_eq!(fire["fire_key"].as_str(), Some(expected_key.as_str()));
        assert_eq!(fire["request_id"].as_str(), Some(expected_req));
        assert_eq!(
            verified_task_fire(
                fire,
                &owner,
                expected_session,
                expected_req,
                logical_trigger
            ),
            Some((expected_key.as_str(), "digest-task")),
            "{label} persisted TriggerFire must verify with logical trigger_id"
        );

        let cross_query = format!(
            r#"{{
                AgentRequest(filter: {{ request_id: {{ _eq: "{}" }} }}) {{ request_id }}
                TriggerFire(filter: {{ fire_key: {{ _eq: "{}" }} }}) {{ fire_key }}
            }}"#,
            escape_graphql_string(other_req),
            escape_graphql_string(&other_key),
        );
        let cross = &access.execute(&cross_query).await.unwrap()["data"];
        assert!(
            cross["AgentRequest"].as_array().unwrap().is_empty(),
            "{label} must not see co-tenant AgentRequest: {cross:?}"
        );
        assert!(
            cross["TriggerFire"].as_array().unwrap().is_empty(),
            "{label} must not see co-tenant TriggerFire: {cross:?}"
        );
    }

    // Tenant A's active request for "weekly-digest" gates Tenant A, NEVER Tenant B!
    assert!(materializer
        .has_active_runtime_request_for_trigger(&owner, &key_a, None)
        .await
        .unwrap());
    assert!(
        !materializer
            .has_active_runtime_request_for_trigger(&owner, &key_b, Some(&req_b))
            .await
            .unwrap(),
        "Tenant A's active request for weekly-digest must NOT block Tenant B"
    );

    // Superseding Tenant A affects ONLY Tenant A's request, leaving Tenant B pending.
    let superseded = materializer
        .supersede_active_runtime_requests_for_trigger(&owner, &key_a, None)
        .await
        .unwrap();
    assert_eq!(superseded, 1);
    assert!(!materializer
        .has_active_runtime_request_for_trigger(&owner, &key_a, None)
        .await
        .unwrap());
    assert!(
        materializer
            .has_active_runtime_request_for_trigger(&owner, &key_b, None)
            .await
            .unwrap(),
        "Tenant B's active request must remain unaffected by Tenant A supersession"
    );

    let budget_reason =
        gents_observe::triggers::engine::durable::budget_stop_reason(id_a.logical_trigger_id(), 5);
    assert!(
        budget_reason.contains("Trigger weekly-digest") && !budget_reason.contains("tenant-a::"),
        "budget stop reason leaked tenant prefix: {budget_reason}"
    );
}
