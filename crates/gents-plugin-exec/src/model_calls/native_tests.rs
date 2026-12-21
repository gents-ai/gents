use super::*;
use gents_documents::test_support::{desired_state_fixtures::config, SignedHome};
use gents_inference::auth::credential::{upsert_oauth_credential, OAuthCredential};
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
    let owner = home.node_did();
    let (auth, wire) = match kind {
        "ChatGptCodex" | "ClaudeCliSubscription" => (json!({"kind":"node_oauth"}), None),
        "AnthropicCompatible" => (json!({"kind":"api_key", "key":KEY}), None),
        "OpenAiCompatible" => (json!({"kind":"unauthenticated"}), Some("responses")),
        _ => unreachable!(),
    };
    let backend = json!({
        "node_did": owner, "backend_id": kind, "name": kind, "provider_kind": kind,
        "endpoint": server.endpoint(), "auth": auth, "openai_wire_api": wire, "enabled": true,
    });
    let profile = json!({
        "node_did":owner, "profile_id":kind, "backend_id":kind,
        "model_name":"test-model", "max_output_tokens":32,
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
    upsert_oauth_credential(&home.node, &credential).await?;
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
