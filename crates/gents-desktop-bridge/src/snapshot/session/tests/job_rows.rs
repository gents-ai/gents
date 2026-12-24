use super::*;
use crate::tests::support::{
    fixture_job_progress, seed_served_job_row, seed_served_tool_call, served_desktop, ServedDesktop,
};
use crate::types::RenderedToolCallView;
use gents_protocol::job::{JobOrigin, JobOutcome, JobPauseReason, JobProgress, JobState};

fn progress(state: JobState, pause_reason: Option<JobPauseReason>) -> JobProgress {
    fixture_job_progress("Job", state, pause_reason)
}

async fn snapshot_of(
    served: &ServedDesktop,
    session_id: &str,
    request_ids: &[&str],
) -> DesktopSessionSnapshot {
    let node = served.node_did();
    let user = served.core.node_identity().did().to_owned();
    for request_id in request_ids {
        served
            .core
            .refresh_local_request(node, session_id, Some(request_id), None, &[])
            .await
            .expect("refresh request");
    }
    let mut publications = served.core.stores().subscribe();
    while !served
        .core
        .stores()
        .snapshot(node)
        .sessions
        .iter()
        .any(|session| session.session_id == session_id)
    {
        publications
            .changed()
            .await
            .expect("store observer is running");
    }
    let access = served.runtime.user_access();
    let page = gents_observe::client_projection::query::load_session_transcript_page_on(
        &access,
        session_id,
        Some(node),
        Some(&user),
        None,
        None,
    )
    .await
    .expect("transcript page");
    build_session_snapshot_for_node_with_transcript(
        served.core.as_ref(),
        &access,
        Some(node),
        session_id,
        None,
        SessionReadInputs {
            transcript_store: Some(&page.store),
            canonical_dependencies: Some(&page.canonical_dependencies),
            context_store: None,
            prompt_ownership: None,
            context_totals_exact: false,
            include_live_tail: true,
            request_projection: None,
            turn_targets: &[],
        },
    )
    .await
    .expect("session snapshot read")
    .expect("session snapshot")
}

fn rendered<'a>(snapshot: &'a DesktopSessionSnapshot, call: &str) -> &'a RenderedToolCallView {
    snapshot
        .timeline_items
        .iter()
        .find_map(|item| match item {
            RenderedTimelineItem::ToolGroup { tools, .. } => tools
                .iter()
                .find(|tool| tool.tool_call_id.as_deref() == Some(call)),
            _ => None,
        })
        .unwrap_or_else(|| panic!("rendered tool row {call}"))
}

fn flat<'a>(snapshot: &'a DesktopSessionSnapshot, call: &str) -> &'a ToolCallView {
    snapshot
        .tool_calls
        .iter()
        .find(|tool| tool.tool_call_id.as_deref() == Some(call))
        .unwrap_or_else(|| panic!("tool row {call}"))
}

#[nuclei::test]
async fn job_rows_project_progress_paused_non_job_and_omitted_step_state() {
    let served = served_desktop().await;

    // Failed and cancelled job rows project progress, handle, state, outcome, and next calls.
    let failed = progress(JobState::Failed, None);
    seed_served_job_row(
        &served,
        "sess-job",
        "call-failed",
        "failed",
        &failed,
        Some(("engine_boom", "boom")),
    )
    .await;
    seed_served_job_row(
        &served,
        "sess-job",
        "call-cancelled",
        "cancelled",
        &progress(JobState::Running, None),
        None,
    )
    .await;
    let snapshot = snapshot_of(
        &served,
        "sess-job",
        &["req-call-failed", "req-call-cancelled"],
    )
    .await;
    let outcome = JobOutcome {
        code: "engine_boom".into(),
        message: "boom".into(),
    };
    let next = gents_protocol::job::next_calls(JobState::Failed, "sess-job:call-failed");
    let wire = rendered(&snapshot, "call-failed");
    let flat_row = flat(&snapshot, "call-failed");
    assert_eq!(wire.job_progress.as_ref(), Some(&failed));
    assert_eq!(flat_row.job_progress.as_ref(), Some(&failed));
    for (handle, state, job_outcome, next_calls) in [
        (
            &wire.job_handle,
            &wire.job_state,
            &wire.job_outcome,
            &wire.job_next_calls,
        ),
        (
            &flat_row.job_handle,
            &flat_row.job_state,
            &flat_row.job_outcome,
            &flat_row.job_next_calls,
        ),
    ] {
        assert_eq!(handle.as_deref(), Some("call-failed"));
        assert_eq!(*state, Some(JobState::Failed));
        assert_eq!(job_outcome.as_ref(), Some(&outcome));
        assert_eq!(next_calls, &next);
    }
    let cancelled = rendered(&snapshot, "call-cancelled");
    assert_eq!(cancelled.job_state, Some(JobState::Cancelled));
    assert_eq!(cancelled.job_outcome, None);
    assert_eq!(
        flat(&snapshot, "call-cancelled").job_state,
        Some(JobState::Cancelled)
    );
    assert_eq!(flat(&snapshot, "call-cancelled").job_outcome, None);

    // Paused job row has state Paused and no outcome.
    let paused = progress(JobState::Paused, Some(JobPauseReason::BudgetExceeded));
    seed_served_job_row(
        &served,
        "sess-pause",
        "call-paused",
        "completed",
        &paused,
        None,
    )
    .await;
    let paused_snapshot = snapshot_of(&served, "sess-pause", &["req-call-paused"]).await;
    let paused_next = gents_protocol::job::next_calls(JobState::Paused, "sess-pause:call-paused");
    let paused_wire = rendered(&paused_snapshot, "call-paused");
    assert_eq!(paused_wire.job_state, Some(JobState::Paused));
    assert_eq!(paused_wire.job_origin, Some(JobOrigin::Installed));
    assert_eq!(paused_wire.job_outcome, None);
    assert_eq!(paused_wire.job_next_calls, paused_next);
    let paused_flat = flat(&paused_snapshot, "call-paused");
    assert_eq!(paused_flat.job_state, Some(JobState::Paused));
    assert_eq!(paused_flat.job_outcome, None);
    assert_eq!(paused_flat.job_next_calls, paused_next);

    // Plain tool call beside a job row carries no job fields, and jobStepState is not projected.
    seed_served_job_row(
        &served,
        "sess_parent",
        "call-job",
        "completed",
        &progress(JobState::Completed, None),
        None,
    )
    .await;
    seed_served_tool_call(&served, "sess_parent", "req-call-job", "call-plain", "read").await;
    let mixed = snapshot_of(&served, "sess_parent", &["req-call-job"]).await;
    let plain_wire = rendered(&mixed, "call-plain");
    assert_eq!(plain_wire.job_progress, None);
    assert_eq!(plain_wire.job_handle, None);
    assert_eq!(plain_wire.job_state, None);
    assert_eq!(plain_wire.job_outcome, None);
    assert!(plain_wire.job_next_calls.is_empty());
    let plain_flat = flat(&mixed, "call-plain");
    assert_eq!(plain_flat.job_progress, None);
    assert_eq!(plain_flat.job_state, None);
    assert!(plain_flat.job_next_calls.is_empty());
    let plain_value = serde_json::to_value(plain_wire).expect("serialize rendered tool");
    for key in [
        "jobProgress",
        "jobHandle",
        "jobState",
        "jobOrigin",
        "jobOutcome",
        "jobNextCalls",
    ] {
        assert!(
            plain_value.get(key).is_none(),
            "{key} on a non-job row: {plain_value}"
        );
    }
    let job_value = serde_json::to_value(rendered(&mixed, "call-job")).expect("serialize");
    assert!(job_value.get("jobStepState").is_none(), "{job_value}");
    assert!(job_value.get("jobState").is_some(), "{job_value}");

    served.shutdown().await;
}

#[nuclei::test]
async fn fill_job_outcomes_batches_multiple_failed_jobs_into_one_read_and_skips_when_none_ended() {
    use gents_protocol::output::rows::output_segment_create_variables;
    use gents_protocol::output::{
        OutputSegment, OutputSource, OutputWriter, SegmentRun, StreamDeclaration, StreamPayload,
    };

    let served = served_desktop().await;
    let node = served.node_did().to_owned();
    let user = served.core.node_identity().did().to_owned();

    seed_served_job_row(
        &served,
        "sess-batch",
        "call-failed-1",
        "failed",
        &progress(JobState::Failed, None),
        Some(("err_one", "first failure")),
    )
    .await;
    seed_served_job_row(
        &served,
        "sess-batch",
        "call-failed-2",
        "failed",
        &progress(JobState::TimedOut, None),
        Some(("err_two", "timed out")),
    )
    .await;
    // Open (unclosed) segment should leave job_outcome as None without failing siblings.
    let open_doc = seed_served_job_row(
        &served,
        "sess-batch",
        "call-open",
        "failed",
        &progress(JobState::Failed, None),
        None,
    )
    .await;
    let open_req = served
        .runtime
        .user_access()
        .execute(
            r#"{ AgentRequest(filter: { request_id: { _eq: "req-call-open" } }) { _docID session_doc_id } }"#,
        )
        .await
        .unwrap()["data"]["AgentRequest"][0]
        .clone();
    let open_req_doc = open_req["_docID"].as_str().unwrap().to_owned();
    let open_session_doc = open_req["session_doc_id"].as_str().unwrap().to_owned();
    served
        .runtime
        .agent_access(&served.agent)
        .await
        .transact_write("test.open_job_segment", |txn| {
            let (node, user, open_doc, open_req_doc, open_session_doc) =
                (&node, &user, &open_doc, &open_req_doc, &open_session_doc);
            Box::pin(async move {
                let payload = r#"{"code":"ignored","message":"still open"}"#.to_owned();
                let segment = OutputSegment {
                    node_did: node.clone(),
                    requester_did: Some(user.clone()),
                    session_id: "sess-batch".into(),
                    request_doc_id: open_req_doc.clone(),
                    source: OutputSource::ToolCall {
                        tool_call_doc_id: open_doc.clone(),
                    },
                    writer: OutputWriter::ToolExecution {
                        tool_call_doc_id: open_doc.clone(),
                    },
                    ordinal: Some(0),
                    runs: vec![SegmentRun {
                        stream: 0,
                        bytes: payload.len() as u32,
                        declaration: Some(StreamDeclaration {
                            block_index: 0,
                            part_index: 0,
                            payload: StreamPayload::ToolOutput,
                        }),
                    }],
                    stream_bytes_after: None,
                    payload,
                    close: None,
                    created_at: "2026-05-20T00:05:00Z".into(),
                };
                let response = txn
                    .execute_with_variables(
                        gents_protocol::output::rows::CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
                        &gents_store::test_support::filed_variables_in_txn(
                            txn,
                            "AgentOutputSegment",
                            output_segment_create_variables(&segment)?,
                        )
                        .await,
                    )
                    .await?;
                let seg_doc =
                    gents_store::graphql::created_doc_id(&response, "AgentOutputSegment")?;
                txn.add_resource_relationship(
                    "AgentOutputSegment",
                    &seg_doc,
                    "parent",
                    "sessions",
                    open_session_doc,
                )
                .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();

    for request_id in ["req-call-failed-1", "req-call-failed-2", "req-call-open"] {
        served
            .core
            .refresh_local_request(&node, "sess-batch", Some(request_id), None, &[])
            .await
            .expect("refresh request");
    }
    let access = served.runtime.user_access();
    let page = gents_observe::client_projection::query::load_session_transcript_page_on(
        &access,
        "sess-batch",
        Some(&node),
        Some(&user),
        None,
        None,
    )
    .await
    .expect("transcript page");
    let store = served.core.stores().snapshot(&node);
    let mut snapshot = build_session_snapshot_from_store_for_node_with_transcript(
        SessionProjection {
            store: store.as_ref(),
            transcript_store: &page.store,
            context_store: store.as_ref(),
            canonical_dependencies: Some(&page.canonical_dependencies),
            prompt_ownership: None,
            request_projection: None,
            transcript_is_bounded: true,
            context_totals_exact: false,
            pending_owner_known: false,
            include_live_tail: true,
            turn_targets: &[],
        },
        Some(&node),
        "sess-batch",
        None,
    )
    .expect("sync snapshot");

    // Add a fourth failed tool call id with no matching AgentToolCallRow to test missing-row handling.
    let mut missing_row = snapshot.tool_calls[0].clone();
    missing_row.tool_call_id = Some("call-missing-row".into());
    missing_row.job_state = Some(JobState::Failed);
    missing_row.job_outcome = None;
    snapshot.tool_calls.push(missing_row);

    let reads = crate::test_support::CountingRead::new(access.clone());
    fill_job_outcomes(&reads, &mut snapshot, &page.store.tool_calls)
        .await
        .expect("batched fill_job_outcomes");
    assert_eq!(reads.queries(), 1);
    assert_eq!(
        flat(&snapshot, "call-failed-1").job_outcome,
        Some(JobOutcome {
            code: "err_one".into(),
            message: "first failure".into(),
        })
    );
    assert_eq!(
        flat(&snapshot, "call-failed-2").job_outcome,
        Some(JobOutcome {
            code: "err_two".into(),
            message: "timed out".into(),
        })
    );
    assert_eq!(flat(&snapshot, "call-open").job_outcome, None);
    assert_eq!(flat(&snapshot, "call-missing-row").job_outcome, None);
    assert!(!flat(&snapshot, "call-missing-row")
        .job_next_calls
        .is_empty());

    // When no jobs are Failed | TimedOut, fill_job_outcomes issues 0 queries.
    for tool in &mut snapshot.tool_calls {
        tool.job_state = Some(JobState::Completed);
    }
    for item in &mut snapshot.timeline_items {
        if let RenderedTimelineItem::ToolGroup { tools, .. } = item {
            for tool in tools {
                tool.job_state = Some(JobState::Completed);
            }
        }
    }
    let zero_reads = crate::test_support::CountingRead::new(access);
    fill_job_outcomes(&zero_reads, &mut snapshot, &page.store.tool_calls)
        .await
        .expect("zero failed jobs");
    assert_eq!(zero_reads.queries(), 0);

    served.shutdown().await;
}

struct DeniedJob {
    _server: crate::client_test_support::mock_server::MockServer,
    access: ConfigAccess,
    tool_row: AgentToolCallRow,
    store: ClientStore,
}

async fn denied_job(reads: u64) -> DeniedJob {
    use crate::client_test_support::mock_server::matchers::method;
    use crate::client_test_support::mock_server::{Mock, MockServer, ResponseTemplate};
    use gents_observe::client_projection::store::ClientStoreRows;

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "errors": [{"message": "opaque", "extensions": {"code": "PERMISSION_DENIED"}}]
        })))
        .expect(reads)
        .mount(&server)
        .await;
    let reader = nuclei::task::spawn_blocking(|| {
        gents_store::test_support::test_identity("job-denied-reader")
    })
    .await;
    let access = ConfigAccess::Graphql(
        gents_store::config_client::GraphqlEndpoint::with_authenticated_delegation(
            format!("{}/api/v0/graphql", server.uri()),
            "Bearer fixture",
            gents_store::identity::NodeIdentity::did(&reader)
                .parse()
                .unwrap(),
        )
        .unwrap(),
    );
    let tool_row: AgentToolCallRow = serde_json::from_value(serde_json::json!({
        "_docID": "tool-doc-1",
        "node_did": "node",
        "request_doc_id": "req-doc-1",
        "tool_call_key": "sess-denied:call-1",
        "session_id": "sess-denied",
        "request_id": "req-1",
        "tool_name": "workflow",
        "tool_call_id": "call-1",
        "message_sequence": 1,
        "status": "failed",
        "lifecycle_state": "failed",
        "await_mode": "background",
        "started_at": "2026-05-20T00:00:00Z",
        "completed_at": "2026-05-20T00:05:00Z",
        "job_pin": {
            "script_id": "s",
            "source_digest": "d",
            "origin": "installed",
            "engine_digest": "e",
            "plugin_ref": "ns/p",
            "agent_budget": 1,
            "handle": "call-1",
            "cwd": "/tmp",
            "adopted_at": 1,
            "args_digest": "a",
            "chain_root_doc_id": "tool-doc-1",
            "ceiling_at_pin": {
                "targets": ["general"],
                "max_live": 1,
                "max_spawns": 1,
                "max_messages_per_slot": 1,
                "result_bytes": 1024,
                "max_wall_secs": 10
            }
        }
    }))
    .unwrap();
    let store = ClientStore::from_rows(ClientStoreRows {
        sessions: vec![gents_protocol::session::AgentSession {
            session_id: "sess-denied".into(),
            node_did: "node".into(),
            requester_did: None,
            agent_did: "agent".into(),
            created_at: "2026-05-20T00:00:00Z".into(),
            closed_at: None,
            archived_at: None,
            archive_revision: 0,
            stopped_at: None,
            title: None,
            tags: Vec::new(),
            provenance: None,
            observation: None,
        }],
        tool_calls: vec![tool_row.clone()],
        ..ClientStoreRows::default()
    });
    DeniedJob {
        _server: server,
        access,
        tool_row,
        store,
    }
}

#[nuclei::test]
async fn fill_job_outcomes_propagates_permission_denial() {
    let DeniedJob {
        _server,
        access,
        tool_row,
        store,
    } = denied_job(1).await;
    let mut snapshot =
        build_session_snapshot_from_store_for_node(&store, Some("node"), "sess-denied", None)
            .expect("snapshot");
    let Err(error) = fill_job_outcomes(&access, &mut snapshot, &[tool_row]).await else {
        panic!("permission denial must propagate");
    };
    assert_eq!(
        gents_store::client_error::BridgeError::classify_transport_error(error).code,
        gents_store::client_error::BridgeErrorCode::PermissionDenied
    );
}

#[nuclei::test]
async fn a_snapshot_returns_the_job_outcome_denial_before_the_context_history_denial() {
    let DeniedJob {
        _server,
        access,
        store,
        ..
    } = denied_job(2).await;
    let live = SessionLiveReads {
        store: std::sync::Arc::new(store),
        projection_revision: gents_observe::client_projection::observe::StoreProjectionRevision {
            store_version: 0,
            provenance_version: 0,
            request_event_version: 0,
        },
        pending_queue: None,
        loaded_context: None,
    };
    let Err(error) = build_session_snapshot_from_live_reads(
        &access,
        Some("node"),
        "sess-denied",
        None,
        SessionReadInputs {
            transcript_store: None,
            canonical_dependencies: None,
            context_store: None,
            prompt_ownership: None,
            context_totals_exact: true,
            include_live_tail: true,
            request_projection: None,
            turn_targets: &[],
        },
        live,
    )
    .await
    else {
        panic!("permission denial must propagate");
    };
    let denial = error
        .downcast_ref::<gents_store::client_error::BridgeError>()
        .expect("the job outcome read's denial, not the context history read's");
    assert_eq!(
        denial.code,
        gents_store::client_error::BridgeErrorCode::PermissionDenied
    );
}
