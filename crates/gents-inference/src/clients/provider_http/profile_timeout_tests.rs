use std::sync::Arc;
use std::time::Duration;

use futures::{FutureExt, StreamExt};
use gents_documents::{InferenceBackend, InferenceProfile};
use gents_loop::backend_provider::BackendProviderKind;
use gents_loop::provider::completion::CompletionRequest;
use gents_loop::provider::error::CompletionError;
use gents_loop::provider::{ProviderClient, ProviderModel};

use super::{http_client, ProviderHttpClient, RedactedNetError};
use crate::llm::backend_client::{build_profile_client_with_http, BackendClient};

struct PendingLookup;

impl net::http::Resolve for PendingLookup {
    type Error = std::io::Error;

    fn resolve(&self, host: String, _: u16) -> net::http::ResolveFuture<Self::Error> {
        assert_eq!(host, "backend.invalid");
        Box::pin(std::future::pending())
    }
}

#[nuclei::test]
async fn profile_responses_times_out_connecting_not_the_whole_request() {
    let node = crate::auth::credential::test_support::test_node().await;
    for (kind, seconds) in [
        (BackendProviderKind::OpenAiCompatible, 2),
        (BackendProviderKind::Vllm, 7),
    ] {
        let backend = InferenceBackend::from_value(&serde_json::json!({
            "node_did": "did:key:backend-owner",
            "backend_id": "reviewers",
            "name": "Reviewers",
            "provider_kind": kind,
            "openai_wire_api": "responses",
            "endpoint": "http://backend.invalid/v1",
            "auth": {"kind": "unauthenticated"},
            "connect_timeout_secs": seconds
        }))
        .unwrap();
        let limit = Duration::from_secs(backend.effective_connect_timeout_secs().unsigned_abs());
        let client = build_profile_client_with_http(
            Arc::default(),
            node.clone(),
            &backend,
            &InferenceProfile::default(),
            "did:key:caller",
            limit,
            || {
                Ok(ProviderHttpClient::credential_client_builder()?
                    .no_proxy()
                    .dns_resolver(Arc::new(PendingLookup)))
            },
        )
        .await
        .unwrap();
        let BackendClient::OpenAiResponses(client) = client else {
            panic!("expected Responses for {kind}");
        };
        let mut stream = client
            .completion_model("model")
            .stream(&CompletionRequest::prompt("hello"), &Default::default())
            .await
            .unwrap();
        nuclei::time::pause();
        let mut first = stream.next();
        assert!(futures::poll!(&mut first).is_pending());
        nuclei::time::advance(limit - Duration::from_millis(1)).await;
        assert!(futures::poll!(&mut first).is_pending());
        nuclei::time::advance(Duration::from_millis(2)).await;
        let error = first
            .now_or_never()
            .expect("the configured connect timeout must end a stalled lookup")
            .expect("stream result")
            .expect_err("no connection");
        nuclei::time::resume();
        let CompletionError::HttpError(http_client::Error::Instance(source)) = error else {
            panic!("expected a transport error: {error:?}");
        };
        let cause = &source.downcast_ref::<RedactedNetError>().unwrap().0;
        assert!(cause.is_timeout() && cause.is_connect(), "{cause:?}");
    }
}
