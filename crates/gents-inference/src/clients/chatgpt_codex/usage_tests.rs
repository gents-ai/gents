use super::*;

const CODEX_USAGE_HEADERS: &[(&str, &str)] = &[
    ("x-codex-primary-used-percent", "12"),
    ("x-codex-primary-window-minutes", "300"),
];

async fn seed_codex_account(
    node: &Arc<EmbeddedNode>,
    node_did: &str,
    key: Option<&str>,
) -> crate::auth::credential::OAuthCredential {
    crate::auth::credential::test_support::seed_credential(
        &crate::auth::credential::runtime_credential_access(node, node_did).unwrap(),
        node_did,
        CHATGPT_CODEX_PROVIDER,
        Utc::now() + chrono::Duration::hours(1),
    )
    .await;
    let mut row = crate::auth::credential::resolve_oauth_credential(
        &crate::auth::credential::runtime_credential_access(node, node_did).unwrap(),
        node_did,
        CHATGPT_CODEX_PROVIDER,
        crate::auth::credential::AccountPick::Reference(None),
    )
    .await
    .unwrap()
    .expect("seeded row");
    if let Some(key) = key {
        row.provider_account_key = Some(key.to_string());
        crate::auth::credential::upsert_oauth_credential(node, &row)
            .await
            .unwrap();
    }
    row
}

#[nuclei::test]
async fn usage_wiring_codex_client_records_under_its_account_key() {
    use gents_loop::provider::ProviderClient;
    use gents_loop::provider::ProviderModel;
    let db = gents_documents::test_support::SignedHome::start(
        "codex-usage",
        gents_store::node_extension::Extensions::none(),
    )
    .await;
    let _binding = crate::test_support::default_agent(&db).await;
    let did = db.node_identity.did();
    let cache: std::sync::Arc<crate::usage_observation::UsageCache> = std::sync::Arc::default();
    let node = db.node.clone();
    let row = seed_codex_account(&node, did, Some("acct-key-a")).await;
    let url =
        crate::clients::provider_http::tests::one_shot_server("200 OK", CODEX_USAGE_HEADERS, "")
            .await;
    let client = build_responses_client(
        cache.clone(),
        node.clone(),
        CodexClientParams {
            node_did: did,
            account_ref: None,
            endpoint: &url,
            service_tier: None,
            client_version: None,
            oauth_broker: None,
        },
    )
    .await
    .expect("client");
    let model = client.completion_model("gpt-5-codex");

    if let Ok(mut stream) = model
        .stream(
            &gents_loop::provider::completion::CompletionRequest::prompt("hi"),
            &Default::default(),
        )
        .await
    {
        let _ = futures::StreamExt::next(&mut stream).await;
    }

    let stored = crate::clients::provider_http::tests::stored_usage_when_recorded(
        &cache,
        &node,
        &crate::usage_observation::UsageAccount::for_credential(&row),
    )
    .await;
    assert_eq!(stored.report.windows[0].used_pct, 12.0);
}

#[nuclei::test]
async fn usage_wiring_codex_key_backfill_lands_under_the_key() {
    use gents_loop::provider::ProviderClient;
    use gents_loop::provider::ProviderModel;
    let db = gents_documents::test_support::SignedHome::start(
        "codex-usage",
        gents_store::node_extension::Extensions::none(),
    )
    .await;
    let _binding = crate::test_support::default_agent(&db).await;
    let did = db.node_identity.did();
    let cache: std::sync::Arc<crate::usage_observation::UsageCache> = std::sync::Arc::default();
    let node = db.node.clone();
    let mut row = seed_codex_account(&node, did, None).await;
    let url =
        crate::clients::provider_http::tests::server_for(2, "200 OK", CODEX_USAGE_HEADERS, "")
            .await;
    let client = build_responses_client(
        cache.clone(),
        node.clone(),
        CodexClientParams {
            node_did: did,
            account_ref: None,
            endpoint: &url,
            service_tier: None,
            client_version: None,
            oauth_broker: None,
        },
    )
    .await
    .expect("client");
    let model = client.completion_model("gpt-5-codex");

    if let Ok(mut stream) = model
        .stream(
            &gents_loop::provider::completion::CompletionRequest::prompt("hi"),
            &Default::default(),
        )
        .await
    {
        let _ = futures::StreamExt::next(&mut stream).await;
    }
    row.provider_account_key = Some("acct-key-a".into());
    crate::auth::credential::upsert_oauth_credential(&node, &row)
        .await
        .unwrap();
    if let Ok(mut stream) = model
        .stream(
            &gents_loop::provider::completion::CompletionRequest::prompt("hi"),
            &Default::default(),
        )
        .await
    {
        let _ = futures::StreamExt::next(&mut stream).await;
    }
    let backend: gents_documents::InferenceBackend = serde_json::from_value(serde_json::json!({
        "node_did": did,
        "backend_id": "backend-usage-a",
        "name": "backend-usage-a",
        "provider_kind": "ChatGptCodex",
        "endpoint": url,
        "auth": { "kind": "node_oauth" },
    }))
    .unwrap();
    let access = crate::auth::credential::runtime_credential_access(&node, did).unwrap();
    let stored = crate::clients::provider_http::tests::when_usage_recorded(
        &cache,
        "both observations recorded, read for the backend",
        async || {
            if *cache.subscribe_records().borrow() < 2 {
                return None;
            }
            Some(
                crate::usage_observation::usage_for_backend(&cache, &access, did, &backend)
                    .await
                    .unwrap()
                    .expect("usage for the backend"),
            )
        },
    )
    .await;
    assert_eq!(stored.report.windows[0].used_pct, 12.0);
}
