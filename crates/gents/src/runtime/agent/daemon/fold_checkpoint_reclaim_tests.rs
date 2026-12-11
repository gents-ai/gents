async fn create_user_message(
    db: &gents_store::test_support::TestStore,
    author: (
        &gents_store::identity::KeyIdentity,
        &gents_store::config_client::ConfigAccess,
    ),
    agent_config: &ResolvedAgent,
    session_id: &str,
    content: &str,
    queued_after: Option<&str>,
    retry_parent: Option<&AgentRequest>,
) -> AgentRequest {
    use gents_protocol::request_admission::{AgentRequestAdmissionRecord, RequestPurpose};
    use gents_session::request::lifecycle::{
        ExecutionOrigin, RequestIdentity, RequestSigner, RequestSpec, RetryLink,
    };
    let (user, client) = author;
    let request_id = uuid::Uuid::new_v4().to_string();
    let mut spec = RequestSpec::new(
        RequestPurpose::Normal,
        RequestIdentity {
            request_id: request_id.clone(),
            node_did: db.node_identity.did().to_owned(),
            requester_did: Some(user.did().to_owned()),
            agent_did: agent_config.agent_did.clone(),
            session_id: session_id.to_owned(),
            content: content.to_owned(),
            execution_origin: ExecutionOrigin::Interactive,
            created_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        },
        AgentRequestAdmissionRecord::client(user.did()),
    );
    spec.input.queue = queued_after.map(|active| gents_protocol::request_input::RequestQueue {
        delivery: gents_protocol::request_input::QueueDelivery::Steer,
        position: None,
        source: gents_protocol::request_input::QueueSource::User,
        policy: gents_protocol::request_input::QueuePolicy::Append,
        key: None,
        queued_after_request_id: Some(active.to_owned()),
        interrupted_request_id: None,
        background_completion_wake_version: None,
    });
    spec.retry = retry_parent.map(|parent| RetryLink {
        parent_request_id: Some(parent.request_id.clone()),
        parent_request_doc_id: Some(parent.doc_id.clone()),
        root_request_id: parent.request_id.clone(),
        retry_count: 1,
    });
    let create = gents_session::request::lifecycle::build_signed_client_request(
        client,
        spec,
        RequestSigner::Identity(user),
    )
    .await
    .unwrap();
    gents_session::request::lifecycle::submit_client_request(client, &create)
        .await
        .unwrap();
    let response = client
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
            gents_store::graphql::escape_graphql_string(&request_id)
        ))
        .await
        .unwrap();
    let doc_id = response["data"]["AgentRequest"][0]["_docID"]
        .as_str()
        .unwrap();
    gents_session::request::admission::load_request_for_admission_test_as(
        &db.node,
        doc_id,
        &agent_config.agent_did,
    )
    .await
    .unwrap()
}

async fn authored_user_entries(
    access: &gents_store::config_client::ConfigAccess,
    request: &AgentRequest,
) -> Vec<(String, gents_inference::llm::message::Message)> {
    let response = access.execute(&format!(
        r#"{{ AgentMessage(filter: {{ request_doc_id: {{ _eq: "{}" }}, role: {{ _eq: "user" }} }}, order: {{ sequence: ASC }}) {{ _docID message_key }} }}"#,
        gents_store::graphql::escape_graphql_string(&request.doc_id)
    )).await.unwrap();
    let mut entries = Vec::new();
    for row in response["data"]["AgentMessage"].as_array().unwrap() {
        let key = row["message_key"].as_str().unwrap();
        if gents_protocol::output::rows::is_runtime_context_key(key) {
            continue;
        }
        let (_, message) = gents_session::session::load_canonical_message(
            access,
            row["_docID"].as_str().unwrap(),
            &request.node_did,
            request.requester_did.as_deref(),
        )
        .await
        .unwrap();
        entries.push((key.to_owned(), message));
    }
    entries
}

async fn admit_client_claim(
    node: &Arc<defra_node::Node>,
    config: &Arc<ResolvedAgent>,
    request: &AgentRequest,
) -> (
    AgentRequest,
    gents_session::request::admission::AgentRequestAdmissionVerifier,
    Option<gents_session::request::admission::ClientClaimAdmission>,
) {
    let verifier = gents_session::request::admission::AgentRequestAdmissionVerifier::new(
        node.clone(),
        config.node_identity().clone(),
        gents_p2p::p2p_reconcile::enrollment_authority_channel().1,
    );
    let (request, admission) = verifier
        .verify_fresh_for_claim_with_identity(request, config.agent_identity.as_ref())
        .await
        .unwrap();
    assert!(admission.is_some());
    (request, verifier, admission)
}

#[nuclei::test]
async fn seeded_replay_of_a_folded_turn_keeps_authored_input_through_checkpoint_restore() {
    for (published_before_crash, persist_checkpoint) in [(0, false), (1, false), (2, true)] {
        let (db, user, client, agent_config) = held_daemon_fixture("daemon-fold-checkpoint").await;
        let node = db.node.clone();
        let agent_access = held_daemon_agent_access(&db, &agent_config);
        let session_id = uuid::Uuid::new_v4().to_string();
        let head = create_user_message(
            &db,
            (&user, &client),
            &agent_config,
            &session_id,
            "how are we looking",
            None,
            None,
        )
        .await;
        let folded = create_user_message(
            &db,
            (&user, &client),
            &agent_config,
            &session_id,
            "we should move faster",
            Some(&head.request_id),
            None,
        )
        .await;
        let folded_key = gents_session::request::lifecycle::queue::folded_input_key(&folded.doc_id);

        let writer = gents_session::request::streaming::DefraStreamWriter::new_managed(
            node.clone(),
            agent_config.agent_identity.as_ref(),
            Duration::ZERO,
        )
        .unwrap();
        let (head, verifier, admission) = admit_client_claim(&node, &agent_config, &head).await;
        let (_, folded_admission) = verifier
            .verify_folded_for_claim(&folded.doc_id, agent_config.agent_identity.as_ref())
            .await
            .unwrap();
        assert!(folded_admission.is_some());
        let mut first = gents_session::request::lifecycle::RequestLifecycle::new_with_node_did(
            node.clone(),
            head.clone(),
            30,
        );
        first
            .bind_managed_agent(agent_config.agent_identity.as_ref())
            .unwrap();
        first.set_client_claim_admission(admission);
        first.set_steering_admission(verifier, agent_config.agent_identity.clone());
        first.set_fold_admitted(vec![folded.doc_id.clone()]);
        assert_eq!(
            first.claim_with_identity().await.unwrap(),
            gents_session::request::lifecycle::ClaimOutcome::Claimed
        );
        first.begin_owned_execution(&writer).await.unwrap();
        let input = [
            ("prompt".to_owned(), head.content.clone()),
            (folded_key.clone(), folded.content.clone()),
        ];
        for (key, content) in input.iter().take(published_before_crash) {
            writer
                .publish_authored_message(
                    &first,
                    key,
                    &gents_inference::llm::message::Message::user(content),
                )
                .await
                .unwrap();
        }
        if persist_checkpoint {
            let commit_cid = first.request_commit_cid().unwrap().to_owned();
            let boundary =
                gents_session::session::provider_context_reduction::capture_source_boundary(
                    &agent_access,
                    &session_id,
                    agent_config.node_did(),
                    Some(user.did()),
                    &head.doc_id,
                    &commit_cid,
                )
                .await
                .unwrap();
            let prefix = vec![gents_inference::llm::message::Message::user(
                "an earlier, larger history",
            )];
            let suffix = vec![
                gents_inference::llm::message::Message::user(head.content.clone()),
                gents_inference::llm::message::Message::user(folded.content.clone()),
            ];
            let row =
                |_| gents_session::session::provider_context_reduction::ReplayRowAssociation {
                    message_time: None,
                    source: None,
                    physical_header: None,
                    block_indices: Vec::new(),
                    stub_receipts: Vec::new(),
                    current_request_context: false,
                    is_runtime_context: false,
                    covered_by_prune_cursor: false,
                };
            let signer = agent_config.agent_identity.managed_agent_signer().unwrap();
            gents_session::session::provider_context_reduction::persist(
                &node,
                &signer,
                gents_session::session::provider_context_reduction::NewProviderContextReduction {
                    agent_did: &agent_config.agent_did,
                    node_did: agent_config.node_did(),
                    requester_did: Some(user.did()),
                    session_id: &session_id,
                    request_id: &head.request_id,
                    request_doc_id: &head.doc_id,
                    request_commit_cid: &commit_cid,
                    reduction_index: 1,
                    turn_index: 0,
                    parent_reduction_key: None,
                    producer_call: None,
                    source_boundary: &boundary,
                    compacted_prefix: &prefix,
                    retained_suffix: &suffix,
                    checkpoint_messages: &suffix,
                    replay_associations:
                        &gents_session::session::provider_context_reduction::ReplayAssociations {
                            required: Vec::new(),
                            prefix_rows: prefix.iter().map(row).collect(),
                            retained_rows: suffix.iter().map(row).collect(),
                        },
                    summary: "",
                    original_tokens: 100,
                    compacted_tokens: 20,
                },
            )
            .await
            .unwrap();
        }
        let mut reclaimed = first.request().clone();
        reclaimed.deadline = None;
        drop(first);
        assert_eq!(
            gents_session::session::provider_context_reduction::load_unconsumed_for_request(
                &agent_access,
                &head.doc_id
            )
            .await
            .unwrap()
            .is_some(),
            persist_checkpoint
        );
        agent_access.write(
            "test.fold_checkpoint_reclaim",
            &format!(
                r#"mutation {{ update_AgentRequest(docID: "{}", input: {{ lifecycle_state: "pending", deadline: null }}) {{ _docID }} }}"#,
                gents_store::graphql::escape_graphql_string(&head.doc_id)
            ),
        )
        .await
        .unwrap();

        let prompt_builder = LayeredPromptBuilder::for_agent(
            &agent_config.system_prompt,
            &agent_config.agent_did,
            &[],
            false,
            &[],
        );
        let preamble = prompt_builder.preamble().to_string();
        let model = wake_input_model(None, None);
        let request_identity = agent_config.node_identity().clone();
        let mut daemon = AgentDaemon::new(AgentDaemonInit {
            node: node.clone(),
            tool_config: Arc::new(Default::default()),
            agent_config: agent_config.clone(),
            provider_family: None,
            model: Arc::new(model.clone()),
            preamble,
            loop_tools: Arc::new(Vec::<Box<dyn ToolDyn>>::new()),
            prompt_builder,
            hook_failure_policy: FailurePolicy::default(),
            rendered_request_capture_factory: Some(
                gents_inference::rendered_request::defra_rendered_request_capture_factory_for_agent(
                    node.clone(), agent_config.agent_identity.as_ref(),
                ).unwrap(),
            ),
            background_tool_registry: BackgroundToolRegistry::default(),
            background_execution_registry: BackgroundExecutionRegistry::default(),
            startup_barrier: Arc::new(StartupBarrier::ready_for_test()),
            runtime_status: crate::runtime::status::RuntimeStatusHandle::new(
                node.clone(),
                agent_config.node_did().to_string(),
            ),
            slot_generation: 1,
            request_admission: gents_session::request::admission::AgentRequestAdmissionVerifier::new(
                node.clone(),
                request_identity,
                gents_p2p::p2p_reconcile::enrollment_authority_channel().1,
            ),
        })
        .unwrap();
        let (_shutdown_tx, shutdown_rx) = nuclei::sync::watch::channel(false);
        daemon
            .process_request(reclaimed, shutdown_rx)
            .await
            .unwrap();

        let case = format!("published {published_before_crash}, checkpoint {persist_checkpoint}");
        assert_eq!(
            persisted_request_state(&client, &head.doc_id).await,
            gents_protocol::request_lifecycle::RequestLifecycleState::Completed,
            "{case}"
        );
        assert_eq!(
            persisted_request_state(&client, &folded.doc_id).await,
            gents_protocol::request_lifecycle::RequestLifecycleState::Superseded,
            "{case}"
        );
        assert_eq!(
            authored_user_entries(&client, &head).await,
            input
                .iter()
                .map(|(key, content)| (
                    gents_protocol::output::rows::authored_message_key(&head.doc_id, key),
                    gents_inference::llm::message::Message::user(content.clone()),
                ))
                .collect::<Vec<_>>(),
            "{case}: each authored key exactly once with its admitted content"
        );
        let inputs = wake_observations(&model).0.clone();
        assert_eq!(
            inputs.len(),
            1,
            "{case}: one inference answers both messages"
        );
        let sent = &inputs[0];
        let first_at = sent.find(&head.content).expect("head reaches the provider");
        let folded_at = sent
            .find(&folded.content)
            .expect("folded message reaches the provider");
        assert!(first_at < folded_at, "{case}: queue order");
        if persist_checkpoint {
            assert!(
                gents_session::session::provider_context_reduction::load_unconsumed_for_request(
                    &agent_access,
                    &head.doc_id
                )
                .await
                .unwrap()
                .is_none(),
                "{case}: the restored checkpoint was the dispatched projection"
            );
        }
        node.shutdown().await.expect("node shutdown");
    }
}

async fn scripted_daemon(
    node: &Arc<defra_node::Node>,
    agent_config: &Arc<ResolvedAgent>,
    model: &ScriptedProvider,
) -> AgentDaemon<ScriptedProvider> {
    let prompt_builder = LayeredPromptBuilder::for_agent(
        &agent_config.system_prompt,
        &agent_config.agent_did,
        &[],
        false,
        &[],
    );
    let preamble = prompt_builder.preamble().to_string();
    AgentDaemon::new(AgentDaemonInit {
        node: node.clone(),
        tool_config: Arc::new(Default::default()),
        agent_config: agent_config.clone(),
        provider_family: None,
        model: Arc::new(model.clone()),
        preamble,
        loop_tools: Arc::new(Vec::<Box<dyn ToolDyn>>::new()),
        prompt_builder,
        hook_failure_policy: FailurePolicy::default(),
        rendered_request_capture_factory: Some(
            gents_inference::rendered_request::defra_rendered_request_capture_factory_for_agent(
                node.clone(),
                agent_config.agent_identity.as_ref(),
            )
            .unwrap(),
        ),
        background_tool_registry: BackgroundToolRegistry::default(),
        background_execution_registry: BackgroundExecutionRegistry::default(),
        startup_barrier: Arc::new(StartupBarrier::ready_for_test()),
        runtime_status: crate::runtime::status::RuntimeStatusHandle::new(
            node.clone(),
            agent_config.node_did().to_string(),
        ),
        slot_generation: 1,
        request_admission: gents_session::request::admission::AgentRequestAdmissionVerifier::new(
            node.clone(),
            agent_config.node_identity().clone(),
            gents_p2p::p2p_reconcile::enrollment_authority_channel().1,
        ),
    })
    .unwrap()
}

/// Lean `SessionQueue.FoldCases.retrySelectionCases`: whether the retry
/// resumes, answers the selected message and answers a steer arriving during
/// its provider call comes from the Lean cases; input the retry does not
/// answer is answered once, by the next turn.
#[nuclei::test(threads = 2)]
async fn generated_retry_selection_cases_bind_to_the_daemon() {
    use futures::stream::{self, StreamExt};

    let cases = gents_lean_vocab::families::fold_queue_contracts_retry_selection::cases();
    stream::iter(cases)
        .map(|case| {
            nuclei::spawn(async move {
                let input = &case.input;
                assert_eq!(
                    input.selected.len(),
                    1,
                    "{}: one queued message",
                    input.name
                );
                assert_eq!(input.arrived.len(), 1, "{}: one arrival", input.name);
                let (db, user, client, agent_config) =
                    held_daemon_fixture("daemon-retry-selection").await;
                let node = db.node.clone();
                let session_id = uuid::Uuid::new_v4().to_string();
                let parent = create_user_message(
                    &db,
                    (&user, &client),
                    &agent_config,
                    &session_id,
                    "how are we looking",
                    None,
                    None,
                )
                .await;
                let writer = gents_session::request::streaming::DefraStreamWriter::new_managed(
                    node.clone(),
                    agent_config.agent_identity.as_ref(),
                    Duration::ZERO,
                )
                .unwrap();
                let (parent, _verifier, admission) =
                    admit_client_claim(&node, &agent_config, &parent).await;
                let mut failed =
                    gents_session::request::lifecycle::RequestLifecycle::new_with_node_did(
                        node.clone(),
                        parent.clone(),
                        30,
                    );
                failed
                    .bind_managed_agent(agent_config.agent_identity.as_ref())
                    .unwrap();
                failed.set_client_claim_admission(admission);
                assert_eq!(
                    failed.claim_with_identity().await.unwrap(),
                    gents_session::request::lifecycle::ClaimOutcome::Claimed
                );
                failed.begin_owned_execution(&writer).await.unwrap();
                if input.parent_published {
                    writer
                        .publish_authored_message(
                            &failed,
                            "prompt",
                            &gents_inference::llm::message::Message::user(parent.content.clone()),
                        )
                        .await
                        .unwrap();
                }
                failed
                    .terminalize_owned(
                        gents_session::request::lifecycle::RequestTerminalOutcome::Failed,
                        gents_protocol::output::TerminalOutput::NoMessage,
                        Some("provider unavailable"),
                    )
                    .await
                    .unwrap();
                drop(failed);

                let retry = create_user_message(
                    &db,
                    (&user, &client),
                    &agent_config,
                    &session_id,
                    &parent.content,
                    None,
                    Some(&parent),
                )
                .await;
                let queued = create_user_message(
                    &db,
                    (&user, &client),
                    &agent_config,
                    &session_id,
                    "and ship it today",
                    Some(&retry.request_id),
                    None,
                )
                .await;
                let queued_key =
                    gents_session::request::lifecycle::queue::folded_input_key(&queued.doc_id);
                let (entered, release) = (
                    Arc::new(nuclei::sync::Notify::new()),
                    Arc::new(nuclei::sync::Notify::new()),
                );
                let model = wake_input_model(None, Some((entered.clone(), release.clone())));
                let mut daemon = scripted_daemon(&node, &agent_config, &model).await;
                let (_shutdown_tx, shutdown_rx) = nuclei::sync::watch::channel(false);
                let (finished, finished_rx) = nuclei::sync::oneshot::channel::<()>();
                let (processed, arrival) = nuclei::join!(
                    async {
                        let processed = daemon
                            .process_request(retry.clone(), shutdown_rx.clone())
                            .await;
                        drop(finished);
                        processed
                    },
                    async {
                        let reached = nuclei::time::timeout(
                            gents_store::test_support::STALL_CEILING,
                            async {
                                nuclei::select! {
                                    () = entered.notified() => true,
                                    _ = finished_rx => false,
                                }
                            },
                        )
                        .await
                        .expect("the retry's provider call starts");
                        if !reached {
                            return None;
                        }
                        let arrival = create_user_message(
                            &db,
                            (&user, &client),
                            &agent_config,
                            &session_id,
                            "and add the release notes",
                            Some(&retry.request_id),
                            None,
                        )
                        .await;
                        release.notify_one();
                        Some(arrival)
                    }
                );
                processed.unwrap();
                let arrival = arrival.expect("the retry reaches its provider call");
                let retry_diagnostic = client
                    .execute(&format!(
                        r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ lifecycle_state failure_reason }} }}"#,
                        gents_store::graphql::escape_graphql_string(&retry.doc_id)
                    ))
                    .await
                    .unwrap();
                assert_eq!(
                    persisted_request_state(&client, &retry.doc_id).await,
                    gents_protocol::request_lifecycle::RequestLifecycleState::Completed,
                    "{}: {:?}",
                    input.name,
                    retry_diagnostic
                );
                let retry_keys = authored_user_entries(&client, &retry)
                    .await
                    .into_iter()
                    .map(|(key, _)| key)
                    .collect::<Vec<_>>();
                let retry_input = wake_observations(&model).0[0].clone();
                let resume = retry_keys.is_empty();
                let answered = retry_keys.contains(
                    &gents_protocol::output::rows::authored_message_key(&retry.doc_id, &queued_key),
                );
                let answered_arrival = retry_keys.contains(
                    &gents_protocol::output::rows::authored_message_key(
                        &retry.doc_id,
                        &gents_session::request::lifecycle::queue::folded_input_key(
                            &arrival.doc_id,
                        ),
                    ),
                );
                case.check(
                    gents_lean_vocab::families::fold_queue_contracts_retry_selection::RetrySelectionOutput {
                        resume,
                        answered: if answered {
                            input.selected.clone()
                        } else {
                            Vec::new()
                        },
                        answered_arrival: if answered_arrival {
                            input.arrived.clone()
                        } else {
                            Vec::new()
                        },
                    },
                );
                assert!(
                    !retry_input.contains(&arrival.content),
                    "{}: the arrival was enqueued during the retry's first provider call",
                    input.name
                );
                assert_eq!(
                    retry_input.contains(&queued.content),
                    answered,
                    "{}: the selected message reaches the retry's provider only when the retry publishes it",
                    input.name
                );
                if answered {
                    assert_eq!(
                        persisted_request_state(&client, &queued.doc_id).await,
                        gents_protocol::request_lifecycle::RequestLifecycleState::Superseded,
                        "{}",
                        input.name
                    );
                    assert_eq!(
                        persisted_request_state(&client, &arrival.doc_id).await,
                        gents_protocol::request_lifecycle::RequestLifecycleState::Superseded,
                        "{}",
                        input.name
                    );
                    assert_eq!(
                        persisted_request_by_doc_id(&client, &arrival.doc_id).await
                            ["superseded_by_request_doc_id"],
                        retry.doc_id.as_str(),
                        "{}: the retry answers the arrival",
                        input.name
                    );
                    let inputs = wake_observations(&model).0;
                    assert_eq!(
                        inputs.len(),
                        2,
                        "{}: both inferences are the retry's",
                        input.name
                    );
                    assert!(inputs[1].contains(&arrival.content), "{}", input.name);
                } else {
                    assert_eq!(
                        persisted_request_state(&client, &queued.doc_id).await,
                        gents_protocol::request_lifecycle::RequestLifecycleState::Pending,
                        "{}: the unanswered message stays queued",
                        input.name
                    );
                    assert_eq!(wake_observations(&model).0.len(), 1, "{}", input.name);
                    assert_eq!(
                        persisted_request_state(&client, &arrival.doc_id).await,
                        gents_protocol::request_lifecycle::RequestLifecycleState::Pending,
                        "{}: the unanswered arrival stays queued",
                        input.name
                    );
                    daemon
                        .process_request(queued.clone(), shutdown_rx)
                        .await
                        .unwrap();
                    assert_eq!(
                        persisted_request_state(&client, &queued.doc_id).await,
                        gents_protocol::request_lifecycle::RequestLifecycleState::Completed,
                        "{}",
                        input.name
                    );
                    let inputs = wake_observations(&model).0.clone();
                    assert_eq!(
                        inputs.len(),
                        2,
                        "{}: the next turn answers both in one inference",
                        input.name
                    );
                    assert!(inputs[1].contains(&queued.content), "{}", input.name);
                    assert!(inputs[1].contains(&arrival.content), "{}", input.name);
                    assert_eq!(
                        persisted_request_state(&client, &arrival.doc_id).await,
                        gents_protocol::request_lifecycle::RequestLifecycleState::Superseded,
                        "{}",
                        input.name
                    );
                    assert_eq!(
                        persisted_request_by_doc_id(&client, &arrival.doc_id).await
                            ["superseded_by_request_doc_id"],
                        queued.doc_id.as_str(),
                        "{}: the next turn answers the arrival",
                        input.name
                    );
                }
                node.shutdown().await.expect("node shutdown");
            })
        })
        .buffer_unordered(4)
        .for_each(|()| async {})
        .await;
}
