use gents_loop::provider::http::Transport;
use serde_json::{json, Value};

use super::*;

#[nuclei::test]
async fn routing_affinity_follows_the_lean_model() {
    use crate::auth::http::OAuthHttpPolicy;
    use gents_loop::provider_input::routing_affinity::RoutingAffinity;
    for case in gents_lean_vocab::families::contracts_routing_affinity::cases() {
        let input = &case.input;
        let call = ProviderCall {
            routing_affinity: RoutingAffinity::start(
                input.codex,
                input.main,
                input.execution_session.clone(),
            ),
            ..Default::default()
        };
        for response in &input.responses {
            let mut headers = HeaderMap::new();
            if let Some(token) = response.as_deref() {
                headers.insert("x-codex-turn-state", HeaderValue::from_str(token).unwrap());
            }
            retain_turn_state(&call, &headers);
        }
        let req = Request::builder()
            .uri("https://chatgpt.com/backend-api/codex/responses")
            .header("session_id", "stale-session")
            .header("x-client-request-id", "stale-session")
            .header("x-codex-turn-state", "stale-token")
            .body(Bytes::from_static(b"{}"))
            .unwrap();
        let req = ChatGptCodexPolicy.patch_request_body(&call, req);
        let header = |name: &str| {
            req.headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };
        assert_eq!(header("session_id"), header("x-client-request-id"));
        case.check(
            gents_lean_vocab::families::contracts_routing_affinity::RoutingAffinityOutput {
                expected_session: header("session_id"),
                expected_token: header("x-codex-turn-state"),
            },
        );
    }
}

#[nuclei::test]
async fn routing_affinity_isolates_concurrent_executions_without_capture() {
    use gents_loop::provider_input::routing_affinity::RoutingAffinity;
    let first = RoutingAffinity::start(true, true, Some("same-session".into())).unwrap();
    let second = RoutingAffinity::start(true, true, Some("same-session".into())).unwrap();
    let run = |state: Arc<RoutingAffinity>, token: &'static str| async move {
        let call = ProviderCall {
            routing_affinity: Some(state.clone()),
            ..Default::default()
        };
        let mut headers = HeaderMap::new();
        headers.insert("x-codex-turn-state", HeaderValue::from_static(token));
        retain_turn_state(&call, &headers);
        nuclei::task::yield_now().await;
        retain_turn_state(&ProviderCall::default(), &headers);
        assert_eq!(state.token(), Some(token));
        use crate::auth::http::OAuthHttpPolicy;
        let other = Request::builder()
            .uri("https://api.x.ai/v1/responses")
            .header("x-custom", "unchanged")
            .body(Bytes::from_static(b"{}"))
            .unwrap();
        let original_headers = other.headers().clone();
        let other = crate::clients::xai_grok::XaiGrokOAuthPolicy::default()
            .patch_request_body(&call, other);
        assert_eq!(other.headers(), &original_headers);

        let mut later = HeaderMap::new();
        later.insert("x-codex-turn-state", HeaderValue::from_static("later"));
        retain_turn_state(&call, &later);
        assert_eq!(state.token(), Some(token));
    };
    nuclei::join!(run(first, "first"), run(second, "second"));
    let next = RoutingAffinity::start(true, true, Some("same-session".into())).unwrap();
    assert_eq!(next.token(), None);
}

use crate::test_support::StaticBearer;

#[nuclei::test]
async fn the_captured_row_is_the_body_codex_rewrote_not_the_one_its_client_serialized() {
    use crate::rendered_request::scope::{arm, test_scope, CaptureScopeKind};
    use crate::rendered_request::{
        AssemblyBuildPath, AssemblyTrace, RenderedCompletionRequest, RenderedRequestCaptureSink,
        RenderedRequestContext,
    };
    use gents_loop::test_support::counting_transport::CountingInner;
    use std::sync::Mutex;

    let terminal = CountingInner::default();
    let client = ChatGptCodexHttpClient::with_inner(
        Arc::new(StaticBearer::new("tok")),
        crate::rendered_request::RenderedRequestCapturingHttpClient::new(terminal.clone()),
    );

    let seen: Arc<Mutex<Vec<RenderedCompletionRequest>>> = Arc::new(Mutex::new(Vec::new()));
    let sink_seen = Arc::clone(&seen);
    let sink: RenderedRequestCaptureSink = Arc::new(move |rendered| {
        let seen = Arc::clone(&sink_seen);
        Box::pin(async move {
            seen.lock().expect("seen").push(rendered);
            Ok(())
        })
    });
    let scope = test_scope(
        RenderedRequestContext {
            request_doc_id: "doc-1".to_string(),
            request_commit_cid: "bafy-request-commit".to_string(),
            request_id: "req-1".to_string(),
            node_did: "did:key:agent".to_string(),
            requester_did: String::new(),
            agent_did: "behavior".to_string(),
            session_id: "session".to_string(),
            model_name: "configured-model".to_string(),
            provider_family: None,
        },
        sink,
    );

    let assembled = serde_json::json!({
        "model": "gpt-5-codex",
        "prompt_cache_key": "session",
        "input": [
            {"role": "system", "content": [{"type": "input_text", "text": "you are gents"}]},
            {"role": "user", "content": [{"type": "input_text", "text": "hi"}]},
        ],
        "tools": [{"type": "function", "name": "read", "strict": true}],
        "temperature": 0.7,
        "max_output_tokens": 4096,
    });

    async {
        let call = ProviderCall {
            capture: Some(scope),
            ..Default::default()
        };
        arm(
            call.capture.as_ref(),
            CaptureScopeKind::Inference,
            0,
            0,
            AssemblyTrace::from_effective_messages(AssemblyBuildPath::Budgeted, Vec::new()),
        )
        .expect("armed");
        let req = Request::builder()
            .method("POST")
            .uri("https://chatgpt.com/backend-api/codex/responses")
            .body(Bytes::from(
                serde_json::to_vec(&assembled).expect("assembled body"),
            ))
            .expect("request");
        let _ = Transport::send_streaming(&client, &call, req)
            .await
            .expect("send");
    }
    .await;

    let seen = seen.lock().expect("seen");
    assert_eq!(seen.len(), 1, "exactly one row for one completion body");
    let captured = &seen[0].request_json;
    assert_eq!(captured["prompt_cache_key"], "session");

    assert_eq!(
        captured["instructions"], "you are gents",
        "the row must show the hoisted instructions, not the assembled `input` system item"
    );
    assert!(
        captured["input"]
            .as_array()
            .expect("input array")
            .iter()
            .all(|item| item["role"] != "system"),
        "system items are stripped from `input` before the send: {captured}"
    );
    assert_eq!(captured["store"], false);
    assert_eq!(captured["stream"], true);
    assert_eq!(captured["tools"][0]["strict"], false);
    assert!(
        captured.get("temperature").is_none() && captured.get("max_output_tokens").is_none(),
        "params Codex deletes must be absent from the row: {captured}"
    );

    assert_eq!(
        terminal.bodies().first().expect("a forwarded body"),
        captured,
        "the persisted row and the bytes the network client received must be identical"
    );
    assert_eq!(terminal.send_count(), 1);
}

#[nuclei::test]
async fn codex_large_system_prompt_promotes_to_leading_developer_item() {
    use gents_loop::test_support::counting_transport::CountingInner;

    let terminal = CountingInner::default();
    let client =
        ChatGptCodexHttpClient::with_inner(Arc::new(StaticBearer::new("tok")), terminal.clone());
    let long_prompt = "You are Gents. ".repeat(16);
    assert!(long_prompt.len() > gents_loop::provider_patches::CODEX_INLINE_INSTRUCTION_LIMIT);

    let assembled = serde_json::json!({
        "model": "gpt-5-codex",
        "prompt_cache_key": "session",
        "input": [
            {"role": "system", "content": [{"type": "input_text", "text": long_prompt}]},
            {"role": "user", "content": [{"type": "input_text", "text": "hi"}]},
        ],
    });

    let req = Request::builder()
        .method("POST")
        .uri("https://chatgpt.com/backend-api/codex/responses")
        .body(Bytes::from(
            serde_json::to_vec(&assembled).expect("assembled body"),
        ))
        .expect("request");
    let _ = Transport::send_streaming(&client, &ProviderCall::default(), req)
        .await
        .expect("send");

    let bodies = terminal.bodies();
    let sent = bodies.first().expect("forwarded body");
    assert_eq!(
        sent["instructions"],
        gents_loop::provider_patches::CODEX_DEVELOPER_BASE_INSTRUCTIONS
    );
    let input = sent["input"].as_array().expect("input array");
    assert_eq!(input.len(), 2);
    assert_eq!(input[0]["role"], "developer");
    assert_eq!(input[0]["content"][0]["text"], long_prompt);
    assert_eq!(input[1]["role"], "user");
}

async fn send_through(status: u16) -> Arc<StaticBearer> {
    let bearer = Arc::new(StaticBearer::new("tok"));
    let client = ChatGptCodexHttpClient::with_inner(
        bearer.clone(),
        crate::test_support::doubles::StatusTransport { status },
    );
    let req = Request::builder()
        .method("POST")
        .uri("https://example.com/v1/models")
        .body(Bytes::from_static(b"{}"))
        .unwrap();
    let _ = Transport::send_streaming(&client, &Default::default(), req).await;
    bearer
}

#[nuclei::test]
async fn provider_401_invalidates_the_bearer() {
    let bearer = send_through(401).await;
    assert_eq!(
        bearer.invalidations(),
        1,
        "a 401 from the provider must invalidate the bearer so the next request refreshes"
    );
}

#[nuclei::test]
async fn injects_fresh_bearer_on_each_request() {
    let bearer = Arc::new(StaticBearer::new("tok-123"));
    let client = ChatGptCodexHttpClient::new(bearer.clone());

    let req = Request::builder()
        .method("POST")
        .uri("https://example.com/v1/responses")
        .header("authorization", "Bearer STALE")
        .body(Bytes::from_static(b"{}"))
        .unwrap();

    let prepared = client.prepare_for_test(req).await.unwrap();
    let auth = prepared
        .headers()
        .get("authorization")
        .unwrap()
        .to_str()
        .unwrap();

    assert_eq!(auth, "Bearer tok-123", "stale bearer was replaced");
    assert_eq!(bearer.bearer_calls(), 1, "refreshed once per request");
}

#[test]
fn chatgpt_codex_headers_advertise_codex_version_and_sse_accept() {
    let headers = build_chatgpt_codex_headers(Some("acct_123"), true, None).unwrap();

    assert_eq!(
        headers.get("version").and_then(|value| value.to_str().ok()),
        Some(chatgpt_codex_client_version(None).as_str())
    );
    assert_eq!(
        headers.get("accept").and_then(|value| value.to_str().ok()),
        Some("text/event-stream, application/json")
    );
    assert_eq!(
        headers
            .get("chatgpt-account-id")
            .and_then(|value| value.to_str().ok()),
        Some("acct_123")
    );
    assert_eq!(
        headers
            .get("x-openai-fedramp")
            .and_then(|value| value.to_str().ok()),
        Some("true")
    );
    assert_eq!(
        headers
            .get("originator")
            .and_then(|value| value.to_str().ok()),
        Some("codex_cli_rs")
    );
}

#[test]
fn default_client_version_supports_gpt_6_2_catalog() {
    let parse = |version: &str| -> Vec<u32> {
        version
            .split('.')
            .map(|part| part.parse().unwrap())
            .collect()
    };
    assert_eq!(CHATGPT_CODEX_CLIENT_VERSION, "0.172.0");
    // Codex rust-v0.172.0, fc3036dba44468096953f0e832f3fecd3adc0228:
    // models-manager/models.json gates gpt-6.2-astra and gpt-6.2-sol at 0.166.0.
    assert!(parse(CHATGPT_CODEX_CLIENT_VERSION) >= parse("0.166.0"));
}

#[test]
fn configured_client_version_replaces_the_built_in_default() {
    let headers = build_chatgpt_codex_headers(None, false, Some("9.9.9")).unwrap();

    assert_eq!(
        headers.get("version").and_then(|value| value.to_str().ok()),
        Some("9.9.9")
    );
    assert_eq!(
        chatgpt_codex_client_version(None),
        CHATGPT_CODEX_CLIENT_VERSION
    );
}

#[test]
fn login_tokens_project_claims_without_codex_auth_types() {
    use base64::Engine as _;

    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(&json!({
            "exp": 1_900_000_000i64,
            "https://api.openai.com/auth": {
                "chatgpt_account_id": "acct-local",
                "chatgpt_account_is_fedramp": true,
                "chatgpt_plan_type": "pro"
            }
        }))
        .expect("payload"),
    );
    let id_token = format!("e30.{payload}.signature");
    let credential = OAuthCredential::from_login_tokens(
        "did:key:zAgent",
        CHATGPT_CODEX_PROVIDER,
        &id_token,
        "access".to_string(),
        "refresh".to_string(),
        Utc::now(),
    );
    assert_eq!(credential.account_id.as_deref(), Some("acct-local"));
    assert_eq!(credential.chatgpt_plan_type.as_deref(), Some("pro"));
    assert!(credential.is_fedramp);
    assert_eq!(credential.id_token.as_deref(), Some(id_token.as_str()));
}

fn chatgpt_login(id_claims: Value, access_token: String) -> OAuthCredential {
    OAuthCredential::from_login_tokens(
        "did:key:zAgent",
        CHATGPT_CODEX_PROVIDER,
        &crate::auth::credential::test_support::unsigned_jwt(id_claims),
        access_token,
        "refresh".to_string(),
        Utc::now(),
    )
}

fn access_token(auth: Value) -> String {
    crate::auth::credential::test_support::unsigned_jwt(
        json!({ "https://api.openai.com/auth": auth }),
    )
}

#[test]
fn login_tokens_store_the_member_account_key() {
    let id_claims = json!({ "https://api.openai.com/auth": { "chatgpt_account_id": "acct-ws" } });
    for member in ["member-a", "member-b"] {
        let credential = chatgpt_login(
            id_claims.clone(),
            access_token(json!({
                "chatgpt_account_id": "acct-ws",
                "chatgpt_account_user_id": member
            })),
        );
        assert_eq!(credential.account_id.as_deref(), Some("acct-ws"));
        assert_eq!(credential.provider_account_key.as_deref(), Some(member));
    }
}

#[test]
fn login_tokens_fall_back_to_workspace_and_user() {
    let no_member = || access_token(json!({ "chatgpt_account_id": "acct-ws" }));
    let with_user_id = json!({ "https://api.openai.com/auth": {
        "chatgpt_account_id": "acct-ws",
        "chatgpt_user_id": "user-a"
    } });
    let with_sub = json!({
        "sub": "user-a",
        "https://api.openai.com/auth": { "chatgpt_account_id": "acct-ws" }
    });
    let other_workspace = access_token(json!({
        "chatgpt_account_id": "acct-other",
        "chatgpt_account_user_id": "member-b"
    }));
    for (id_claims, access) in [
        (with_user_id, no_member()),
        (with_sub.clone(), no_member()),
        (with_sub, other_workspace),
    ] {
        let credential = chatgpt_login(id_claims, access);
        assert_eq!(
            credential.provider_account_key.as_deref(),
            Some("acct-ws:user-a")
        );
    }
}

#[test]
fn login_tokens_without_readable_claims_have_no_key() {
    let no_user = json!({ "https://api.openai.com/auth": { "chatgpt_account_id": "acct-ws" } });
    let no_workspace = json!({ "sub": "user-a" });
    let member = access_token(json!({
        "chatgpt_account_id": "acct-ws",
        "chatgpt_account_user_id": "member-a"
    }));
    for (id_claims, access) in [(no_user, "not-a-jwt".to_string()), (no_workspace, member)] {
        assert_eq!(chatgpt_login(id_claims, access).provider_account_key, None);
    }
}
