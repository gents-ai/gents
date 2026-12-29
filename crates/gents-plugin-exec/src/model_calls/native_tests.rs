use super::*;
use gents_documents::test_support::{desired_state_fixtures::config, SignedHome};
use gents_inference::auth::credential::{upsert_oauth_credential_on, OAuthCredential};
use gents_inference::clients::chatgpt_codex::CHATGPT_CODEX_PROVIDER;
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamChunk, StreamResponse,
};
use gents_pack::pack::{preview_pack_inference_bindings, PackManifest};

async fn native_home() -> SignedHome {
    SignedHome::start(
        "native-plugin-model",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await
}

async fn publish(home: &SignedHome, server: &ScriptedBackend, kind: &str) -> Result<ModelBinding> {
    publish_profile(home, server.endpoint(), kind, "test-model", None).await
}

async fn publish_profile(
    home: &SignedHome,
    endpoint: &str,
    kind: &str,
    model: &str,
    effort: Option<&str>,
) -> Result<ModelBinding> {
    let owner = home.node_did();
    let (auth, wire) = match kind {
        "ChatGptCodex" | "ClaudeCliSubscription" => (json!({"kind":"node_oauth"}), None),
        "AnthropicCompatible" => (json!({"kind":"api_key", "key":KEY}), None),
        "OpenAiCompatible" => (json!({"kind":"unauthenticated"}), Some("responses")),
        _ => unreachable!(),
    };
    let backend = json!({
        "node_did": owner, "backend_id": kind, "name": kind, "provider_kind": kind,
        "endpoint": endpoint, "auth": auth, "openai_wire_api": wire, "enabled": true,
    });
    let profile = json!({
        "node_did":owner, "profile_id":kind, "backend_id":kind,
        "model_name":model, "max_output_tokens":32, "reasoning_effort":effort,
    });
    let plan = gents_documents::DesiredStateApplyPlan::new(vec![
        config(Collection::InferenceBackend, backend),
        config(Collection::InferenceProfile, profile),
    ])?;
    home.user_access
        .transact_write("test.plugin.native", |txn| {
            let plan = &plan;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await?;
    Ok(ModelBinding {
        node_did: owner.to_owned(),
        profile_id: kind.into(),
    })
}

async fn codex_login(home: &SignedHome) -> Result<()> {
    let credential = OAuthCredential::from_login_tokens(
        home.node_did(),
        CHATGPT_CODEX_PROVIDER,
        "fixture",
        KEY.into(),
        "fixture".into(),
        chrono::Utc::now(),
    );
    upsert_oauth_credential_on(&home.user_access, &credential).await?;
    Ok(())
}

async fn invoke(
    home: &SignedHome,
    binding: ModelBinding,
    stage: &str,
    requests: Vec<Value>,
) -> Result<Value> {
    let (dir, mut record) = installed(&asking(requests), false, false);
    record.declaration.model_slot = Some(stage.to_owned());
    record.model_binding = Some(binding);
    store::write_record(dir.path(), &record)?;
    let result = executor(&dir, AccessModels(ConfigAccess::local(home.node.clone())))
        .call_bound_data_as(
            &record,
            json!({}),
            None,
            None,
            Some(identity::Did::new(home.user.did())?),
            &Default::default(),
        )
        .await?;
    assert_eq!(result.outcome.verdict, PluginVerdict::Success);
    assert!(!result.outcome.output.to_string().contains(KEY));
    Ok(result.outcome.output["model_results"].clone())
}

#[nuclei::test]
async fn native_stage_preview_and_codex_calls_use_the_bound_account_and_no_tools() -> Result<()> {
    let home = native_home().await;
    let server = ScriptedBackend::builder("test-model")
        .require_bearer(Some(KEY))
        .replies("answer")
        .start()?;
    codex_login(&home).await?;
    let binding = publish(&home, &server, "ChatGptCodex").await?;
    let claude = publish(&home, &server, "ClaudeCliSubscription").await?;
    let stages = ["find", "verify", "escalate", "write"];
    let (_dir, record) = installed(&asking(vec![]), false, false);
    let manifest: PackManifest = serde_json::from_value(json!({
        "manifest_version":1, "name":"reviewer", "namespace":"team", "version":"1.0.0", "description":"d",
        "authors":["t"], "assets":["README.md","plugins/plugin.afb"],
        "inference_slots":stages.map(|name| json!({"name":name,"description":"review stage","optional":true})),
        "plugins":stages.map(|name| {
            let mut plugin = record.declaration.clone();
            plugin.name = name.into();
            plugin.model_slot = Some(name.into());
            plugin
        }),
    }))?;
    for candidate in [&binding, &claude] {
        let requested = stages
            .into_iter()
            .map(|stage| (stage.to_owned(), candidate.profile_id.clone()))
            .collect();
        let preview = preview_pack_inference_bindings(
            &home.user_access,
            &manifest,
            home.node_did(),
            &requested,
        )
        .await
        .map_err(|e| e.into_anyhow())?;
        assert_eq!(preview.bindings, requested);
    }
    assert_eq!(server.observed_completion_requests(), 0);
    for stage in stages {
        let results = invoke(&home, binding.clone(), stage, vec![request(stage)]).await?;
        assert_eq!(results[stage], json!({"text":"answer"}));
    }
    let recorded = server.recorded_requests();
    assert_eq!(recorded.len(), stages.len());
    for (stage, req) in stages.into_iter().zip(recorded) {
        assert_eq!(req.path, "/v1/responses");
        let body: Value = serde_json::from_str(&req.body)?;
        assert_eq!(body["model"], "test-model");
        assert_eq!(body["store"], false);
        assert_eq!(body["stream"], true);
        assert_eq!(body["reasoning"]["effort"], "medium");
        assert_eq!(body["input"][0]["content"][0]["text"], format!("p{stage}"));
        for key in ["tools", "tool_choice", "max_output_tokens", "temperature"] {
            assert!(body.get(key).is_none(), "{key}");
        }
    }
    server.shutdown().await;
    Ok(())
}

#[nuclei::test]
async fn messages_and_responses_return_only_text_and_send_the_tighter_limit() -> Result<()> {
    let home = native_home().await;
    for (kind, path, limit) in [
        ("AnthropicCompatible", "/v1/messages", "max_tokens"),
        ("OpenAiCompatible", "/v1/responses", "max_output_tokens"),
    ] {
        let server = ScriptedBackend::builder("test-model")
            .respond(|_| {
                Some(StreamResponse::streams(
                    "answer",
                    vec![
                        StreamChunk::reasoning("private"),
                        StreamChunk::text("one"),
                        StreamChunk::text("two"),
                    ],
                ))
            })
            .start()?;
        let binding = publish(&home, &server, kind).await?;
        let results = invoke(&home, binding, "verify", vec![
            json!({"id":"a", "prompt":"check", "max_tokens":17, "images":[{"mime":"image/png","data_base64":"AAAA"}]}),
            json!({"id":"b", "prompt":"check", "max_tokens":64}),
        ]).await?;
        assert_eq!(
            results,
            json!({"a":{"text":"onetwo"},"b":{"text":"onetwo"}}),
            "{kind}"
        );
        let mut limits = vec![];
        for req in server.recorded_requests() {
            assert!(req.path.starts_with(path));
            let body: Value = serde_json::from_str(&req.body)?;
            if kind == "AnthropicCompatible" {
                assert_eq!(req.headers["x-api-key"], KEY);
            }
            assert!(body.get("tools").is_none_or(|tools| tools == &json!([])));
            assert!(body.get("tool_choice").is_none());
            if body[limit] == 17 {
                assert!(req.body.contains("AAAA"));
            }
            limits.push(body[limit].as_u64().unwrap());
        }
        limits.sort();
        assert_eq!(limits, [17, 32]);
        server.shutdown().await;
    }
    Ok(())
}

#[nuclei::test]
async fn messages_preserve_explicit_effort_and_the_unset_catalog_default() -> Result<()> {
    let home = native_home().await;
    let server = ScriptedBackend::builder("claude-sonnet-5")
        .replies("ok")
        .start()?;
    for (effort, sent) in [(Some("low"), "low"), (None, "high")] {
        let binding = publish_profile(
            &home,
            server.endpoint(),
            "AnthropicCompatible",
            "claude-sonnet-5",
            effort,
        )
        .await?;
        let results = invoke(&home, binding, "verify", vec![request("effort")]).await?;
        assert_eq!(results["effort"], json!({"text":"ok"}));
        let recorded = server.recorded_requests();
        let body: Value = serde_json::from_str(&recorded.last().unwrap().body)?;
        assert_eq!(body["output_config"]["effort"], sent);
    }
    assert_eq!(server.observed_completion_requests(), 2);
    server.shutdown().await;
    Ok(())
}

#[nuclei::test]
async fn xai_responses_render_only_currently_advertised_effort() -> Result<()> {
    use gents_inference::backends::{
        registry::record_model_catalog_in_txn, setup::XAI_API_ENDPOINT,
    };
    use gents_inference::llm::reasoning::profile_call_params;
    use gents_loop::openai_responses_wire::{request_body, ResponsesDialect};
    use gents_loop::provider::completion::CompletionRequest;

    let home = native_home().await;
    let binding = publish_profile(
        &home,
        XAI_API_ENDPOINT,
        "OpenAiCompatible",
        "test-model",
        Some("low"),
    )
    .await?;
    let actor = identity::Did::new(home.user.did())?;
    let endpoint = AccessModels(ConfigAccess::local(home.node.clone()))
        .resolve(&binding, Some(&actor))
        .await?;
    let visibility = endpoint.profile_visibility.as_ref().unwrap();
    let backend = InferenceBackend::from_value(&visibility.backend_value)?;
    for (day, support, sent) in [
        (1, None, None),
        (2, Some(json!(["low", "high"])), Some("low")),
        (3, Some(json!(["high"])), None),
        (4, Some(json!([])), None),
    ] {
        if let Some(support) = support {
            let catalog: gents_documents::BackendModelCatalog = serde_json::from_value(json!({
                "observed_at":format!("2026-01-{day:02}T00:00:00Z"),
                "models":[{"model_name":"test-model", "reasoning_efforts":support}],
            }))?;
            home.node_access()
                .transact_write("test.plugin.catalog", |txn| {
                    let catalog = catalog.clone();
                    let backend = &backend;
                    Box::pin(
                        async move { record_model_catalog_in_txn(txn, backend, catalog).await },
                    )
                })
                .await?;
        }
        let selected = super::check_profile_visibility(visibility, &endpoint.target).await?;
        let mut request = CompletionRequest::prompt("render locally");
        request.additional_params = profile_call_params(&selected, 32)?;
        let body = request_body(&endpoint.model, &request, ResponsesDialect::OpenAi)?;
        assert_eq!(
            body.get("reasoning").cloned(),
            sent.map(|effort| json!({"effort":effort}))
        );
        assert_eq!(body["store"], false);
    }
    Ok(())
}

fn text_at_limit(messages: bool, truncated: bool) -> StreamResponse {
    let events = if messages {
        let reason = if truncated { "max_tokens" } else { "end_turn" };
        vec![
            json!({"type":"message_start","message":{"usage":{"input_tokens":4}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"answer"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":reason},"usage":{"output_tokens":3}}),
            json!({"type":"message_stop"}),
        ]
    } else {
        let status = if truncated { "incomplete" } else { "completed" };
        vec![
            json!({"type":"response.output_text.delta","delta":"answer","item_id":"msg_1","content_index":0,"output_index":0}),
            json!({"type":format!("response.{status}"),"response":{
                "status":status, "usage":{"input_tokens":4,"output_tokens":3,"total_tokens":7},
                "incomplete_details":truncated.then(|| json!({"reason":"max_output_tokens"})),
            }}),
        ]
    };
    StreamResponse::Events(
        events
            .into_iter()
            .map(|event| format!("data: {event}\n\n"))
            .collect(),
    )
}

#[nuclei::test]
async fn only_a_complete_answer_is_released_at_the_exact_token_limit() -> Result<()> {
    let home = native_home().await;
    codex_login(&home).await?;
    for kind in ["OpenAiCompatible", "AnthropicCompatible", "ChatGptCodex"] {
        let server = ScriptedBackend::builder("test-model")
            .respond(move |body| {
                Some(text_at_limit(
                    kind == "AnthropicCompatible",
                    body.to_string().contains("prompt-cut"),
                ))
            })
            .start()?;
        let binding = publish(&home, &server, kind).await?;
        let batch = ["cut", "complete"]
            .into_iter()
            .map(|id| json!({"id": id,"prompt":format!("prompt-{id}"),"max_tokens":3}))
            .collect();
        let results = invoke(&home, binding, "verify", batch).await?;
        assert_eq!(server.observed_completion_requests(), 2);
        assert_eq!(results["complete"], json!({"text":"answer"}), "{kind}");
        assert!(results["cut"]["error"].is_string(), "{kind}: {results}");
        assert!(results["cut"].get("text").is_none(), "{kind}: {results}");
        server.shutdown().await;
    }
    Ok(())
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn a_connected_responses_call_can_outlast_the_connect_timeout() -> Result<()> {
    let home = native_home().await;
    let server = ScriptedBackend::builder("test-model")
        .replies("done")
        .start()?;
    let binding = publish(&home, &server, "OpenAiCompatible").await?;
    let actor = identity::Did::new(home.user.did())?;
    let endpoint = AccessModels(ConfigAccess::local(home.node.clone()))
        .resolve(&binding, Some(&actor))
        .await?;
    let elapsed = endpoint.connect_timeout * 2;
    assert!(elapsed < endpoint.request_timeout);
    let mut session = Session::new(endpoint)?;
    let mut batch = requests(&["slow"]);
    batch[0].prompt = "hold-until-connected".to_owned();
    let held = server.hold(&batch[0].prompt);
    let deadline = Instant::now() + gents_store::test_support::UNREACHED_DEADLINE;
    let mut call = std::pin::pin!(session.serve(batch, deadline));
    nuclei::select! {
        () = held.entered() => {}
        result = &mut call => panic!("call ended before the backend received it: {result:?}"),
    }
    nuclei::time::pause();
    nuclei::time::advance(elapsed).await;
    assert!(futures::poll!(&mut call).is_pending());
    nuclei::time::resume();
    held.release();
    assert_eq!(call.await["slow"], json!({"text":"done"}));
    server.shutdown().await;
    Ok(())
}

#[nuclei::test]
async fn native_failures_never_release_partial_answers_provider_errors_or_tools() -> Result<()> {
    let home = native_home().await;
    codex_login(&home).await?;
    let server = ScriptedBackend::builder("test-model").respond(|body| {
        let raw = body.to_string();
        Some(if raw.contains("prompt-error") {
            StreamResponse::bad_request(format!("provider secret {KEY}"))
        } else if raw.contains("prompt-tool") {
            StreamResponse::tool_call("id", "forbidden", "{}")
        } else if raw.contains("prompt-cut") {
            StreamResponse::Events("data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\",\"output_index\":0,\"content_index\":0,\"item_id\":\"msg_1\"}\n\n".into())
        } else {
            StreamResponse::text("over budget")
        })
    }).start()?;
    let binding = publish(&home, &server, "ChatGptCodex").await?;
    // Preview and binding need only signed metadata reads; a remote
    // configuration client alone must not get a native execution handle.
    assert!(AccessModels(&home.user_access)
        .resolve(&binding, None)
        .await
        .is_err());
    let actor = identity::Did::new(home.user.did())?;
    let endpoint = AccessModels(ConfigAccess::local(home.node.clone()))
        .resolve(&binding, Some(&actor))
        .await?;
    let mut stale = Session::new(endpoint)?;
    let ids = ["error", "tool", "cut", "budget"];
    let batch = ids
        .into_iter()
        .map(|id| {
            let limit = if id == "budget" { 1 } else { 32 };
            json!({"id": id, "prompt": format!("prompt-{id}"), "max_tokens": limit})
        })
        .collect();
    let results = invoke(&home, binding, "write", batch).await?;
    assert_eq!(server.observed_completion_requests(), ids.len());
    for id in ids {
        assert!(results[id]["error"].is_string(), "{id}: {results}");
        assert!(results[id].get("text").is_none());
    }
    assert!(results["budget"]["error"]
        .as_str()
        .unwrap()
        .contains("token budget"));
    assert!(!results.to_string().contains(server.endpoint()));
    let missing = ScriptedBackend::builder("test-model")
        .without_usage()
        .replies("unmetered")
        .start()?;
    let binding = publish(&home, &missing, "ChatGptCodex").await?;
    let deadline = Instant::now() + gents_store::test_support::UNREACHED_DEADLINE;
    let refused = stale.serve(requests(&["stale"]), deadline).await;
    assert!(refused["stale"]["error"].is_string());
    assert_eq!(server.observed_completion_requests(), ids.len());
    assert_eq!(missing.observed_completion_requests(), 0);
    server.shutdown().await;
    let results = invoke(&home, binding, "write", vec![request("missing")]).await?;
    assert!(results["missing"]["error"]
        .as_str()
        .unwrap()
        .contains("token budget"));
    assert_eq!(missing.observed_completion_requests(), 1);
    missing.shutdown().await;
    Ok(())
}
