use crate::provider::http::{self as http_client, Response};
use crate::rendered_request::scope::CaptureScopeKind;
use crate::test_support::doubles::{empty_trace, test_capture_scope};
use bytes::Bytes;
use futures::StreamExt;

#[nuclei::test]
async fn late_token_limit_from_superseded_attempt_does_not_change_retry() {
    use crate::provider_stream::{guard_response, ProviderStreamProtocol};
    use crate::rendered_request::scope::{arm, attempt_activity};

    let capture = Some(test_capture_scope());
    arm(
        capture.as_ref(),
        CaptureScopeKind::Inference,
        0,
        0,
        empty_trace(),
    );
    let old = attempt_activity(capture.as_ref(), 0, 0).unwrap();
    let body: http_client::BoxedStream = Box::pin(futures::stream::iter([Ok(Bytes::from_static(
        b"data: {\"choices\":[{\"finish_reason\":\"length\"}]}\n\n",
    ))]));
    let response = Response::builder().status(200).body(body).unwrap();
    let stale = guard_response(
        response,
        Some(ProviderStreamProtocol::ChatCompletions),
        Some(old.clone()),
    );
    arm(
        capture.as_ref(),
        CaptureScopeKind::Inference,
        0,
        1,
        empty_trace(),
    );
    let retry = attempt_activity(capture.as_ref(), 0, 1).unwrap();
    assert!(!retry.token_limit_reached());
    for chunk in stale.into_body().collect::<Vec<_>>().await {
        chunk.unwrap();
    }
    assert!(old.token_limit_reached());
    assert!(!retry.token_limit_reached());
    assert!(attempt_activity(capture.as_ref(), 0, 0).is_none());
}
