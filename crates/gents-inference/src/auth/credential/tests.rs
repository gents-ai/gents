use serde_json::json;
use std::sync::Arc;

use super::document::oauth_credential_from_value;
use super::test_support::lookup_oauth_credential_by_id;
use super::*;

fn sample_credential() -> OAuthCredential {
    OAuthCredential {
        doc_id: Some("doc-1".to_string()),
        credential_id: oauth_credential_id("did:key:zAgent", "chatgpt-codex"),
        node_did: "did:key:zAgent".to_string(),
        provider: "chatgpt-codex".to_string(),
        access_token: "access-tok".to_string(),
        refresh_token: "refresh-tok".to_string(),
        id_token: Some("id-tok".to_string()),
        account_id: Some("acct-1".to_string()),
        chatgpt_plan_type: Some("pro".to_string()),
        is_fedramp: false,
        access_token_expires_at: DateTime::<Utc>::from_timestamp(1_900_000_000, 0).unwrap(),
        last_refresh: Some(DateTime::<Utc>::from_timestamp(1_800_000_000, 0).unwrap()),
        enabled: true,
        account_ref: None,
        connected_at: None,
        provider_account_key: None,
        label: None,
        dpop_key: None,
        dpop_nonce: None,
    }
}

#[test]
fn debug_redacts_every_token() {
    let mut credential = sample_credential();
    credential.provider_account_key = Some("pak-sentinel".to_string());
    let refreshed = RefreshedTokens {
        access_token: credential.access_token.clone(),
        refresh_token: credential.refresh_token.clone(),
        id_token: credential.id_token.clone(),
        account_id: credential.account_id.clone(),
        is_fedramp: false,
        plan_type: None,
        access_token_expires_at: credential.access_token_expires_at,
        dpop_nonce: None,
    };
    let debug = format!("{credential:?} {credential:#?} {refreshed:?} {refreshed:#?}");
    for token in ["access-tok", "refresh-tok", "id-tok", "pak-sentinel"] {
        assert!(!debug.contains(token), "{token} leaked: {debug}");
    }
    assert!(debug.contains("acct-1"), "{debug}");
    for field in [
        "account_ref",
        "connected_at",
        "provider_account_key",
        "label",
    ] {
        assert!(debug.contains(field), "{field} missing: {debug}");
    }
}

#[test]
fn account_label_is_display_only_and_prefers_email() {
    use base64::Engine;
    let mut credential = sample_credential();
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(r#"{"email":"person@example.test","sub":"provider-user"}"#);
    credential.id_token = Some(format!("header.{payload}.signature"));
    assert_eq!(
        account_display_label(&credential).as_deref(),
        Some("person@example.test")
    );
    assert_eq!(credential.account_id.as_deref(), Some("acct-1"));
    credential.id_token = None;
    assert_eq!(
        account_display_label(&credential).as_deref(),
        Some("acct-1")
    );
    credential.account_id = None;
    assert_eq!(account_display_label(&credential), None);
}

/// A refresh copies the email its tokens show, and one whose tokens show
/// none leaves the stored email as it was (Lean `AccountListing.write`).
#[test]
fn a_refresh_writes_the_email_its_tokens_show() {
    use base64::Engine;
    let mut credential = sample_credential();
    let mutation = refresh_update_mutation(&credential, "refresh-old", false);
    assert!(!mutation.contains("account_email"), "{mutation}");
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(r#"{"email":"person@example.test"}"#);
    credential.id_token = Some(format!("header.{payload}.signature"));
    let mutation = refresh_update_mutation(&credential, "refresh-old", false);
    assert!(
        mutation.contains(r#"account_email: "person@example.test""#),
        "{mutation}"
    );
}

#[nuclei::test]
async fn a_shared_bearer_neither_retains_its_node_nor_crosses_nodes() {
    use super::test_support::test_node;
    let provider = crate::clients::xai_grok::XAI_OAUTH_PROVIDER;
    let did = "did:test:shared-bearer";
    let bearer_on = |node: Arc<defra_node::Node>| {
        DbCredentialBearer::new(
            node,
            did,
            provider,
            oauth_credential_id(did, provider),
            true,
            OAuthRefreshKind::Xai,
            XAI_OAUTH_PRODUCT,
        )
    };

    let node = test_node().await;
    let weak = Arc::downgrade(&node);
    let first = shared_bearer(&node, "cred-shared-bearer", || bearer_on(node.clone()));
    let again = shared_bearer(&node, "cred-shared-bearer", || -> DbCredentialBearer {
        panic!("a live bearer for this node is reused")
    });
    assert!(Arc::ptr_eq(&first, &again), "one live bearer per node");

    let other = test_node().await;
    let rebound = shared_bearer(&other, "cred-shared-bearer", || bearer_on(other.clone()));
    assert!(
        !Arc::ptr_eq(&first, &rebound),
        "a credential id on another node must not reuse the first node's bearer"
    );

    drop((first, again, rebound));
    assert_eq!(
        Arc::strong_count(&node),
        1,
        "the registry must not retain a released bearer's node"
    );
    drop(node);
    assert!(
        weak.upgrade().is_none(),
        "the node is released once its holders drop"
    );
}

#[test]
fn apply_refreshed_tokens_preserves_omitted_optionals_and_ors_fedramp() {
    let mut credential = sample_credential();
    credential.is_fedramp = true;
    let prior_id = credential.id_token.clone();

    apply_refreshed_tokens(
        &mut credential,
        RefreshedTokens {
            access_token: "new-access".to_string(),
            refresh_token: "new-refresh".to_string(),
            id_token: None,
            account_id: None,
            is_fedramp: false,
            plan_type: None,
            access_token_expires_at: DateTime::<Utc>::from_timestamp(2_000_000_000, 0).unwrap(),
            dpop_nonce: None,
        },
    );

    assert_eq!(credential.access_token, "new-access");
    assert_eq!(credential.refresh_token, "new-refresh");
    assert_eq!(credential.id_token, prior_id, "omitted id_token preserved");
    assert_eq!(
        credential.account_id.as_deref(),
        Some("acct-1"),
        "omitted account_id preserved"
    );
    assert_eq!(
        credential.chatgpt_plan_type.as_deref(),
        Some("pro"),
        "omitted plan preserved"
    );
    assert!(credential.is_fedramp, "is_fedramp stays true via OR");
    assert_eq!(
        credential.access_token_expires_at.timestamp(),
        2_000_000_000
    );
    assert!(credential.last_refresh.is_some());
}

#[test]
fn oauth_credential_from_value_applies_defaults_and_cleans_blanks() {
    let row = json!({
        "_docID": "doc-9",
        "credential_id": "chatgpt-codex:did:key:zA",
        "node_did": "did:key:zA",
        "provider": "chatgpt-codex",
        "access_token": "acc",
        "refresh_token": "ref",
        "id_token": null,
        "account_id": "",
        "chatgpt_plan_type": null,
        "access_token_expires_at": "2030-01-01T00:00:00Z",
        "last_refresh": null,
    });

    let credential = oauth_credential_from_value(row).expect("row parses");

    assert_eq!(credential.doc_id.as_deref(), Some("doc-9"));
    assert_eq!(credential.access_token, "acc");
    assert_eq!(credential.id_token, None, "explicit null -> None");
    assert_eq!(credential.account_id, None, "blank string cleaned to None");
    assert!(!credential.is_fedramp, "missing is_fedramp defaults false");
    assert!(credential.enabled, "missing enabled defaults true");
    assert_eq!(credential.last_refresh, None);
    assert_eq!(
        credential.access_token_expires_at,
        DateTime::parse_from_rfc3339("2030-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    );
}

#[test]
fn oauth_credential_from_value_rejects_a_blank_refresh_token() {
    let row = json!({
        "_docID": "doc-9",
        "credential_id": "gents-cloud:did:key:zA",
        "node_did": "did:key:zA",
        "provider": "gents-cloud",
        "access_token": "workspace-token",
        "refresh_token": "  ",
        "access_token_expires_at": "2030-01-01T00:00:00Z",
    });
    let error = oauth_credential_from_value(row).expect_err("blank refresh token");
    assert!(
        error.to_string().contains("missing refresh_token"),
        "{error}"
    );
    let rows = oauth_credentials_from_response(&json!({
        "data": {
            "OAuthCredential": [{
                "_docID": "doc-9",
                "credential_id": "gents-cloud:did:key:zA",
                "node_did": "did:key:zA",
                "provider": "gents-cloud",
                "access_token": "workspace-token",
                "refresh_token": "",
                "access_token_expires_at": "2030-01-01T00:00:00Z",
            }]
        }
    }));
    let listed = rows.into_iter().collect::<Result<Vec<_>, _>>();
    assert!(listed
        .expect_err("one blank row fails the list")
        .to_string()
        .contains("missing refresh_token"));
}

#[nuclei::test]
async fn account_fields_are_kept_when_a_row_is_stored_again() {
    let db = gents_documents::test_support::SignedHome::start(
        "credential-fields",
        gents_store::node_extension::Extensions::none(),
    )
    .await;
    let _binding = crate::test_support::default_agent(&db).await;
    let node = db.node.clone();
    let access = super::rows::runtime_credential_access(&node, db.node_identity.did()).unwrap();
    let connected_at = DateTime::<Utc>::from_timestamp(1_700_000_000, 0).unwrap();
    let mut credential = sample_credential();
    credential.doc_id = None;
    credential.node_did = db.node_identity.did().to_owned();
    credential.credential_id = oauth_credential_id(&credential.node_did, &credential.provider);
    credential.account_ref = Some("acct-b".to_string());
    credential.connected_at = Some(connected_at);
    upsert_oauth_credential_on(&access, &credential)
        .await
        .unwrap();

    let stored = lookup_oauth_credential_by_id(&node, &credential.credential_id)
        .await
        .unwrap()
        .expect("stored row");
    assert_eq!(stored.account_ref.as_deref(), Some("acct-b"));
    assert_eq!(stored.connected_at, Some(connected_at));

    credential.account_ref = None;
    credential.connected_at = None;
    credential.access_token = "access-rotated".to_string();
    upsert_oauth_credential_on(&access, &credential)
        .await
        .unwrap();

    let stored = lookup_oauth_credential_by_id(&node, &credential.credential_id)
        .await
        .unwrap()
        .expect("stored row");
    assert_eq!(stored.access_token, "access-rotated");
    assert_eq!(stored.account_ref.as_deref(), Some("acct-b"));
    assert_eq!(stored.connected_at, Some(connected_at));
}

#[test]
fn not_entitled_copy_is_product_specific() {
    let msg = classify_oauth_auth_error(
        &CHATGPT_OAUTH_PRODUCT,
        "did:key:zAgent",
        "chatgpt-codex",
        &OAuthAuthProblem::NotEntitled,
    );
    assert!(
        !msg.contains("api.x.ai") && !msg.contains("SuperGrok"),
        "ChatGPT tier-gate copy must not carry xAI guidance: {msg}"
    );
    assert!(msg.contains("ChatGPT"), "{msg}");
}

#[test]
fn classifies_not_entitled_without_relogin_guidance() {
    let msg = classify_oauth_auth_error(
        &XAI_OAUTH_PRODUCT,
        "did:key:zAgent",
        "xai-oauth",
        &OAuthAuthProblem::NotEntitled,
    );
    assert!(msg.contains("not entitled"), "{msg}");
    assert!(
        !msg.contains("gents accounts login grok"),
        "tier gate should not push re-login as the fix: {msg}"
    );
    assert!(msg.contains("api.x.ai"), "{msg}");
}
