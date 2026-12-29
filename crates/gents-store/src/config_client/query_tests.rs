use gents_protocol::error_chain::ErrorChain;
use std::time::Duration;

use axum::{http::StatusCode, routing::post, Router};
use nuclei::net::TcpListener;

use super::{
    query_graphql_with_options, ConfigClientError, GraphqlEndpoint, GraphqlRequestOptions,
};

fn one_attempt(timeout: Duration) -> GraphqlRequestOptions {
    GraphqlRequestOptions {
        timeout: Some(timeout),
        max_attempts: 1,
        retry_backoff: Duration::ZERO,
    }
}

fn transport_source(error: &ConfigClientError) -> Option<&net::Error> {
    gents_protocol::error_chain::find_source::<net::Error>(error)
}

fn assert_diagnostic(error: &ConfigClientError, endpoint: &GraphqlEndpoint) {
    let message = error.to_string();
    assert!(message.contains(endpoint.url()), "{message}");
    assert_eq!(message.matches("\nNext:\n").count(), 1, "{message}");
    assert!(message.contains("gents runtime server"), "{message}");
    assert!(!message.starts_with("Next:"), "the cause precedes the hint");
}

#[nuclei::test]
async fn graphql_connection_errors_keep_their_source_and_diagnostic() {
    let endpoint = GraphqlEndpoint::anonymous("http://127.0.0.1:0/graphql");
    let error = query_graphql_with_options(
        &endpoint,
        "{ __typename }",
        one_attempt(Duration::from_secs(5)),
    )
    .await
    .expect_err("destination port zero cannot host a listener");
    let source = transport_source(&error).expect("connection error remains downcastable");
    assert!(source.is_connect(), "{}", ErrorChain(&error));
    assert!(!source.is_timeout(), "{}", ErrorChain(&error));
    assert_eq!(
        gents_protocol::graphql::http_error_url(source)
            .as_ref()
            .map(url::Url::as_str),
        Some(endpoint.url())
    );
    assert_diagnostic(&error, &endpoint);
}

#[nuclei::test]
async fn graphql_timeouts_keep_their_source_and_diagnostic() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint =
        GraphqlEndpoint::anonymous(format!("http://{}/graphql", listener.local_addr().unwrap()));
    let error = query_graphql_with_options(
        &endpoint,
        "{ __typename }",
        one_attempt(Duration::from_millis(100)),
    )
    .await
    .expect_err("the HTTP response never arrives");
    let source = transport_source(&error).expect("timeout remains downcastable");
    assert!(source.is_timeout(), "{}", ErrorChain(&error));
    assert_eq!(
        gents_protocol::graphql::http_error_url(source)
            .as_ref()
            .map(url::Url::as_str),
        Some(endpoint.url())
    );
    assert_diagnostic(&error, &endpoint);
}

#[nuclei::test]
async fn graphql_response_errors_remain_distinct_from_transport_failures() {
    for (kind, status, body) in [
        ("status", StatusCode::FORBIDDEN, "denied"),
        ("decode", StatusCode::OK, "not JSON"),
        (
            "graphql",
            StatusCode::OK,
            r#"{"errors":[{"message":"the field named timeout is invalid"}]}"#,
        ),
    ] {
        let app = Router::new().route("/graphql", post(move || async move { (status, body) }));
        let (addr, server) = crate::test_support::spawn_test_router(app).await;
        let endpoint = GraphqlEndpoint::anonymous(format!("http://{addr}/graphql"));
        let response = query_graphql_with_options(
            &endpoint,
            "{ __typename }",
            one_attempt(Duration::from_secs(5)),
        )
        .await;
        server.abort();
        let _ = server.join().await;
        let error = response.expect_err(kind);
        match (kind, transport_source(&error)) {
            ("status", Some(source)) => {
                let message = error.to_string();
                assert_eq!(message.matches("\nNext:\n").count(), 1, "{message}");
                assert!(
                    message.contains("does not admit this identity"),
                    "{message}"
                );
                assert!(!message.contains("gents init"), "{message}");
                assert_eq!(source.status(), Some(StatusCode::FORBIDDEN));
                assert!(
                    !source.is_connect()
                        && !source.is_timeout()
                        && !gents_protocol::graphql::http_error_is_body(source)
                );
            }
            ("decode", Some(source)) => {
                assert_diagnostic(&error, &endpoint);
                assert!(gents_protocol::graphql::http_error_is_decode(source));
                assert!(
                    !source.is_connect()
                        && !source.is_timeout()
                        && !gents_protocol::graphql::http_error_is_body(source)
                );
            }
            ("graphql", None) => {
                let message = error.to_string();
                assert!(message.contains(endpoint.url()), "{message}");
                assert!(message.contains("timeout"), "{message}");
                assert!(!message.contains("gents init"), "{message}");
                assert!(!message.contains("gents runtime server"), "{message}");
                assert!(!message.contains("\nNext:\n"), "{message}");
            }
            _ => panic!("{kind} changed classification: {}", ErrorChain(&error)),
        }
    }
}

#[nuclei::test]
async fn authenticated_delegation_preserves_actor_without_minting_a_token() {
    let actor =
        identity::Did::new("did:key:z6MkeXBLjYiSvqnhFb6D7sHm8yKm4jV45wwBFRaatf1cfZ76".to_owned())
            .unwrap();
    let endpoint = GraphqlEndpoint::with_authenticated_delegation(
        "http://127.0.0.1:9181/api/v0/graphql",
        "Bearer original-caller-token",
        actor.clone(),
    )
    .unwrap();
    assert_eq!(
        endpoint.runtime_authorization().await.unwrap().as_deref(),
        Some("Bearer original-caller-token")
    );
    let access = super::ConfigAccess::Graphql(endpoint);
    assert_eq!(access.actor_did().as_deref(), Some(actor.as_ref()));
}
