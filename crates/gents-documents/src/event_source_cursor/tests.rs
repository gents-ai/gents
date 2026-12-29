use super::*;
use crate::event_consumer::{
    exclude_arrival, load_or_seed_for_source, load_or_seed_for_source_with_node_binding,
};
use crate::test_support::event_cursor::{
    create_source, cursor, fixture, publish, source, trigger, trigger_consumer,
};
use crate::DesiredStateApplyPlan;
use gents_store::test_support::PIN_FIXED_DID;

#[test]
fn callback_checkpoint_claim_markers_match_lean() {
    gents_lean_vocab::families::household_callback_claim_recorded::replay(|case| {
        let row = json!({
            "claimed_at": case.claim_time.then_some("2024-01-01T00:00:00Z"),
            "claimed_callback": case.retained_configuration.then_some("{}"),
        });
        callback_claim_recorded(&row)
    });
}

#[test]
fn read_access_probe_decisions_match_lean() {
    gents_lean_vocab::families::event_delivery_read_access_classify_probe::replay(|i| {
        classify_probe(i.policy_protected, i.has_filter, i.visible, i.matched)
    });
    gents_lean_vocab::families::event_delivery_read_access_probe_action::replay(|i| {
        probe_action(i.source_probe_outcome)
    });
    gents_lean_vocab::families::event_delivery_read_access_cursor_may_advance::replay(|i| {
        cursor_may_advance(i.all_visible, i.outcome, i.admitted)
    });
}

#[test]
fn multi_tenant_actor_probe_decision_matches_lean() {
    use gents_lean_vocab::families::conformance_multi_tenant_probe_decide_actor_probe as fam;
    fam::replay(|i: &fam::Input<ProbeMode, ProbeOutcomeKind>| {
        decide_actor_probe(
            i.mode,
            i.actor_tenant_active,
            i.source_tenant_active,
            i.already_seen,
            i.suppressed_at_current_rev,
            i.outcome,
        )
    });
}

#[test]
fn multi_tenant_probe_cursor_prefix_matches_lean() {
    use gents_lean_vocab::families::multi_tenant_probe_cursor_prefix as fam;
    fam::replay(|i: &fam::CursorPrefixInput| {
        let outcome1 = match i.doc1_outcome.as_str() {
            "visible_match" => ProbeOutcomeKind::VisibleMatch,
            "visible_miss" => ProbeOutcomeKind::VisibleMiss,
            "transient" => ProbeOutcomeKind::TransientError,
            _ => ProbeOutcomeKind::NotVisibleToActor,
        };
        let obs1 = step_doc_observation(
            ProbeMode::BoundedAtAuthRev,
            i.actor_tenant_active,
            true,
            DocObservation::default(),
            0,
            outcome1,
            outcome1 == ProbeOutcomeKind::VisibleMatch,
        );
        let mut obs_repeat = obs1;
        for _ in 0..3 {
            obs_repeat = step_doc_observation(
                ProbeMode::BoundedAtAuthRev,
                i.actor_tenant_active,
                true,
                obs_repeat,
                0,
                outcome1,
                false,
            );
        }
        let obs2 = if i.doc2_delivered {
            step_doc_observation(
                ProbeMode::BoundedAtAuthRev,
                i.actor_tenant_active,
                true,
                DocObservation::default(),
                0,
                ProbeOutcomeKind::VisibleMatch,
                true,
            )
        } else {
            DocObservation::default()
        };
        let journal = if i.partial_slice {
            vec![ArrivalSlot {
                pos: 2,
                doc_id: "d2".to_owned(),
            }]
        } else {
            vec![
                ArrivalSlot {
                    pos: 1,
                    doc_id: "d1".to_owned(),
                },
                ArrivalSlot {
                    pos: 2,
                    doc_id: "d2".to_owned(),
                },
            ]
        };
        let cursor_before = advance_cursor_prefix(
            |d| match d {
                "d1" => obs_repeat.seen,
                "d2" => obs2.seen,
                _ => false,
            },
            0,
            &journal,
        );
        let obs_after = if i.doc1_rev_bump {
            step_doc_observation(
                ProbeMode::BoundedAtAuthRev,
                i.actor_tenant_active,
                true,
                obs_repeat.clone(),
                1,
                ProbeOutcomeKind::VisibleMatch,
                true,
            )
        } else {
            obs_repeat.clone()
        };
        let cursor_after = advance_cursor_prefix(
            |d| match d {
                "d1" => obs_after.seen,
                "d2" => obs2.seen,
                _ => false,
            },
            cursor_before,
            &journal,
        );
        fam::CursorPrefixOutcome {
            suppressed_at_rev0: obs_repeat.is_suppressed_at(0),
            defer_count: obs_repeat.defer_count,
            probe_count_after_repeat: obs_repeat.probe_count,
            delivered_after_bump: obs_after.admitted,
            cursor_before_bump: cursor_before,
            cursor_after_bump: cursor_after,
        }
    });
}

#[nuclei::test]
async fn held_agent_cursor_seed_uses_runtime_observed_node_binding() -> Result<()> {
    let fixture = fixture(false)
        .await
        .context("build the held-Agent cursor fixture")?;
    let agent = &fixture.agent;
    let hidden = agent.execute("{ Node { _docID } }").await?;
    assert!(hidden["data"]["Node"].as_array().unwrap().is_empty());
    let node = fixture.user.execute("{ Node { _docID node_did } }").await?;
    let node_doc = node["data"]["Node"][0]["_docID"]
        .as_str()
        .context("fixture Node has no physical ID")?
        .to_owned();
    let binding = super::super::ConfigurationNodeBinding {
        node_did: identity::Did::new(PIN_FIXED_DID)?,
        doc_id: node_doc,
        enabled: true,
        default_agent_did: None,
    };
    let without_binding = agent
        .transact_write("test.cursor.no_node_binding", |txn| {
            Box::pin(async move {
                load_or_seed_for_source(txn, PIN_FIXED_DID, &trigger_consumer(), "WorkB").await
            })
        })
        .await;
    assert!(
        without_binding.is_err(),
        "the Agent cannot substitute for the Node"
    );
    let agent_did = fixture.agent_identity.did().to_owned();
    let record = agent
        .transact_write("test.cursor.held_node_binding", |txn| {
            let binding = &binding;
            let agent_did = &agent_did;
            Box::pin(async move {
                assert_eq!(txn.actor_did(), Some(agent_did.as_str()));
                load_or_seed_for_source_with_node_binding(
                    txn,
                    PIN_FIXED_DID,
                    &trigger_consumer(),
                    "WorkB",
                    Some(binding),
                )
                .await
            })
        })
        .await
        .context("seed a cursor using the held Node binding")?;
    assert!(!record.doc_id.is_empty());
    assert_eq!(record.cursor.source_collection, "WorkB");
    assert_eq!(cursor(agent, "WorkB").await?, record.cursor.after);

    let mut new_source = source("WorkA");
    new_source.add["event_source_id"] = json!("source-agent-created");
    new_source.update["event_source_id"] = json!("source-agent-created");
    let mut new_trigger = trigger(false);
    new_trigger.add["trigger_id"] = json!("trigger-agent-created");
    new_trigger.update["trigger_id"] = json!("trigger-agent-created");
    new_trigger.add["source"]["event_source_id"] = json!("source-agent-created");
    new_trigger.update["source"]["event_source_id"] = json!("source-agent-created");
    let plan = DesiredStateApplyPlan::new(vec![new_source, new_trigger])?;
    agent
        .transact_write("test.cursor.agent_trigger", |txn| {
            let plan = &plan;
            let binding = &binding;
            Box::pin(async move {
                crate::apply_desired_state_plan_with_node_binding(
                    txn,
                    plan,
                    Some(binding),
                    &crate::test_support::AdmitAllProfiles,
                )
                .await
            })
        })
        .await
        .context("create an Agent-owned source and Trigger with the bound Node")?;
    let consumer = EventConsumer::Trigger {
        trigger_id: "trigger-agent-created".into(),
    };
    let seeded = agent
        .transact_readonly("test.cursor.agent_trigger_read", |txn| {
            let consumer = &consumer;
            Box::pin(async move { load_for_source(txn, PIN_FIXED_DID, consumer, "WorkA").await })
        })
        .await?;
    assert!(
        seeded.is_some(),
        "configuration committed its initial cursor"
    );
    fixture.node.shutdown().await.expect("node shutdown");
    Ok(())
}

#[nuclei::test]
async fn source_only_replacement_seeds_disabled_consumers_before_later_arrivals() -> Result<()> {
    let fixture = fixture(false).await?;
    let node = &fixture.node;
    let access = &fixture.user;
    let agent = &fixture.agent;
    create_source(access, "WorkB", "before-replacement").await?;
    publish(access, vec![source("WorkB")]).await?;
    let held = create_source(access, "WorkB", "after-replacement").await?;
    assert_eq!(cursor(agent, "WorkB").await?, "1");
    publish(access, vec![trigger(true)]).await?;
    assert_eq!(cursor(agent, "WorkB").await?, "1");
    let page = access.execute("{_documentArrivals(collection:\"WorkB\",after:\"1\",limit:128){entries{docID cursor}}}").await?;
    assert_eq!(
        page["data"]["_documentArrivals"]["entries"],
        json!([{"docID":held,"cursor":"2"}])
    );
    assert!(agent
        .transact_write("test.cursor.stale_source", |txn| Box::pin(async move {
            exclude_arrival(txn, PIN_FIXED_DID, &trigger_consumer(), "WorkA", "1").await
        }))
        .await
        .is_err());
    // The source change revoked the Agent's writer on the stale WorkA cursor
    // (Lean `moveEventCursor`); the Agent cannot read it or seed a duplicate.
    assert!(cursor(agent, "WorkA").await.is_err());
    assert_eq!(cursor(access, "WorkA").await?, "0");
    publish(access, vec![source("WorkA")]).await?;
    assert_eq!(cursor(agent, "WorkA").await?, "0");
    // Moving back revokes the Agent's writer on the now-stale WorkB cursor.
    assert!(cursor(agent, "WorkB").await.is_err());
    assert_eq!(cursor(access, "WorkB").await?, "1");
    node.shutdown().await.expect("node shutdown");
    Ok(())
}

#[test]
fn seed_position_matches_the_lean_model() {
    gents_lean_vocab::families::event_source_cursor_seed::replay(
        |i: &gents_lean_vocab::families::event_source_cursor_seed::SeedInput| -> u64 {
            let head = i.collection_exists.then(|| i.head.to_string());
            seed_after(head.as_deref()).parse().unwrap()
        },
    );
}

#[nuclei::test]
async fn first_arrival_after_missing_collection_matches_the_lean_model() -> Result<()> {
    let cases = gents_lean_vocab::families::event_source_cursor_first_arrival::cases();
    for case in &cases {
        let fixture = fixture(false).await?;
        let node = &fixture.node;
        let access = &fixture.user;
        let agent = &fixture.agent;
        publish(access, vec![source("FutureWork")]).await?;
        let seeded: u64 = cursor(agent, "FutureWork").await?.parse()?;
        access
            .add_collection("type FutureWork { label: String @immutable }")
            .await?;
        let mut created = Vec::new();
        for index in 0..case.input.arrivals {
            created.push(create_source(access, "FutureWork", &format!("arrival-{index}")).await?);
        }
        publish(access, vec![trigger(true)]).await?;
        let after_publish: u64 = cursor(agent, "FutureWork").await?.parse()?;
        let page = access.execute("{_documentArrivals(collection:\"FutureWork\",after:\"0\",limit:128){entries{docID cursor}}}").await?;
        let entries = page["data"]["_documentArrivals"]["entries"]
            .as_array()
            .context("arrival page omitted entries")?;
        let docs = entries
            .iter()
            .map(|entry| {
                Ok(entry["docID"]
                    .as_str()
                    .context("arrival omitted document ID")?
                    .to_owned())
            })
            .collect::<Result<Vec<String>>>()?;
        assert_eq!(docs, created, "{:?}", case.input);
        let pending = entries
            .iter()
            .map(|entry| {
                Ok(entry["cursor"]
                    .as_str()
                    .context("arrival omitted cursor")?
                    .parse::<u64>()?)
            })
            .collect::<Result<Vec<u64>>>()?;
        case.check(
            gents_lean_vocab::families::event_source_cursor_first_arrival::FirstArrivalOutput {
                seeded,
                after_publish,
                pending,
            },
        );
        node.shutdown().await.expect("node shutdown");
    }
    Ok(())
}

#[nuclei::test]
async fn tenant_user_seeds_isolated_event_source_cursors_without_node_binding() -> Result<()> {
    use crate::DesiredStateApplyDocument;
    use gents_store::collection::Collection;
    use gents_store::config_client::ConfigAccess;
    use gents_store::identity::{
        create_tenant, enroll_tenant_member, KeyIdentity, NodeIdentity, UserEnrollmentRole,
    };
    use gents_store::node_extension::Extensions;

    let home =
        crate::test_support::SignedHome::start("tenant-cursor-seed", Extensions::none()).await;
    let node_did = home.node_did().to_owned();
    let admin = home.node_access();
    let operator = &home.user_access;
    admin
        .add_collection("type AlertItem { title: String }")
        .await?;

    let dir = tempfile::tempdir()?;
    let user_a = KeyIdentity::load_or_create(dir.path().join("user_a.key"), None)?;
    let user_b = KeyIdentity::load_or_create(dir.path().join("user_b.key"), None)?;
    let agent_a = home.provision_agent().await;
    let agent_b = home.provision_agent().await;

    create_tenant(
        operator,
        &admin,
        &node_did,
        "tenant-a",
        "Tenant A",
        user_a.did(),
        false,
    )
    .await?;
    create_tenant(
        operator,
        &admin,
        &node_did,
        "tenant-b",
        "Tenant B",
        user_b.did(),
        false,
    )
    .await?;

    let access_a = home.store.client_access(&user_a);
    let access_b = home.store.client_access(&user_b);

    // Neither TenantUser can observe the shared Node document.
    for (label, access) in [("tenant-a", &access_a), ("tenant-b", &access_b)] {
        let node_rows = access.execute("{ Node { _docID } }").await?;
        assert!(
            node_rows["data"]["Node"].as_array().unwrap().is_empty(),
            "{label} must not see shared Node"
        );
    }

    // Both co-tenants create identically named EventSource, Task, Trigger,
    // Callback, and CallbackBinding documents as TenantUser with binding = None.
    let seed_tenant = |tenant_id: &str, agent_did: &str, access: &ConfigAccess| {
        let node_did = node_did.clone();
        let tenant_id = tenant_id.to_owned();
        let agent_did = agent_did.to_owned();
        let access = access.clone();
        async move {
            let plan = DesiredStateApplyPlan::new(
                vec![
                    (
                        Collection::EventSource,
                        json!({
                            "node_did": node_did,
                            "tenant_id": tenant_id,
                            "event_source_id": "alerts-src",
                            "source_collection": "AlertItem",
                        }),
                    ),
                    (
                        Collection::Task,
                        json!({
                            "node_did": node_did,
                            "tenant_id": tenant_id,
                            "task_id": "handle-alert",
                            "agent_did": agent_did,
                            "prompt_template": "Handle {{ doc.title }}",
                        }),
                    ),
                    (
                        Collection::Trigger,
                        json!({
                            "node_did": node_did,
                            "tenant_id": tenant_id,
                            "trigger_id": "on-alert",
                            "task_id": "handle-alert",
                            "source": {
                                "kind": "event",
                                "event_source_id": "alerts-src",
                            },
                        }),
                    ),
                    (
                        Collection::Callback,
                        json!({
                            "node_did": node_did,
                            "tenant_id": tenant_id,
                            "callback_id": "alert-cb",
                            "handler": {
                                "kind": "built_in",
                                "emitter": "create_workspace",
                            },
                        }),
                    ),
                    (
                        Collection::CallbackBinding,
                        json!({
                            "node_did": node_did,
                            "tenant_id": tenant_id,
                            "binding_id": "on-alert-cb",
                            "agent_did": agent_did,
                            "event_source_id": "alerts-src",
                            "callback_id": "alert-cb",
                            "input_fields": ["title"],
                        }),
                    ),
                ]
                .into_iter()
                .map(|(collection, value)| DesiredStateApplyDocument {
                    collection,
                    add: value.clone(),
                    update: value,
                })
                .collect(),
            )?;
            access
                .transact_write("test.tenant.seed_event_cursors", |txn| {
                    let plan = &plan;
                    Box::pin(async move {
                        crate::apply_desired_state_plan(
                            txn,
                            plan,
                            &crate::test_support::AdmitAllProfiles,
                        )
                        .await
                    })
                })
                .await
        }
    };

    // Provision each tenant's InferenceProfile + Agent first (matching pooled_provisioner).
    let backend_plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
        collection: Collection::InferenceBackend,
        add: json!({
            "node_did": node_did,
            "backend_id": "shared-b",
            "name": "Shared",
            "provider_kind": "OpenAiCompatible",
            "endpoint": "http://127.0.0.1:1/v1",
            "auth": { "kind": "unauthenticated" },
        }),
        update: json!({
            "node_did": node_did,
            "backend_id": "shared-b",
            "name": "Shared",
            "provider_kind": "OpenAiCompatible",
            "endpoint": "http://127.0.0.1:1/v1",
            "auth": { "kind": "unauthenticated" },
        }),
    }])?;
    operator
        .transact_write("test.tenant.backend", |txn| {
            let plan = &backend_plan;
            Box::pin(async move {
                crate::apply_desired_state_plan(txn, plan, &crate::test_support::AdmitAllProfiles)
                    .await
            })
        })
        .await?;
    for (tenant_id, user_access, agent_binding) in [
        ("tenant-a", &access_a, &agent_a),
        ("tenant-b", &access_b, &agent_b),
    ] {
        let base_plan = DesiredStateApplyPlan::new(
            vec![
                (
                    Collection::InferenceSampling,
                    json!({
                        "node_did": node_did,
                        "tenant_id": tenant_id,
                        "sampling_id": "s1",
                        "temperature": 0.2,
                    }),
                ),
                (
                    Collection::InferenceProfile,
                    json!({
                        "node_did": node_did,
                        "tenant_id": tenant_id,
                        "profile_id": "p1",
                        "backend_id": "shared-b",
                        "model_name": "test-model",
                        "sampling_id": "s1",
                    }),
                ),
                (
                    Collection::Agent,
                    json!({
                        "node_did": node_did,
                        "tenant_id": tenant_id,
                        "agent_did": agent_binding.agent_did,
                        "creation_nonce": agent_binding.creation_nonce,
                        "inference_profile_id": "p1",
                    }),
                ),
            ]
            .into_iter()
            .map(|(collection, value)| DesiredStateApplyDocument {
                collection,
                add: value.clone(),
                update: value,
            })
            .collect(),
        )?;
        admin
            .transact_write("test.tenant.agent_base", |txn| {
                let plan = &base_plan;
                Box::pin(async move {
                    crate::apply_desired_state_plan(
                        txn,
                        plan,
                        &crate::test_support::AdmitAllProfiles,
                    )
                    .await
                })
            })
            .await?;
        enroll_tenant_member(
            &home.store.node,
            user_access,
            &admin,
            &node_did,
            tenant_id,
            &agent_binding.agent_did,
            UserEnrollmentRole::Member,
        )
        .await?;
    }

    seed_tenant("tenant-a", &agent_a.agent_did, &access_a)
        .await
        .context("tenant-a must seed EventSource + Trigger + CallbackBinding without Node")?;
    seed_tenant("tenant-b", &agent_b.agent_did, &access_b)
        .await
        .context("tenant-b must seed EventSource + Trigger + CallbackBinding without Node")?;

    // Each tenant sees ONLY its own 2 EventSourceCursor docs (Trigger + CallbackBinding),
    // and ZERO rows from its sibling tenant.
    for (tenant_id, access) in [("tenant-a", &access_a), ("tenant-b", &access_b)] {
        let rows = access
            .execute("{ EventSourceCursor { _docID cursor_key consumer source_collection } }")
            .await?;
        let cursors = rows["data"]["EventSourceCursor"]
            .as_array()
            .expect("EventSourceCursor rows");
        assert_eq!(
            cursors.len(),
            2,
            "{tenant_id} must see exactly its own 2 cursors: {cursors:#?}"
        );
        for row in cursors {
            let consumer_str = row["consumer"].to_string();
            assert!(
                consumer_str.contains(tenant_id),
                "{tenant_id} cursor must belong to {tenant_id}, got {row}"
            );
        }
    }

    use gents_protocol::document_query::{
        fields::event_source_cursor as cursor_fields,
        fields::tenant_registration as tenant_reg_fields, Filter, Query, Selection,
    };

    let cursor_query = |key: &str, full_scope: bool| {
        let selection = if full_scope {
            Selection::doc_id()
                .field(cursor_fields::CURSOR_KEY)
                .field(cursor_fields::OWNER_DID)
                .field(cursor_fields::CONSUMER)
                .field(cursor_fields::SOURCE_COLLECTION)
                .field(cursor_fields::AFTER)
        } else {
            Selection::doc_id().field(cursor_fields::AFTER)
        };
        Query::select(selection)
            .filter(Filter::eq(cursor_fields::CURSOR_KEY, key))
            .render()
    };

    let agent_a_did = identity::Did::new(&agent_a.agent_did)?;
    let agent_b_did = identity::Did::new(&agent_b.agent_did)?;
    let agent_a_local = home.agent_access(&agent_a);
    let agent_b_local = home.agent_access(&agent_b);
    let trigger_consumer_a = EventConsumer::Trigger {
        trigger_id: gents_protocol::trigger_delivery::scoped_automation_key("tenant-a", "on-alert"),
    };
    let callback_consumer_a = EventConsumer::CallbackBinding {
        binding_id: gents_protocol::trigger_delivery::scoped_automation_key(
            "tenant-a",
            "on-alert-cb",
        ),
    };
    for consumer in [&trigger_consumer_a, &callback_consumer_a] {
        let loaded_as_node = admin
            .transact_readonly("test.tenant.load_cursor_as_node", |txn| {
                let node_did = &node_did;
                Box::pin(async move { load_for_source(txn, node_did, consumer, "AlertItem").await })
            })
            .await?
            .expect("TenantUser-seeded cursor must be admitted when read by served Node");
        let loaded_as_agent = agent_a_local
            .transact_readonly("test.tenant.load_cursor_as_agent", |txn| {
                let node_did = &node_did;
                Box::pin(async move { load_for_source(txn, node_did, consumer, "AlertItem").await })
            })
            .await?
            .expect("TenantUser-seeded cursor must be admitted when read by tenant Agent");
        assert_eq!(loaded_as_agent.doc_id, loaded_as_node.doc_id);
        let reused = agent_a_local
            .transact_write("test.tenant.load_or_seed_existing", |txn| {
                let node_did = &node_did;
                Box::pin(async move {
                    load_or_seed_for_source(txn, node_did, consumer, "AlertItem").await
                })
            })
            .await
            .context("load_or_seed_for_source must reuse admitted TenantUser-seeded cursor")?;
        assert_eq!(reused.doc_id, loaded_as_node.doc_id);
    }

    let tenant_a_query = Query::select(Selection::new().field(tenant_reg_fields::TENANT_DOC_ID))
        .filter(Filter::eq(tenant_reg_fields::TENANT_ID, "tenant-a"))
        .render();
    let tenant_a_doc = admin
        .transact_readonly("test.tenant.registration_lookup", |txn| {
            let query = &tenant_a_query;
            Box::pin(async move { txn.run(query).await })
        })
        .await?["data"]["TenantRegistration"][0]["tenant_doc_id"]
        .as_str()
        .expect("tenant-a registration")
        .to_owned();
    access_a
        .transact_write("test.tenant.trigger_without_cursor", |txn| {
            let (node_did, tenant_a_doc) = (&node_did, &tenant_a_doc);
            Box::pin(async move {
                let created = txn
                    .execute_client_signed_create(
                        "mutation($input: TriggerMutationInputArg!) { create_Trigger(input: $input) { _docID } }",
                        &json!({
                            "input": {
                                "node_did": node_did,
                                "tenant_id": "tenant-a",
                                "trigger_id": "on-alert-agent-seeded",
                                "task_id": "handle-alert",
                                "source": {
                                    "kind": "event",
                                    "event_source_id": "alerts-src",
                                },
                            }
                        }),
                        gents_protocol::schemas::TRIGGER,
                    )
                    .await?;
                let doc_id = gents_store::graphql::created_doc_id(&created, "Trigger")?;
                txn.add_resource_relationship(
                    "Trigger",
                    &doc_id,
                    "tenant_parent",
                    "tenants",
                    tenant_a_doc,
                )
                .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await?;
    let agent_seeded_consumer = EventConsumer::Trigger {
        trigger_id: gents_protocol::trigger_delivery::scoped_automation_key(
            "tenant-a",
            "on-alert-agent-seeded",
        ),
    };
    let seeded_by_agent = agent_a_local
        .transact_write("test.tenant.agent_seeds_cursor", |txn| {
            let (node_did, consumer) = (&node_did, &agent_seeded_consumer);
            Box::pin(
                async move { load_or_seed_for_source(txn, node_did, consumer, "AlertItem").await },
            )
        })
        .await
        .context("tenant Agent must seed its own cursor")?;
    let reloaded_by_agent = agent_a_local
        .transact_write("test.tenant.agent_reloads_cursor", |txn| {
            let (node_did, consumer) = (&node_did, &agent_seeded_consumer);
            Box::pin(
                async move { load_or_seed_for_source(txn, node_did, consumer, "AlertItem").await },
            )
        })
        .await
        .context("tenant Agent must reload its own admitted cursor without colliding")?;
    assert_eq!(reloaded_by_agent.doc_id, seeded_by_agent.doc_id);
    let reloaded_by_node = admin
        .transact_readonly("test.tenant.node_reloads_agent_cursor", |txn| {
            let (node_did, consumer) = (&node_did, &agent_seeded_consumer);
            Box::pin(async move { load_for_source(txn, node_did, consumer, "AlertItem").await })
        })
        .await?
        .expect("Tenant-Agent-seeded cursor must be admitted when read by served Node");
    assert_eq!(reloaded_by_node.doc_id, seeded_by_agent.doc_id);

    let forged_consumer = EventConsumer::Trigger {
        trigger_id: gents_protocol::trigger_delivery::scoped_automation_key(
            "tenant-a",
            "forged-by-tenant-b",
        ),
    };
    let forged_key = forged_consumer.cursor_key(&node_did, "AlertItem");
    let node_actor = identity::Did::new(&node_did)?;
    access_b
        .transact_write("test.tenant.forged_cursor", |txn| {
            let (node_did, forged_key, forged_consumer, node_actor, agent_a_did) = (
                &node_did,
                &forged_key,
                &forged_consumer,
                &node_actor,
                &agent_a_did,
            );
            Box::pin(async move {
                let created = txn
                    .execute_client_signed_create(
                        "mutation($input: EventSourceCursorMutationInputArg!) { create_EventSourceCursor(input: $input) { _docID } }",
                        &json!({
                            "input": {
                                "cursor_key": forged_key,
                                "owner_did": node_did,
                                "consumer": forged_consumer,
                                "source_collection": "AlertItem",
                                "after": "0",
                            }
                        }),
                        gents_protocol::schemas::EVENT_SOURCE_CURSOR,
                    )
                    .await?;
                let doc_id = gents_store::graphql::created_doc_id(&created, "EventSourceCursor")?;
                txn.add_actor_relationship("EventSourceCursor", &doc_id, "reader", node_actor)
                    .await?;
                txn.add_actor_relationship("EventSourceCursor", &doc_id, "reader", agent_a_did)
                    .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await?;
    let forged_query = cursor_query(&forged_key, true);
    let raw_forged = admin
        .transact_readonly("test.tenant.raw_forged", |txn| {
            let query = &forged_query;
            Box::pin(async move { txn.run(query).await })
        })
        .await?;
    assert_eq!(
        raw_forged["data"]["EventSourceCursor"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    for (label, reader) in [("node", &admin), ("agent-a", &agent_a_local)] {
        let admitted_forged = reader
            .transact_readonly("test.tenant.refuse_forged_cursor", |txn| {
                let (node_did, consumer) = (&node_did, &forged_consumer);
                Box::pin(async move { load_for_source(txn, node_did, consumer, "AlertItem").await })
            })
            .await?;
        assert!(
            admitted_forged.is_none(),
            "{label} must refuse cross-tenant forged cursor owned by tenant-b"
        );
    }

    let inverse_decoy = EventConsumer::Trigger {
        trigger_id: gents_protocol::trigger_delivery::scoped_automation_key("tenant-a", "decoy"),
    };
    let victim_node_consumer = EventConsumer::Trigger {
        trigger_id: "node-inverse-victim".into(),
    };
    let victim_tenant_b_consumer = EventConsumer::Trigger {
        trigger_id: gents_protocol::trigger_delivery::scoped_automation_key(
            "tenant-b",
            "inverse-victim",
        ),
    };
    let user_b_did = identity::Did::new(user_b.did())?;
    for (victim_consumer, extra_readers) in [
        (&victim_node_consumer, vec![&node_actor]),
        (
            &victim_tenant_b_consumer,
            vec![&node_actor, &agent_b_did, &user_b_did],
        ),
    ] {
        let victim_key = victim_consumer.cursor_key(&node_did, "AlertItem");
        access_a
            .transact_write("test.tenant.inverse_forged_cursor", |txn| {
                let (node_did, victim_key, inverse_decoy, extra_readers) = (
                    &node_did,
                    &victim_key,
                    &inverse_decoy,
                    extra_readers.as_slice(),
                );
                Box::pin(async move {
                    let created = txn
                        .execute_client_signed_create(
                            "mutation($input: EventSourceCursorMutationInputArg!) { create_EventSourceCursor(input: $input) { _docID } }",
                            &json!({
                                "input": {
                                    "cursor_key": victim_key,
                                    "owner_did": node_did,
                                    "consumer": inverse_decoy,
                                    "source_collection": "AlertItem",
                                    "after": "0",
                                }
                            }),
                            gents_protocol::schemas::EVENT_SOURCE_CURSOR,
                        )
                        .await?;
                    let doc_id =
                        gents_store::graphql::created_doc_id(&created, "EventSourceCursor")?;
                    for reader in extra_readers {
                        txn.add_actor_relationship("EventSourceCursor", &doc_id, "reader", reader)
                            .await?;
                    }
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await?;
        let raw_inverse_query = cursor_query(&victim_key, true);
        let raw_inverse = admin
            .transact_readonly("test.tenant.raw_inverse", |txn| {
                let query = &raw_inverse_query;
                Box::pin(async move { txn.run(query).await })
            })
            .await?;
        assert_eq!(
            raw_inverse["data"]["EventSourceCursor"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let loaded_by_node = admin
            .transact_readonly("test.tenant.refuse_inverse_node", |txn| {
                let (node_did, consumer) = (&node_did, victim_consumer);
                Box::pin(async move { load_for_source(txn, node_did, consumer, "AlertItem").await })
            })
            .await?;
        assert!(
            loaded_by_node.is_none(),
            "inverse-forged cursor must be refused for {victim_consumer:?}"
        );
    }
    let loaded_by_agent_b = agent_b_local
        .transact_readonly("test.tenant.refuse_inverse_agent_b", |txn| {
            let (node_did, consumer) = (&node_did, &victim_tenant_b_consumer);
            Box::pin(async move { load_for_source(txn, node_did, consumer, "AlertItem").await })
        })
        .await?;
    assert!(
        loaded_by_agent_b.is_none(),
        "tenant-b Agent must refuse inverse-forged cursor owned by tenant-a"
    );
    let http_scope_mismatch_err = access_b
        .transact_readonly("test.tenant.http_scope_mismatch_rejected", |txn| {
            let (node_did, consumer) = (&node_did, &victim_tenant_b_consumer);
            Box::pin(async move { inspect_for_source(txn, node_did, consumer, "AlertItem").await })
        })
        .await
        .expect_err(
            "unowned HTTP cursor with mismatched scope must error, never UndecodableContained",
        );
    assert!(
        http_scope_mismatch_err
            .to_string()
            .contains("arrival cursor scope disagrees with its key"),
        "unexpected error for HTTP scope mismatch: {http_scope_mismatch_err:#}"
    );

    let runtime_access =
        ConfigAccess::local_runtime(home.store.node.clone(), home.store.node_identity.clone())?;
    let valid_node_seed = gents_protocol::owner_staged::SeedEventCursorRequest {
        owner_did: node_did.clone(),
        consumer: EventConsumer::Trigger {
            trigger_id: "node-valid-staged".into(),
        },
        source_collection: "AlertItem".into(),
        after: "0".into(),
        writer_agent_did: agent_a.agent_did.clone(),
    };
    runtime_access
        .request_seed_event_cursor(&valid_node_seed)
        .await
        .context("valid Node-scoped owner-staged cursor seed must succeed")?;
    runtime_access
        .request_seed_event_cursor(&valid_node_seed)
        .await
        .context("repeated valid Node-scoped owner-staged cursor seed must hit Staged")?;

    let staged_seed = gents_protocol::owner_staged::SeedEventCursorRequest {
        owner_did: node_did.clone(),
        consumer: victim_node_consumer.clone(),
        source_collection: "AlertItem".into(),
        after: "0".into(),
        writer_agent_did: agent_a.agent_did.clone(),
    };
    let forged_seed_err = runtime_access
        .request_seed_event_cursor(&staged_seed)
        .await
        .expect_err(
            "owner-staged cursor seed must never return Staged for an inverse-forged cursor",
        );
    assert!(
        !matches!(
            forged_seed_err,
            gents_store::config_client::ConfigClientError::OwnerStagedTargetRefused { .. }
                | gents_store::config_client::ConfigClientError::OwnerStagedRelationshipDenied { .. }
        ),
        "forged cursor rejection must happen at existing-cursor admission, not authorization: {forged_seed_err:?}"
    );

    let malformed_key = "malformed-consumer-cursor-key";
    access_a
        .transact_write("test.tenant.malformed_cursor", |txn| {
            let (node_did, node_actor) = (&node_did, &node_actor);
            Box::pin(async move {
                let created = txn
                    .execute_client_signed_create(
                        "mutation($input: EventSourceCursorMutationInputArg!) { create_EventSourceCursor(input: $input) { _docID } }",
                        &json!({
                            "input": {
                                "cursor_key": malformed_key,
                                "owner_did": node_did,
                                "consumer": { "kind": "bogus", "tenant_id": "tenant-a" },
                                "source_collection": "AlertItem",
                                "after": "0",
                            }
                        }),
                        gents_protocol::schemas::EVENT_SOURCE_CURSOR,
                    )
                    .await?;
                let doc_id = gents_store::graphql::created_doc_id(&created, "EventSourceCursor")?;
                txn.add_actor_relationship("EventSourceCursor", &doc_id, "reader", node_actor)
                    .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await?;
    let malformed_query = cursor_query(malformed_key, true);
    let raw_malformed = admin
        .transact_readonly("test.tenant.raw_malformed", |txn| {
            let query = &malformed_query;
            Box::pin(async move { txn.run(query).await })
        })
        .await?;
    assert_eq!(
        raw_malformed["data"]["EventSourceCursor"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let admitted_malformed = admin
        .run_configuration(&node_did, &malformed_query, &["EventSourceCursor"])
        .await?;
    assert!(
        admitted_malformed["data"]["EventSourceCursor"]
            .as_array()
            .unwrap()
            .is_empty(),
        "malformed consumer on tenant-owned cursor must be refused"
    );
    let omitted_query = cursor_query(
        &trigger_consumer_a.cursor_key(&node_did, "AlertItem"),
        false,
    );
    let omitted_consumer = admin
        .run_configuration(&node_did, &omitted_query, &["EventSourceCursor"])
        .await?;
    assert!(
        omitted_consumer["data"]["EventSourceCursor"]
            .as_array()
            .unwrap()
            .is_empty(),
        "omitting scope fields from EventSourceCursor selection must be refused"
    );

    let agent_a2 = home.provision_agent().await;
    let agent_a2_did = identity::Did::new(&agent_a2.agent_did)?;
    let agent_a2_local = home.agent_access(&agent_a2);
    let agent_a2_plan = DesiredStateApplyPlan::new(
        vec![
            (
                Collection::Agent,
                json!({
                    "node_did": node_did,
                    "tenant_id": "tenant-a",
                    "agent_did": agent_a2.agent_did,
                    "creation_nonce": agent_a2.creation_nonce,
                    "inference_profile_id": "p1",
                }),
            ),
            (
                Collection::Task,
                json!({
                    "node_did": node_did,
                    "tenant_id": "tenant-a",
                    "task_id": "handle-alert-a2",
                    "agent_did": agent_a2.agent_did,
                    "prompt_template": "Handle {{ doc.title }}",
                }),
            ),
        ]
        .into_iter()
        .map(|(collection, value)| DesiredStateApplyDocument {
            collection,
            add: value.clone(),
            update: value,
        })
        .collect(),
    )?;
    admin
        .transact_write("test.tenant.agent_a2", |txn| {
            let plan = &agent_a2_plan;
            Box::pin(async move {
                crate::apply_desired_state_plan(txn, plan, &crate::test_support::AdmitAllProfiles)
                    .await
            })
        })
        .await?;
    enroll_tenant_member(
        &home.store.node,
        &access_a,
        &admin,
        &node_did,
        "tenant-a",
        &agent_a2.agent_did,
        UserEnrollmentRole::Member,
    )
    .await?;

    let contained_undecodable_consumer = EventConsumer::Trigger {
        trigger_id: gents_protocol::trigger_delivery::scoped_automation_key(
            "tenant-a",
            "undecodable-contained",
        ),
    };
    let contained_undecodable_key =
        contained_undecodable_consumer.cursor_key(&node_did, "AlertItem");
    let operator_did = identity::Did::new(home.user.did())?;
    enroll_tenant_member(
        &home.store.node,
        &access_a,
        &admin,
        &node_did,
        "tenant-a",
        home.user.did(),
        UserEnrollmentRole::Member,
    )
    .await?;
    operator
        .transact_write("test.tenant.undecodable_trigger", |txn| {
            let (node_did, tenant_a_doc, node_actor) = (&node_did, &tenant_a_doc, &node_actor);
            Box::pin(async move {
                let created = txn
                    .execute_client_signed_create(
                        "mutation($input: TriggerMutationInputArg!) { create_Trigger(input: $input) { _docID } }",
                        &json!({
                            "input": {
                                "node_did": node_did,
                                "tenant_id": "tenant-a",
                                "trigger_id": "undecodable-contained",
                                "task_id": "handle-alert-a2",
                                "source": {
                                    "kind": "event",
                                    "event_source_id": "alerts-src",
                                },
                            }
                        }),
                        gents_protocol::schemas::TRIGGER,
                    )
                    .await?;
                let doc_id = gents_store::graphql::created_doc_id(&created, "Trigger")?;
                txn.add_resource_relationship(
                    "Trigger",
                    &doc_id,
                    "tenant_parent",
                    "tenants",
                    tenant_a_doc,
                )
                .await?;
                txn.add_actor_relationship("Trigger", &doc_id, "reader", node_actor)
                    .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await?;
    let undecodable_doc_id = agent_a_local
        .transact_write("test.tenant.contained_undecodable_cursor", |txn| {
            let (node_did, key, consumer, node_actor, operator_did, agent_a2_did) = (
                &node_did,
                &contained_undecodable_key,
                &contained_undecodable_consumer,
                &node_actor,
                &operator_did,
                &agent_a2_did,
            );
            Box::pin(async move {
                let created = txn
                    .execute_client_signed_create(
                        "mutation($input: EventSourceCursorMutationInputArg!) { create_EventSourceCursor(input: $input) { _docID } }",
                        &json!({
                            "input": {
                                "cursor_key": key,
                                "owner_did": node_did,
                                "consumer": consumer,
                                "source_collection": "AlertItem",
                            }
                        }),
                        gents_protocol::schemas::EVENT_SOURCE_CURSOR,
                    )
                    .await?;
                let doc_id = gents_store::graphql::created_doc_id(&created, "EventSourceCursor")?;
                txn.add_actor_relationship("EventSourceCursor", &doc_id, "reader", node_actor)
                    .await?;
                txn.add_actor_relationship("EventSourceCursor", &doc_id, "reader", operator_did)
                    .await?;
                txn.add_actor_relationship("EventSourceCursor", &doc_id, "writer", agent_a2_did)
                    .await?;
                Ok::<_, anyhow::Error>(doc_id)
            })
        })
        .await?;
    let skipped_contained = admin
        .transact_readonly("test.tenant.skip_undecodable_contained", |txn| {
            let (node_did, consumer) = (&node_did, &contained_undecodable_consumer);
            Box::pin(async move { load_for_source(txn, node_did, consumer, "AlertItem").await })
        })
        .await
        .context("undecodable Admission::Contained cursor must be skipped, not fail the load")?;
    assert!(skipped_contained.is_none());
    let inspected_contained = admin
        .transact_readonly("test.tenant.inspect_undecodable_contained", |txn| {
            let (node_did, consumer) = (&node_did, &contained_undecodable_consumer);
            Box::pin(async move { inspect_for_source(txn, node_did, consumer, "AlertItem").await })
        })
        .await?;
    assert_eq!(
        inspected_contained.doc_id(),
        Some(undecodable_doc_id.as_str())
    );
    let explained_unreadable = admin
        .transact_readonly("test.tenant.explain_unreadable_cursor", |txn| {
            let node_did = &node_did;
            Box::pin(async move {
                crate::trigger_explain::explain_trigger_in_txn(
                    txn,
                    node_did,
                    "undecodable-contained",
                    None,
                )
                .await
            })
        })
        .await?;
    let cursor_step = explained_unreadable.metadata["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|step| step["name"] == "cursor")
        .expect("cursor step");
    assert_eq!(cursor_step["status"], "failed");
    assert!(
        cursor_step["detail"]
            .as_str()
            .unwrap()
            .contains(&undecodable_doc_id),
        "trigger_explain must identify the unreadable cursor doc_id: {cursor_step}"
    );
    assert!(
        cursor_step["detail"]
            .as_str()
            .unwrap()
            .contains("cannot be decoded"),
        "trigger_explain must not falsely report an absent cursor: {cursor_step}"
    );
    assert!(
        explained_unreadable
            .how_to_proceed
            .contains(&undecodable_doc_id)
            && explained_unreadable
                .how_to_proceed
                .contains("occupied cursor_key"),
        "trigger_explain remediation must point at the occupied unreadable cursor: {}",
        explained_unreadable.how_to_proceed
    );
    assert_eq!(
        explained_unreadable.metadata["cursor"],
        json!({ "doc_id": undecodable_doc_id, "unreadable": true })
    );

    let non_numeric_contained_consumer = EventConsumer::Trigger {
        trigger_id: gents_protocol::trigger_delivery::scoped_automation_key(
            "tenant-a",
            "non-numeric-after-contained",
        ),
    };
    let non_numeric_contained_key =
        non_numeric_contained_consumer.cursor_key(&node_did, "AlertItem");
    let non_numeric_doc_id = agent_a_local
        .transact_write("test.tenant.non_numeric_contained_cursor", |txn| {
            let (node_did, key, consumer, node_actor) = (
                &node_did,
                &non_numeric_contained_key,
                &non_numeric_contained_consumer,
                &node_actor,
            );
            Box::pin(async move {
                let created = txn
                    .execute_client_signed_create(
                        "mutation($input: EventSourceCursorMutationInputArg!) { create_EventSourceCursor(input: $input) { _docID } }",
                        &json!({
                            "input": {
                                "cursor_key": key,
                                "owner_did": node_did,
                                "consumer": consumer,
                                "source_collection": "AlertItem",
                                "after": "not-a-u64",
                            }
                        }),
                        gents_protocol::schemas::EVENT_SOURCE_CURSOR,
                    )
                    .await?;
                let doc_id = gents_store::graphql::created_doc_id(&created, "EventSourceCursor")?;
                txn.add_actor_relationship("EventSourceCursor", &doc_id, "reader", node_actor)
                    .await?;
                Ok::<_, anyhow::Error>(doc_id)
            })
        })
        .await?;
    let inspected_non_numeric = admin
        .transact_readonly("test.tenant.inspect_non_numeric_contained", |txn| {
            let (node_did, consumer) = (&node_did, &non_numeric_contained_consumer);
            Box::pin(async move { inspect_for_source(txn, node_did, consumer, "AlertItem").await })
        })
        .await?;
    assert!(
        matches!(
            inspected_non_numeric,
            CursorLoad::UndecodableContained { ref doc_id } if doc_id == &non_numeric_doc_id
        ),
        "non-numeric after on contained cursor must yield UndecodableContained: {inspected_non_numeric:?}"
    );
    assert!(admin
        .transact_readonly("test.tenant.load_non_numeric_contained", |txn| {
            let (node_did, consumer) = (&node_did, &non_numeric_contained_consumer);
            Box::pin(async move { load_for_source(txn, node_did, consumer, "AlertItem").await })
        })
        .await?
        .is_none());

    let node_agent = home
        .create_agent("node-rebind-agent", &crate::test_support::AdmitAllProfiles)
        .await;
    let node_agent_did = identity::Did::new(&node_agent.agent_did)?;
    let node_agent_local = home.agent_access(&node_agent);
    let non_numeric_trusted_consumer = EventConsumer::Trigger {
        trigger_id: "non-numeric-after-trusted".into(),
    };
    let non_numeric_trusted_key = non_numeric_trusted_consumer.cursor_key(&node_did, "AlertItem");
    let non_numeric_trusted_doc_id = admin
        .transact_write("test.tenant.non_numeric_trusted_cursor", |txn| {
            let (node_did, key, consumer, node_agent_did, operator_did) = (
                &node_did,
                &non_numeric_trusted_key,
                &non_numeric_trusted_consumer,
                &node_agent_did,
                &operator_did,
            );
            Box::pin(async move {
                let created = txn
                    .execute_with_variables(
                        "mutation($input: EventSourceCursorMutationInputArg!) { create_EventSourceCursor(input: $input) { _docID } }",
                        &json!({
                            "input": {
                                "cursor_key": key,
                                "owner_did": node_did,
                                "consumer": consumer,
                                "source_collection": "AlertItem",
                                "after": "not-a-u64",
                            }
                        }),
                    )
                    .await?;
                let doc_id = gents_store::graphql::created_doc_id(&created, "EventSourceCursor")?;
                txn.add_actor_relationship("EventSourceCursor", &doc_id, "writer", node_agent_did)
                    .await?;
                txn.add_actor_relationship("EventSourceCursor", &doc_id, "reader", operator_did)
                    .await?;
                Ok::<_, anyhow::Error>(doc_id)
            })
        })
        .await?;
    assert!(
        admin
            .transact_readonly("test.tenant.error_non_numeric_trusted", |txn| {
                let (node_did, consumer) = (&node_did, &non_numeric_trusted_consumer);
                Box::pin(async move { load_for_source(txn, node_did, consumer, "AlertItem").await })
            })
            .await
            .is_err(),
        "non-numeric after on Admission::Trusted cursor must fail the load"
    );
    let node_trusted_setup = DesiredStateApplyPlan::new(
        vec![
            (
                Collection::EventSource,
                json!({
                    "node_did": node_did,
                    "event_source_id": "node-alerts-src",
                    "source_collection": "AlertItem",
                }),
            ),
            (
                Collection::Task,
                json!({
                    "node_did": node_did,
                    "task_id": "node-handle-alert",
                    "agent_did": node_agent.agent_did,
                    "prompt_template": "Handle {{ doc.title }}",
                }),
            ),
            (
                Collection::Trigger,
                json!({
                    "node_did": node_did,
                    "trigger_id": "non-numeric-after-trusted",
                    "task_id": "node-handle-alert",
                    "source": {
                        "kind": "event",
                        "event_source_id": "node-alerts-src",
                    },
                }),
            ),
        ]
        .into_iter()
        .map(|(collection, value)| DesiredStateApplyDocument {
            collection,
            add: value.clone(),
            update: value,
        })
        .collect(),
    )?;
    operator
        .transact_write("test.node.setup_non_numeric_trusted_trigger", |txn| {
            let plan = &node_trusted_setup;
            Box::pin(async move {
                crate::apply_desired_state_plan(txn, plan, &crate::test_support::AdmitAllProfiles)
                    .await
            })
        })
        .await?;
    let trusted_cursor_query = cursor_query(&non_numeric_trusted_key, true);
    assert_eq!(
        node_agent_local
            .transact_readonly("test.node.trusted_writer_visible_before", |txn| {
                let query = &trusted_cursor_query;
                Box::pin(async move { txn.run(query).await })
            })
            .await?["data"]["EventSourceCursor"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        admin
            .transact_readonly("test.node.admitted_doc_id_non_numeric", |txn| {
                let (node_did, consumer) = (&node_did, &non_numeric_trusted_consumer);
                Box::pin(async move {
                    admitted_doc_id_for_source(txn, node_did, consumer, "AlertItem").await
                })
            })
            .await?,
        Some(non_numeric_trusted_doc_id)
    );
    admin
        .add_collection("type AlertItem3 { title: String }")
        .await?;
    let node_trusted_rebind = DesiredStateApplyPlan::new(
        vec![
            (
                Collection::EventSource,
                json!({
                    "node_did": node_did,
                    "event_source_id": "node-alerts-src-2",
                    "source_collection": "AlertItem3",
                }),
            ),
            (
                Collection::Trigger,
                json!({
                    "node_did": node_did,
                    "trigger_id": "non-numeric-after-trusted",
                    "task_id": "node-handle-alert",
                    "source": {
                        "kind": "event",
                        "event_source_id": "node-alerts-src-2",
                    },
                }),
            ),
        ]
        .into_iter()
        .map(|(collection, value)| DesiredStateApplyDocument {
            collection,
            add: value.clone(),
            update: value,
        })
        .collect(),
    )?;
    operator
        .transact_write("test.node.rebind_non_numeric_trusted_cursor", |txn| {
            let plan = &node_trusted_rebind;
            Box::pin(async move {
                crate::apply_desired_state_plan(txn, plan, &crate::test_support::AdmitAllProfiles)
                    .await
            })
        })
        .await
        .context(
            "rebind_cursor must still revoke writer on a Node-owned cursor with nonnumeric after",
        )?;
    assert!(
        node_agent_local
            .transact_readonly("test.node.trusted_writer_revoked_after", |txn| {
                let query = &trusted_cursor_query;
                Box::pin(async move { txn.run(query).await })
            })
            .await?["data"]["EventSourceCursor"]
            .as_array()
            .unwrap()
            .is_empty(),
        "writer must be revoked on Node-owned cursor even when after is nonnumeric"
    );
    let load_or_seed_err = agent_a_local
        .transact_write("test.tenant.no_duplicate_on_undecodable", |txn| {
            let (node_did, consumer) = (&node_did, &contained_undecodable_consumer);
            Box::pin(
                async move { load_or_seed_for_source(txn, node_did, consumer, "AlertItem").await },
            )
        })
        .await
        .expect_err(
            "load_or_seed_for_source must refuse to duplicate an undecodable contained cursor",
        );
    assert!(
        load_or_seed_err
            .to_string()
            .contains("refusing to duplicate cursor_key"),
        "expected clean refusal rather than unique-index collision, got: {load_or_seed_err:#}"
    );

    let undecodable_query = cursor_query(&contained_undecodable_key, true);
    let visible_before_rebind = agent_a2_local
        .transact_readonly("test.tenant.writer_visible_before_rebind", |txn| {
            let query = &undecodable_query;
            Box::pin(async move { txn.run(query).await })
        })
        .await?;
    assert_eq!(
        visible_before_rebind["data"]["EventSourceCursor"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    admin
        .add_collection("type AlertItem2 { title: String }")
        .await?;
    let rebind_plan = DesiredStateApplyPlan::new(
        vec![
            (
                Collection::EventSource,
                json!({
                    "node_did": node_did,
                    "tenant_id": "tenant-a",
                    "event_source_id": "alerts-src-op",
                    "source_collection": "AlertItem2",
                }),
            ),
            (
                Collection::Trigger,
                json!({
                    "node_did": node_did,
                    "tenant_id": "tenant-a",
                    "trigger_id": "undecodable-contained",
                    "task_id": "handle-alert-a2",
                    "source": {
                        "kind": "event",
                        "event_source_id": "alerts-src-op",
                    },
                }),
            ),
        ]
        .into_iter()
        .map(|(collection, value)| DesiredStateApplyDocument {
            collection,
            add: value.clone(),
            update: value,
        })
        .collect(),
    )?;
    operator
        .transact_write("test.tenant.rebind_undecodable_cursor", |txn| {
            let plan = &rebind_plan;
            Box::pin(async move {
                crate::apply_desired_state_plan(txn, plan, &crate::test_support::AdmitAllProfiles)
                    .await
            })
        })
        .await
        .context(
            "rebind_cursor must succeed and revoke previous writer on undecodable contained cursor",
        )?;
    let visible_after_rebind = agent_a2_local
        .transact_readonly("test.tenant.writer_revoked_after_rebind", |txn| {
            let query = &undecodable_query;
            Box::pin(async move { txn.run(query).await })
        })
        .await?;
    assert!(
        visible_after_rebind["data"]["EventSourceCursor"]
            .as_array()
            .unwrap()
            .is_empty(),
        "previous writer must be revoked even when the contained cursor has undecodable after"
    );

    let trusted_undecodable_consumer = EventConsumer::Trigger {
        trigger_id: "undecodable-trusted".into(),
    };
    let trusted_undecodable_key = trusted_undecodable_consumer.cursor_key(&node_did, "AlertItem");
    admin
        .transact_write("test.tenant.trusted_undecodable_cursor", |txn| {
            let (node_did, key, consumer) = (
                &node_did,
                &trusted_undecodable_key,
                &trusted_undecodable_consumer,
            );
            Box::pin(async move {
                txn.execute_with_variables(
                    "mutation($input: EventSourceCursorMutationInputArg!) { create_EventSourceCursor(input: $input) { _docID } }",
                    &json!({
                        "input": {
                            "cursor_key": key,
                            "owner_did": node_did,
                            "consumer": consumer,
                            "source_collection": "AlertItem",
                        }
                    }),
                )
                .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await?;
    let trusted_err = admin
        .transact_readonly("test.tenant.error_undecodable_trusted", |txn| {
            let (node_did, consumer) = (&node_did, &trusted_undecodable_consumer);
            Box::pin(async move { load_for_source(txn, node_did, consumer, "AlertItem").await })
        })
        .await;
    assert!(
        trusted_err.is_err(),
        "undecodable Admission::Trusted cursor must still fail the load"
    );

    home.store.node.shutdown().await?;
    Ok(())
}
