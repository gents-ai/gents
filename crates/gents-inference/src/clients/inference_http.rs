//! HTTP client wrapper that tags outbound inference requests with the current
//! agent session id and trace context. `x-session-id` lets a load balancer in
//! front of a multi-replica, prefix-caching inference backend pin every turn
//! of a conversation to the same replica (sticky-session routing), keeping its
//! prefix cache warm; the session id comes from the admission of the call
//! each request belongs to, because the provider's reusable parts are built
//! once per agent while the session id varies per request.

use rapidhash::RapidHashMap;
use std::future::Future;

use bytes::Bytes;
use gents_loop::provider::http::{
    self as http_client, HeaderMap, HeaderValue, Request, StreamingResponse, Transport,
};
use gents_loop::provider_call::ProviderCall;
use net::http::header::HeaderName;

use serde::{Deserialize, Serialize};

const SESSION_ID_HEADER: &str = "x-session-id";

/// Which HTTP routing header carries the session identifier for sticky prefix
/// cache routing (Lean `Runtime.CompletionParameters.InferenceRoutingHeader`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InferenceRoutingHeader {
    XSessionId,
    XGrokConvId,
    None,
}

/// Lean `Runtime.CompletionParameters.inferenceRoutingHeader`.
pub fn inference_routing_header(provider: &str) -> InferenceRoutingHeader {
    match provider {
        "Vllm" | "OpenAiCompatible" | "OpenRouter" => InferenceRoutingHeader::XSessionId,
        "XaiGrokOAuth" => InferenceRoutingHeader::XGrokConvId,
        _ => InferenceRoutingHeader::None,
    }
}

#[derive(Clone, Debug, Default)]
pub struct SessionTaggingHttpClient<H = super::provider_http::ProviderHttpClient> {
    inner: H,
}

impl<H> SessionTaggingHttpClient<H> {
    pub fn new(inner: H) -> Self {
        Self { inner }
    }

    fn tag(call: &ProviderCall, req: Request<Bytes>) -> Request<Bytes> {
        Self::tag_with_trace_context_headers(
            call,
            req,
            crate::trace_context::current_trace_context_headers(),
        )
    }

    fn tag_with_trace_context_headers(
        call: &ProviderCall,
        mut req: Request<Bytes>,
        trace_context_headers: RapidHashMap<String, String>,
    ) -> Request<Bytes> {
        Self::inject_headers(call, req.headers_mut(), trace_context_headers);
        req
    }

    fn inject_headers(
        call: &ProviderCall,
        headers: &mut HeaderMap,
        trace_context_headers: RapidHashMap<String, String>,
    ) {
        if let Some(admission) = &call.admission {
            if let Ok(value) = HeaderValue::from_str(admission.session_id()) {
                headers.insert(SESSION_ID_HEADER, value);
            }
        }
        Self::insert_trace_context_headers(headers, trace_context_headers);
    }

    fn insert_trace_context_headers(
        headers: &mut HeaderMap,
        trace_context_headers: RapidHashMap<String, String>,
    ) {
        for (name, value) in trace_context_headers {
            let Ok(name) = HeaderName::from_bytes(name.as_bytes()) else {
                continue;
            };
            let Ok(value) = HeaderValue::from_str(value.as_str()) else {
                continue;
            };
            headers.entry(name).or_insert(value);
        }
    }
}

impl<H> Transport for SessionTaggingHttpClient<H>
where
    H: Clone + Transport + 'static,
{
    fn send_streaming(
        &self,
        call: &ProviderCall,
        req: Request<Bytes>,
    ) -> impl Future<Output = http_client::Result<StreamingResponse>> + Send {
        let inner = self.inner.clone();
        let call = call.clone();
        let req = Self::tag(&call, req);
        async move { Transport::send_streaming(&inner, &call, req).await }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_is_noop_without_session_context() {
        let req = Request::new(Bytes::from_static(b""));
        let tagged =
            SessionTaggingHttpClient::<crate::clients::provider_http::ProviderHttpClient>::tag(
                &ProviderCall::default(),
                req,
            );
        assert!(
            !tagged.headers().contains_key(SESSION_ID_HEADER),
            "x-session-id must not be set when there is no active session context"
        );
    }

    #[test]
    fn tag_adds_valid_trace_context_headers() {
        let req = Request::new(Bytes::from_static(b""));
        let tagged = SessionTaggingHttpClient::<crate::clients::provider_http::ProviderHttpClient>::tag_with_trace_context_headers(
            &ProviderCall::default(),
            req,
            RapidHashMap::from_iter([
                (
                    "traceparent".to_string(),
                    "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01".to_string(),
                ),
                ("tracestate".to_string(), "vendor=value".to_string()),
                ("bad header".to_string(), "ignored".to_string()),
                ("x-bad-value".to_string(), "bad\nvalue".to_string()),
            ]),
        );

        assert_eq!(
            tagged
                .headers()
                .get("traceparent")
                .and_then(|value| value.to_str().ok()),
            Some("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01")
        );
        assert_eq!(
            tagged
                .headers()
                .get("tracestate")
                .and_then(|value| value.to_str().ok()),
            Some("vendor=value")
        );
        assert!(!tagged.headers().contains_key("bad header"));
        assert!(!tagged.headers().contains_key("x-bad-value"));
    }

    #[test]
    fn inference_routing_header_matches_lean() {
        gents_lean_vocab::families::runtime_completion_parameters_inference_routing_header_cases::replay(
            |input| inference_routing_header(&input.provider),
        );
    }
}
