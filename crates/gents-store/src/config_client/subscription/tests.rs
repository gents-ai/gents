use super::*;
use crate::config_client::GraphqlEndpoint;
use crate::identity::{KeyIdentity, NodeIdentity};
use crate::node_scope::ContextCalls as _;
use serde_json::json;
use std::sync::Arc;

#[nuclei::test]
async fn fragmented_subscription_preserves_utf8_and_completion() {
    let wire = "event: next\r\ndata: {\"data\":{\"Parcel\":[{\"value\":\"café\"}]}}\r\n\r\nevent: complete\ndata: {}\n\n";
    let chunks = wire
        .as_bytes()
        .chunks(3)
        .map(|chunk| Ok::<_, net::Error>(chunk.to_vec()))
        .collect::<Vec<_>>();
    let mut subscription = GraphqlSubscription {
        events: Some(Box::pin(futures::stream::iter(chunks).eventsource())),
        renew_at: None,
        renewal: SUBSCRIPTION_RENEWAL_PERIOD,
        ended: None,
    };
    assert_eq!(
        subscription.recv().await.unwrap(),
        Some(json!({"data":{"Parcel":[{"value":"café"}]}}))
    );
    assert_eq!(subscription.recv().await.unwrap(), None);
    assert_eq!(subscription.recv().await.unwrap(), None);
}

#[derive(Debug, Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Arrival {
    Data,
    Denial,
    ErrorsList,
    ErrorsObject,
    ErrorsText,
    Complete,
    Closed,
    UnknownEvent,
    Malformed,
    LateData,
    Silence,
    ExpiredEnd,
    RevokedEnd,
}

#[derive(Debug, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum Received {
    Data,
    Nothing,
    Denied,
    Rejected,
    UnknownEvent,
    StreamError,
    Pending,
}

#[derive(Debug, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum End {
    RenewalDue,
    Completed,
}

const DEADLINE: Duration = Duration::from_secs(1);

fn arriving(arrival: Arrival) -> Events {
    let data = "event: next\ndata: {\"data\":{\"Parcel\":[]}}\n\n";
    let errors =
        |errors: &str| format!("event: next\ndata: {{\"data\":null,\"errors\":{errors}}}\n\n");
    let wire = match arrival {
        Arrival::Data | Arrival::LateData => data.as_bytes().to_vec(),
        Arrival::Denial => {
            errors(r#"[{"message":"opaque","extensions":{"code":"PERMISSION_DENIED"}}]"#)
                .into_bytes()
        }
        Arrival::ErrorsList => errors(r#"[{"message":"opaque"}]"#).into_bytes(),
        Arrival::ErrorsObject => errors(r#"{"message":"not a list"}"#).into_bytes(),
        Arrival::ErrorsText => errors(r#""text""#).into_bytes(),
        Arrival::Complete => b"event: complete\ndata: {}\n\n".to_vec(),
        Arrival::UnknownEvent => b"event: ping\ndata: {}\n\n".to_vec(),
        Arrival::Malformed => b"event: next\ndata: \xff\xfe\n\n".to_vec(),
        Arrival::ExpiredEnd => b"event: gents-end\ndata: {\"reason\":\"expired\"}\n\n".to_vec(),
        Arrival::RevokedEnd => b"event: gents-end\ndata: {\"reason\":\"revoked\"}\n\n".to_vec(),
        Arrival::Closed | Arrival::Silence => Vec::new(),
    };
    let delay = match arrival {
        Arrival::LateData => DEADLINE * 2,
        _ => Duration::ZERO,
    };
    let chunk = futures::stream::once(async move {
        nuclei::time::sleep(delay).await;
        Ok::<_, net::Error>(wire)
    });
    match arrival {
        Arrival::Closed => Box::pin(
            futures::stream::empty::<std::result::Result<Vec<u8>, net::Error>>().eventsource(),
        ),
        Arrival::Silence => Box::pin(
            futures::stream::pending::<std::result::Result<Vec<u8>, net::Error>>().eventsource(),
        ),
        Arrival::Malformed => Box::pin(chunk.eventsource()),
        _ => Box::pin(chunk.chain(futures::stream::pending()).eventsource()),
    }
}

async fn receive(subscription: &mut GraphqlSubscription) -> (Received, bool) {
    match nuclei::time::timeout(DEADLINE * 10, subscription.recv()).await {
        Err(_) => (Received::Pending, false),
        Ok(Ok(Some(_))) => (Received::Data, false),
        Ok(Ok(None)) => (Received::Nothing, false),
        Ok(Err(error)) => {
            let retryable = super::super::retry::is_retryable_ambiguous_write(&error);
            let received = match &error {
                error if error.is_permission_denied() => Received::Denied,
                ConfigClientError::SubscriptionEvent(_) => Received::UnknownEvent,
                ConfigClientError::SubscriptionStream(_) => Received::StreamError,
                _ => Received::Rejected,
            };
            (received, retryable)
        }
    }
}

#[nuclei::test(start_paused = true)]
async fn every_receive_matches_the_lean_model() {
    use gents_lean_vocab::families::subscription_stream_step as family;
    let cases = nuclei::task::spawn_blocking(family::cases::<Arrival, End, Received>)
        .join()
        .await
        .unwrap();
    for case in cases {
        let mut subscription = GraphqlSubscription {
            events: Some(arriving(case.input.arrival)),
            renew_at: case.input.minted.then(|| Instant::now() + DEADLINE),
            renewal: SUBSCRIPTION_RENEWAL_PERIOD,
            ended: None,
        };
        if case.input.taken {
            subscription.take_renewal();
        }
        let (received, retryable) = receive(&mut subscription).await;
        let ended = subscription.end().map(|end| match end {
            SubscriptionEnd::RenewalDue => End::RenewalDue,
            SubscriptionEnd::Completed => End::Completed,
        });
        let (again, _) = receive(&mut subscription).await;
        case.check(family::Step {
            received,
            again,
            ended,
            retryable,
        });
    }
}

#[nuclei::test]
async fn renewal_offers_match_the_lean_model() {
    gents_lean_vocab::families::subscription_stream_take_renewal::replay(|i| {
        let mut subscription = GraphqlSubscription {
            events: Some(arriving(Arrival::Silence)),
            renew_at: i.minted.then(|| Instant::now() + DEADLINE),
            renewal: SUBSCRIPTION_RENEWAL_PERIOD,
            ended: None,
        };
        if i.already_taken {
            subscription.take_renewal();
        }
        subscription.take_renewal().map(|period| period.as_secs())
    });
}

#[nuclei::test]
async fn native_subscription_uses_caller_and_observes_nonbranchable_deletion() {
    let directory = tempfile::tempdir().unwrap();
    let owner_path = directory.path().join("owner.key");
    let reader_path = directory.path().join("reader.key");
    let (owner, reader) = nuclei::task::spawn_blocking(move || {
        (
            KeyIdentity::load_or_create(owner_path, None).unwrap(),
            KeyIdentity::load_or_create(reader_path, None).unwrap(),
        )
    })
    .join()
    .await
    .unwrap();
    let listener = nuclei::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/api/v0/graphql", listener.local_addr().unwrap());
    let node = Arc::new(
        defra_node::Node::builder()
            .with_node_identity_did(owner.did())
            .with_http(defra_node::HttpConfig::with_listener(listener.into_inner()).unwrap())
            .build()
            .await
            .unwrap(),
    );
    let policy = node
        .add_dac_policy_as(
            &defra_core::RequestContext::default().with_identity(Some(owner.did().to_owned())),
            "name: Subscription identity\nresources:\n  - name: parcels\n    relations:\n      - name: reader\n    permissions:\n      - name: read\n        expr: reader\n      - name: update\n      - name: delete\n",
        )
        .await
        .unwrap();
    let access = ConfigAccess::local_as(node.clone(), owner.did().parse().unwrap());
    access
        .add_collection(
            &gents_protocol::schemas::HomePolicyIds::node_store().render(&format!(
        "type SubscriptionParcel @policy(id: \"{}\", resource: \"parcels\") {{ value: String }}",
        crate::graphql::escape_graphql_string(&policy),
    )),
        )
        .await
        .unwrap();
    let created = access.write("test.subscription.seed", "mutation { create_SubscriptionParcel(input: [{value:\"visible\"}, {value:\"private\"}]) { _docID } }").await.unwrap();
    let rows = crate::graphql::mutation_documents(&created, "create_SubscriptionParcel")
        .unwrap()
        .expect("created parcels");
    assert_eq!(rows.len(), 2);
    let visible = rows[0]["_docID"].as_str().unwrap();
    let private = rows[1]["_docID"].as_str().unwrap();
    node.add_dac_actor_relationship_by(
        owner.did(),
        "SubscriptionParcel",
        visible,
        "reader",
        reader.did(),
    )
    .await
    .unwrap();
    let reader_access = ConfigAccess::Graphql(
        GraphqlEndpoint::as_principal(endpoint, reader.did())
            .with_client_signing_capability(reader.client_signing_capability().unwrap())
            .unwrap(),
    );
    let mut subscription = reader_access
        .subscribe(
            "subscription { SubscriptionParcel(showDeleted: true) { _docID _deleted value } }",
        )
        .await
        .unwrap();
    for (doc, value) in [(private, "private-update"), (visible, "visible-update")] {
        access.write("test.subscription.update", &format!(
            "mutation {{ update_SubscriptionParcel(docID: \"{}\", input: {{value:\"{}\"}}) {{ _docID }} }}",
            crate::graphql::escape_graphql_string(doc),
            crate::graphql::escape_graphql_string(value),
        )).await.unwrap();
    }
    let event = nuclei::time::timeout(Duration::from_secs(10), subscription.recv())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(event["data"]["SubscriptionParcel"][0]["_docID"], visible);
    assert_eq!(
        event["data"]["SubscriptionParcel"][0]["value"],
        "visible-update"
    );
    access
        .write(
            "test.subscription.delete",
            &format!(
                "mutation {{ delete_SubscriptionParcel(docID: \"{}\") {{ _docID }} }}",
                crate::graphql::escape_graphql_string(visible),
            ),
        )
        .await
        .unwrap();
    let deleted = nuclei::time::timeout(Duration::from_secs(10), subscription.recv())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(deleted["data"]["SubscriptionParcel"][0]["_docID"], visible);
    assert_eq!(deleted["data"]["SubscriptionParcel"][0]["_deleted"], true);
    drop(subscription);
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn http_sse_subscriptions_strictly_filter_events_by_subscriber_acp_identity() {
    let directory = tempfile::tempdir().unwrap();
    let owner_path = directory.path().join("owner.key");
    let tenant_a_path = directory.path().join("tenant-a.key");
    let tenant_b_path = directory.path().join("tenant-b.key");
    let (owner, tenant_a, tenant_b) = nuclei::task::spawn_blocking(move || {
        (
            KeyIdentity::load_or_create(owner_path, None).unwrap(),
            KeyIdentity::load_or_create(tenant_a_path, None).unwrap(),
            KeyIdentity::load_or_create(tenant_b_path, None).unwrap(),
        )
    })
    .join()
    .await
    .unwrap();
    let listener = nuclei::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/api/v0/graphql", listener.local_addr().unwrap());
    let node = Arc::new(
        defra_node::Node::builder()
            .with_node_identity_did(owner.did())
            .with_http(defra_node::HttpConfig::with_listener(listener.into_inner()).unwrap())
            .build()
            .await
            .unwrap(),
    );
    let policy = node
        .add_dac_policy_as(
            &defra_core::RequestContext::default().with_identity(Some(owner.did().to_owned())),
            "name: Tenant SSE isolation\nresources:\n  - name: parcels\n    relations:\n      - name: reader\n    permissions:\n      - name: read\n        expr: reader\n      - name: update\n      - name: delete\n",
        )
        .await
        .unwrap();
    let owner_access = ConfigAccess::local_as(node.clone(), owner.did().parse().unwrap());
    owner_access
        .add_collection(
            &gents_protocol::schemas::HomePolicyIds::node_store().render(&format!(
                "type TenantParcel @policy(id: \"{}\", resource: \"parcels\") {{ tenant: String value: String }}",
                crate::graphql::escape_graphql_string(&policy),
            )),
        )
        .await
        .unwrap();

    let access_a = ConfigAccess::Graphql(
        GraphqlEndpoint::as_principal(endpoint.clone(), tenant_a.did())
            .with_client_signing_capability(tenant_a.client_signing_capability().unwrap())
            .unwrap(),
    );
    let access_b = ConfigAccess::Graphql(
        GraphqlEndpoint::as_principal(endpoint, tenant_b.did())
            .with_client_signing_capability(tenant_b.client_signing_capability().unwrap())
            .unwrap(),
    );

    let mut sub_a = access_a
        .subscribe("subscription { TenantParcel { _docID tenant value } }")
        .await
        .unwrap();
    let mut sub_b = access_b
        .subscribe("subscription { TenantParcel { _docID tenant value } }")
        .await
        .unwrap();

    // Commit order: A1 -> B1 -> A2. Because SSE delivers in commit order,
    // observing B1 as Tenant B's first event proves A1 was filtered by ACP,
    // and observing A1 then A2 on Tenant A's stream proves B1 was filtered.
    let create_a1 = access_a
        .write(
            "test.sub.create_a1",
            r#"mutation { create_TenantParcel(input: {tenant: "A", value: "a-secret-1"}) { _docID } }"#,
        )
        .await
        .unwrap();
    let a1_doc = crate::graphql::created_doc_id(&create_a1, "TenantParcel").unwrap();

    let create_b1 = access_b
        .write(
            "test.sub.create_b1",
            r#"mutation { create_TenantParcel(input: {tenant: "B", value: "b-secret-1"}) { _docID } }"#,
        )
        .await
        .unwrap();
    let b1_doc = crate::graphql::created_doc_id(&create_b1, "TenantParcel").unwrap();

    let create_a2 = access_a
        .write(
            "test.sub.create_a2",
            r#"mutation { create_TenantParcel(input: {tenant: "A", value: "a-secret-2"}) { _docID } }"#,
        )
        .await
        .unwrap();
    let a2_doc = crate::graphql::created_doc_id(&create_a2, "TenantParcel").unwrap();

    let b_first = nuclei::time::timeout(crate::test_support::STALL_CEILING, sub_b.recv())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(b_first["data"]["TenantParcel"][0]["_docID"], b1_doc);
    assert_eq!(b_first["data"]["TenantParcel"][0]["tenant"], "B");
    assert_eq!(b_first["data"]["TenantParcel"][0]["value"], "b-secret-1");

    let a_first = nuclei::time::timeout(crate::test_support::STALL_CEILING, sub_a.recv())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(a_first["data"]["TenantParcel"][0]["_docID"], a1_doc);
    assert_eq!(a_first["data"]["TenantParcel"][0]["value"], "a-secret-1");

    let a_second = nuclei::time::timeout(crate::test_support::STALL_CEILING, sub_a.recv())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(a_second["data"]["TenantParcel"][0]["_docID"], a2_doc);
    assert_eq!(a_second["data"]["TenantParcel"][0]["value"], "a-secret-2");

    drop(sub_a);
    drop(sub_b);
    node.shutdown().await.expect("node shutdown");
}
