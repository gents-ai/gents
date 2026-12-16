use std::time::Duration;
use std::time::Instant;

use super::cooldown::ProcessedMark;
use super::*;
use crate::test_support::ScopedWatcherFixture;

fn publish_watcher_update(bus: &events::ChannelBus, collection_id: &str, doc_id: &str) {
    use events::Bus;
    let block = format!("{collection_id}:{doc_id}").into_bytes();
    let cid = defra_core::block::generate_cid_from_bytes(&block).unwrap();
    bus.publish(events::Message::update(events::Update::new(
        doc_id.to_owned(),
        cid,
        collection_id.to_owned(),
        block,
        false,
        true,
    )));
}

#[nuclei::test(start_paused = true)]
async fn unrelated_changes_do_not_wake_or_postpone_the_request_scan() {
    use events::Bus;
    let bus = events::ChannelBus::new();
    let mut subscription: gents_store::subscription_source::ChangeSubscription = bus
        .subscribe_collection_changes(vec!["requests".into()])
        .into();
    let mut wait = std::pin::pin!(wait_for_request_change(&mut subscription));
    for _ in 0..30 {
        publish_watcher_update(&bus, "output", "streaming-output");
        nuclei::select! {
            biased;
            result = wait.as_mut() => panic!("unrelated output woke the queue scan: {result:?}"),
            _ = nuclei::task::yield_now() => {}
        }
        nuclei::time::advance(Duration::from_secs(1)).await;
    }
    assert!(
        wait.await.is_err(),
        "output traffic must not postpone fallback polling"
    );
}

#[nuclei::test(start_paused = true)]
async fn request_changes_wake_without_waiting_for_the_fallback() {
    use events::Bus;
    let bus = events::ChannelBus::new();
    let mut subscription: gents_store::subscription_source::ChangeSubscription = bus
        .subscribe_collection_changes(vec!["requests".into()])
        .into();
    publish_watcher_update(&bus, "output", "first");
    publish_watcher_update(&bus, "requests", "second");
    let started = nuclei::time::Instant::now();
    let batch = wait_for_request_change(&mut subscription)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(nuclei::time::Instant::now(), started);
    assert_eq!(batch.changes.len(), 1);
    assert_eq!(batch.changes[0].doc_id, "second");
}

#[nuclei::test]
async fn a_closed_request_change_feed_stops_the_watcher_wait() {
    use events::Bus;
    let bus = events::ChannelBus::new();
    let mut subscription: gents_store::subscription_source::ChangeSubscription = bus
        .subscribe_collection_changes(vec!["requests".into()])
        .into();
    bus.close();
    assert!(wait_for_request_change(&mut subscription)
        .await
        .unwrap()
        .is_none());
}

#[nuclei::test(start_paused = true)]
async fn closed_feed_reopens_only_at_fallback_and_wait_is_cancellable() {
    use events::Bus;
    use std::cell::Cell;

    let bus = events::ChannelBus::new();
    let mut subscription: gents_store::subscription_source::ChangeSubscription = bus
        .subscribe_collection_changes(vec!["requests".into()])
        .into();
    bus.close();
    let attempts = Cell::new(0);
    let mut first = Box::pin(wait_for_change_or_resubscribe(&mut subscription, || {
        attempts.set(attempts.get() + 1);
        Err(anyhow::anyhow!("transient subscription failure"))
    }));
    assert!(futures::poll!(first.as_mut()).is_pending());
    nuclei::time::advance(GOSSIP_FALLBACK_POLL - Duration::from_millis(1)).await;
    assert!(futures::poll!(first.as_mut()).is_pending());
    assert_eq!(attempts.get(), 0);
    nuclei::time::advance(Duration::from_millis(1)).await;
    assert!(matches!(
        futures::poll!(first.as_mut()),
        std::task::Poll::Ready(Err(_))
    ));
    drop(first);
    assert_eq!(attempts.get(), 1, "observer may re-read after the fallback");

    let mut second = Box::pin(wait_for_change_or_resubscribe(&mut subscription, || {
        attempts.set(attempts.get() + 1);
        Ok(bus
            .subscribe_collection_changes(vec!["requests".into()])
            .into())
    }));
    assert!(futures::poll!(second.as_mut()).is_pending());
    nuclei::time::advance(GOSSIP_FALLBACK_POLL - Duration::from_millis(1)).await;
    assert!(futures::poll!(second.as_mut()).is_pending());
    assert_eq!(attempts.get(), 1, "a failed reopen cannot spin");
    nuclei::time::advance(Duration::from_millis(1)).await;
    assert!(matches!(
        futures::poll!(second.as_mut()),
        std::task::Poll::Ready(Ok(()))
    ));
    drop(second);
    assert_eq!(
        attempts.get(),
        2,
        "observer re-reads after the next fallback"
    );

    let mut cancelled = Box::pin(wait_for_change_or_resubscribe(&mut subscription, || {
        attempts.set(attempts.get() + 1);
        Ok(bus
            .subscribe_collection_changes(vec!["requests".into()])
            .into())
    }));
    assert!(futures::poll!(cancelled.as_mut()).is_pending());
    drop(cancelled);
    nuclei::time::advance(GOSSIP_FALLBACK_POLL).await;
    assert_eq!(attempts.get(), 2, "dropping the wait cancels the reopen");
}

#[nuclei::test]
async fn generated_release_cases_preserve_native_session_order() {
    use gents_lean_vocab::families::event_delivery_watcher_releases as family;
    for case in family::cases::<String>() {
        let input = &case.input;
        let doc = &input.document;
        let fixture = ScopedWatcherFixture::new().await;
        let session = format!("session-{doc}");
        let head = fixture
            .insert_request("native-head", &session, "pending", "2026-03-12T00:00:00Z")
            .await;
        for request_id in &input.pre.persistent_set {
            fixture
                .insert_request(
                    &request_id.raw,
                    &format!("session-{}", request_id.raw),
                    "pending",
                    "2026-03-12T00:00:00Z",
                )
                .await;
        }
        let mut watcher = fixture.watcher();
        watcher.processed_request_ids = input
            .pre
            .processed_set
            .iter()
            .map(|id| {
                (
                    id.raw.clone(),
                    ProcessedMark {
                        at: Instant::now(),
                        queue_session: Some(format!("session-{}", id.raw)),
                        execution_generation: None,
                    },
                )
            })
            .collect();
        let selected =
            nuclei::time::timeout(std::time::Duration::from_secs(2), watcher.next_request())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
        assert_eq!(selected.request_id, "native-head", "{}", input.name);
        let mut retained = watcher
            .processed_request_ids
            .keys()
            .filter(|id| id.as_str() != "native-head")
            .cloned()
            .collect::<Vec<_>>();
        retained.sort();
        fixture.set_completed(&head).await;
        let released =
            nuclei::time::timeout(std::time::Duration::from_secs(2), watcher.next_request())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
        case.check(family::ReleaseObservation {
            retained,
            released: vec![released.request_id],
        });
    }
}

#[nuclei::test]
async fn generated_watcher_transitions_observe_delivery() {
    use gents_lean_vocab::families::event_delivery_watcher_transitions as family;
    for case in family::cases::<String>() {
        let input = &case.input;
        let fixture = ScopedWatcherFixture::new().await;
        for (index, id) in input.pre.persistent_set.iter().enumerate() {
            fixture
                .insert_request(
                    &id.raw,
                    &format!("session-{}", id.raw),
                    "pending",
                    &format!("2026-03-12T00:00:{index:02}Z"),
                )
                .await;
        }
        let mut watcher = fixture.watcher();
        watcher.processed_request_ids = input
            .pre
            .processed_set
            .iter()
            .map(|id| {
                (
                    id.raw.clone(),
                    ProcessedMark {
                        at: Instant::now(),
                        queue_session: Some(format!("session-{}", id.raw)),
                        execution_generation: None,
                    },
                )
            })
            .collect();
        let mut observed = Vec::new();
        if input.operation == "handle" {
            let request = nuclei::time::timeout(Duration::from_secs(2), watcher.next_request())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            observed.push(request.request_id);
        } else {
            assert_eq!(input.operation, "rescan");
            let requests = watcher.pending_requests().await.unwrap();
            while let Some(request) = super::cooldown::take_next_eligible_pending_request(
                &mut watcher.processed_request_ids,
                requests.clone(),
                Instant::now(),
            ) {
                observed.push(request.request_id);
            }
        }
        case.check(observed);
    }
}

#[nuclei::test]
async fn native_arrival_head_is_delivered_despite_reverse_lexical_timestamp_tie() {
    let fixture = ScopedWatcherFixture::new().await;
    let first = fixture
        .insert_request("z-first", "same-session", "pending", "2026-03-12T00:00:00Z")
        .await;
    let later = fixture
        .insert_request("a-later", "same-session", "pending", "2026-03-12T00:00:00Z")
        .await;
    let watcher = fixture.watcher();
    let held = gents_store::config_client::ConfigApplyTxn::begin_local(&fixture.node, None)
        .await
        .unwrap();
    let pending = nuclei::time::timeout(Duration::from_secs(5), watcher.pending_requests())
        .await
        .expect("arrival observation must not wait for the mutation gate")
        .unwrap();
    held.discard().await.unwrap();
    assert_eq!(
        pending
            .iter()
            .map(|row| row.request_id.as_str())
            .collect::<Vec<_>>(),
        vec!["z-first"]
    );
    assert!(watcher.try_fetch_request(&later).await.unwrap().is_none());
    assert_eq!(
        watcher
            .try_fetch_request(&first)
            .await
            .unwrap()
            .unwrap()
            .request_id,
        "z-first"
    );
    fixture.set_completed(&first).await;
    assert_eq!(
        watcher
            .pending_requests()
            .await
            .unwrap()
            .iter()
            .map(|row| row.request_id.as_str())
            .collect::<Vec<_>>(),
        vec!["a-later"]
    );
    assert_eq!(
        watcher
            .try_fetch_request(&later)
            .await
            .unwrap()
            .unwrap()
            .request_id,
        "a-later"
    );
}

#[nuclei::test]
async fn pending_requests_skip_queued_same_session_rows_until_claimable() {
    let fixture = ScopedWatcherFixture::new().await;
    let active_doc_id = fixture
        .insert_request(
            "req-active",
            "sess-queue",
            "processing",
            "2026-03-12T00:00:00Z",
        )
        .await;
    fixture
        .insert_request(
            "req-queued",
            "sess-queue",
            "pending",
            "2026-03-12T00:00:01Z",
        )
        .await;
    fixture
        .insert_request("req-other", "sess-other", "pending", "2026-03-12T00:00:02Z")
        .await;

    let watcher = fixture.watcher();
    let pending = watcher.pending_requests().await.unwrap();
    assert_eq!(
        pending
            .iter()
            .map(|request| request.request_id.as_str())
            .collect::<Vec<_>>(),
        vec!["req-other"]
    );

    fixture.set_completed(&active_doc_id).await;
    let pending = watcher.pending_requests().await.unwrap();
    assert_eq!(
        pending
            .iter()
            .map(|request| request.request_id.as_str())
            .collect::<Vec<_>>(),
        vec!["req-queued", "req-other"]
    );
}

#[nuclei::test]
async fn pending_requests_quarantines_incoherent_row_without_hiding_valid_work() {
    let fixture = ScopedWatcherFixture::new().await;
    let mut incoherent = fixture.request_input("req-incoherent-pending", "sess-incoherent");
    incoherent["request_hop"] = serde_json::json!(1);
    incoherent["caused_by_parent_request_id"] = serde_json::json!("parent-req-exists");
    let doc_id = fixture.create_request(incoherent).await;
    fixture
        .create_request(fixture.request_input("req-valid-pending", "sess-incoherent"))
        .await;

    let watcher = fixture.watcher();
    let pending = watcher.pending_requests().await.unwrap();
    assert_eq!(
        pending
            .iter()
            .map(|request| request.request_id.as_str())
            .collect::<Vec<_>>(),
        vec!["req-valid-pending"],
        "an incoherent row must not poison or queue-block coherent work"
    );
    let terminal = fixture.request_row(&doc_id).await;
    assert_eq!(terminal["lifecycle_state"], "failed");
    assert!(terminal["terminalized_at"].is_string());
    assert_eq!(terminal["terminal_redrive_attempts"], 0);
    assert!(terminal["failure_reason"]
        .as_str()
        .is_some_and(|reason| reason.contains("incoherent durable lineage")));
}

#[nuclei::test]
async fn the_watcher_settles_an_unclaimable_head_and_offers_its_successor() {
    use gents_lean_vocab::families::request_context_watcher_refuses as family;

    for case in family::cases::<String>() {
        let fixture = ScopedWatcherFixture::new().await;
        let mut first = fixture.request_input("first", "session");
        first["valid_until"] = match case.input.ttl.as_str() {
            "not_set" => serde_json::Value::Null,
            "expired" => "2000-01-01T00:00:00Z".into(),
            "live" => "2999-01-01T00:00:00Z".into(),
            "malformed" => "invalid".into(),
            other => panic!("unknown TTL observation {other}"),
        };
        let doc = fixture.create_request(first).await;
        fixture
            .create_request(fixture.request_input("next", "session"))
            .await;
        let scan = fixture.watcher().scan_pending_requests().await.unwrap();
        assert!(scan.failures.is_empty(), "{:?}", scan.failures);
        let pending = scan.requests;
        let row = fixture.request_row(&doc).await;
        assert!(row["claimed_at"].is_null());
        let refused = row["lifecycle_state"] == "failed";
        case.check(refused);
        let [offered] = pending.as_slice() else {
            panic!("expected one offer: {pending:?}")
        };
        if refused {
            assert_eq!(scan.terminalized_incoherent, ["first"]);
            assert!(row["failure_reason"]
                .as_str()
                .unwrap()
                .contains("valid_until"));
            assert_eq!(offered.request_id, "next");
        } else {
            assert!(scan.terminalized_incoherent.is_empty());
            assert_eq!(offered.request_id, "first");
        }
    }
}

#[nuclei::test]
async fn malformed_pending_row_terminalizes_by_doc_id_without_poisoning_valid_row() {
    let fixture = ScopedWatcherFixture::new().await;
    let mut malformed = fixture.request_input("unused", "sess-malformed-a");
    malformed.as_object_mut().unwrap().remove("request_id");
    let malformed_doc = fixture.create_request(malformed).await;
    fixture
        .create_request(fixture.request_input("req-valid-b", "sess-valid-b"))
        .await;

    let watcher = fixture.watcher();
    let pending = watcher.pending_requests().await.unwrap();
    assert_eq!(
        pending
            .iter()
            .map(|row| row.request_id.as_str())
            .collect::<Vec<_>>(),
        vec!["req-valid-b"]
    );
    let malformed = fixture.request_row(&malformed_doc).await;
    assert_eq!(malformed["lifecycle_state"], "failed");
    assert!(malformed["claimed_at"].is_null());
}

#[nuclei::test]
async fn malformed_row_without_selected_agent_stays_pending_without_blocking_valid_work() {
    let fixture = ScopedWatcherFixture::new().await;
    let mut malformed = fixture.request_input("unused", "sess-no-agent");
    let fields = malformed.as_object_mut().unwrap();
    fields.remove("request_id");
    fields.remove("agent_did");
    let doc = fixture.create_request(malformed).await;
    fixture
        .create_request(fixture.request_input("req-valid", "sess-valid"))
        .await;

    let pending = fixture.watcher().pending_requests().await.unwrap();
    assert_eq!(
        pending
            .iter()
            .map(|row| row.request_id.as_str())
            .collect::<Vec<_>>(),
        ["req-valid"]
    );
    let malformed = fixture.request_row(&doc).await;
    assert_eq!(malformed["lifecycle_state"], "pending");
    assert!(malformed["claimed_at"].is_null());
}

#[nuclei::test]
async fn unresolved_agent_request_stays_pending_until_identity_is_available() {
    let fixture = ScopedWatcherFixture::new().await;
    let doc = fixture
        .create_request(fixture.request_input("req-unresolved", "sess-unresolved"))
        .await;
    let unresolved = DefraWatcher::for_agents(fixture.node.clone(), &fixture.node_did, vec![])
        .expect("watcher without a resolved identity");
    let pending = unresolved.pending_requests().await.unwrap();
    assert!(pending.is_empty());
    assert_eq!(
        fixture.request_row(&doc).await["lifecycle_state"],
        "pending"
    );
    let resolved = fixture.watcher().pending_requests().await.unwrap();
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].doc_id, doc);
}

#[test]
fn confirmed_rejection_reporting_matches_lean() {
    use crate::request::admission::PendingRejectionOutcome;
    gents_lean_vocab::families::request_cross_actor_authorization_watcher_report_confirmed::replay(
        |i| PendingRejectionOutcome::confirmed(i.updated),
    );
    gents_lean_vocab::families::request_cross_actor_authorization_watcher_report_report::replay(
        |i| PendingRejectionOutcome::report(i.rejection),
    );
}

#[nuclei::test]
async fn revoked_request_is_not_rejected_or_reported_as_terminalized() {
    use crate::request::admission::{
        terminalize_pending_request_rejection, PendingRejectionOutcome,
    };

    let fixture = ScopedWatcherFixture::new().await;
    let admin = gents_store::config_client::ConfigAccess::local_as(
        fixture.node.clone(),
        fixture.node_did.parse().unwrap(),
    );
    let client: identity::Did = fixture.client_access.actor_did().unwrap().parse().unwrap();
    for permission in [
        gents_store::config_client::NodePermission::DacRelationDelete,
        gents_store::config_client::NodePermission::DocumentDelete,
    ] {
        admin
            .grant_node_permission(&client, permission)
            .await
            .unwrap();
    }
    let mut input = fixture.request_input("req-revoked", "sess-revoked");
    input["request_hop"] = serde_json::json!(1);
    input["caused_by_parent_request_id"] = serde_json::json!("parent-req-exists");
    let created = fixture
        .client_access
        .transact_write("test.watcher.client_request", |txn| {
            let input = &input;
            Box::pin(async move {
                txn.execute_client_signed_create(
                    "mutation($input: AgentRequestMutationInputArg!) { create_AgentRequest(input: $input) { _docID } }",
                    &serde_json::json!({"input": input}),
                    gents_protocol::schemas::AGENT_REQUEST,
                )
                .await
            })
        })
        .await
        .unwrap();
    let revoked = gents_store::graphql::created_doc_id(&created, "AgentRequest").unwrap();
    let actor: identity::Did = fixture.agent.did().parse().unwrap();
    fixture
        .client_access
        .add_actor_relationship("AgentRequest", &revoked, "working_agent", &actor)
        .await
        .unwrap();
    let visible = fixture.request_row(&revoked).await;
    assert_eq!(visible["lifecycle_state"], "pending");
    fixture
        .client_access
        .delete_actor_relationship("AgentRequest", &revoked, "working_agent", &actor)
        .await
        .unwrap();
    let doc = gents_store::graphql::escape_graphql_string(&revoked);
    let hidden = fixture
        .access
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{doc}" }} }}) {{ _docID }} }}"#
        ))
        .await
        .unwrap();
    assert!(hidden["data"]["AgentRequest"]
        .as_array()
        .unwrap()
        .is_empty());

    admin
        .grant_node_permission(
            &actor,
            gents_store::config_client::NodePermission::DocumentDelete,
        )
        .await
        .unwrap();
    let absent = fixture
        .create_request(fixture.request_input("req-absent", "sess-absent"))
        .await;
    let absent_doc = gents_store::graphql::escape_graphql_string(&absent);
    // The requester owns its request; only its signed deletion removes it.
    fixture
        .client_access
        .transact_write("test.watcher.delete_absent", |txn| {
            let absent = &absent;
            Box::pin(async move { txn.delete_request_for_native_fixture(absent).await })
        })
        .await
        .unwrap();
    let gone = fixture
        .client_access
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{absent_doc}" }} }}) {{ _docID }} }}"#
        ))
        .await
        .unwrap();
    assert!(gone["data"]["AgentRequest"].as_array().unwrap().is_empty());

    for doc_id in [&revoked, &absent] {
        let result = terminalize_pending_request_rejection(
            &fixture.node,
            doc_id,
            &fixture.node_did,
            fixture.agent.did(),
            fixture.agent.as_ref(),
            "incoherent request",
            "test.watcher.revoked_rejection",
        )
        .await
        .expect("hidden and absent requests do not cause an authorization fallback");
        assert_eq!(result, PendingRejectionOutcome::NotMatched);
    }

    let mut accepted = fixture.request_input("req-visible-incoherent", "sess-visible");
    accepted["request_hop"] = serde_json::json!(1);
    accepted["caused_by_parent_request_id"] = serde_json::json!("parent-req-exists");
    let accepted_doc = fixture.create_request(accepted).await;
    let scan = fixture.watcher().scan_pending_requests().await.unwrap();
    assert!(scan.failures.is_empty(), "{:?}", scan.failures);
    assert!(scan.requests.is_empty(), "{:?}", scan.requests);
    assert_eq!(scan.terminalized_incoherent, ["req-visible-incoherent"]);
    assert_eq!(
        fixture.request_row(&accepted_doc).await["lifecycle_state"],
        "failed"
    );
    let row = fixture
        .client_access
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{doc}" }} }}) {{ lifecycle_state }} }}"#
        ))
        .await
        .unwrap();
    assert_eq!(row["data"]["AgentRequest"][0]["lifecycle_state"], "pending");
}

#[nuclei::test]
async fn incoherent_live_row_still_blocks_a_second_same_session_claim() {
    let fixture = ScopedWatcherFixture::new().await;
    let incoherent_doc_id = fixture
        .insert_incoherent_request("req-incoherent-active", "sess-incoherent")
        .await;
    fixture
        .update_request(
            &incoherent_doc_id,
            serde_json::json!({ "lifecycle_state": "processing" }),
        )
        .await;
    fixture
        .insert_request(
            "req-valid-pending",
            "sess-incoherent",
            "pending",
            "2026-03-12T00:00:01Z",
        )
        .await;

    let watcher = fixture.watcher();
    assert!(watcher.pending_requests().await.unwrap().is_empty());
}

#[nuclei::test]
async fn try_fetch_request_terminalizes_incoherent_parent_linkage() {
    let fixture = ScopedWatcherFixture::new().await;
    let mut incoherent = fixture.request_input("req-incoherent-fetch", "sess-incoherent");
    incoherent["request_hop"] = serde_json::json!(1);
    incoherent["caused_by_parent_request_id"] = serde_json::json!("parent-req-exists");
    let doc_id = fixture.create_request(incoherent).await;

    let watcher = fixture.watcher();
    let result = watcher.try_fetch_request(&doc_id).await.unwrap();
    assert!(result.is_none());
    let terminal = fixture.request_row(&doc_id).await;
    assert_eq!(terminal["lifecycle_state"], "failed");
    assert!(terminal["terminalized_at"].is_string());
    assert_eq!(terminal["terminal_redrive_attempts"], 0);
}

#[nuclei::test]
async fn later_request_cannot_overtake_delivered_native_session_head() {
    use crate::request::lifecycle::{ClaimOutcome, ExecutionOrigin, RequestLifecycle};

    let fixture = ScopedWatcherFixture::new().await;
    let session = "sess-requeue";
    let second = "2026-09-27T19:47:28Z";
    let continuation_id = "goal-cont-00000000000000000003-requeue";
    let wake_id = "background-completion-sess-requeue-00000000000000000000";
    let deliver = Duration::from_secs(5);
    let session_input = serde_json::json!({
        "node_did": fixture.node_did,
        "agent_did": fixture.agent.did(),
        "session_id": session,
        "created_at": second,
    });
    let agent = identity::Did::new(fixture.agent.did()).unwrap();
    fixture
        .client_access
        .transact_write("test.watcher.session", |txn| {
            let session_input = &session_input;
            let agent = &agent;
            Box::pin(async move {
                let created = txn
                    .execute_client_signed_create(
                        "mutation($input: AgentSessionMutationInputArg!) { create_AgentSession(input: $input) { _docID } }",
                        &serde_json::json!({"input": session_input}),
                        gents_protocol::schemas::AGENT_SESSION,
                    )
                    .await?;
                let doc_id = gents_store::graphql::created_doc_id(&created, "AgentSession")?;
                txn.add_actor_relationship("AgentSession", &doc_id, "working_agent", agent)
                    .await?;
                crate::session::interrupt_marker::create_in_txn(
                    txn,
                    &doc_id,
                    session_input["node_did"].as_str().unwrap_or_default(),
                    session_input["session_id"].as_str().unwrap_or_default(),
                )
                .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .expect("create agent-owned session");
    let mut continuation_input = fixture.request_input(continuation_id, session);
    continuation_input["created_at"] = serde_json::json!(second);
    let continuation_doc = fixture.create_request(continuation_input).await;
    let mut watcher = fixture.watcher();
    let continuation = nuclei::time::timeout(deliver, watcher.next_request())
        .await
        .expect("first delivery")
        .expect("watcher open")
        .expect("pending scan");
    assert_eq!(continuation.request_id, continuation_id);

    let mut wake_input = fixture.request_input(wake_id, session);
    wake_input["created_at"] = serde_json::json!(second);
    fixture.create_request(wake_input).await;
    assert!(wake_id < continuation_id);
    let mut lifecycle = RequestLifecycle::new_with_execution_binding(
        fixture.node.clone(),
        continuation,
        60,
        ExecutionOrigin::Interactive,
        "backend",
    );
    lifecycle
        .bind_managed_agent(fixture.agent.as_ref())
        .unwrap();
    assert_eq!(lifecycle.claim().await.unwrap(), ClaimOutcome::Claimed);
    assert!(watcher.pending_requests().await.unwrap().is_empty());
    let doc = gents_store::graphql::escape_graphql_string(&continuation_doc);
    let updated = fixture.access.write("test.watcher.complete", &format!(
        r#"mutation {{ update_AgentRequest(docID: "{doc}", input: {{ lifecycle_state: "completed" }}) {{ _docID }} }}"#
    )).await.expect("complete request as selected agent");
    assert_eq!(
        gents_store::graphql::mutation_documents(&updated, "update_AgentRequest")
            .unwrap()
            .unwrap()
            .len(),
        1
    );
    let wake = nuclei::time::timeout(deliver, watcher.next_request())
        .await
        .expect("next native arrival")
        .expect("watcher open")
        .expect("pending scan");
    assert_eq!(wake.request_id, wake_id);
}

#[nuclei::test]
async fn generated_watcher_convergence_reaches_fixed_point() {
    for case in gents_lean_vocab::families::event_delivery_watcher_convergence::cases::<String>() {
        assert!(case.input.initial_world.persistent_set.is_empty());
        assert!(case.input.initial_world.subscription_queue.is_empty());
        assert!(case.input.initial_world.processed_set.is_empty());
        assert!(case.input.initial_world.handled.is_empty());
        let fixture = ScopedWatcherFixture::new().await;
        let mut watcher = fixture.watcher();
        let mut offered = Vec::new();
        let mut attempts = Vec::new();
        let mut handled = Vec::new();
        for action in &case.input.actions {
            match action.kind.as_str() {
                "persist" => {
                    fixture
                        .insert_request(
                            &action.document,
                            &format!("session-{}", action.document),
                            "pending",
                            "2026-03-12T00:00:00Z",
                        )
                        .await;
                }
                "rescan" => {
                    let requests = watcher.pending_requests().await.unwrap();
                    while let Some(request) = super::cooldown::take_next_eligible_pending_request(
                        &mut watcher.processed_request_ids,
                        requests.clone(),
                        Instant::now(),
                    ) {
                        attempts.push(request.request_id.clone());
                        offered.push(request.request_id);
                    }
                }
                "handle" => {
                    let observed = offered.remove(0);
                    assert_eq!(observed, action.document);
                    handled.insert(0, observed);
                }
                other => panic!("unsupported trace action {other}"),
            }
        }
        let marks_before = watcher.processed_request_ids.clone();
        let requests = watcher.pending_requests().await.unwrap();
        let next = super::cooldown::take_next_eligible_pending_request(
            &mut watcher.processed_request_ids,
            requests,
            Instant::now(),
        );
        let fixed = next.is_none() && marks_before == watcher.processed_request_ids;
        if let Some(next) = next {
            offered.push(next.request_id);
        }
        case.check(Some(gents_lean_vocab::families::event_delivery_watcher_convergence::ConvergenceObservation {
            offered: attempts,
            handled,
            offered_after: offered,
            status: if fixed { "fixed_point" } else { "pending" }.into(),
        }));
    }
}

#[nuclei::test]
async fn watcher_hydrates_aged_background_wake_with_narrow_active_scan() {
    let fixture = ScopedWatcherFixture::new().await;
    fixture
        .insert_request(
            "req-processing-busy",
            "sess-busy",
            "processing",
            "2026-03-12T00:00:00Z",
        )
        .await;
    let normal_created = (chrono::Utc::now() - chrono::Duration::seconds(10))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    fixture
        .insert_request("req-normal", "sess-normal", "pending", &normal_created)
        .await;

    let aged_created = (chrono::Utc::now() - chrono::Duration::seconds(120))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let mut wake = fixture.request_input("req-aged-wake", "sess-wake");
    wake["created_at"] = serde_json::json!(aged_created);
    wake["execution_origin"] = serde_json::json!("scheduled");
    wake["input"] = serde_json::json!({
        "queue": {
            "source": "background_completion",
            "policy": "coalesce",
            "key": "background_completion:sess-wake",
            "queued_after_request_id": "parent",
            "background_completion_wake_version": 1
        }
    });
    fixture.create_request(wake).await;

    let pending = fixture.watcher().pending_requests().await.unwrap();
    assert_eq!(
        pending
            .iter()
            .map(|row| row.request_id.as_str())
            .collect::<Vec<_>>(),
        vec!["req-aged-wake", "req-normal"]
    );
    assert!(pending[0].input.queue.is_some());
}

#[nuclei::test]
async fn watcher_gates_delegated_recovery_between_scans_until_change_or_poll_period() {
    let fixture = ScopedWatcherFixture::new().await;
    let mut watcher = fixture.watcher();
    assert!(watcher
        .last_delegated_recovery
        .lock()
        .expect("recovery lock")
        .is_none());

    let _ = watcher.scan_pending_requests().await.unwrap();
    let first_stamp = *watcher
        .last_delegated_recovery
        .lock()
        .expect("recovery lock");
    assert!(first_stamp.is_some());

    let _ = watcher.scan_pending_requests().await.unwrap();
    let second_stamp = *watcher
        .last_delegated_recovery
        .lock()
        .expect("recovery lock");
    assert_eq!(second_stamp, first_stamp);

    watcher.set_agent_identities(Vec::new()).unwrap();
    assert!(watcher
        .last_delegated_recovery
        .lock()
        .expect("recovery lock")
        .is_none());

    let _ = watcher.scan_pending_requests().await.unwrap();
    assert!(watcher
        .last_delegated_recovery
        .lock()
        .expect("recovery lock")
        .is_some());
}

#[nuclei::test]
async fn pending_requests_quarantines_malformed_input_row_and_returns_valid_row_in_same_session() {
    let fixture = ScopedWatcherFixture::new().await;
    let mut bad = fixture.request_input("req-malformed-input", "sess-malformed-input");
    bad["input"] = serde_json::json!("not-an-object");
    let bad_doc = fixture.create_request(bad).await;
    fixture
        .create_request(fixture.request_input("req-valid-tail", "sess-malformed-input"))
        .await;

    let watcher = fixture.watcher();
    let pending = watcher.pending_requests().await.unwrap();
    assert_eq!(
        pending
            .iter()
            .map(|request| request.request_id.as_str())
            .collect::<Vec<_>>(),
        vec!["req-valid-tail"],
        "a pending row with malformed input must not poison or block valid work in the same session"
    );
    let terminal = fixture.request_row(&bad_doc).await;
    assert_eq!(terminal["lifecycle_state"], "failed");
    assert!(terminal["claimed_at"].is_null());
}

/// A scan over several Agents covers the same rows as one scan per Agent, each
/// exactly once, in the native arrival order the merge owner keeps. Rows
/// interleave across Agents, so neither the actor order nor one Agent's
/// timestamps reproduce it.
#[nuclei::test]
async fn multi_agent_scan_covers_every_per_agent_row_once_in_arrival_order() {
    let fixture = ScopedWatcherFixture::with_agent_count(3).await;
    let inserted = [
        (1, "req-z", "2026-03-12T00:00:00Z"),
        (2, "req-b", "2026-03-12T00:00:01Z"),
        (0, "req-a", "2026-03-12T00:00:01Z"),
        (2, "req-y", "2026-03-12T00:00:02Z"),
        (0, "req-m", "2026-03-12T00:00:03Z"),
    ];
    for (agent_index, request_id, created_at) in inserted {
        fixture
            .insert_request_for_index(
                agent_index,
                request_id,
                &format!("sess-{request_id}"),
                "pending",
                created_at,
            )
            .await;
    }
    let watcher = fixture.watcher_for_all();
    let merged = watcher.pending_requests().await.unwrap();
    let observed = merged
        .iter()
        .map(|request| request.request_id.as_str())
        .collect::<Vec<_>>();
    let arrival_order = inserted
        .iter()
        .map(|(_, request_id, _)| *request_id)
        .collect::<Vec<_>>();
    assert_eq!(
        observed, arrival_order,
        "one scan hands rows out in the native arrival order, across Agents"
    );

    let mut per_agent = Vec::new();
    for agent in &fixture.agents {
        let single =
            DefraWatcher::for_agents(fixture.node.clone(), &fixture.node_did, vec![agent.clone()])
                .unwrap();
        per_agent.extend(
            single
                .pending_requests()
                .await
                .unwrap()
                .into_iter()
                .map(|request| request.request_id),
        );
    }
    per_agent.sort();
    let mut covered = observed.clone();
    covered.sort();
    assert_eq!(
        covered, per_agent,
        "the merge neither drops nor duplicates a row any per-Agent scan saw"
    );

    fixture
        .insert_request_for_index(
            1,
            "req-late",
            "sess-late",
            "pending",
            "2026-03-12T00:00:04Z",
        )
        .await;
    let next = watcher.pending_requests().await.unwrap();
    let mut next_ids = next
        .iter()
        .map(|request| request.request_id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        next_ids.pop(),
        Some("req-late"),
        "a request created while a scan runs is picked up by the next scan"
    );
    next_ids.sort();
    assert_eq!(next_ids, covered, "the earlier rows are not lost");
}

/// Only held Agents are scanned: an Agent removed between scans contributes no
/// rows, and an Agent added contributes its own, each still handed out once.
#[nuclei::test]
async fn multi_agent_scan_follows_the_held_agent_set_between_scans() {
    let fixture = ScopedWatcherFixture::with_agent_count(2).await;
    fixture
        .insert_request_for_index(
            0,
            "req-first",
            "sess-first",
            "pending",
            "2026-03-12T00:00:00Z",
        )
        .await;
    fixture
        .insert_request_for_index(
            1,
            "req-second",
            "sess-second",
            "pending",
            "2026-03-12T00:00:01Z",
        )
        .await;
    let mut watcher = fixture.watcher_for_all();
    assert_eq!(
        watcher
            .pending_requests()
            .await
            .unwrap()
            .iter()
            .map(|request| request.request_id.as_str())
            .collect::<Vec<_>>(),
        ["req-first", "req-second"]
    );
    watcher
        .set_agent_identities(vec![fixture.agents[0].clone()])
        .unwrap();
    assert_eq!(
        watcher
            .pending_requests()
            .await
            .unwrap()
            .iter()
            .map(|request| request.request_id.as_str())
            .collect::<Vec<_>>(),
        ["req-first"],
        "an Agent removed between scans contributes no rows"
    );
    watcher
        .set_agent_identities(fixture.agents.clone())
        .unwrap();
    assert_eq!(
        watcher
            .pending_requests()
            .await
            .unwrap()
            .iter()
            .map(|request| request.request_id.as_str())
            .collect::<Vec<_>>(),
        ["req-first", "req-second"],
        "an Agent added between scans contributes its own rows, once"
    );
}

/// One query filtered on several `agent_did`s cannot keep the per-Agent
/// identity: `delivered_requests.read` is the row's own `working_agent`,
/// `reader`, session read and Agent `session_read`, so an Agent reads only its
/// own rows and the hosting node key is refused `RequestWatch` outright
/// (`Identity.RuntimeActorAuthority`). This is why the scan fans out per Agent.
#[nuclei::test]
async fn no_single_agent_identity_reads_every_held_agents_requests() {
    let fixture = ScopedWatcherFixture::with_agent_count(2).await;
    fixture
        .insert_request_for_index(0, "req-a", "sess-a", "pending", "2026-03-12T00:00:00Z")
        .await;
    fixture
        .insert_request_for_index(1, "req-b", "sess-b", "pending", "2026-03-12T00:00:01Z")
        .await;
    let dids = fixture
        .agents
        .iter()
        .map(|agent| format!("\"{}\"", agent.did()))
        .collect::<Vec<_>>()
        .join(", ");
    let query = format!(
        "{{ AgentRequest(filter: {{ agent_did: {{ _in: [{dids}] }} }}) {{ request_id agent_did }} }}"
    );
    for (index, access) in fixture.accesses.iter().enumerate() {
        let visible = access.execute(&query).await.unwrap()["data"]["AgentRequest"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["request_id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        assert_eq!(
            visible,
            [format!("req-{}", ["a", "b"][index])],
            "Agent {index} reads only the requests it works"
        );
    }
    let node_key = gents_store::config_client::ConfigAccess::local_as(
        fixture.node.clone(),
        fixture.node_did.parse().unwrap(),
    );
    let refused = gents_store::config_client::ensure_access_for_runtime_path(
        &node_key,
        &fixture.node_did,
        gents_store::config_client::RuntimePath::RequestWatch,
    );
    assert!(
        gents_store::config_client::is_runtime_actor_authority_error(
            &refused.expect_err("the node key may not watch private requests")
        ),
        "RequestWatch refuses the hosting node key"
    );
}

/// Profile: reports the cost of one scan by Agent count (1, 6, 20) rather than
/// asserting a budget. Run with `--ignored --nocapture`.
#[nuclei::test(threads = 2)]
#[ignore = "profile: reports measurements rather than asserting them"]
async fn scan_pending_requests_profile() {
    for count in [1_usize, 6, 20] {
        let fixture = ScopedWatcherFixture::with_agent_count(count).await;
        for index in 0..fixture.agents.len() {
            fixture
                .insert_request_for_index(
                    index,
                    &format!("profile-{index}"),
                    &format!("profile-session-{index}"),
                    "pending",
                    "2026-03-12T00:00:00Z",
                )
                .await;
        }
        let watcher = fixture.watcher_for_all();
        // Warm both paths once so the first scan's fixed costs leave the sample.
        watcher.pending_requests().await.unwrap();
        let mut samples = Vec::new();
        for _ in 0..15 {
            let started = std::time::Instant::now();
            let pending = watcher.pending_requests().await.unwrap();
            assert_eq!(pending.len(), count);
            samples.push(started.elapsed());
        }
        samples.sort();
        let p50 = samples[samples.len() / 2];
        println!(
            "scan agents={count} p50={:?} min={:?} max={:?}",
            p50,
            samples[0],
            samples[samples.len() - 1]
        );
    }
}

/// Profile: send -> claim through the watcher owner on a node holding 1, 6 and
/// 20 Agents. Each sample submits a User-signed request, takes the watcher's
/// scan, and claims the row as its Agent, so the scan's cost is inside the
/// measurement. Reports rather than asserts a budget.
#[nuclei::test(threads = 2)]
#[ignore = "profile: reports measurements rather than asserting them"]
async fn send_to_claim_profile() {
    use crate::request::lifecycle::{ClaimOutcome, ExecutionOrigin, RequestLifecycle};

    for count in [1_usize, 6, 20] {
        let fixture = ScopedWatcherFixture::with_agent_count(count).await;
        let watcher = fixture.watcher_for_all();
        // Warm the scan path once so its fixed costs leave the samples.
        let _ = watcher.pending_requests().await.unwrap();
        let mut samples = Vec::new();
        for turn in 0..9 {
            let request_id = format!("profile-{count}-{turn}");
            let session = format!("profile-{count}-{turn}-session");
            let started = std::time::Instant::now();
            fixture
                .insert_request_for_index(
                    0,
                    &request_id,
                    &session,
                    "pending",
                    "2026-03-12T00:00:00Z",
                )
                .await;
            let pending = watcher.pending_requests().await.unwrap();
            let request = pending
                .into_iter()
                .find(|request| request.request_id == request_id)
                .expect("the scan finds the submitted request");
            let mut lifecycle = RequestLifecycle::new_with_execution_binding(
                fixture.node.clone(),
                request,
                60,
                ExecutionOrigin::Interactive,
                "profile-backend",
            );
            lifecycle
                .bind_managed_agent(fixture.agent.as_ref())
                .unwrap();
            assert_eq!(
                lifecycle.claim_with_identity().await.unwrap(),
                ClaimOutcome::Claimed
            );
            samples.push(started.elapsed());
            fixture.set_completed(&lifecycle.request().doc_id).await;
        }
        samples.sort();
        let p50 = samples[samples.len() / 2];
        println!(
            "send->claim agents={count} p50={:?} min={:?} max={:?}",
            p50,
            samples[0],
            samples[samples.len() - 1]
        );
    }
}

/// A request written *during* a scan sits between the concurrent reads and the
/// merge, so that scan cannot see it; the next scan must, and it must neither
/// drop nor reorder the rows the first scan handed out.
#[nuclei::test]
async fn a_request_created_during_a_scan_is_picked_up_by_the_next_scan_in_order() {
    use std::sync::Arc;

    use crate::request::watcher::ScanGate;

    let fixture = ScopedWatcherFixture::with_agent_count(2).await;
    fixture
        .insert_request_for_index(
            0,
            "req-first",
            "sess-first",
            "pending",
            "2026-03-12T00:00:00Z",
        )
        .await;
    fixture
        .insert_request_for_index(
            1,
            "req-second",
            "sess-second",
            "pending",
            "2026-03-12T00:00:01Z",
        )
        .await;
    let gate = ScanGate::new();
    let reached = Arc::clone(&gate.reached);
    let release = Arc::clone(&gate.release);
    let watcher = fixture.watcher_for_all().with_scan_gate(gate);
    let mut scan = std::pin::pin!(watcher.pending_requests());
    nuclei::select! {
        biased;
        _ = reached.notified() => {}
        result = scan.as_mut() => panic!("the scan finished before its reads: {result:?}"),
    }
    fixture
        .insert_request_for_index(
            1,
            "req-during",
            "sess-during",
            "pending",
            "2026-03-11T00:00:00Z",
        )
        .await;
    release.notify_one();
    let first = scan.await.unwrap();
    assert_eq!(
        first
            .iter()
            .map(|request| request.request_id.as_str())
            .collect::<Vec<_>>(),
        ["req-first", "req-second"],
        "a row created after the reads began is not in that scan"
    );
    let second = watcher.pending_requests().await.unwrap();
    assert_eq!(
        second
            .iter()
            .map(|request| request.request_id.as_str())
            .collect::<Vec<_>>(),
        ["req-first", "req-second", "req-during"],
        "the next scan keeps the rows the first scan handed out in place and adds the mid-scan row once"
    );
}

/// A parked Agent and a cooling-down Agent are scanned alongside active ones:
/// the parked Agent's row is observed and left parked, the cooling-down Agent's
/// row is not re-offered, and the active Agent's work is still handed out once.
#[nuclei::test]
async fn a_parked_and_a_cooling_agent_do_not_block_the_other_agents_rows() {
    use crate::request::watcher::cooldown::ProcessedMark;
    use crate::request::watcher::Watcher as _;

    let fixture = ScopedWatcherFixture::with_agent_count(3).await;
    fixture
        .insert_request_for_index(
            0,
            "req-active",
            "sess-active",
            "pending",
            "2026-03-12T00:00:00Z",
        )
        .await;
    let parked = fixture
        .insert_request_for_index(
            1,
            "req-parked",
            "sess-parked",
            "waitingForBackend",
            "2026-03-12T00:00:01Z",
        )
        .await;
    fixture
        .insert_request_for_index(
            2,
            "req-cooling",
            "sess-cooling",
            "pending",
            "2026-03-12T00:00:02Z",
        )
        .await;
    let mut watcher = fixture.watcher_for_all();
    watcher.processed_request_ids.insert(
        "req-cooling".into(),
        ProcessedMark {
            at: Instant::now(),
            queue_session: Some("sess-cooling".into()),
            execution_generation: None,
        },
    );
    let pending = watcher.pending_requests().await.unwrap();
    assert_eq!(
        pending
            .iter()
            .map(|request| request.request_id.as_str())
            .collect::<Vec<_>>(),
        ["req-active", "req-cooling"],
        "the parked Agent contributes no claimable row and no other Agent's row is lost"
    );
    let delivered = watcher.next_request().await.unwrap().unwrap();
    assert_eq!(
        delivered.request_id, "req-active",
        "the active Agent's row is handed out while one Agent is parked and another cools down"
    );
    let parked_row = fixture.request_row_for_index(1, &parked).await;
    assert_eq!(parked_row["lifecycle_state"], "waitingForBackend");
    assert!(parked_row["claimed_at"].is_null());
}

#[nuclei::test]
async fn watcher_releases_session_cooldown_immediately_after_expired_lease_recovery() {
    use crate::request::watcher::cooldown::ProcessedMark;
    use crate::request::watcher::Watcher as _;

    let fixture = ScopedWatcherFixture::new().await;
    let active_doc = fixture
        .insert_request(
            "req-expired-a",
            "sess-expired-drain",
            "processing",
            "2026-03-12T00:00:00Z",
        )
        .await;
    fixture
        .insert_request(
            "req-queued-b",
            "sess-expired-drain",
            "pending",
            "2026-03-12T00:00:01Z",
        )
        .await;
    fixture
        .insert_request(
            "req-continue-c",
            "sess-expired-drain",
            "pending",
            "2026-03-12T00:00:02Z",
        )
        .await;
    fixture
        .insert_request(
            "req-other-session",
            "sess-unrelated",
            "pending",
            "2026-03-12T00:00:03Z",
        )
        .await;
    fixture
        .insert_request(
            "req-cooling-unrelated",
            "sess-still-cooling",
            "pending",
            "2026-03-12T00:00:04Z",
        )
        .await;

    let mut watcher = fixture
        .watcher()
        .with_fallback(gents_store::test_support::UNREACHED_DEADLINE);
    watcher.processed_request_ids.insert(
        "req-queued-b".into(),
        ProcessedMark {
            at: Instant::now(),
            queue_session: Some("sess-expired-drain".into()),
            execution_generation: None,
        },
    );
    watcher.processed_request_ids.insert(
        "req-cooling-unrelated".into(),
        ProcessedMark {
            at: Instant::now(),
            queue_session: Some("sess-still-cooling".into()),
            execution_generation: None,
        },
    );

    // First scan observes `sess-expired-drain` blocked by `req-expired-a` and
    // delivers the unrelated session's request.
    let first = nuclei::time::timeout(
        gents_store::test_support::STALL_CEILING,
        watcher.next_request(),
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap();
    assert_eq!(first.request_id, "req-other-session");
    assert!(
        watcher.blocked_sessions.contains("sess-expired-drain"),
        "blocked session must be recorded while req-expired-a is processing"
    );

    // Now `req-expired-a` transitions to `failed: execution lease expired`.
    let fail_mutation = format!(
        r#"mutation {{ update_AgentRequest(docID: "{}", input: {{ lifecycle_state: "failed", failure_reason: "execution lease expired" }}) {{ _docID }} }}"#,
        gents_store::graphql::escape_graphql_string(&active_doc),
    );
    fixture
        .access
        .write("test.watcher.expire_a", &fail_mutation)
        .await
        .unwrap();

    // `req-queued-b` must be delivered immediately on the next wake without
    // waiting out the 30s cooldown, while unrelated session cooldowns stay intact.
    let next = nuclei::time::timeout(
        gents_store::test_support::STALL_CEILING,
        watcher.next_request(),
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap();
    assert_eq!(next.request_id, "req-queued-b");
    assert!(
        watcher
            .processed_request_ids
            .contains_key("req-cooling-unrelated"),
        "unrelated session cooldown marks must remain intact"
    );
}
