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
    let agent_a = KeyIdentity::load_or_create(dir.path().join("agent_a.key"), None)?;
    let agent_b = KeyIdentity::load_or_create(dir.path().join("agent_b.key"), None)?;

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
    for (tenant_id, user_access, agent_key, nonce) in [
        ("tenant-a", &access_a, &agent_a, "nonce-a"),
        ("tenant-b", &access_b, &agent_b, "nonce-b"),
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
                        "agent_did": agent_key.did(),
                        "creation_nonce": nonce,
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
            agent_key.did(),
            UserEnrollmentRole::Member,
        )
        .await?;
    }

    seed_tenant("tenant-a", agent_a.did(), &access_a)
        .await
        .context("tenant-a must seed EventSource + Trigger + CallbackBinding without Node")?;
    seed_tenant("tenant-b", agent_b.did(), &access_b)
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

    home.store.node.shutdown().await?;
    Ok(())
}
