use gents_inference::llm::message::Message;
use std::sync::atomic::AtomicBool;

const ACTIVE_STREAM_INTERVAL: Duration = Duration::from_millis(300);

struct LeaseDaemonEnv {
    db: gents_store::test_support::TestStore,
    user: gents_store::identity::KeyIdentity,
    access: gents_store::config_client::ConfigAccess,
    agent_access: gents_store::config_client::ConfigAccess,
    node: Arc<defra_node::Node>,
    agent_config: Arc<ResolvedAgent>,
}

impl LeaseDaemonEnv {
    async fn new<F>(name: &str, configure: F) -> Self
    where
        F: FnOnce(&mut ResolvedAgent),
    {
        let (db, user, access, mut agent_config) = held_daemon_fixture(name).await;
        configure(Arc::get_mut(&mut agent_config).unwrap());
        let node = db.node.clone();
        let agent_access = held_daemon_agent_access(&db, &agent_config);
        Self {
            db,
            user,
            access,
            agent_access,
            node,
            agent_config,
        }
    }

    fn node_did(&self) -> String {
        self.agent_config.node_did().to_owned()
    }

    fn daemon(
        &self,
        model: ScriptedProvider,
        loop_tools: Vec<Box<dyn gents_loop::tool::ToolDyn>>,
    ) -> AgentDaemon {
        AgentDaemon::new(AgentDaemonInit {
            loop_tools: Arc::new(loop_tools),
            ..AgentDaemonInit::for_test(&self.node, self.agent_config.clone(), model)
        })
        .expect("construct daemon with valid execution configuration")
    }

    async fn routed_request(&self, title: &str) -> AgentRequest {
        create_held_routed_request(
            &self.db,
            &self.user,
            &self.access,
            &self.agent_config,
            Some(title),
        )
        .await
    }

    async fn shutdown(self) {
        self.node.shutdown().await.expect("node shutdown");
    }
}

fn sorted_rows_by_doc_id(data: &serde_json::Value) -> Vec<serde_json::Value> {
    let mut rows = data["AgentOutputSegment"].as_array().unwrap().clone();
    rows.sort_by(|left, right| left["_docID"].as_str().cmp(&right["_docID"].as_str()));
    rows
}

/// Fails every call while the backend is not `available`, at dispatch or,
/// as an HTTP client does, once the opened stream is first read; replies once
/// it is.
fn recovering_provider(available: Arc<AtomicBool>, fails_on_first_read: bool) -> ScriptedProvider {
    ScriptedProvider::responding(move |_| {
        let unavailable = || {
            gents_loop::provider::error::CompletionError::ProviderError("HTTP status 503: unavailable".into())
        };
        match (available.load(Ordering::SeqCst), fails_on_first_read) {
            (true, _) => Reply::text("recovered reply"),
            (false, true) => Reply::Stream(vec![Step::Error(unavailable())]),
            (false, false) => Reply::Fail(unavailable()),
        }
    })
    .capturing_openai("backend-recovery")
}

#[nuclei::test]
async fn unavailable_provider_parks_and_resumes_the_same_request() {
    unavailable_provider_parks_and_resumes(false).await;
}

#[nuclei::test]
async fn provider_failing_on_first_read_parks_and_resumes_the_same_request() {
    unavailable_provider_parks_and_resumes(true).await;
}

async fn unavailable_provider_parks_and_resumes(fails_on_first_read: bool) {
    let env = LeaseDaemonEnv::new("backend-recovery", |config| {
        config.completion_retry.retry_interactive_max = Some(1);
    })
    .await;
    let available = Arc::new(AtomicBool::new(false));
    let mut daemon = env.daemon(
        recovering_provider(available.clone(), fails_on_first_read),
        Vec::new(),
    );
    let request = env.routed_request("backend recovery").await;
    let doc_id = request.doc_id.clone();
    let (_shutdown, shutdown_rx) = nuclei::sync::watch::channel(false);
    daemon
        .process_request(request.clone(), shutdown_rx.clone())
        .await
        .unwrap();
    let doc = gents_store::graphql::escape_graphql_string(&doc_id);
    let read_state = || async {
        let response = held_daemon_query(
            &env.agent_access,
            &format!(
                r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{doc}" }} }}) {{ lifecycle_state execution_generation deadline failure_reason }} }}"#
            ),
        )
        .await;
        response.data.unwrap()["AgentRequest"][0].clone()
    };
    let parked = read_state().await;
    assert_eq!(parked["lifecycle_state"], "waitingForBackend", "{parked}");
    let old_generation = parked["execution_generation"].as_str().unwrap().to_owned();
    let deadline = parked["deadline"].clone();
    available.store(true, Ordering::SeqCst);
    let past = gents_store::graphql::escape_graphql_string(
        &(chrono::Utc::now() - chrono::Duration::seconds(1)).to_rfc3339(),
    );
    let wait = held_daemon_query(
        &env.agent_access,
        &format!(
            r#"{{ AgentRequestBackendWait(filter: {{ request_doc_id: {{ _eq: "{doc}" }} }}) {{ _docID }} }}"#
        ),
    )
    .await;
    let wait_doc = gents_store::graphql::escape_graphql_string(
        wait.data.as_ref().unwrap()["AgentRequestBackendWait"][0]["_docID"]
            .as_str()
            .expect("the parking Agent reads its wait record"),
    );
    let resumed = held_daemon_query(
        &env.agent_access,
        &format!(
            r#"mutation {{ update_AgentRequestBackendWait(docID: "{wait_doc}", input: {{ retry_at: "{past}" }}) {{ _docID }} }}"#
        ),
    )
    .await;
    assert!(!resumed.has_errors(), "{:?}", resumed.errors);
    let resumed_request = gents_session::request::admission::load_request_for_admission_test_as(
        &env.node,
        &doc_id,
        &env.agent_config.agent_did,
    )
    .await
    .unwrap();
    daemon
        .process_request(resumed_request, shutdown_rx)
        .await
        .unwrap();
    let completed = read_state().await;
    assert_eq!(completed["lifecycle_state"], "completed", "{completed}");
    assert_ne!(completed["execution_generation"], old_generation);
    assert_eq!(completed["deadline"], deadline);
    let history = gents_session::session::load_history_with_access(
        &env.agent_access,
        &request.session_id,
        &request.node_did,
        request.requester_did.as_deref(),
    )
    .await
    .unwrap();
    assert_eq!(
        history
            .iter()
            .filter(|message| matches!(message, Message::User { .. })
                && !gents_loop::loop_stream::is_request_context_message(message))
            .count(),
        1
    );
    assert_eq!(
        history
            .iter()
            .filter(|message| gents_loop::loop_stream::is_request_context_message(message))
            .count(),
        1
    );
    assert!(history
        .iter()
        .any(|message| matches!(message, Message::Assistant { .. })));
    let captures = held_daemon_query(
        &env.agent_access,
        &format!(
            r#"{{ RenderedRequest(filter: {{ request_doc_id: {{ _eq: "{doc}" }} }}) {{ capture_scope capture_key }} }}"#
        ),
    )
    .await;
    assert!(!captures.has_errors(), "{:?}", captures.errors);
    let captures = captures.data.as_ref().unwrap()["RenderedRequest"]
        .as_array()
        .unwrap();
    let scopes: rapidhash::RapidHashSet<_> = captures
        .iter()
        .filter_map(|capture| capture["capture_scope"].as_str())
        .collect();
    assert!(
        scopes.len() >= 2,
        "resumed provider calls must use a new capture scope"
    );
    env.shutdown().await;
}

/// Streams two reasoning chunks, notifies `processed_two` once both were
/// taken, then never answers again.
fn buffered_reasoning_shutdown_provider(
    processed_two: Arc<nuclei::sync::Notify>,
) -> ScriptedProvider {
    ScriptedProvider::responding(move |_| {
        Reply::Stream(vec![
            Step::Chunk(gents_loop::provider::streaming::RawStreamingChoice::ReasoningDelta {
                id: None,
                reasoning: "first".into(),
            }),
            Step::Chunk(gents_loop::provider::streaming::RawStreamingChoice::ReasoningDelta {
                id: None,
                reasoning: " second".into(),
            }),
            Step::Signal(processed_two.clone()),
            Step::Pending,
        ])
    })
    .capturing_openai("shutdown-reasoning")
}

/// Calls the `lease_block` tool on every call.
fn lease_loss_provider() -> ScriptedProvider {
    ScriptedProvider::responding(|_| {
        Reply::turn(vec![
            gents_loop::provider::streaming::RawStreamingChoice::ToolCall(
                gents_loop::provider::streaming::RawStreamingToolCall::new(
                    "lease-tool".into(),
                    "lease_block".into(),
                    serde_json::json!({}),
                ),
            ),
            gents_loop::provider::streaming::RawStreamingChoice::FinalResponse(Default::default()),
        ])
    })
    .capturing_openai("lease-loss")
}

/// Answers every call without a terminal response: received reasoning that
/// then never progresses (`reasoning_prefix`); or partial text followed by
/// `active_chunks` paced chunks and a final response, by empty deltas forever
/// (`empty_forever`), or by the end of the stream.
fn non_terminal_provider(
    empty_forever: bool,
    active_chunks: Option<usize>,
    reasoning_prefix: bool,
) -> ScriptedProvider {
    ScriptedProvider::responding(move |_| {
        if reasoning_prefix {
            return Reply::Stream(vec![
                Step::Chunk(gents_loop::provider::streaming::RawStreamingChoice::ReasoningDelta {
                    id: None,
                    reasoning: "received deadline reasoning".into(),
                }),
                Step::Pending,
            ]);
        }
        let mut steps = vec![Step::Chunk(gents_loop::provider::streaming::RawStreamingChoice::Message(
            "durable partial incident text".into(),
        ))];
        if let Some(chunks) = active_chunks {
            for index in 1..=chunks {
                steps.push(Step::Delay(ACTIVE_STREAM_INTERVAL));
                steps.push(Step::Chunk(gents_loop::provider::streaming::RawStreamingChoice::Message(
                    format!(" chunk-{index}"),
                )));
            }
            steps.push(Step::Chunk(
                gents_loop::provider::streaming::RawStreamingChoice::FinalResponse(Default::default()),
            ));
        } else if empty_forever {
            steps.push(Step::Repeat {
                chunk: gents_loop::provider::streaming::RawStreamingChoice::Message(String::new()),
                every: Duration::from_millis(10),
                until: None,
            });
        }
        Reply::Stream(steps)
    })
    .capturing_openai("scripted")
}

/// Calls whose stream yielded its partial text.
fn partials_emitted(model: &ScriptedProvider) -> usize {
    model
        .records()
        .iter()
        .filter(|record| record.yielded > 0)
        .count()
}

/// Empty deltas streamed after each call's partial text.
fn empty_deltas(model: &ScriptedProvider) -> usize {
    model
        .records()
        .iter()
        .map(|record| record.yielded.saturating_sub(1))
        .sum()
}

async fn graceful_shutdown_reasoning_case(fail_drain: bool, prior_ownership_loss: Option<&str>) {
    use gents_protocol::output::reconstruction::{reconstruct_stream, ObservedSegment};
    use gents_protocol::output::rows::{decode_output_segment_row, AGENT_OUTPUT_SEGMENT_FIELDS};
    use gents_protocol::output::{OutputOutcome, PayloadRef, SourceClose, StreamPayload};

    let env = LeaseDaemonEnv::new("daemon-lease", |config| {
        config.stream_batch_ms = 300_000;
        config.deadline_duration = gents_store::test_support::UNREACHED_DEADLINE;
        config.stream_liveness_timeout = gents_store::test_support::UNREACHED_DEADLINE;
        config.provider_idle_timeout = gents_store::test_support::UNREACHED_DEADLINE;
    })
    .await;
    let processed_two = Arc::new(nuclei::sync::Notify::new());
    let model = buffered_reasoning_shutdown_provider(processed_two.clone());
    let mut daemon = env.daemon(model, Vec::new());
    let request = env.routed_request("lease regression").await;
    let doc_id = request.doc_id.clone();

    let (shutdown_tx, shutdown_rx) = nuclei::sync::watch::channel(false);
    let process = daemon.process_request(request, shutdown_rx);
    let mut process = std::pin::pin!(process);
    nuclei::time::timeout(Duration::from_secs(10), async {
        nuclei::select! {
            _ = processed_two.notified() => {},
            _ = &mut process => panic!("request exited before both reasoning chunks were processed"),
        }
    })
    .await
    .expect("both provider chunks must be processed");
    let escaped = gents_store::graphql::escape_graphql_string(&doc_id);
    let query = format!(
        r#"{{ AgentOutputSegment(filter: {{ request_doc_id: {{ _eq: "{escaped}" }} }}) {{ {AGENT_OUTPUT_SEGMENT_FIELDS} }} }}"#
    );
    let before = held_daemon_query(&env.agent_access, &query).await;
    assert!(!before.has_errors(), "{:?}", before.errors);
    assert!(
        before.data.as_ref().unwrap().to_string().contains("first"),
        "first chunk must be durable before shutdown"
    );
    assert!(
        !before
            .data
            .as_ref()
            .unwrap()
            .to_string()
            .contains(" second"),
        "second received chunk must still be buffered before shutdown"
    );

    if let Some(loss) = prior_ownership_loss {
        let input = match loss {
            "generation" => r#"execution_generation: "replacement-generation""#.to_owned(),
            "expired" => r#"execution_lease_expires_at: "2000-01-01T00:00:00Z""#.to_owned(),
            "completed" | "failed" | "dead" => {
                format!(
                    "lifecycle_state: \"{}\"",
                    gents_store::graphql::escape_graphql_string(loss)
                )
            }
            _ => panic!("unsupported ownership-loss fixture"),
        };
        env.agent_access
            .write(
                "test.shutdown_prior_ownership_loss",
                &format!(
                    r#"mutation {{ update_AgentRequest(filter: {{ _docID: {{ _eq: "{escaped}" }} }}, input: {{ {input} }}) {{ _docID }} }}"#
                ),
            )
            .await
            .unwrap();
        let authority_query = format!(
            r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{escaped}" }} }}) {{ _docID lifecycle_state execution_generation execution_lease_expires_at terminal_output failure_reason }} }}"#
        );
        let authority_before = env.agent_access.execute(&authority_query).await.unwrap();
        let authority = &authority_before["data"]["AgentRequest"][0];
        if loss == "generation" {
            assert_eq!(authority["lifecycle_state"], "processing");
            assert_eq!(authority["execution_generation"], "replacement-generation");
        } else if loss == "expired" {
            assert_eq!(authority["lifecycle_state"], "processing");
            assert!(
                chrono::DateTime::parse_from_rfc3339(
                    authority["execution_lease_expires_at"].as_str().unwrap()
                )
                .unwrap()
                    < chrono::Utc::now()
            );
        } else {
            assert_eq!(authority["lifecycle_state"], loss);
        }

        shutdown_tx.send_replace(true);
        nuclei::time::timeout(Duration::from_secs(10), &mut process)
            .await
            .expect("already-lost execution must exit promptly")
            .expect("already-lost ownership is not a still-owned drain failure");
        assert_eq!(
            env.agent_access.execute(&authority_query).await.unwrap(),
            authority_before,
            "old execution changed the authoritative request during shutdown"
        );
        let after = env.agent_access.execute(&query).await.unwrap();
        assert_eq!(
            sorted_rows_by_doc_id(&after["data"]),
            sorted_rows_by_doc_id(before.data.as_ref().unwrap()),
            "old execution must neither retain its buffered chunk nor claim a new close"
        );
        env.shutdown().await;
        return;
    }

    if fail_drain {
        let (result, operations) =
            gents_store::config_client::ConfigApplyTxn::with_successful_mutation_failure_and_trace(
                Some(1),
                async {
                    shutdown_tx.send_replace(true);
                    nuclei::time::timeout(Duration::from_secs(10), &mut process)
                        .await
                        .expect("failed drain must stop promptly")
                },
            )
            .await;
        assert_eq!(
            operations, [Some("streaming.append_provider_segment")],
            "injected fault must reach the real canonical drain write"
        );
        let error = result.expect_err("failed drain must be reported to the daemon caller");
        assert!(
            error.is::<super::ShutdownDrainFailure>(),
            "unexpected failure: {error:#}"
        );
        let persisted = held_daemon_query(
            &env.agent_access,
            &format!(
                r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{escaped}" }} }}) {{ lifecycle_state terminal_output }} }}"#
            ),
        )
        .await;
        assert!(!persisted.has_errors(), "{:?}", persisted.errors);
        let request = &persisted.data.as_ref().unwrap()["AgentRequest"][0];
        assert_eq!(
            request["lifecycle_state"], "processing",
            "uncertain drain must leave durable lease for recovery"
        );
        assert!(
            request["terminal_output"].is_null(),
            "failed drain must not claim saved terminal output"
        );
        let after = held_daemon_query(&env.agent_access, &query).await;
        assert!(!after.has_errors(), "{:?}", after.errors);
        let before_rows = sorted_rows_by_doc_id(before.data.as_ref().unwrap());
        let after_rows = sorted_rows_by_doc_id(after.data.as_ref().unwrap());
        assert_eq!(
            after_rows, before_rows,
            "failed transaction must leave exact canonical segment facts unchanged"
        );
        let closed_ids = |rows: &[serde_json::Value]| {
            rows.iter()
                .filter(|row| {
                    matches!(
                        decode_output_segment_row(row).unwrap().segment.close,
                        Some(SourceClose::Closed { .. })
                    )
                })
                .map(|row| row["_docID"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            closed_ids(&after_rows),
            closed_ids(&before_rows),
            "failed drain must not add a claimed source close"
        );
        env.shutdown().await;
        return;
    }

    shutdown_tx.send_replace(true);
    nuclei::time::timeout(Duration::from_secs(10), &mut process)
        .await
        .expect("graceful shutdown must finish")
        .expect("received reasoning drain must succeed");
    let persisted = held_daemon_query(
        &env.agent_access,
        &format!(
            r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{escaped}" }} }}) {{ lifecycle_state execution_lease_expires_at failure_reason }} }}"#
        ),
    )
    .await;
    assert!(!persisted.has_errors(), "{:?}", persisted.errors);
    let req_row = &persisted.data.as_ref().unwrap()["AgentRequest"][0];
    assert_eq!(
        req_row["lifecycle_state"], "waitingForBackend",
        "graceful shutdown must park a cleanly drained request for resume: {req_row}"
    );
    assert!(
        req_row["execution_lease_expires_at"].is_null(),
        "parked request must hold no execution lease: {req_row}"
    );
    assert!(
        req_row["failure_reason"].as_str().is_none_or(str::is_empty),
        "parked request must not record a failure reason: {req_row}"
    );
    let wait_query = held_daemon_query(
        &env.agent_access,
        &format!(
            r#"{{ AgentRequestBackendWait(filter: {{ request_doc_id: {{ _eq: "{escaped}" }} }}, limit: 1) {{ wait_kind }} }}"#
        ),
    )
    .await;
    assert!(!wait_query.has_errors(), "{:?}", wait_query.errors);
    assert_eq!(
        wait_query.data.as_ref().unwrap()["AgentRequestBackendWait"][0]["wait_kind"],
        "shutdown"
    );
    let after = held_daemon_query(&env.agent_access, &query).await;
    assert!(!after.has_errors(), "{:?}", after.errors);
    let rows = after.data.as_ref().unwrap()["AgentOutputSegment"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| decode_output_segment_row(row).unwrap())
        .collect::<Vec<_>>();
    let closes = rows
        .iter()
        .filter(|row| {
            matches!(
                row.segment.close,
                Some(SourceClose::Closed {
                    outcome: OutputOutcome::Partial,
                    ..
                })
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        closes.len(),
        1,
        "shutdown must close the exact received prefix once"
    );
    let facts = rows
        .iter()
        .map(|row| ObservedSegment {
            doc_id: &row.doc_id,
            segment: &row.segment,
        })
        .collect::<Vec<_>>();
    let Some(SourceClose::Closed { stream_bytes, .. }) = &closes[0].segment.close else {
        unreachable!()
    };
    let reconstructed = (0..stream_bytes.len())
        .map(|stream| {
            reconstruct_stream(
                &facts,
                &[],
                &[],
                &PayloadRef {
                    close_doc_id: closes[0].doc_id.clone(),
                    stream: u32::try_from(stream).unwrap(),
                },
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        reconstructed.len(),
        1,
        "exact received part count: {reconstructed:?}"
    );
    let content = reconstructed[0]
        .as_ref()
        .expect("closed reasoning stream reconstructs");
    assert_eq!(content.declaration.payload, StreamPayload::Reasoning);
    assert_eq!(content.declaration.block_index, 0);
    assert_eq!(content.declaration.part_index, 0);
    assert_eq!(content.text, "first second");
    env.shutdown().await;
}

#[nuclei::test]
async fn graceful_shutdown_closes_all_received_buffered_reasoning() {
    graceful_shutdown_reasoning_case(false, None).await;
}

#[nuclei::test]
async fn failed_graceful_shutdown_drain_reports_error_without_terminal_claim() {
    graceful_shutdown_reasoning_case(true, None).await;
}

#[nuclei::test]
async fn graceful_shutdown_after_authoritative_terminal_does_not_claim_lost_output() {
    for state in ["completed", "failed", "dead"] {
        graceful_shutdown_reasoning_case(false, Some(state)).await;
    }
}

#[nuclei::test]
async fn graceful_shutdown_after_generation_replacement_does_not_claim_lost_output() {
    graceful_shutdown_reasoning_case(false, Some("generation")).await;
}

#[nuclei::test]
async fn graceful_shutdown_after_lease_expiry_does_not_claim_lost_output() {
    graceful_shutdown_reasoning_case(false, Some("expired")).await;
}

#[nuclei::test]
async fn graceful_shutdown_during_active_foreground_tool_fails_honestly_instead_of_expiring_lease() {
    let env = LeaseDaemonEnv::new("daemon-lease", |_| {}).await;
    let mut daemon = env.daemon(
        lease_loss_provider(),
        vec![Box::new(crate::test_support::tools::PendingTool::new(
            "lease_block",
            "wait for shutdown during foreground tool",
        ))],
    );
    let request = env.routed_request("shutdown foreground tool").await;
    let doc_id = request.doc_id.clone();
    let escaped = gents_store::graphql::escape_graphql_string(&doc_id);
    let (shutdown_tx, shutdown_rx) = nuclei::sync::watch::channel(false);
    let process = daemon.process_request(request, shutdown_rx);
    let mut process = std::pin::pin!(process);
    {
        let observe_running = gents_store::test_support::rows_when(
            &env.agent_access,
            "AgentToolCall",
            r#"{ AgentToolCall(filter:{tool_name:{_eq:"lease_block"}}){_docID lifecycle_state} }"#,
            |data| {
                data["AgentToolCall"]
                    .as_array()
                    .and_then(|rows| rows.first())
                    .is_some_and(|row| row["lifecycle_state"] == "running")
            },
        );
        let mut observe_running = std::pin::pin!(observe_running);
        nuclei::select! {
            _ = &mut observe_running => {}
            result = &mut process => panic!("request exited before foreground tool started: {result:?}"),
        }
    }
    shutdown_tx.send_replace(true);
    nuclei::time::timeout(gents_store::test_support::STALL_CEILING, &mut process)
        .await
        .expect("shutdown during active foreground tool must settle")
        .expect("honest terminalization on refused shutdown park returns Ok");
    let persisted = held_daemon_query(
        &env.agent_access,
        &format!(
            r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{escaped}" }} }}) {{ lifecycle_state failure_reason }} }}"#
        ),
    )
    .await;
    assert!(!persisted.has_errors(), "{:?}", persisted.errors);
    let row = &persisted.data.as_ref().unwrap()["AgentRequest"][0];
    assert_eq!(
        row["lifecycle_state"], "failed",
        "shutdown with an active foreground tool must refuse parking and fail honestly: {row}"
    );
    let reason = row["failure_reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("shutdown requested during inference stream"),
        "expected honest shutdown failure reason, got: {reason}"
    );
    assert!(
        !reason.contains("execution lease expired"),
        "must never leave the request for lease expiry: {reason}"
    );
    env.shutdown().await;
}

#[nuclei::test]
async fn graceful_shutdown_confirmed_park_abort_fails_honestly_instead_of_expiring_lease() {
    let env = LeaseDaemonEnv::new("daemon-lease", |config| {
        config.stream_batch_ms = 300_000;
        config.deadline_duration = gents_store::test_support::UNREACHED_DEADLINE;
        config.stream_liveness_timeout = gents_store::test_support::UNREACHED_DEADLINE;
        config.provider_idle_timeout = gents_store::test_support::UNREACHED_DEADLINE;
    })
    .await;
    let processed_two = Arc::new(nuclei::sync::Notify::new());
    let model = buffered_reasoning_shutdown_provider(processed_two.clone());
    let mut daemon = env.daemon(model, Vec::new());
    let request = env.routed_request("shutdown park abort").await;
    let doc_id = request.doc_id.clone();
    let escaped = gents_store::graphql::escape_graphql_string(&doc_id);
    let (shutdown_tx, shutdown_rx) = nuclei::sync::watch::channel(false);
    let process = daemon.process_request(request, shutdown_rx);
    let mut process = std::pin::pin!(process);
    nuclei::time::timeout(gents_store::test_support::STALL_CEILING, async {
        nuclei::select! {
            _ = processed_two.notified() => {},
            _ = &mut process => panic!("request exited before provider chunks were processed"),
        }
    })
    .await
    .expect("provider chunks must be processed");
    // Seed a mismatched backend wait metadata row so `park_for_shutdown`
    // returns an uncommitted non-refusal error while execution ownership stays live.
    let node_did_escaped = gents_store::graphql::escape_graphql_string(&env.node_did());
    let now_rfc = gents_store::graphql::escape_graphql_string(&chrono::Utc::now().to_rfc3339());
    let seed = held_daemon_query(
        &env.agent_access,&gents_store::test_support::filed_rows_as(&env.agent_access, &format!(
            r#"mutation {{ create_AgentRequestBackendWait(input: {{ request_doc_id: "{escaped}", node_did: "{node_did_escaped}", claim_cid: "mismatched-claim-cid", attempts: 1, retry_at: "{now_rfc}", wait_started_at: "{now_rfc}", wait_kind: "backend" }}) {{ _docID }} }}"#
        )).await,
    )
    .await;
    assert!(!seed.has_errors(), "{:?}", seed.errors);
    shutdown_tx.send_replace(true);
    let result = nuclei::time::timeout(gents_store::test_support::STALL_CEILING, &mut process)
        .await
        .expect("shutdown after park abort must settle");
    result.expect("confirmed shutdown park abort terminalizes honestly and returns Ok");
    let persisted = held_daemon_query(
        &env.agent_access,
        &format!(
            r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{escaped}" }} }}) {{ lifecycle_state failure_reason }} }}"#
        ),
    )
    .await;
    assert!(!persisted.has_errors(), "{:?}", persisted.errors);
    let row = &persisted.data.as_ref().unwrap()["AgentRequest"][0];
    assert_eq!(
        row["lifecycle_state"], "failed",
        "uncommitted shutdown park while still owned must fail honestly rather than leaving a live lease: {row}"
    );
    let reason = row["failure_reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("shutdown requested during inference stream"),
        "expected honest shutdown failure reason, got: {reason}"
    );
    assert!(!reason.contains("execution lease expired"), "{reason}");
    env.shutdown().await;
}

#[nuclei::test]
async fn graceful_shutdown_ambiguous_park_commit_reconciles_as_parked() {
    let env = LeaseDaemonEnv::new("daemon-lease", |config| {
        config.stream_batch_ms = 300_000;
        config.deadline_duration = gents_store::test_support::UNREACHED_DEADLINE;
        config.stream_liveness_timeout = gents_store::test_support::UNREACHED_DEADLINE;
        config.provider_idle_timeout = gents_store::test_support::UNREACHED_DEADLINE;
    })
    .await;
    let processed_two = Arc::new(nuclei::sync::Notify::new());
    let model = buffered_reasoning_shutdown_provider(processed_two.clone());
    let mut daemon = env.daemon(model, Vec::new());
    let request = env.routed_request("shutdown park receipt loss").await;
    let doc_id = request.doc_id.clone();
    let escaped = gents_store::graphql::escape_graphql_string(&doc_id);
    let (shutdown_tx, shutdown_rx) = nuclei::sync::watch::channel(false);
    let process = daemon.process_request(request, shutdown_rx);
    let mut process = std::pin::pin!(process);
    nuclei::time::timeout(gents_store::test_support::STALL_CEILING, async {
        nuclei::select! {
            _ = processed_two.notified() => {},
            _ = &mut process => panic!("request exited before provider chunks were processed"),
        }
    })
    .await
    .expect("provider chunks must be processed");
    let (result, injected) =
        gents_store::config_client::ConfigApplyTxn::with_persistent_post_commit_receipt_loss_for_operation(
            Some("lifecycle.park_backend_wait"),
            async {
                shutdown_tx.send_replace(true);
                nuclei::time::timeout(gents_store::test_support::STALL_CEILING, &mut process)
                    .await
                    .expect("shutdown after ambiguous park commit must settle")
            },
        )
        .await;
    assert!(injected, "receipt loss must reach lifecycle.park_backend_wait");
    result.expect("committed shutdown park must reconcile as Parked");
    let persisted = held_daemon_query(
        &env.agent_access,
        &format!(
            r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{escaped}" }} }}) {{ lifecycle_state execution_lease_expires_at failure_reason }} }}"#
        ),
    )
    .await;
    assert!(!persisted.has_errors(), "{:?}", persisted.errors);
    let row = &persisted.data.as_ref().unwrap()["AgentRequest"][0];
    assert_eq!(row["lifecycle_state"], "waitingForBackend", "{row}");
    assert!(row["execution_lease_expires_at"].is_null(), "{row}");
    assert!(row["failure_reason"].as_str().is_none_or(str::is_empty), "{row}");
    env.shutdown().await;
}

#[nuclei::test]
async fn closed_interrupt_channel_does_not_turn_graceful_shutdown_into_interrupt_failure() {
    let (interrupt_tx, mut interrupt_rx) = nuclei::sync::watch::channel::<
        Option<gents_session::request::interrupt::InterruptIntent>,
    >(None);
    let (shutdown_tx, mut shutdown_rx) = nuclei::sync::watch::channel(false);
    // Simulate the interrupt observer exiting on shutdown before stream startup.
    drop(interrupt_tx);
    shutdown_tx.send_replace(true);
    let outcome = super::super::request::prepare_unless_stopped(
        &mut interrupt_rx,
        &mut shutdown_rx,
        std::future::pending::<()>(),
    )
    .await;
    assert!(
        matches!(outcome, super::super::request::PreparationOutcome::Shutdown),
        "closed interrupt channel with None must yield to graceful shutdown"
    );
    let selected = nuclei::select! {
        biased;
        () = super::super::request::wait_for_interrupt(&mut interrupt_rx) => "interrupted",
        () = super::super::request::wait_for_shutdown(&mut shutdown_rx) => "shutdown",
    };
    assert_eq!(selected, "shutdown");
}

#[nuclei::test]
async fn lease_poll_ownership_loss_does_not_fail_a_running_tool() {
    let env = LeaseDaemonEnv::new("daemon-lease", |_| {}).await;
    let mut daemon = env.daemon(
        lease_loss_provider(),
        vec![Box::new(crate::test_support::tools::PendingTool::new(
            "lease_block",
            "wait for lease replacement",
        ))],
    );
    let request = env.routed_request("lease regression").await;
    let request_doc_id = request.doc_id.clone();
    let (_shutdown_tx, shutdown_rx) = nuclei::sync::watch::channel(false);
    let process = daemon.process_request(request, shutdown_rx);
    let mut process = std::pin::pin!(process);
    nuclei::time::timeout(Duration::from_secs(10), async {
        let observe_running = gents_store::test_support::rows_when(
            &env.agent_access,
            "AgentToolCall",
            r#"{ AgentToolCall(filter:{tool_name:{_eq:"lease_block"}}){_docID lifecycle_state tool_failure_class cancel_cause} }"#,
            |data| {
                data["AgentToolCall"]
                    .as_array()
                    .and_then(|rows| rows.first())
                    .is_some_and(|row| row["lifecycle_state"] == "running")
            },
        );
        let mut observe_running = std::pin::pin!(observe_running);
        nuclei::select! {
            _ = &mut observe_running => {}
            _ = &mut process => panic!("daemon exited before the accepted tool reached running"),
        }
        let escaped = gents_store::graphql::escape_graphql_string(&request_doc_id);
        let replaced = held_daemon_query(
            &env.agent_access,
            &format!(
                r#"mutation {{ update_AgentRequest(filter:{{_docID:{{_eq:"{escaped}"}}}},input:{{execution_generation:"replacement-generation"}}){{_docID}} }}"#
            ),
        )
        .await;
        assert!(!replaced.has_errors(), "{:?}", replaced.errors);
        (&mut process)
            .await
            .expect("lease replacement handling completes");
    })
    .await
    .expect("lease poll must observe replacement");
    let response = held_daemon_query(
        &env.agent_access,
        r#"{ AgentToolCall(filter:{tool_name:{_eq:"lease_block"}}){lifecycle_state tool_failure_class cancel_cause} }"#,
    )
    .await;
    let row = &response.data.as_ref().unwrap()["AgentToolCall"][0];
    assert_eq!(row["lifecycle_state"], "running");
    assert!(row["tool_failure_class"].is_null());
    assert!(row["cancel_cause"].is_null());
}

fn assert_owner_kept(report: &gents_session::request::lifecycle::RecoveryReport, when: &str) {
    assert_eq!(
        report.requests_recovered, 0,
        "{when} must not steal a silently renewing owner: {report:?}"
    );
    assert_eq!(
        report.requests_awaiting_outcome, 1,
        "{when} must see the renewing owner's live lease: {report:?}"
    );
    assert_eq!(
        report.requests_failed, 0,
        "{when} must not fail the renewing owner: {report:?}"
    );
    assert_eq!(
        report.signing_skipped, 0,
        "{when} must sign as the Agent: {report:?}"
    );
}

async fn eight_nonterminal_requests_converge_on_same_daemon(empty_forever: bool) {
    let env = LeaseDaemonEnv::new("daemon-lease", |config| {
        // The lease must outlast any one storage step of a saturated host, or the
        // recovery sweep below legitimately takes over a starved owner (Lean
        // `expired_recovery_is_atomic_generation_swap`); a claim alone was seen
        // to take a second. Production leases default to 120 s.
        config.stream_liveness_timeout = Duration::from_secs(5);
    })
    .await;
    let node_did = env.node_did();
    let model = non_terminal_provider(empty_forever, None, false);
    let mut daemon = env.daemon(model.clone(), Vec::new());
    let (_shutdown_tx, shutdown_rx) = nuclei::sync::watch::channel(false);
    for index in 0..8 {
        let request = env.routed_request("lease regression").await;
        let request_doc_id = request.doc_id.clone();
        let session_id = request.session_id.clone();
        let requester_did = request.requester_did.clone();
        let escaped_doc = gents_store::graphql::escape_graphql_string(&request_doc_id);
        let query = format!(
            r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{escaped_doc}" }} }}) {{
                lifecycle_state execution_generation execution_lease_expires_at terminal_output
            }} }}"#
        );
        // The interrupt must follow the provider's partial text: the request
        // promises to retain output the loop received, not text a provider
        // has yet to send (TLA+ `InterruptPartialOutput`).
        let partial_before = partials_emitted(&model);
        nuclei::time::timeout(Duration::from_secs(15), async {
            let process = daemon.process_request(request, shutdown_rx.clone());
            let mut process = std::pin::pin!(process);
            let mut observed_renewal = false;
            {
                let mut changes = gents_store::subscription_source::subscribe_collections(
                    &env.node,
                    ["AgentRequest"],
                )
                .expect("subscribe AgentRequest");
                let maintenance = async {
                    let mut initial_owner: Option<(String, chrono::DateTime<chrono::FixedOffset>)> =
                        None;
                    loop {
                        let Some(_) = changes.recv().await else {
                            std::future::pending::<()>().await;
                            unreachable!();
                        };
                        let recovered = gents_session::request::lifecycle::RequestLifecycle::recover_all_with_identities(
                            &env.node,
                            &node_did,
                            std::slice::from_ref(&env.agent_config.agent_identity),
                        )
                        .await
                        .unwrap();
                        if !empty_forever || observed_renewal {
                            continue;
                        }
                        let result = held_daemon_query(&env.agent_access, &query).await;
                        assert!(!result.has_errors(), "{:?}", result.errors);
                        let row = &result.data.as_ref().unwrap()["AgentRequest"][0];
                        if row["lifecycle_state"] != "processing" {
                            continue;
                        }
                        let generation = row["execution_generation"]
                            .as_str()
                            .expect("claimed generation");
                        let expiry = chrono::DateTime::parse_from_rfc3339(
                            row["execution_lease_expires_at"]
                                .as_str()
                                .expect("stored lease deadline"),
                        )
                        .unwrap();
                        let (initial_generation, initial_expiry) =
                            initial_owner.get_or_insert_with(|| (generation.to_owned(), expiry));
                        let renewed = expiry > *initial_expiry
                            && partials_emitted(&model) > partial_before;
                        let outlived = index > 0 || chrono::Utc::now() > *initial_expiry;
                        if !(renewed && outlived) {
                            continue;
                        }
                        assert_eq!(
                            generation,
                            initial_generation.as_str(),
                            "renewal must preserve ownership"
                        );
                        assert!(
                            expiry > *initial_expiry && expiry > chrono::Utc::now(),
                            "silent owner must renew beyond its original stored deadline"
                        );
                        assert_owner_kept(&recovered, "recovery at the current time");
                        let past_initial_expiry = gents_session::request::lifecycle::RequestLifecycle::recover_all_with_identities_at(
                            &env.node,
                            &node_did,
                            std::slice::from_ref(&env.agent_config.agent_identity),
                            initial_expiry.with_timezone(&chrono::Utc)
                                + chrono::Duration::milliseconds(1),
                        )
                        .await
                        .unwrap();
                        assert_owner_kept(
                            &past_initial_expiry,
                            "recovery just past the original deadline",
                        );
                        observed_renewal = true;
                        gents_session::request::interrupt::interrupt_request_by_doc_id_with_access(
                            &env.agent_access,
                            &request_doc_id,
                            &node_did,
                            requester_did.as_deref(),
                        )
                        .await
                        .unwrap();
                    }
                };
                let mut maintenance = std::pin::pin!(maintenance);
                nuclei::select! {
                    result = &mut process => result.expect("nonterminal request handling completes"),
                    _ = &mut maintenance => unreachable!("maintenance is continuous"),
                }
            }
            assert_eq!(observed_renewal, empty_forever);
            let result = held_daemon_query(&env.agent_access, &query).await;
            assert!(!result.has_errors(), "{:?}", result.errors);
            let row = &result.data.as_ref().unwrap()["AgentRequest"][0];
            assert_eq!(
                row["lifecycle_state"],
                if empty_forever {
                    "interrupted"
                } else {
                    "failed"
                },
                "silent work needs explicit interruption; premature EOF fails"
            );
            let selected: gents_protocol::output::TerminalOutput =
                serde_json::from_value(row["terminal_output"].clone()).expect("terminal selection");
            match selected {
                gents_protocol::output::TerminalOutput::Message { message_doc_id } => {
                    let (header, native) = gents_session::session::load_canonical_message(
                        &env.agent_access,
                        &message_doc_id,
                        &node_did,
                        requester_did.as_deref(),
                    )
                    .await
                    .unwrap();
                    assert_eq!(
                        header.request_doc_id.as_deref(),
                        Some(request_doc_id.as_str())
                    );
                    assert_eq!(
                        header.outcome,
                        gents_protocol::output::OutputOutcome::Partial
                    );
                    assert!(
                        gents_protocol::transcript::present_message(&native)
                            .body_markdown
                            .contains("durable partial incident text")
                    );
                }
                gents_protocol::output::TerminalOutput::NoMessage => {
                    use gents_protocol::output::live::{
                        project_live, LiveObservation, LiveTarget, LiveView, OwnerLiveness,
                    };
                    use gents_protocol::output::reconstruction::ObservedSegment;
                    use gents_protocol::output::rows::{
                        decode_output_segment_row, AGENT_OUTPUT_SEGMENT_FIELDS,
                    };
                    let result = held_daemon_query(
                        &env.agent_access,
                        &format!(
                            r#"{{ AgentOutputSegment(filter: {{ request_doc_id: {{ _eq: "{escaped_doc}" }} }}) {{ {AGENT_OUTPUT_SEGMENT_FIELDS} }} }}"#
                        ),
                    )
                    .await;
                    assert!(!result.has_errors(), "{:?}", result.errors);
                    let records = result.data.as_ref().unwrap()["AgentOutputSegment"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|row| decode_output_segment_row(row).unwrap())
                        .collect::<Vec<_>>();
                    let provider = records
                        .iter()
                        .filter(|row| {
                            matches!(
                                row.segment.source,
                                gents_protocol::output::OutputSource::ProviderTurn { .. }
                            )
                        })
                        .collect::<Vec<_>>();
                    let target = provider.first().expect("retained provider source");
                    assert!(provider.iter().all(|row| row.segment.source
                        == target.segment.source
                        && row.segment.writer == target.segment.writer));
                    let facts = records
                        .iter()
                        .map(|row| ObservedSegment {
                            doc_id: &row.doc_id,
                            segment: &row.segment,
                        })
                        .collect::<Vec<_>>();
                    let view = project_live(&LiveObservation {
                        request_doc_id: &request_doc_id,
                        session_id: &session_id,
                        target: LiveTarget {
                            request_doc_id: &request_doc_id,
                            source: &target.segment.source,
                            writer: &target.segment.writer,
                            message_id: None,
                        },
                        messages: &[],
                        node_did: &node_did,
                        requester_did: requester_did.as_deref(),
                        records: &facts,
                        denied_headers: &[],
                        denied_segments: &[],
                        dependency_denials: &[],
                        owner: OwnerLiveness::default(),
                        request_terminal: true,
                        terminal_selection: Some(
                            gents_protocol::output::TerminalOutput::NoMessage,
                        ),
                    });
                    let LiveView::RetainedPartial { streams } = view else {
                        panic!("closed bytes must remain retained diagnostics, not live or missing: {view:?}");
                    };
                    assert!(streams
                        .iter()
                        .any(|stream| stream.text.contains("durable partial incident text")));
                }
            }
            let second = gents_session::request::lifecycle::RequestLifecycle::recover_all_with_identities(
                &env.node,
                &node_did,
                std::slice::from_ref(&env.agent_config.agent_identity),
            )
            .await
            .unwrap();
            assert_eq!(second.requests_recovered, 0);
        })
        .await
        .expect("owned request must converge without restarting the daemon");
    }
    assert_eq!(model.calls(), 8);
    let captures = held_daemon_query(&env.agent_access, "{ RenderedRequest { _docID } }").await;
    assert!(!captures.has_errors(), "{:?}", captures.errors);
    assert_eq!(
        captures.data.as_ref().unwrap()["RenderedRequest"]
            .as_array()
            .unwrap()
            .len(),
        8,
        "every fake provider call must have crossed the durable capture transport"
    );
    if empty_forever {
        assert!(
            empty_deltas(&model) >= 8,
            "provider emitted traffic after its last semantic progress"
        );
    }
    env.shutdown().await;
}

#[nuclei::test]
async fn eight_partial_provider_eofs_fail_and_preserve_progress_without_restart() {
    eight_nonterminal_requests_converge_on_same_daemon(false).await;
}

#[nuclei::test]
async fn eight_silent_provider_streams_renew_until_explicitly_interrupted_without_restart() {
    eight_nonterminal_requests_converge_on_same_daemon(true).await;
}

#[nuclei::test]
async fn daemon_interrupt_completion_preserves_wake_published_after_latch() {
    let env = LeaseDaemonEnv::new("daemon-lease", |_| {}).await;
    let node_did = env.node_did();
    let tool_entered = Arc::new(AtomicBool::new(false));
    let tool_entered_notify = Arc::new(nuclei::sync::Notify::new());
    let mut daemon = env.daemon(
        lease_loss_provider(),
        vec![Box::new(
            crate::test_support::tools::PendingTool::new(
                "lease_block",
                "wait for lease replacement",
            )
            .with_entered(tool_entered.clone())
            .with_entered_notify(tool_entered_notify.clone()),
        )],
    );
    let request = env.routed_request("lease regression").await;
    let request_doc_id = request.doc_id.clone();
    let session_id = request.session_id.clone();
    let requester_did = request.requester_did.clone();
    let (_shutdown_tx, shutdown_rx) = nuclei::sync::watch::channel(false);
    let process = daemon.process_request(request, shutdown_rx);
    let mut process = std::pin::pin!(process);
    let escaped_request_doc = gents_store::graphql::escape_graphql_string(&request_doc_id);
    nuclei::time::timeout(Duration::from_secs(10), async {
        let wait_for_blocked_tool = async {
            let mut changes = gents_store::subscription_source::subscribe_collections(
                &env.node,
                ["AgentRequest", "AgentToolCall"],
            )
            .expect("subscribe blocked tool collections");
            loop {
                let notified = tool_entered_notify.notified();
                let mut notified = std::pin::pin!(notified);
                notified.as_mut().enable();
                let response = env
                    .access
                    .execute(&format!(
                        r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{escaped_request_doc}" }} }}) {{ lifecycle_state }} AgentToolCall(filter: {{ tool_name: {{ _eq: "lease_block" }} }}) {{ lifecycle_state request_doc_id }} }}"#
                    ))
                    .await
                    .unwrap();
                if response["data"]["AgentRequest"][0]["lifecycle_state"] == "processing"
                    && tool_entered.load(Ordering::SeqCst)
                    && response["data"]["AgentToolCall"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|row| {
                            row["lifecycle_state"] == "running"
                                && row["request_doc_id"] == request_doc_id
                        })
                {
                    break;
                }
                nuclei::select! {
                    () = notified => {}
                    changed = changes.recv() => assert!(changed.is_some()),
                }
            }
        };
        let mut wait_for_blocked_tool = std::pin::pin!(wait_for_blocked_tool);
        nuclei::select! {
            _ = &mut wait_for_blocked_tool => {}
            _ = &mut process => panic!("daemon exited before the accepted tool reached running"),
        }
    })
    .await
    .expect("accepted tool should block after its running state commits");

    gents_session::request::interrupt::interrupt_request_by_doc_id_with_access(
        &env.agent_access,
        &request_doc_id,
        &node_did,
        requester_did.as_deref(),
    )
    .await
    .unwrap();
    let wake_id = "daemon-post-latch-wake";
    let wake_input = serde_json::json!({
        "request_id": wake_id,
        "node_did": node_did,
        "requester_did": requester_did,
        "session_id": session_id,
        "agent_did": env.agent_config.agent_did,
        "lifecycle_state": "pending",
        "execution_origin": "scheduled",
        "input": {"queue": {
            "source": "background_completion",
            "policy": "coalesce",
            "key": format!("background_completion:{session_id}"),
        }},
        "created_at": chrono::Utc::now().to_rfc3339(),
    });
    env.agent_access
        .transact_write("test.daemon_post_latch_wake", |txn| {
            let wake_input = wake_input.clone();
            Box::pin(async move {
                txn.execute_with_variables(
                    "mutation($input: AgentRequestMutationInputArg!) { create_AgentRequest(input: $input) { _docID } }",
                    &serde_json::json!({"input": gents_store::test_support::filed_input_in_txn(txn, "AgentRequest", serde_json::json!(wake_input)).await}),
                )
                .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();

    nuclei::time::timeout(Duration::from_secs(10), &mut process)
        .await
        .expect("interrupted daemon request should terminalize")
        .expect("interrupted request handling completes");
    let wake_id = gents_store::graphql::escape_graphql_string(wake_id);
    let result = env
        .agent_access
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "{wake_id}" }} }}) {{ lifecycle_state }} AgentRequestParent: AgentRequest(filter: {{ _docID: {{ _eq: "{escaped_request_doc}" }} }}) {{ lifecycle_state terminal_output }} }}"#
        ))
        .await
        .unwrap();
    assert_eq!(
        result["data"]["AgentRequest"][0]["lifecycle_state"],
        "pending"
    );
    assert_eq!(
        result["data"]["AgentRequestParent"][0]["lifecycle_state"],
        "interrupted"
    );
    assert!(!result["data"]["AgentRequestParent"][0]["terminal_output"].is_null());
    env.shutdown().await;
}

#[nuclei::test]
async fn nonempty_stream_outlives_multiple_short_leases_with_default_batching() {
    const ACTIVE_CHUNKS: usize = 40;
    let lease = Duration::from_secs(5);
    assert!(ACTIVE_STREAM_INTERVAL * ACTIVE_CHUNKS as u32 > lease * 2);
    let env = LeaseDaemonEnv::new("daemon-lease", |config| {
        config.stream_batch_ms = gents_inference::resolved::DEFAULT_STREAM_BATCH_MS;
        config.stream_liveness_timeout = lease;
        config.deadline_duration = Duration::from_secs(120);
    })
    .await;
    let node_did = env.node_did();
    let model = non_terminal_provider(false, Some(ACTIVE_CHUNKS), false);
    let mut daemon = env.daemon(model.clone(), Vec::new());
    let (_shutdown_tx, shutdown_rx) = nuclei::sync::watch::channel(false);
    let request = env.routed_request("lease regression").await;
    let request_id = request.request_id.clone();
    let request_doc_id = request.doc_id.clone();
    let requester_did = request.requester_did.clone();

    nuclei::time::timeout(
        Duration::from_secs(45),
        daemon.process_request(request, shutdown_rx),
    )
    .await
    .expect("active stream completes across multiple lease durations")
    .expect("active request handling completes");

    let request_id = gents_store::graphql::escape_graphql_string(&request_id);
    let result = held_daemon_query(
        &env.agent_access,
        &format!(
            r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "{request_id}" }} }}) {{ lifecycle_state terminal_output }} }}"#
        ),
    )
    .await;
    assert!(!result.has_errors(), "{:?}", result.errors);
    let data = result.data.unwrap();
    assert_eq!(data["AgentRequest"][0]["lifecycle_state"], "completed");
    let selected: gents_protocol::output::TerminalOutput =
        serde_json::from_value(data["AgentRequest"][0]["terminal_output"].clone()).unwrap();
    let gents_protocol::output::TerminalOutput::Message { message_doc_id } = selected else {
        panic!("completed streaming request must select its canonical message: {data}");
    };
    let (header, message) = gents_session::session::load_canonical_message(
        &env.agent_access,
        &message_doc_id,
        &node_did,
        requester_did.as_deref(),
    )
    .await
    .unwrap();
    assert_eq!(
        header.request_doc_id.as_deref(),
        Some(request_doc_id.as_str())
    );
    assert_eq!(
        header.outcome,
        gents_protocol::output::OutputOutcome::Complete
    );
    let content = gents_protocol::transcript::present_message(&message).body_markdown;
    assert!(
        content.contains(&format!("chunk-{ACTIVE_CHUNKS}")),
        "final output was truncated: {data}"
    );
    assert_eq!(model.calls(), 1);
    env.shutdown().await;
}

/// The deadline is the property here, so the test drives the cut itself
/// (TLA+ `WallClockBound` `"driven"`): it waits until the received reasoning
/// is committed, then reaches the request deadline, which the clock never
/// does. A 3 s wall-clock deadline instead raced the steps from the claim to
/// the provider call and, on a loaded host, cut the request before the
/// provider was called, leaving no prefix to close.
#[nuclei::test]
async fn deadline_closes_received_openai_reasoning_without_another_provider_call() {
    use gents_protocol::output::reconstruction::{reconstruct_stream, ObservedSegment};
    use gents_protocol::output::rows::{decode_output_segment_row, AGENT_OUTPUT_SEGMENT_FIELDS};
    use gents_protocol::output::{OutputOutcome, PayloadRef, SourceClose};

    let unreached = gents_store::test_support::UNREACHED_DEADLINE;
    let env = LeaseDaemonEnv::new("daemon-lease", |config| {
        config.deadline_duration = unreached;
        config.stream_liveness_timeout = unreached;
        config.provider_idle_timeout = unreached;
    })
    .await;
    let cut = Arc::new(nuclei::sync::Notify::new());
    let model = non_terminal_provider(false, None, true);
    let mut daemon = env
        .daemon(model.clone(), Vec::new())
        .with_driven_deadline(cut.clone());
    let request = env.routed_request("lease regression").await;
    let doc_id = request.doc_id.clone();
    let escaped = gents_store::graphql::escape_graphql_string(&doc_id);
    let (_shutdown_tx, shutdown_rx) = nuclei::sync::watch::channel(false);
    let process = daemon.process_request(request, shutdown_rx);
    let mut process = std::pin::pin!(process);
    nuclei::select! {
        outcome = &mut process => panic!("the request ended before its deadline: {outcome:?}"),
        () = gents_store::test_support::read_when_changed(
            &env.node,
            "AgentOutputSegment",
            "the received reasoning is committed before the cut",
            async || {
                let result = held_daemon_query(
                    &env.agent_access,
                    &format!(
                        r#"{{ AgentOutputSegment(filter: {{ request_doc_id: {{ _eq: "{escaped}" }} }}) {{ payload }} }}"#
                    ),
                )
                .await;
                let payloads = result.data.as_ref().map(|data| data["AgentOutputSegment"].to_string());
                match payloads {
                    Some(payloads) if payloads.contains("received deadline reasoning") => Ok(()),
                    _ => Err(format!("{:?} {:?}", result.data, result.errors)),
                }
            },
        ) => {}
    }
    cut.notify_one();
    process.await.expect("deadline request handling completes");

    let response = held_daemon_query(
        &env.agent_access,
        &format!(
            r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{escaped}" }} }}) {{ lifecycle_state }} }}"#
        ),
    )
    .await;
    assert!(!response.has_errors(), "{:?}", response.errors);
    assert_eq!(
        response.data.as_ref().unwrap()["AgentRequest"][0]["lifecycle_state"],
        "failed"
    );
    let result = held_daemon_query(
        &env.agent_access,
        &format!(
            r#"{{ AgentOutputSegment(filter: {{ request_doc_id: {{ _eq: "{escaped}" }} }}) {{ {AGENT_OUTPUT_SEGMENT_FIELDS} }} }}"#
        ),
    )
    .await;
    assert!(!result.has_errors(), "{:?}", result.errors);
    let rows = result.data.as_ref().unwrap()["AgentOutputSegment"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| decode_output_segment_row(row).unwrap())
        .collect::<Vec<_>>();
    let closes = rows
        .iter()
        .filter(|row| {
            matches!(
                row.segment.close,
                Some(SourceClose::Closed {
                    outcome: OutputOutcome::Partial,
                    ..
                })
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        closes.len(),
        1,
        "deadline must close the owned received prefix once"
    );
    let facts = rows
        .iter()
        .map(|row| ObservedSegment {
            doc_id: &row.doc_id,
            segment: &row.segment,
        })
        .collect::<Vec<_>>();
    let Some(SourceClose::Closed { stream_bytes, .. }) = &closes[0].segment.close else {
        unreachable!("filtered partial close")
    };
    assert!((0..stream_bytes.len()).any(|stream| {
        reconstruct_stream(
            &facts,
            &[],
            &[],
            &PayloadRef {
                close_doc_id: closes[0].doc_id.clone(),
                stream: u32::try_from(stream).unwrap(),
            },
        )
        .is_ok_and(|content| content.text == "received deadline reasoning")
    }));
    assert_eq!(model.calls(), 1);
    env.shutdown().await;
}

#[nuclei::test]
async fn embedded_execute_caller_timeout_parks_request_and_resumes_to_completion() {
    let env = LeaseDaemonEnv::new("store-timeout-recovery", |_| {}).await;
    let model = ScriptedProvider::responding(|_| Reply::text("recovered after store timeout"))
        .capturing_openai("store-timeout-recovery");
    let mut daemon = env.daemon(model.clone(), Vec::new());
    let request = env.routed_request("embedded timeout resilience").await;
    let doc_id = request.doc_id.clone();
    let (_shutdown, shutdown_rx) = nuclei::sync::watch::channel(false);

    gents_store::config_client::ConfigApplyTxn::with_operation_execute_caller_timeout_once(
        "streaming.append_provider_segment",
        daemon.process_request(request.clone(), shutdown_rx.clone()),
    )
    .await
    .unwrap();

    let doc = gents_store::graphql::escape_graphql_string(&doc_id);
    let read_state = || async {
        let response = held_daemon_query(
            &env.agent_access,
            &format!(
                r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{doc}" }} }}) {{ lifecycle_state execution_generation deadline failure_reason }} }}"#
            ),
        )
        .await;
        response.data.unwrap()["AgentRequest"][0].clone()
    };
    let parked = read_state().await;
    assert_eq!(parked["lifecycle_state"], "waitingForBackend", "{parked}");
    let old_generation = parked["execution_generation"].as_str().unwrap().to_owned();
    let deadline = parked["deadline"].clone();
    let segments = held_daemon_query(
        &env.agent_access,
        &format!(
            r#"{{ AgentOutputSegment(filter: {{ request_doc_id: {{ _eq: "{doc}" }} }}) {{ {fields} }} }}"#,
            fields = gents_protocol::output::rows::AGENT_OUTPUT_SEGMENT_FIELDS,
        ),
    )
    .await;
    let segment_rows = segments.data.as_ref().unwrap()["AgentOutputSegment"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| gents_protocol::output::rows::decode_output_segment_row(row).unwrap())
        .collect::<Vec<_>>();
    assert!(
        segment_rows.iter().any(|row| row.segment.close.is_some()),
        "timeout during publish must close any open provider output source before parking: {segment_rows:?}"
    );

    let wait = held_daemon_query(
        &env.agent_access,
        &format!(
            r#"{{ AgentRequestBackendWait(filter: {{ request_doc_id: {{ _eq: "{doc}" }} }}) {{ _docID wait_kind }} }}"#
        ),
    )
    .await;
    let wait_row = &wait.data.as_ref().unwrap()["AgentRequestBackendWait"][0];
    assert_eq!(wait_row["wait_kind"], "store", "{wait_row}");
    let wait_doc = gents_store::graphql::escape_graphql_string(wait_row["_docID"].as_str().unwrap());
    let past = gents_store::graphql::escape_graphql_string(
        &(chrono::Utc::now() - chrono::Duration::seconds(1)).to_rfc3339(),
    );
    let updated = held_daemon_query(
        &env.agent_access,
        &format!(
            r#"mutation {{ update_AgentRequestBackendWait(docID: "{wait_doc}", input: {{ retry_at: "{past}" }}) {{ _docID }} }}"#
        ),
    )
    .await;
    assert!(!updated.has_errors(), "{:?}", updated.errors);

    let resumed_request = gents_session::request::admission::load_request_for_admission_test_as(
        &env.node,
        &doc_id,
        &env.agent_config.agent_did,
    )
    .await
    .unwrap();
    daemon
        .process_request(resumed_request, shutdown_rx)
        .await
        .unwrap();

    let completed = read_state().await;
    assert_eq!(completed["lifecycle_state"], "completed", "{completed}");
    assert_ne!(completed["execution_generation"], old_generation);
    assert_eq!(completed["deadline"], deadline);
    let history = gents_session::session::load_history_with_access(
        &env.agent_access,
        &request.session_id,
        &request.node_did,
        request.requester_did.as_deref(),
    )
    .await
    .unwrap();
    assert!(history
        .iter()
        .any(|message| matches!(message, Message::Assistant { .. })));
    env.shutdown().await;
}
