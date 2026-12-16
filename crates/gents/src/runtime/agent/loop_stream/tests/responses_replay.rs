#[nuclei::test]
async fn responses_encrypted_reasoning_round_trip_through_owned_loop() {
    use axum::extract::State;
    use axum::routing::post;
    use gents_loop::provider::ProviderClient;
    use std::sync::Mutex as StdMutex;
    fn sse(events: &[serde_json::Value]) -> String {
        events
            .iter()
            .map(|event| {
                format!(
                    "event: {}\ndata: {event}\n\n",
                    event["type"].as_str().unwrap()
                )
            })
            .collect()
    }
    fn completed(output: serde_json::Value) -> serde_json::Value {
        serde_json :: json ! ({ "type" : "response.completed" , "sequence_number" : 9 , "response" : { "id" : "resp_1" , "object" : "response" , "created_at" : 1 , "status" : "completed" , "error" : null , "incomplete_details" : null , "instructions" : null , "max_output_tokens" : null , "model" : "gpt-test" , "output" : output , "usage" : { "input_tokens" : 10 , "input_tokens_details" : { "cached_tokens" : 0 } , "output_tokens" : 5 , "output_tokens_details" : { "reasoning_tokens" : 1 } , "total_tokens" : 15 } } })
    }
    let reasoning = serde_json :: json ! ({ "type" : "reasoning" , "id" : "rs_1" , "summary" : [{ "type" : "summary_text" , "text" : "plan" }] , "encrypted_content" : "sealed-1" });
    let call = serde_json :: json ! ({ "type" : "function_call" , "id" : "fc_1" , "call_id" : "call_1" , "name" : "echo" , "arguments" : "{\"text\":\"hi\"}" , "status" : "completed" });
    let message = serde_json :: json ! ({ "type" : "message" , "id" : "msg_2" , "role" : "assistant" , "status" : "completed" , "content" : [{ "type" : "output_text" , "text" : "done" , "annotations" : [] }] });
    let turns = vec![
        sse(&[
            serde_json :: json ! ({ "type" : "response.output_item.done" , "output_index" : 0 , "sequence_number" : 1 , "item" : reasoning }),
            serde_json :: json ! ({ "type" : "response.output_item.added" , "output_index" : 1 , "sequence_number" : 2 , "item" : call }),
            serde_json :: json ! ({ "type" : "response.output_item.done" , "output_index" : 1 , "sequence_number" : 3 , "item" : call }),
            completed(serde_json::json!([reasoning, call])),
        ]),
        sse(&[
            serde_json :: json ! ({ "type" : "response.output_text.delta" , "item_id" : "msg_2" , "output_index" : 0 , "content_index" : 0 , "sequence_number" : 1 , "delta" : "done" }),
            serde_json :: json ! ({ "type" : "response.output_item.done" , "output_index" : 0 , "sequence_number" : 2 , "item" : message }),
            completed(serde_json::json!([message])),
        ]),
    ];
    type Server = Arc<StdMutex<(std::collections::VecDeque<String>, Vec<serde_json::Value>)>>;
    let state: Server = Arc::new(StdMutex::new((turns.into(), Vec::new())));
    async fn respond(
        State(state): State<Server>,
        body: axum::body::Bytes,
    ) -> axum::response::Response {
        let mut state = state.lock().unwrap();
        state
            .1
            .push(serde_json::from_slice(&body).unwrap_or_default());
        let body = state.0.pop_front().unwrap_or_default();
        axum::response::Response::builder()
            .header("content-type", "text/event-stream")
            .body(axum::body::Body::from(body))
            .unwrap()
    }
    let app = axum::Router::new()
        .route("/v1/responses", post(respond))
        .with_state(state.clone());
    let (address, _server) = gents_store::test_support::spawn_test_router(app).await;
    let client = gents_inference::clients::openai_responses::OpenAiResponsesClient::new(
        "test-key",
        &format!("http://{address}/v1"),
        gents_inference::clients::inference_http::SessionTaggingHttpClient::new(
            gents_inference::rendered_request::RenderedRequestCapturingHttpClient::<
                gents_inference::clients::provider_http::ProviderHttpClient,
            >::default(),
        ),
        Default::default(),
        gents_loop::openai_responses_wire::ResponsesDialect::OpenAi,
    )
    .unwrap();
    let backend = gents_inference::llm::backend_client::BackendClient::OpenAiResponses(client);
    let issuer = backend.replay_issuer().unwrap().expect("Responses route");
    let family = backend.provider_family().to_owned();
    let gents_inference::llm::backend_client::BackendClient::OpenAiResponses(client) = backend
    else {
        unreachable!("constructed above")
    };
    let model = client.completion_model("gpt-test");
    let (db, hook, writer, mut lifecycle) = owned_test_hook().await;
    let node = db.node.clone();
    let scope_kind = gents_protocol::rendered_request::CaptureScopeKind::Inference;
    let tools: Arc<Vec<Box<dyn ToolDyn>>> = Arc::new(vec![echo_tool()]);
    let mut config = owned_config_for(4, &lifecycle);
    config.on_rendered_request =
        Some(gents_inference::rendered_request::scope::arming_sink(scope_kind));
    config.provider_input_counter =
        Arc::new(crate::turn::provider_input::ProviderInputCounter::new(
            gents_inference::backends::provider::BackendProviderKind::OpenAiCompatible,
            gents_loop::openai_wire::OpenAiWireApi::Responses,
            "gpt-test",
        ));
    let profile = config.provider_input_counter.profile();
    let request_commit_cid = lifecycle
        .request_commit_cid()
        .expect("claimed request commit CID")
        .to_owned();
    config.replay = crate::turn::provider_input::replay::owned_replay_input(
        node.clone(),
        lifecycle.request().clone(),
        request_commit_cid.clone(),
        scope_kind,
        Some(issuer),
        profile,
    );
    let capture_factory =
        gents_inference::rendered_request::defra_rendered_request_capture_factory_for_signer(
            node.clone(),
            lifecycle
                .managed_agent_signer()
                .expect("claimed Agent signer"),
        )
        .unwrap();
    let capture_scope = gents_inference::rendered_request::scope_from_factory(
        gents_inference::rendered_request::context_for_claimed_request(
            lifecycle.request(),
            &request_commit_cid,
            "gpt-test".to_owned(),
            Some(family),
        ),
        Some(&capture_factory),
    )
    .expect("DefraDB rendered-request capture scope");
    config.provider_call.capture = Some(capture_scope);
    let stream = run_loop_stream(
        model,
        Some(hook.clone()),
        TaggedMessage::unassociated(Message::user("use the echo tool")),
        Vec::new(),
        tools,
        config,
    );
    let collected = collect_owned_scripted_stream(stream, &hook, &writer, &mut lifecycle, profile)
    .await;
    assert!(collected.error.is_none(), "{:?}", collected.error);
    assert_eq!(collected.tool_results, vec!["ECHOED".to_string()]);
    assert_eq!(collected.final_text.as_deref(), Some("done"));
    let bodies = state.lock().unwrap().1.clone();
    assert_eq!(bodies.len(), 2, "two provider sends");
    let replayed = bodies[1]["input"]
        .as_array()
        .expect("Responses input")
        .iter()
        .filter(|item| item["type"] == "reasoning")
        .map(|item| item["encrypted_content"].clone())
        .collect::<Vec<_>>();
    assert_eq!(
        replayed,
        vec![serde_json::json!("sealed-1")],
        "the continuation replays the exact encrypted reasoning: {}",
        bodies[1]
    );
}

#[nuclei::test]
async fn real_defra_capture_sink_retries_transient_store_timeout_and_fails_fast_on_integrity_conflict(
) {
    use axum::extract::State;
    use axum::routing::post;
    use gents_loop::provider::ProviderClient;
    use std::sync::Mutex as StdMutex;

    fn completed_sse(text: &str) -> String {
        let message = serde_json::json!({
            "type": "message",
            "id": "msg_1",
            "role": "assistant",
            "status": "completed",
            "content": [{ "type": "output_text", "text": text, "annotations": [] }]
        });
        let delta = serde_json::json!({
            "type": "response.output_text.delta",
            "item_id": "msg_1",
            "output_index": 0,
            "content_index": 0,
            "sequence_number": 1,
            "delta": text
        });
        let item_done = serde_json::json!({
            "type": "response.output_item.done",
            "output_index": 0,
            "sequence_number": 2,
            "item": message
        });
        let completed = serde_json::json!({
            "type": "response.completed",
            "sequence_number": 3,
            "response": {
                "id": "resp_1",
                "object": "response",
                "created_at": 1,
                "status": "completed",
                "error": null,
                "incomplete_details": null,
                "instructions": null,
                "max_output_tokens": null,
                "model": "gpt-test",
                "output": [message],
                "usage": {
                    "input_tokens": 10,
                    "input_tokens_details": { "cached_tokens": 0 },
                    "output_tokens": 5,
                    "output_tokens_details": { "reasoning_tokens": 0 },
                    "total_tokens": 15
                }
            }
        });
        [delta, item_done, completed]
            .into_iter()
            .map(|event| format!("event: {}\ndata: {event}\n\n", event["type"].as_str().unwrap()))
            .collect()
    }

    type Server = Arc<StdMutex<Vec<serde_json::Value>>>;
    let received: Server = Arc::new(StdMutex::new(Vec::new()));
    async fn respond(
        State(received): State<Server>,
        body: axum::body::Bytes,
    ) -> axum::response::Response {
        received
            .lock()
            .unwrap()
            .push(serde_json::from_slice(&body).unwrap_or_default());
        axum::response::Response::builder()
            .header("content-type", "text/event-stream")
            .body(axum::body::Body::from(completed_sse("done")))
            .unwrap()
    }
    let app = axum::Router::new()
        .route("/v1/responses", post(respond))
        .with_state(received.clone());
    let (address, _server) = gents_store::test_support::spawn_test_router(app).await;
    let make_model = || {
        let client = gents_inference::clients::openai_responses::OpenAiResponsesClient::new(
            "test-key",
            &format!("http://{address}/v1"),
            gents_inference::clients::inference_http::SessionTaggingHttpClient::new(
                gents_inference::rendered_request::RenderedRequestCapturingHttpClient::<
                    gents_inference::clients::provider_http::ProviderHttpClient,
                >::default(),
            ),
            Default::default(),
            gents_loop::openai_responses_wire::ResponsesDialect::OpenAi,
        )
        .unwrap();
        let backend = gents_inference::llm::backend_client::BackendClient::OpenAiResponses(client);
        let family = backend.provider_family().to_owned();
        let gents_inference::llm::backend_client::BackendClient::OpenAiResponses(client) = backend
        else {
            unreachable!()
        };
        (client.completion_model("gpt-test"), family)
    };

    let (db, hook, writer, mut lifecycle) = owned_test_hook().await;
    let node = db.node.clone();
    let scope_kind = gents_protocol::rendered_request::CaptureScopeKind::Inference;
    let (model, family) = make_model();
    let mut config = owned_config_for(4, &lifecycle);
    config.retry_policy.transport_backoff = vec![std::time::Duration::from_millis(10)];
    config.on_rendered_request =
        Some(gents_inference::rendered_request::scope::arming_sink(scope_kind));
    config.provider_input_counter =
        Arc::new(crate::turn::provider_input::ProviderInputCounter::new(
            gents_inference::backends::provider::BackendProviderKind::OpenAiCompatible,
            gents_loop::openai_wire::OpenAiWireApi::Responses,
            "gpt-test",
        ));
    let profile = config.provider_input_counter.profile();
    let request_commit_cid = lifecycle
        .request_commit_cid()
        .expect("claimed request commit CID")
        .to_owned();
    let signer = lifecycle
        .managed_agent_signer()
        .expect("claimed Agent signer");
    let capture_factory =
        gents_inference::rendered_request::defra_rendered_request_capture_factory_for_signer(
            node.clone(),
            signer.clone(),
        )
        .unwrap();
    let capture_context = gents_inference::rendered_request::context_for_claimed_request(
        lifecycle.request(),
        &request_commit_cid,
        "gpt-test".to_owned(),
        Some(family.clone()),
    );
    config.provider_call.capture = Some(
        gents_inference::rendered_request::scope_from_factory(
            capture_context,
            Some(&capture_factory),
        )
        .expect("DefraDB rendered-request capture scope"),
    );

    let stream = run_loop_stream(
        model,
        Some(hook.clone()),
        TaggedMessage::unassociated(Message::user("recover after capture timeout")),
        Vec::new(),
        Arc::new(Vec::new()),
        config,
    );
    let collected = gents_store::config_client::ConfigApplyTxn::with_operation_query_timeout_once(
        "rendered_request.capture",
        collect_owned_scripted_stream(stream, &hook, &writer, &mut lifecycle, profile),
    )
    .await;
    assert!(collected.error.is_none(), "{:?}", collected.error);
    assert_eq!(collected.final_text.as_deref(), Some("done"));
    assert_eq!(
        collected.attempts.len(),
        1,
        "expected attempt 0 timeout to be observed and retried once: {:?}",
        collected.attempts
    );
    assert_eq!(collected.attempts[0].attempt, 0);
    assert!(
        collected.attempts[0].will_retry,
        "transient capture timeout must schedule a retry: {:?}",
        collected.attempts
    );
    assert_eq!(
        received.lock().unwrap().len(),
        1,
        "attempt 0 failed in capture before send; attempt 1 succeeded"
    );
    node.shutdown().await.expect("node shutdown");

    received.lock().unwrap().clear();
    let (db, hook, writer, mut lifecycle) = owned_test_hook().await;
    let node = db.node.clone();
    let (model, family) = make_model();
    let request_commit_cid = lifecycle
        .request_commit_cid()
        .expect("claimed request commit CID")
        .to_owned();
    let signer = lifecycle
        .managed_agent_signer()
        .expect("claimed Agent signer");
    let capture_context = gents_inference::rendered_request::context_for_claimed_request(
        lifecycle.request(),
        &request_commit_cid,
        "gpt-test".to_owned(),
        Some(family),
    );
    let capture_factory =
        gents_inference::rendered_request::defra_rendered_request_capture_factory_for_signer(
            node.clone(),
            signer,
        )
        .unwrap();
    let make_config = |lifecycle: &gents_session::request::lifecycle::RequestLifecycle| {
        let mut config = owned_config_for(4, lifecycle);
        config.retry_policy.transport_backoff = vec![std::time::Duration::from_millis(10)];
        config.on_rendered_request =
            Some(gents_inference::rendered_request::scope::arming_sink(scope_kind));
        config.provider_input_counter =
            Arc::new(crate::turn::provider_input::ProviderInputCounter::new(
                gents_inference::backends::provider::BackendProviderKind::OpenAiCompatible,
                gents_loop::openai_wire::OpenAiWireApi::Responses,
                "gpt-test",
            ));
        config.provider_call.capture = Some(
            gents_inference::rendered_request::scope_from_factory(
                capture_context.clone(),
                Some(&capture_factory),
            )
            .expect("DefraDB rendered-request capture scope"),
        );
        config
    };

    let seed_stream = run_loop_stream(
        model.clone(),
        Some(hook.clone()),
        TaggedMessage::unassociated(Message::user("seeded body A")),
        Vec::new(),
        Arc::new(Vec::new()),
        make_config(&lifecycle),
    );
    let seeded = collect_owned_scripted_stream(seed_stream, &hook, &writer, &mut lifecycle, profile)
        .await;
    assert!(seeded.error.is_none(), "{:?}", seeded.error);
    assert_eq!(received.lock().unwrap().len(), 1);
    received.lock().unwrap().clear();

    let colliding_stream = run_loop_stream(
        model,
        Some(hook.clone()),
        TaggedMessage::unassociated(Message::user("different body B collides on inference.1")),
        Vec::new(),
        Arc::new(Vec::new()),
        make_config(&lifecycle),
    );
    let collected =
        collect_owned_scripted_stream(colliding_stream, &hook, &writer, &mut lifecycle, profile)
            .await;
    let error = collected
        .error
        .as_deref()
        .expect("permanent capture integrity conflict must fail immediately");
    assert!(
        error.contains("integrity") || error.contains("different fact"),
        "unexpected error: {error}"
    );
    assert!(
        collected.attempts.iter().all(|event| !event.will_retry),
        "permanent capture integrity conflict must fail fast without retrying: {:?}",
        collected.attempts
    );
    assert_eq!(
        received.lock().unwrap().len(),
        0,
        "permanent capture integrity conflict must never issue a provider send"
    );
    node.shutdown().await.expect("node shutdown");
}
