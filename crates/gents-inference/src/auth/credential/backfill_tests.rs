use defra_node::Node as EmbeddedNode;
use serde_json::{json, Value};
use std::sync::Arc;

use super::test_support::lookup_oauth_credential_by_id;
use super::test_support::{one_shot_token_server, unsigned_jwt};
use super::*;
use crate::clients::chatgpt_codex::CHATGPT_CODEX_PROVIDER;
use crate::clients::xai_grok::XAI_OAUTH_PROVIDER;
use gents_store::config_client::ConfigAccess;

fn token_response(access_claims: Value) -> &'static str {
    let body = json!({
        "access_token": unsigned_jwt(access_claims),
        "refresh_token": "refresh-rotated",
        "expires_in": 900
    });
    Box::leak(body.to_string().into_boxed_str())
}

async fn remove_grok(access: &ConfigAccess, did: &str) {
    let credential_id = oauth_credential_id(did, XAI_OAUTH_PROVIDER);
    access
        .transact_write("test.remove", |txn| {
            let credential_id = credential_id.clone();
            Box::pin(async move { remove_account_in_txn(txn, did, &credential_id).await })
        })
        .await
        .unwrap();
}

async fn seed_expired_grok(access: &ConfigAccess, did: &str, key: Option<&str>) {
    let credential_id = oauth_credential_id(did, XAI_OAUTH_PROVIDER);
    if lookup_oauth_credential_by_id_on(access, did, &credential_id)
        .await
        .unwrap()
        .is_some()
    {
        remove_grok(access, did).await;
    }
    let credential = OAuthCredential {
        doc_id: None,
        credential_id,
        node_did: did.to_string(),
        provider: XAI_OAUTH_PROVIDER.to_string(),
        access_token: "access-TEST".into(),
        refresh_token: "refresh-TEST".into(),
        id_token: None,
        account_id: None,
        chatgpt_plan_type: None,
        is_fedramp: false,
        access_token_expires_at: Utc::now() - Duration::minutes(1),
        last_refresh: None,
        enabled: true,
        account_ref: None,
        connected_at: None,
        provider_account_key: key.map(str::to_owned),
        label: None,
    };
    upsert_oauth_credential_on(access, &credential)
        .await
        .unwrap();
}

async fn refresh_once(
    node: &Arc<EmbeddedNode>,
    did: &str,
    provider: &str,
    kind: OAuthRefreshKind,
    body: &'static str,
) -> OAuthCredential {
    let product = match kind {
        OAuthRefreshKind::ChatGpt => CHATGPT_OAUTH_PRODUCT,
        _ => XAI_OAUTH_PRODUCT,
    };
    let credential_id = oauth_credential_id(did, provider);
    let (url, handle) = one_shot_token_server(200, body).await;
    let bearer = DbCredentialBearer::new(
        node.clone(),
        did,
        provider,
        credential_id.clone(),
        true,
        kind,
        product,
    )
    .with_token_url(url);
    let refreshed = bearer.current_bearer().await;
    handle.join().await.expect("server");
    refreshed.expect("refresh");
    lookup_oauth_credential_by_id(node, &credential_id)
        .await
        .unwrap()
        .expect("stored row")
}

async fn refresh_racing<F>(node: &Arc<EmbeddedNode>, did: &str, change: F) -> DbCredentialBearer
where
    F: std::future::Future<Output = ()>,
{
    let body = token_response(json!({ "principal_type": "user", "principal_id": "principal-1" }));
    let (received_tx, received) = nuclei::sync::oneshot::channel();
    let (release, release_rx) = nuclei::sync::oneshot::channel();
    let (url, handle) =
        super::test_support::gated_token_server(200, body, Some((received_tx, release_rx))).await;
    let bearer = DbCredentialBearer::new(
        node.clone(),
        did,
        XAI_OAUTH_PROVIDER,
        oauth_credential_id(did, XAI_OAUTH_PROVIDER),
        true,
        OAuthRefreshKind::Xai,
        XAI_OAUTH_PRODUCT,
    )
    .with_token_url(url);
    let (refreshed, ()) = nuclei::join!(bearer.current_bearer(), async {
        received.await.expect("the owner asked for a refresh");
        change.await;
        release.send(()).expect("server waits");
    });
    handle.join().await.expect("server");
    refreshed.expect("the owner still serves its refreshed token");
    bearer
}

async fn seed_upgraded_row(
    access: &ConfigAccess,
    did: &str,
    provider: &str,
    account_id: Option<&str>,
) {
    let mut input = json!({
        "credential_id": oauth_credential_id(did, provider),
        "node_did": did,
        "provider": provider,
        "access_token": "placeholder-access",
        "refresh_token": "placeholder-refresh",
        "is_fedramp": false,
        "access_token_expires_at": "2020-01-01T00:00:00Z",
        "last_refresh": "2019-12-31T00:00:00Z",
        "enabled": true,
    });
    if let Some(account_id) = account_id {
        input["account_id"] = json!(account_id);
    }
    access.transact_write("test.seed_upgraded_row", |txn| {
        let mut input = input.clone();
        Box::pin(async move {
            input["_nodeID"] = gents_documents::registered_node_doc_in_txn(txn, did).await?.into();
            let response = txn.execute_client_signed_create(
                "mutation($input: OAuthCredentialMutationInputArg!) { create_OAuthCredential(input: $input) { _docID } }",
                &json!({"input": input}),
                gents_protocol::schemas::OAUTH_CREDENTIAL,
            ).await?;
            let doc = gents_protocol::graphql::extract_mutation_doc_id(&response, "OAuthCredential")?;
            gents_documents::publish_secret_configuration_in_txn(txn, "OAuthCredential", &doc, did).await?;
            Ok::<(), anyhow::Error>(())
        })
    }).await.unwrap();
}

#[nuclei::test]
async fn credential_refresh_backfill_and_race_scenarios() {
    let signed_home = gents_documents::test_support::SignedHome::start(
        "credential-refresh",
        gents_store::node_extension::Extensions::none(),
    )
    .await;
    let _binding = crate::test_support::default_agent(&signed_home).await;
    let (db, _user, user_access) = signed_home.into_parts();
    let node = db.node.clone();
    let did = db.node_identity.did();
    let access = super::rows::runtime_credential_access(&node, did).unwrap();
    let credential_id = oauth_credential_id(did, XAI_OAUTH_PROVIDER);

    // Refresh fills an empty key, preserves a present key, and leaves key empty without the claim.
    for (initial, claims, expected) in [
        (
            None,
            json!({ "principal_type": "user", "principal_id": "principal-1" }),
            Some("user:principal-1"),
        ),
        (
            Some("user:principal-old"),
            json!({ "principal_type": "user", "principal_id": "principal-1" }),
            Some("user:principal-old"),
        ),
        (None, json!({ "sub": "user-a" }), None),
    ] {
        seed_expired_grok(&user_access, did, initial).await;
        let stored = refresh_once(
            &node,
            did,
            XAI_OAUTH_PROVIDER,
            OAuthRefreshKind::Xai,
            token_response(claims),
        )
        .await;
        assert_eq!(stored.refresh_token, "refresh-rotated");
        assert_eq!(stored.provider_account_key.as_deref(), expected);
    }

    // Refresh racing a remove does not revive the row.
    seed_expired_grok(&user_access, did, None).await;
    refresh_racing(&node, did, remove_grok(&user_access, did)).await;
    assert_eq!(
        lookup_oauth_credential_by_id(&node, &credential_id)
            .await
            .unwrap(),
        None
    );

    // Refresh racing a disable keeps it disabled.
    seed_expired_grok(&user_access, did, None).await;
    refresh_racing(&node, did, async {
        set_account_enabled(&user_access, did, &credential_id, false)
            .await
            .unwrap();
    })
    .await;
    let stored = lookup_oauth_credential_by_id(&node, &credential_id)
        .await
        .unwrap()
        .expect("stored row");
    assert!(!stored.enabled);
    assert_eq!(stored.refresh_token, "refresh-rotated");
    assert_eq!(
        stored.provider_account_key.as_deref(),
        Some("user:principal-1")
    );
    remove_grok(&user_access, did).await;

    // Refresh racing a sign-in keeps the sign-in.
    seed_expired_grok(&user_access, did, None).await;
    let sign_in = crate::auth::xai_login::credential_from_login_tokens(
        did,
        XAI_OAUTH_PROVIDER,
        &crate::auth::xai_login::XaiLoginTokens {
            access_token: unsigned_jwt(
                json!({ "principal_type": "user", "principal_id": "principal-1" }),
            ),
            refresh_token: "refresh-signed-in".into(),
            id_token: None,
            expires_in: Some(900),
        },
        Utc::now(),
    );
    let bearer = refresh_racing(&node, did, async {
        let signed = store_sign_in(&user_access, sign_in.clone(), None)
            .await
            .unwrap();
        assert_eq!(signed.result, SignInResult::Refreshed);
    })
    .await;
    let stored = lookup_oauth_credential_by_id(&node, &credential_id)
        .await
        .unwrap()
        .expect("stored row");
    assert_eq!(stored.refresh_token, "refresh-signed-in");
    assert_eq!(stored.access_token, sign_in.access_token);
    assert_eq!(
        stored.provider_account_key.as_deref(),
        Some("user:principal-1")
    );
    let body = token_response(json!({ "principal_type": "user", "principal_id": "principal-1" }));
    let (url, handle) = one_shot_token_server(200, body).await;
    let bearer = bearer.with_token_url(url);
    bearer.invalidate().await;
    let refreshed = bearer.current_bearer().await;
    let request = handle.join().await.expect("server");
    refreshed.expect("second refresh");
    assert!(request.contains("refresh-signed-in"), "{request}");

    // Refresh racing a replaced sign-in keeps the new row.
    seed_expired_grok(&user_access, did, None).await;
    let sign_in = crate::auth::xai_login::credential_from_login_tokens(
        did,
        XAI_OAUTH_PROVIDER,
        &crate::auth::xai_login::XaiLoginTokens {
            access_token: unsigned_jwt(
                json!({ "principal_type": "user", "principal_id": "principal-2" }),
            ),
            refresh_token: "refresh-replaced".into(),
            id_token: None,
            expires_in: Some(900),
        },
        Utc::now(),
    );
    refresh_racing(&node, did, async {
        remove_grok(&user_access, did).await;
        let signed = store_sign_in(&user_access, sign_in.clone(), None)
            .await
            .unwrap();
        assert_eq!(signed.result, SignInResult::Added);
        assert_eq!(signed.credential.credential_id, credential_id);
    })
    .await;
    let stored = lookup_oauth_credential_by_id(&node, &credential_id)
        .await
        .unwrap()
        .expect("stored row");
    assert_eq!(stored.refresh_token, "refresh-replaced");
    assert_eq!(stored.access_token, sign_in.access_token);
    assert_eq!(
        stored.provider_account_key.as_deref(),
        Some("user:principal-2")
    );

    // Refresh adopts a replaced document.
    seed_expired_grok(&user_access, did, None).await;
    let mut removed = lookup_oauth_credential_by_id(&node, &credential_id)
        .await
        .unwrap()
        .expect("stored row");
    removed.doc_id = Some("doc-removed".into());
    removed.refresh_token = "refresh-removed".into();
    removed.access_token_expires_at = Utc::now() - Duration::seconds(30);
    let body = token_response(json!({ "principal_type": "user", "principal_id": "principal-1" }));
    let (url, handle) = one_shot_token_server(200, body).await;
    let bearer = DbCredentialBearer::new(
        node.clone(),
        did,
        XAI_OAUTH_PROVIDER,
        credential_id.clone(),
        true,
        OAuthRefreshKind::Xai,
        XAI_OAUTH_PRODUCT,
    )
    .with_cache_seed(removed)
    .with_token_url(url);
    let refreshed = bearer.current_bearer().await;
    let request = handle.join().await.expect("server");
    refreshed.expect("refresh");
    assert!(request.contains("refresh-TEST"), "{request}");

    // Upgraded rows keep their identity and fill the key on first refresh.
    remove_grok(&user_access, did).await;
    seed_upgraded_row(&user_access, did, CHATGPT_CODEX_PROVIDER, Some("acct-ws")).await;
    seed_upgraded_row(&user_access, did, XAI_OAUTH_PROVIDER, None).await;
    let cases = [
        (
            CHATGPT_CODEX_PROVIDER,
            OAuthRefreshKind::ChatGpt,
            CHATGPT_OAUTH_PRODUCT,
            token_response(json!({ "https://api.openai.com/auth": {
                "chatgpt_account_id": "acct-ws",
                "chatgpt_account_user_id": "member-a"
            } })),
            "member-a",
        ),
        (
            XAI_OAUTH_PROVIDER,
            OAuthRefreshKind::Xai,
            XAI_OAUTH_PRODUCT,
            token_response(json!({ "principal_type": "user", "principal_id": "principal-1" })),
            "user:principal-1",
        ),
    ];
    for (provider, kind, product, body, key) in cases {
        let resolve = |pick| resolve_oauth_credential(&access, did, provider, pick);
        let before = resolve(AccountPick::Reference(None))
            .await
            .unwrap()
            .expect("an upgraded row resolves");
        assert_eq!(before.provider_account_key, None);
        let default = resolve(AccountPick::ProviderDefault).await.unwrap();
        assert_eq!(default.as_ref(), Some(&before));
        let (_, bootstrapped) = crate::auth::http::bootstrap_oauth_client(
            node.clone(),
            did,
            provider,
            kind,
            product,
            AccountPick::ProviderDefault,
        )
        .await
        .expect("an upgraded row builds a client");
        assert_eq!(bootstrapped.credential_id, before.credential_id);
        let credential_id = oauth_credential_id(did, provider);
        let stored = lookup_oauth_credential_by_id(&node, &credential_id)
            .await
            .unwrap()
            .expect("stored row");
        assert_eq!(stored, before, "{provider}");
        assert_eq!(stored.credential_id, credential_id);
        assert_eq!(stored.access_token, "placeholder-access");
        assert_eq!(stored.refresh_token, "placeholder-refresh");
        assert!(stored.enabled);

        let after = refresh_once(&node, did, provider, kind, body).await;
        assert_eq!(
            after.provider_account_key.as_deref(),
            Some(key),
            "{provider}"
        );
        assert_eq!(after.credential_id, before.credential_id);
        assert_eq!(after.doc_id, before.doc_id);
        assert!(after.enabled);
        assert_eq!(after.account_ref, None);
        assert_eq!(after.connected_at, None);
        assert_eq!(after.account_id, before.account_id);
        let resolved = resolve(AccountPick::ProviderDefault).await.unwrap();
        assert_eq!(resolved.as_ref(), Some(&after));
    }
}

#[nuclei::test]
async fn secret_creation_follows_the_lean_publication_model() {
    let signed_home = gents_documents::test_support::SignedHome::start(
        "secret-publication",
        gents_store::node_extension::Extensions::none(),
    )
    .await;
    let _binding = crate::test_support::default_agent(&signed_home).await;
    let (db, _user, user_access) = signed_home.into_parts();
    let node = db.node.clone();
    let did = db.node_identity.did().to_owned();
    let access = super::rows::runtime_credential_access(&node, &did).unwrap();
    for case in gents_lean_vocab::families::identity_secret_publication_creation::cases() {
        let parent = if case.input.node_registered {
            did.clone()
        } else {
            "did:key:z6MkunregisteredSecretParentNode".to_owned()
        };
        let credential: OAuthCredential = serde_json::from_value(json!({
            "credential_id": format!("secret-publication:{}", case.input.name),
            "node_did": parent,
            "provider": XAI_OAUTH_PROVIDER,
            "access_token": "placeholder-access",
            "refresh_token": "placeholder-refresh",
            "is_fedramp": false,
            "access_token_expires_at": "2020-01-01T00:00:00Z",
            "enabled": true,
        }))
        .unwrap();
        let written = user_access
            .transact_write("test.secret_publication", |txn| {
                let credential = credential.clone();
                Box::pin(
                    async move { super::rows::create_credential_in_txn(txn, &credential).await },
                )
            })
            .await;
        let stored = super::rows::lookup_oauth_credential_by_id_on(
            &access,
            &credential.node_did,
            &credential.credential_id,
        )
        .await
        .unwrap();
        assert_eq!(written.is_ok(), stored.is_some(), "{:?}", case.input);
        case.check(
            gents_lean_vocab::families::identity_secret_publication_creation::Creation {
                created: stored.is_some(),
            },
        );
    }
    node.shutdown().await.expect("shut down test node");
}
