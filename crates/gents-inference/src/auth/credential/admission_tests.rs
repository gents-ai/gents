use super::*;
use crate::clients::xai_grok::XAI_OAUTH_PROVIDER;
use gents_documents::test_support::SignedHome;
use gents_store::config_client::ConfigAccess;
use gents_store::identity::{GrantSet, NodeIdentity as _};
use serde_json::{json, Value};

/// The author files the row under a Node of its own, whichever Node its
/// `node_did` names; `readers` may use the row.
async fn file(access: &ConfigAccess, input: Value, readers: &[&str]) {
    access
        .transact_write("test.foreign_account", |txn| {
            let input = json!({"input": input.clone()});
            Box::pin(async move {
                let created = txn
                    .execute_client_signed_create(
                        "mutation($input: OAuthCredentialMutationInputArg!) { create_OAuthCredential(input: $input) { _docID } }",
                        &input,
                        gents_protocol::schemas::OAUTH_CREDENTIAL,
                    )
                    .await?;
                let doc = gents_store::graphql::created_doc_id(&created, "OAuthCredential")?;
                for reader in readers {
                    txn.add_actor_relationship(
                        "OAuthCredential",
                        &doc,
                        "runtime_writer",
                        &reader.parse().unwrap(),
                    )
                    .await?;
                }
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();
}

/// An actor who may create documents, holds nothing on the home's Node, and
/// publishes a Node of its own, whose document is returned.
async fn unrelated_user_with_a_node(home: &SignedHome) -> (ConfigAccess, String) {
    let unrelated = nuclei::task::spawn_blocking(|| {
        gents_store::test_support::test_identity("foreign-account-unrelated")
    })
    .await;
    GrantSet::AgentBaseline
        .grant(&home.node_access(), &unrelated.did().parse().unwrap())
        .await
        .unwrap();
    let foreign = home.client_access(&unrelated);
    gents_documents::test_support::bootstrap_signed_test_node(&foreign, unrelated.did()).await;
    let own_node = foreign
        .transact_readonly("test.foreign_node", |txn| {
            let unrelated = &unrelated;
            Box::pin(async move {
                gents_documents::registered_node_doc_in_txn(txn, unrelated.did()).await
            })
        })
        .await
        .unwrap();
    (foreign, own_node)
}

fn account(node_did: &str, credential_id: &str, access_token: &str) -> OAuthCredential {
    OAuthCredential {
        doc_id: None,
        credential_id: credential_id.to_owned(),
        node_did: node_did.to_owned(),
        provider: XAI_OAUTH_PROVIDER.to_owned(),
        access_token: access_token.to_owned(),
        refresh_token: "refresh-TEST".to_owned(),
        id_token: None,
        account_id: None,
        chatgpt_plan_type: None,
        is_fedramp: false,
        access_token_expires_at: Utc::now() + Duration::hours(1),
        last_refresh: None,
        enabled: true,
        account_ref: Some(credential_id.to_owned()),
        connected_at: DateTime::from_timestamp(1_700_000_000, 0),
        provider_account_key: None,
        label: None,
    }
}

/// Only accounts admitted under the Node are read.
#[nuclei::test]
async fn an_account_nobody_of_the_node_stored_is_never_read() {
    let home = SignedHome::start(
        "foreign-account",
        gents_store::node_extension::Extensions::none(),
    )
    .await;
    let binding = crate::test_support::default_agent(&home).await;
    let node_did = home.node_did().to_owned();
    let node_access = home.node_access();
    let (foreign, own_node) = unrelated_user_with_a_node(&home).await;
    let own = account(&node_did, "own", "access-TEST");
    upsert_oauth_credential_on(&home.user_access, &own)
        .await
        .unwrap();
    let readers = [node_did.as_str(), home.user.did()];
    file(
        &foreign,
        json!({
            "_nodeID": own_node, "credential_id": "foreign", "node_did": node_did, "provider": XAI_OAUTH_PROVIDER,
            "access_token": "foreign", "refresh_token": "foreign", "enabled": true,
            "access_token_expires_at": "2099-01-01T00:00:00Z",
        }),
        &readers,
    )
    .await;
    file(
        &foreign,
        json!({"_nodeID": own_node, "credential_id": "unreadable", "node_did": node_did, "provider": XAI_OAUTH_PROVIDER, "enabled": true}),
        &readers,
    )
    .await;

    let only_own = |rows: &[OAuthCredential]| {
        assert_eq!(
            rows.iter()
                .map(|row| row.credential_id.as_str())
                .collect::<Vec<_>>(),
            ["own"]
        );
    };
    for access in [&node_access, &home.user_access] {
        only_own(&list_oauth_credentials_on(access, &node_did).await.unwrap());
        only_own(
            &resolve_oauth_pool(access, &node_did, XAI_OAUTH_PROVIDER)
                .await
                .unwrap(),
        );
        let default = resolve_oauth_credential(
            access,
            &node_did,
            XAI_OAUTH_PROVIDER,
            AccountPick::ProviderDefault,
        )
        .await
        .unwrap()
        .unwrap();
        only_own(std::slice::from_ref(&default));
        let accounts = list_accounts(access, &node_did).await.unwrap();
        assert_eq!(accounts.len(), 1);
        assert!(accounts[0].default);
        for foreign in ["foreign", "unreadable"] {
            assert!(
                rows::lookup_oauth_credential_by_id_on(access, &node_did, foreign)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        let in_txn = access
            .transact_readonly("test.foreign_account.default", |txn| {
                let node_did = node_did.clone();
                Box::pin(async move {
                    resolve_oauth_credential_in_txn(
                        txn,
                        &node_did,
                        XAI_OAUTH_PROVIDER,
                        AccountPick::ProviderDefault,
                    )
                    .await
                })
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(in_txn.credential_id, "own");
    }
    let default_ref = home
        .agent_access(&binding)
        .transact_readonly("test.foreign_account.agent", |txn| {
            let node_did = node_did.clone();
            Box::pin(async move {
                provider_default_account_ref(txn, &node_did, XAI_OAUTH_PROVIDER).await
            })
        })
        .await
        .unwrap();
    assert_eq!(default_ref.as_deref(), Some("own"));
    set_account_label(&home.user_access, &node_did, "own", "mine")
        .await
        .unwrap();
}

/// A sign-in creates or updates the account of its own Node, whether or not it
/// holds one of that ID.
#[nuclei::test]
async fn a_sign_in_never_writes_an_account_filed_under_another_node() {
    let home = SignedHome::start(
        "foreign-account-twin",
        gents_store::node_extension::Extensions::none(),
    )
    .await;
    let node_did = home.node_did().to_owned();
    let node_access = home.node_access();
    let (foreign, own_node) = unrelated_user_with_a_node(&home).await;
    let readers = [node_did.as_str(), home.user.did()];
    let ids = (0..8).map(|index| format!("shared-{index}"));
    for (index, id) in ids.enumerate() {
        if index % 2 == 0 {
            upsert_oauth_credential_on(&home.user_access, &account(&node_did, &id, "first"))
                .await
                .unwrap();
        }
        file(
            &foreign,
            json!({
                "_nodeID": own_node, "credential_id": id, "node_did": node_did, "provider": XAI_OAUTH_PROVIDER,
                "access_token": "foreign", "refresh_token": "foreign", "enabled": true,
                "access_token_expires_at": "2099-01-01T00:00:00Z",
            }),
            &readers,
        )
        .await;
        let stored =
            upsert_oauth_credential_on(&home.user_access, &account(&node_did, &id, "secret"))
                .await
                .unwrap();
        for access in [&node_access, &home.user_access] {
            let found = rows::lookup_oauth_credential_by_id_on(access, &node_did, &id)
                .await
                .unwrap()
                .expect("the account the User stored");
            assert_eq!(found.doc_id.as_deref(), Some(stored.as_str()));
            assert_eq!(found.access_token, "secret");
        }
        let elsewhere = node_access
            .execute(&format!(
                r#"{{ OAuthCredential(filter: {{ credential_id: {{ _eq: "{id}" }}, _docID: {{ _ne: "{stored}" }} }}) {{ access_token refresh_token }} }}"#
            ))
            .await
            .unwrap();
        assert_eq!(
            elsewhere["data"]["OAuthCredential"],
            json!([{"access_token": "foreign", "refresh_token": "foreign"}])
        );
    }
}
