use super::*;
use gents_protocol::request_lifecycle::RequestLifecycleState;

use crate::types::TriggerView;

fn canonical_session(requester: Option<&str>) -> AgentSession {
    serde_json::from_value(serde_json::json!({
        "session_id":"session", "node_did":"did:test:owner", "requester_did":requester,
        "agent_did":"agent", "created_at":"2026-09-01T00:00:00Z",
        "title":{"text":"Saved title","source":"user"}, "tags":["review"],
        "provenance":{"task_id":"task","fork":{"source_session_id":"parent","at_user_turn":2}}
    }))
    .expect("canonical session")
}

fn indexed_session(requester: Option<&str>) -> AgentSession {
    let mut session = canonical_session(requester);
    session.observation = Some(SessionObservation {
        reply_preview: Some("latest reply".into()),
        last_activity_at: "2026-09-02T00:00:00Z".into(),
        preview: Some("latest prompt".into()),
        latest_request: Some(SessionRequestObservation {
            request_doc_id: "physical-head".into(),
            request_id: "logical-head".into(),
            lifecycle_state: RequestLifecycleState::Processing,
        }),
    });
    session
}

fn indexed_request(requester: Option<&str>) -> AgentRequestRow {
    AgentRequestRow {
        purpose: Some(gents_protocol::request_admission::RequestPurpose::Normal),
        doc_id: Some("physical-head".into()),
        request_id: "logical-head".into(),
        node_did: Some("did:test:owner".into()),
        requester_did: requester.map(str::to_owned),
        session_id: Some("session".into()),
        agent_did: Some("agent".into()),
        lifecycle_state: Some(RequestLifecycleState::Processing),
        ..Default::default()
    }
}

#[test]
fn canonical_empty_sessions_preserve_title_fork_and_requester_groups() {
    let summaries = session_summaries(
        &[
            canonical_session(None),
            canonical_session(Some("did:test:requester")),
        ],
        &[],
        "did:test:owner",
        &[],
        &[],
    );
    assert_eq!(summaries.len(), 2);
    assert_eq!(summaries[0].session_id, summaries[1].session_id);
    assert_ne!(summaries[0].requester_did, summaries[1].requester_did);
    for summary in summaries {
        assert_eq!(summary.title.as_deref(), Some("Saved title"));
        assert_eq!(summary.task_id.as_deref(), Some("task"));
        assert_eq!(summary.tags, ["review"]);
        assert_eq!(summary.provenance.unwrap().fork.unwrap().at_user_turn, 2);
        assert_eq!(summary.created_at.as_deref(), Some("2026-09-01T00:00:00Z"));
        assert!(summary.latest_request_doc_id.is_none());
    }
}

#[test]
fn missing_indexed_request_does_not_fall_back_to_older_or_foreign_rows() {
    let session = indexed_session(None);
    let mut older = indexed_request(None);
    older.doc_id = Some("older-physical".into());
    older.lifecycle_state = Some(RequestLifecycleState::Completed);
    let mut foreign = indexed_request(Some("did:test:foreign"));
    foreign.lifecycle_state = Some(RequestLifecycleState::Failed);
    let summaries = session_summaries(&[session], &[older, foreign], "did:test:owner", &[], &[]);
    assert_eq!(
        summaries[0].latest_request_doc_id.as_deref(),
        Some("physical-head")
    );
    assert_eq!(summaries[0].status.as_deref(), Some("processing"));
    assert_eq!(summaries[0].preview_text.as_deref(), Some("latest prompt"));
    assert_eq!(summaries[0].reply_preview.as_deref(), Some("latest reply"));
    assert!(
        session_summaries(&[], &[indexed_request(None)], "did:test:owner", &[], &[]).is_empty()
    );
}

#[test]
fn verified_worker_lineage_inherits_the_task_without_changing_provenance() {
    let mut parent = canonical_session(Some("did:test:requester"));
    parent.session_id = "parent".into();
    let mut child = canonical_session(Some("did:test:requester"));
    child.session_id = "child".into();
    child.provenance = None;
    let mut summaries = session_summaries(
        &[parent.clone(), child.clone()],
        &[],
        "did:test:owner",
        &[],
        &[],
    );
    let child_summary = summaries
        .iter_mut()
        .find(|summary| summary.session_id == "child")
        .unwrap();
    child_summary.started_by = Some(crate::types::LinkedSessionView {
        node_did: "did:test:owner".into(),
        session_id: "parent".into(),
        requester_did: Some("did:test:requester".into()),
        cause_request_doc_id: "opening".into(),
    });
    super::super::runtime_tasks::apply_originating_tasks(&mut summaries, &[], "did:test:owner");
    let child_summary = summaries
        .iter()
        .find(|summary| summary.session_id == "child")
        .unwrap();
    assert_eq!(child_summary.task_id.as_deref(), Some("task"));
    assert!(child_summary.provenance.is_none());

    let mut ambiguous = session_summaries(
        &[parent.clone(), parent, child],
        &[],
        "did:test:owner",
        &[],
        &[],
    );
    let child_summary = ambiguous
        .iter_mut()
        .find(|summary| summary.session_id == "child")
        .unwrap();
    child_summary.started_by = Some(crate::types::LinkedSessionView {
        node_did: "did:test:owner".into(),
        session_id: "parent".into(),
        requester_did: Some("did:test:requester".into()),
        cause_request_doc_id: "opening".into(),
    });
    super::super::runtime_tasks::apply_originating_tasks(&mut ambiguous, &[], "did:test:owner");
    assert!(ambiguous
        .iter()
        .find(|summary| summary.session_id == "child")
        .unwrap()
        .task_id
        .is_none());
}

#[test]
fn session_reply_previews_are_cut_on_a_character_boundary() {
    let reply_for = |reply: String| {
        let mut session = indexed_session(None);
        session
            .observation
            .as_mut()
            .expect("observation")
            .reply_preview = Some(reply);
        session_summaries(&[session], &[], "did:test:owner", &[], &[])
            .remove(0)
            .reply_preview
            .expect("reply preview")
    };
    let exact = "a".repeat(120);
    assert_eq!(reply_for(exact.clone()), exact);
    let cut = reply_for("é".repeat(200));
    assert_eq!(cut, format!("{}…", "é".repeat(120)));
    assert_eq!(
        reply_for(format!("{} tail", "b".repeat(119))),
        format!("{}…", "b".repeat(119))
    );
}

#[test]
fn session_summary_uses_request_lifecycle_not_retired_response_rows() {
    let summaries = session_summaries(
        &[indexed_session(Some("did:test:requester"))],
        &[indexed_request(Some("did:test:requester"))],
        "did:test:owner",
        &[],
        &[],
    );
    assert_eq!(summaries[0].turn_state.as_deref(), Some("running"));
}

#[test]
fn live_session_response_requires_physical_and_requester_identity() {
    let session = indexed_session(Some("did:test:requester"));
    let mut wrong_physical = indexed_request(Some("did:test:requester"));
    wrong_physical.doc_id = Some("wrong-physical".into());
    wrong_physical.lifecycle_state = Some(RequestLifecycleState::Failed);
    let mut wrong_requester = indexed_request(None);
    wrong_requester.lifecycle_state = Some(RequestLifecycleState::Completed);
    let adversarial = session_summaries(
        std::slice::from_ref(&session),
        &[wrong_physical, wrong_requester],
        "did:test:owner",
        &[],
        &[],
    );
    assert_eq!(adversarial[0].turn_state.as_deref(), Some("running"));
    assert_eq!(adversarial[0].status.as_deref(), Some("processing"));
    let exact = session_summaries(
        &[session],
        &[indexed_request(Some("did:test:requester"))],
        "did:test:owner",
        &[],
        &[],
    );
    assert_eq!(
        exact[0].latest_request_doc_id.as_deref(),
        Some("physical-head")
    );
    assert_eq!(exact[0].turn_state.as_deref(), Some("running"));
}

#[test]
fn task_run_history_is_node_scoped_when_trigger_ids_match() {
    let store = ClientStore::from_rows(ClientStoreRows {
        requests: vec![
            AgentRequestRow {
                purpose: Some(gents_protocol::request_admission::RequestPurpose::Normal),
                doc_id: Some("doc-mini-1".into()),
                request_id: "req-mini-1".into(),
                node_did: Some("did:test:mini-1".into()),
                session_id: Some("session-mini-1".into()),
                lifecycle_state: Some(RequestLifecycleState::Completed),
                caused_by_trigger_id: Some("shared-schedule".into()),
                caused_by_trigger_kind: Some("schedule".into()),
                ..Default::default()
            },
            AgentRequestRow {
                purpose: Some(gents_protocol::request_admission::RequestPurpose::Normal),
                doc_id: Some("doc-mini-2".into()),
                request_id: "req-mini-2".into(),
                node_did: Some("did:test:mini-2".into()),
                session_id: Some("session-mini-2".into()),
                lifecycle_state: Some(RequestLifecycleState::Completed),
                caused_by_trigger_id: Some("shared-schedule".into()),
                caused_by_trigger_kind: Some("schedule".into()),
                ..Default::default()
            },
        ],
        ..ClientStoreRows::default()
    });
    let triggers = vec![TriggerView {
        config: serde_json::from_value(serde_json::json!({
            "node_did":"did:test:mini-1", "trigger_id":"shared-schedule", "task_id":"task-1",
            "source":{"kind":"schedule","schedule_id":"schedule"}
        }))
        .expect("trigger"),
        next_run_at: None,
        last_attempt_at: None,
        last_fired_source_doc_id: None,
        last_status: None,
        last_error: None,
        fire_count: None,
    }];
    let histories = task_run_histories(&store, "did:test:mini-1", &triggers);
    let runs = histories.get("task-1").unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].request_id, "req-mini-1");
}

#[test]
fn manual_task_history_uses_exact_opening_and_preserves_later_turns() {
    let mut session = indexed_session(Some("requester"));
    session.provenance.as_mut().unwrap().opening_request_doc_id = Some("opening-doc".into());
    let mut opening = indexed_request(Some("requester"));
    opening.doc_id = Some("opening-doc".into());
    opening.request_id = "opening".into();
    opening.caused_by_trigger_kind = Some("manual".into());
    opening.lifecycle_state = Some(RequestLifecycleState::Completed);
    let mut foreign = opening.clone();
    foreign.request_id = "foreign".into();
    foreign.requester_did = Some("other".into());
    let mut wrong_agent = opening.clone();
    wrong_agent.request_id = "wrong-agent".into();
    wrong_agent.agent_did = Some("other".into());
    let later = indexed_request(Some("requester"));
    let store = ClientStore::from_rows(ClientStoreRows {
        sessions: vec![session.clone()],
        requests: vec![opening.clone(), foreign, wrong_agent, later.clone()],
        ..Default::default()
    });
    let histories = task_run_histories(&store, "did:test:owner", &[]);
    assert_eq!(histories["task"].len(), 1);
    assert_eq!(histories["task"][0].request_id, "opening");
    let summaries = session_summaries(
        &[session.clone()],
        &[opening.clone(), later],
        "did:test:owner",
        &[],
        &[],
    );
    assert_eq!(summaries[0].task_id.as_deref(), Some("task"));
    assert_eq!(summaries[0].trigger_kind.as_deref(), Some("manual"));
    assert_eq!(
        summaries[0].latest_request_id.as_deref(),
        Some("logical-head")
    );

    let ambiguous = ClientStore::from_rows(ClientStoreRows {
        sessions: vec![session.clone(), session],
        requests: vec![opening],
        ..Default::default()
    });
    assert!(!task_run_histories(&ambiguous, "did:test:owner", &[]).contains_key("task"));

    let mut duplicate = indexed_request(Some("requester"));
    duplicate.doc_id = Some("opening-doc".into());
    let mut other = duplicate.clone();
    other.request_id = "conflicting-opening".into();
    let mut session = indexed_session(Some("requester"));
    session.provenance.as_mut().unwrap().opening_request_doc_id = Some("opening-doc".into());
    let ambiguous_request = ClientStore::from_rows(ClientStoreRows {
        sessions: vec![session],
        requests: vec![duplicate, other],
        ..Default::default()
    });
    assert!(!task_run_histories(&ambiguous_request, "did:test:owner", &[]).contains_key("task"));
}

#[test]
fn task_histories_keep_eight_latest_rows_per_task_without_foreign_or_duplicate_triggers() {
    let request = |index, owner: &str, trigger: &str| AgentRequestRow {
        purpose: Some(gents_protocol::request_admission::RequestPurpose::Normal),
        request_id: format!("{trigger}-{index:02}"),
        node_did: Some(owner.into()),
        caused_by_trigger_id: Some(trigger.into()),
        created_at: Some(format!("2026-01-01T00:00:{index:02}Z")),
        ..Default::default()
    };
    let trigger = |id: &str, task: &str| TriggerView {
        config: serde_json::from_value(serde_json::json!({
            "node_did":"owner", "trigger_id":id, "task_id":task,
            "source":{"kind":"schedule","schedule_id":"schedule"}
        }))
        .unwrap(),
        next_run_at: None,
        last_attempt_at: None,
        last_fired_source_doc_id: None,
        last_status: None,
        last_error: None,
        fire_count: None,
    };
    let store = ClientStore::from_rows(ClientStoreRows {
        requests: (0..20)
            .map(|i| request(i, "owner", "a"))
            .chain((0..4).map(|i| request(i, "owner", "b")))
            .chain((30..40).map(|i| request(i, "foreign", "a")))
            .collect(),
        ..Default::default()
    });
    let histories = task_run_histories(
        &store,
        "owner",
        &[
            trigger("a", "task-a"),
            trigger("a", "task-a"),
            trigger("b", "task-b"),
        ],
    );
    assert_eq!(
        histories["task-a"]
            .iter()
            .map(|row| row.request_id.as_str())
            .collect::<Vec<_>>(),
        ["a-19", "a-18", "a-17", "a-16", "a-15", "a-14", "a-13", "a-12"]
    );
    assert_eq!(histories["task-b"].len(), 4);
    assert_eq!(histories.len(), 2);

    // Equal timestamps break by request_id DESC, and equal (created_at, request_id)
    // preserves stable slice order regardless of post-loop sorting.
    let mut tied = (0..10)
        .map(|i| {
            let mut row = request(0, "owner", "tie");
            row.request_id = format!("tie-{:02}", i / 2);
            row.doc_id = Some(format!("doc-{i:02}"));
            row
        })
        .collect::<Vec<_>>();
    let mut newer = request(1, "owner", "tie");
    newer.doc_id = Some("doc-newer".into());
    tied.push(newer);
    let tied_store = ClientStore::from_rows(ClientStoreRows {
        requests: tied,
        ..Default::default()
    });
    let tied_histories = task_run_histories(&tied_store, "owner", &[trigger("tie", "task-tie")]);
    assert_eq!(
        tied_histories["task-tie"]
            .iter()
            .map(|row| row.request_doc_id.as_deref().unwrap())
            .collect::<Vec<_>>(),
        [
            "doc-newer",
            "doc-08",
            "doc-09",
            "doc-06",
            "doc-07",
            "doc-04",
            "doc-05",
            "doc-02"
        ]
    );
}

#[test]
fn task_recent_runs_view_consumes_generated_trigger_dispatch_lineage_contract_cases() {
    for (index, case) in
        gents_lean_vocab::families::trigger_contracts_recent_run::cases::<String, String, String>()
            .into_iter()
            .enumerate()
    {
        let input = &case.input;
        let task_id = format!("contract-task-{}", input.name);
        let request_id = format!("contract-req-{index}");
        let created_at = format!("2026-04-21T12:{index:02}:00Z");
        let trigger_id = input
            .trigger_id
            .as_deref()
            .expect("schedule and event dispatches carry a trigger id");
        let kind = match input.trigger_kind.as_str() {
            "schedule" => gents_documents::task_delivery::TriggerKind::Schedule,
            "event" => gents_documents::task_delivery::TriggerKind::Event,
            other => panic!(
                "case {} is not a trigger-caused dispatch: {other}",
                input.name
            ),
        };
        let trigger_kind = kind.as_str();
        let execution_origin =
            gents_automation::triggers::engine::production_materializer::execution_origin_for_trigger_kind(kind);

        let source = if trigger_kind == "schedule" {
            serde_json::json!({"kind":"schedule","schedule_id":"schedule"})
        } else {
            serde_json::json!({"kind":"event","event_source_id":"event-source"})
        };
        let triggers = vec![TriggerView {
            config: serde_json::from_value(serde_json::json!({
                "node_did":"did:test:contract-node", "trigger_id": trigger_id,
                "task_id": task_id, "source":source, "concurrency":input.concurrency
            }))
            .unwrap(),
            next_run_at: None,
            last_attempt_at: Some(created_at.clone()),
            last_fired_source_doc_id: Some("source-doc-1".into()),
            last_status: Some("completed".into()),
            last_error: None,
            fire_count: Some(1),
        }];
        let store = ClientStore::from_rows(ClientStoreRows {
            requests: vec![AgentRequestRow {
                purpose: Some(gents_protocol::request_admission::RequestPurpose::Normal),
                request_id: request_id.clone(),
                node_did: Some("did:test:contract-node".to_string()),
                requester_did: None,
                agent_did: Some("contract-agent".to_string()),
                session_id: Some(format!("contract-session-{index}")),
                retry_parent_request: None,
                retry_root_request: None,
                superseded_by_request: None,
                content: Some("contract prompt".to_string()),
                max_total_tokens: None,
                lifecycle_state: Some(RequestLifecycleState::Completed),
                backend_id: None,
                execution_origin: Some(execution_origin.as_str().to_owned()),
                failure_reason: None,
                terminalized_at: None,
                terminal_redrive_attempts: None,
                created_at: Some(created_at.clone()),
                claimed_at: None,
                deadline: None,
                retry_count: Some(0),
                caused_by_trigger_id: Some(trigger_id.to_string()),
                caused_by_trigger_kind: Some(trigger_kind.to_string()),
                caused_by_correlation: None,
                caused_by_trigger_context: None,
                caused_by_trigger_doc_id: None,
                caused_by_source_doc_id: None,
                caused_by_parent_request_id: None,
                interrupt_generation: None,
                valid_until: None,
                workspace_id: None,
                workspace_authority: None,
                workspace_seal_hash: None,
                ..Default::default()
            }],
            ..ClientStoreRows::default()
        });

        let recent_runs = recent_runs_for_task_views(&triggers, "did:test:contract-node", &task_id);
        assert_eq!(
            recent_runs.total_fires, 1,
            "case {} should project one recent fire",
            input.name
        );
        assert_eq!(
            recent_runs.last_attempt_at.as_deref(),
            Some(created_at.as_str()),
            "case {} should surface the trigger bookkeeping timestamp",
            input.name
        );
        assert_eq!(
            recent_runs.last_status.as_deref(),
            Some("completed"),
            "case {} should surface the latest attempt's status",
            input.name
        );
        assert!(
            recent_runs.last_error.is_none(),
            "case {} must not invent an error for a clean latest attempt",
            input.name
        );
        assert_eq!(
            recent_runs.schedule_count,
            usize::from(trigger_kind == "schedule"),
            "case {} schedule count drifted",
            input.name
        );
        assert_eq!(
            recent_runs.event_count,
            usize::from(trigger_kind == "event"),
            "case {} event trigger count drifted",
            input.name
        );

        let histories = task_run_histories(&store, "did:test:contract-node", &triggers);
        let run_history = histories.get(&task_id).unwrap();
        assert_eq!(
            run_history.len(),
            1,
            "case {} should project one recent-runs history row",
            input.name
        );
        let run = &run_history[0];
        assert_eq!(run.request_id, request_id);
        case.check(
            gents_lean_vocab::families::trigger_contracts_recent_run::RecentRunOutput {
                request_caused_by_id: run.caused_by_trigger_id.clone(),
                request_caused_by_kind: run.caused_by_trigger_kind.clone(),
                execution_origin: run.execution_origin.clone(),
            },
        );
    }
}

fn starter_receipt(
    session: &AgentSession,
    session_doc_id: &str,
    source: &gents_protocol::session::SessionReference,
    parent: &str,
) -> gents_protocol::session::SessionCreationReceipt {
    gents_protocol::session::SessionCreationReceipt {
        node_did: session.node_did.clone(),
        session_id: session.session_id.clone(),
        session_doc_id: session_doc_id.into(),
        requester_did: session.requester_did.clone(),
        agent_did: session.agent_did.clone(),
        opening_request_doc_id: "opening".into(),
        cause: gents_protocol::session::SessionCreationCause::AgentNew,
        cause_binding: "tool".into(),
        starter: Some(gents_protocol::session::SessionCreationStarter {
            source: source.clone(),
            parent_request_doc_id: parent.into(),
        }),
        signature: Vec::new(),
    }
}

#[tokio::test]
async fn recorded_summary_starters_follow_the_starter_verification_model() {
    use crate::test_support::SessionRead;
    use gents_store::identity::NodeIdentity;
    let cases = gents_lean_vocab::families::contracts_starter_verification::cases();
    let dir = tempfile::tempdir().unwrap();
    let signer =
        gents_store::identity::KeyIdentity::load_or_create(dir.path().join("node.key"), None)
            .unwrap();
    for requester in [None, Some("did:test:source-requester")] {
        // An agent-started session's receipt is signed by its requester, the
        // Agent that created it.
        let mut session = canonical_session(Some(signer.did()));
        let source = gents_protocol::session::SessionReference {
            node_did: "did:test:remote-node".into(),
            session_id: "source-session".into(),
            requester_did: requester.map(str::to_owned),
        };
        let mut receipt = starter_receipt(&session, "physical-session", &source, "missing-request");
        receipt.signature = signer.sign(&receipt.signing_payload()).await.unwrap();
        session.provenance = Some(gents_protocol::session::SessionProvenance {
            parent_request_doc_id: Some("missing-request".into()),
            opening_request_doc_id: Some("opening".into()),
            started_by: Some(source.clone()),
            creation_receipt: Some(receipt),
            ..Default::default()
        });
        let mut row = serde_json::to_value(&session).unwrap();
        row["_docID"] = "physical-session".into();
        row["started_by_node_did"] = source.node_did.clone().into();
        row["started_by_session_id"] = source.session_id.clone().into();
        let scope = gents_protocol::session::SessionScope::from(&session);
        let candidate = |name: &str| {
            let mut row = row.clone();
            match name {
                "valid" => {}
                "source" => {
                    row["provenance"]["started_by"]["session_id"] = "forged".into();
                    row["started_by_session_id"] = "forged".into();
                }
                "physical" => row["_docID"] = "different-physical-session".into(),
                "index" => row["started_by_session_id"] = "other".into(),
                "parent" => row["provenance"]["parent_request_doc_id"] = "forged-parent".into(),
                "signature" => {
                    let signature = &mut row["provenance"]["creation_receipt"]["signature"][0];
                    *signature = (signature.as_u64().unwrap() ^ 1).into();
                }
                "starter_removed" => {
                    row["provenance"]
                        .as_object_mut()
                        .unwrap()
                        .remove("started_by");
                }
                "starter_removed_parent_rewritten" => {
                    row["provenance"]
                        .as_object_mut()
                        .unwrap()
                        .remove("started_by");
                    row["provenance"]["parent_request_doc_id"] = "other-request".into();
                }
                "unindexed" => {
                    row["started_by_node_did"] = serde_json::Value::Null;
                    row["started_by_session_id"] = serde_json::Value::Null;
                }
                other => panic!("unmapped starter verification case {other}"),
            }
            row
        };
        for case in &cases {
            let name = case.input.name.as_str();
            let candidate = candidate(name);
            let read = SessionRead::new(candidate.clone());
            let verified = gents_session::session::origin::verified_recorded_starter(&read, &scope)
                .await
                .unwrap();
            let mut stored = candidate.clone();
            for field in ["_docID", "started_by_node_did", "started_by_session_id"] {
                stored.as_object_mut().unwrap().remove(field);
            }
            let stored: AgentSession = serde_json::from_value(stored).unwrap();
            let mut summaries = session_summaries(&[stored], &[], &session.node_did, &[], &[]);
            let cache = Default::default();
            super::super::runtime_tasks::resolve_summary_starters(&read, &cache, &mut summaries)
                .await;
            let summarized = summaries[0].started_by.as_ref();
            assert_eq!(summarized.is_some(), verified.is_some(), "{name}");
            if let (Some(link), Some(view)) = (&verified, summarized) {
                assert_eq!(view.node_did, source.node_did);
                assert_eq!(view.session_id, source.session_id);
                assert_eq!(view.requester_did, source.requester_did);
                assert_eq!(view.cause_request_doc_id, "missing-request");
                assert_eq!(link.cause_request_doc_id, "missing-request");
            }
            let before = read.reads();
            super::super::runtime_tasks::resolve_summary_starters(&read, &cache, &mut summaries)
                .await;
            assert_eq!(
                read.reads(),
                before,
                "{name}: a rebuild with verified evidence does not read"
            );
            case.check(verified.is_some());
        }
    }
}

#[tokio::test]
async fn build_runtime_snapshot_resolves_deployments_concurrently() {
    use crate::client_runtime::ClientRuntime;
    use crate::snapshot::build_runtime_snapshot;
    use axum::routing::{get, post};
    use gents_store::client_journal::paths::DesktopPaths;
    use gents_store::identity::NodeIdentity;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use tokio::sync::Barrier;

    let dir = tempfile::tempdir().unwrap();
    let signer = Arc::new(
        gents_store::identity::KeyIdentity::load_or_create(dir.path().join("signer.key"), None)
            .unwrap(),
    );
    let core = ClientRuntime::start_with_paths_and_options(
        DesktopPaths::from_root(dir.path()),
        crate::client_test_support::file_journal_options(),
    )
    .await
    .unwrap();

    let barrier = Arc::new(Barrier::new(2));
    let gate_starters = Arc::new(AtomicBool::new(false));
    let mut server_tasks = Vec::new();
    for (node_idx, label) in [(1, "Alpha"), (2, "Beta")] {
        let node_key = Arc::new(
            tokio::task::spawn_blocking(move || {
                gents_store::test_support::test_identity(&format!("concurrent-node-{node_idx}"))
            })
            .await
            .unwrap(),
        );
        let node_did = NodeIdentity::did(node_key.as_ref()).to_owned();
        let source = gents_protocol::session::SessionReference {
            node_did: node_did.clone(),
            session_id: format!("parent-{node_idx}"),
            requester_did: Some(signer.did().to_owned()),
        };
        let mut child = canonical_session(Some(signer.did()));
        child.node_did = node_did.clone();
        child.session_id = format!("child-{node_idx}");
        child.provenance = Some(gents_protocol::session::SessionProvenance {
            parent_request_doc_id: Some(format!("parent-req-{node_idx}")),
            opening_request_doc_id: Some("opening".into()),
            started_by: Some(source.clone()),
            creation_receipt: None,
            ..Default::default()
        });
        let mut receipt = starter_receipt(
            &child,
            &format!("phys-child-{node_idx}"),
            &source,
            &format!("parent-req-{node_idx}"),
        );
        receipt.signature = signer.sign(&receipt.signing_payload()).await.unwrap();
        child.provenance.as_mut().unwrap().creation_receipt = Some(receipt);

        let mut parent = canonical_session(Some(signer.did()));
        parent.node_did = node_did.clone();
        parent.session_id = format!("parent-{node_idx}");
        parent.provenance = Some(gents_protocol::session::SessionProvenance {
            task_id: Some(format!("task-{node_idx}")),
            ..Default::default()
        });

        let mut child_row = serde_json::to_value(&child).unwrap();
        child_row["_docID"] = format!("phys-child-{node_idx}").into();
        child_row["started_by_node_did"] = source.node_did.into();
        child_row["started_by_session_id"] = source.session_id.into();

        let status_node = node_did.clone();
        let status_key = Arc::clone(&node_key);
        let starter_barrier = Arc::clone(&barrier);
        let gate_flag = Arc::clone(&gate_starters);
        let b_node = node_did.clone();
        let router = axum::Router::new()
            .route(
                "/status",
                get(move |req: axum::extract::RawQuery| {
                    let status_node = status_node.clone();
                    let status_key = Arc::clone(&status_key);
                    async move {
                        axum::Json(gents_store::test_support::local_home_status_now(
                            &status_node,
                            &|payload| status_key.sign_now(payload).unwrap(),
                            req.0.as_deref(),
                        ))
                    }
                }),
            )
            .route(
                "/api/v0/tx",
                post(|| async { axum::Json(serde_json::json!({ "id": "tx-starters" })) }),
            )
            .route(
                "/api/v0/tx/{id}",
                post(|| async { axum::Json(serde_json::json!({})) })
                    .delete(|| async { axum::Json(serde_json::json!({})) }),
            )
            .route(
                "/api/v0/graphql",
                post(move |axum::Json(body): axum::Json<serde_json::Value>| {
                    let starter_barrier = Arc::clone(&starter_barrier);
                    let gate_flag = Arc::clone(&gate_flag);
                    let child_row = child_row.clone();
                    let b_node = b_node.clone();
                    async move {
                        let query = body["query"].as_str().unwrap_or_default();
                        if query.contains("AgentSession") && gate_flag.load(Ordering::SeqCst) {
                            // Only concurrent deployment resolution can pass a 2-party barrier.
                            starter_barrier.wait().await;
                            return axum::Json(serde_json::json!({
                                "data": { "AgentSession": [child_row] }
                            }));
                        }
                        let rows = serde_json::json!({
                            "Node": [{
                                "_docID": format!("node-doc-{node_idx}"),
                                "node_did": b_node,
                                "display_name": label,
                                "enabled": true
                            }],
                        });
                        axum::Json(gents_store::test_support::wire_database::answer(
                            &rows, query,
                        ))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let graphql = format!("http://{}/api/v0/graphql", listener.local_addr().unwrap());
        server_tasks.push(tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        }));

        core.connect_runtime(gents_protocol::runtime_connection::RuntimeConnection {
            node_did: node_did.clone(),
            label: label.to_owned(),
            graphql,
            local_node_home: Some(format!("/tmp/test-concurrent-node-{node_idx}")),
            access_request: None,
            access_state: None,
        })
        .await
        .unwrap();
        core.refresh_node(&node_did).await.unwrap();
        let store = gents_observe::client_projection::store::ClientStore::from_rows(
            gents_observe::client_projection::store::ClientStoreRows {
                sessions: vec![parent, child],
                ..Default::default()
            },
        );
        core.stores().insert_for_test(&node_did, store);
    }

    gate_starters.store(true, Ordering::SeqCst);
    let snapshot = tokio::time::timeout(
        gents_store::test_support::STALL_CEILING,
        build_runtime_snapshot(&core),
    )
    .await
    .expect("deployments must resolve concurrently without deadlock");
    assert_eq!(snapshot.deployments.len(), 2);
    for (idx, deployment) in snapshot.deployments.iter().enumerate() {
        let node_idx = idx + 1;
        let child = deployment
            .sessions
            .iter()
            .find(|s| s.session_id == format!("child-{node_idx}"))
            .expect("child session");
        assert_eq!(
            child
                .started_by
                .as_ref()
                .map(|link| link.session_id.as_str()),
            Some(format!("parent-{node_idx}").as_str())
        );
        assert_eq!(
            child.task_id.as_deref(),
            Some(format!("task-{node_idx}").as_str())
        );
    }

    for task in server_tasks {
        task.abort();
    }
    Arc::new(core).shutdown().await.unwrap();
}
