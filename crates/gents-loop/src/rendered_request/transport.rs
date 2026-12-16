use std::fmt;
use std::future::Future;

use crate::provider::http::{self as http_client, Request, StreamingResponse, Transport};
use crate::provider_call::ProviderCall;
use bytes::Bytes;
use gents_protocol::error_chain::ErrorChain;
use sha2::{Digest, Sha256};

use super::scope::{self, CaptureClaim, PendingCapture, RequestCaptureScope};
use super::RenderedRequestSource;

/// Why the capturing transport refused a provider send. A transport failure
/// is rendered by its `Display` alone, so each message carries its whole
/// cause; the source keeps the capture failure typed for chain walkers.
#[derive(Debug, thiserror::Error)]
pub(crate) enum TransportError {
    #[error(
        "a completion request to {path} reached the provider transport for request \
         {request_id} with no armed rendered-request capture; the completion loop that issued \
         it does not install `LoopConfig::on_rendered_request`, so the call cannot be made \
         durable and was not issued"
    )]
    UnexplainedSend { request_id: String, path: String },
    #[error(
        "rendered-request capture failed at stage {} for scope {capture_scope} turn \
         {turn_index} attempt {attempt}; the provider call was not issued: {}",
        .source.stage().as_str(),
        ErrorChain(.source)
    )]
    CaptureFailed {
        capture_scope: String,
        turn_index: usize,
        attempt: u32,
        #[source]
        source: scope::CaptureBodyError,
    },
}

impl TransportError {
    pub(crate) fn capture_failure_kind_in(
        error: &(dyn std::error::Error + 'static),
    ) -> Option<scope::CaptureFailureKind> {
        gents_protocol::error_chain::find_map_source(error, |cause| {
            match cause.downcast_ref::<Self>()? {
                Self::CaptureFailed { source, .. } => Some(source.failure_kind()),
                Self::UnexplainedSend { .. } => Some(scope::CaptureFailureKind::BuildFact),
            }
        })
    }
}

/// Persist the exact provider body before sending; a failed capture refuses
/// the request (`capture_failure_blocks_send` in `Proofs/Shared/RenderedCapture.lean`).
#[derive(Clone, Debug, Default)]
pub struct RenderedRequestCapturingHttpClient<H> {
    inner: H,
}

impl<H> RenderedRequestCapturingHttpClient<H> {
    pub fn new(inner: H) -> Self {
        Self { inner }
    }
}

enum CaptureDecision {
    Forward,
    Capture {
        scope: std::sync::Arc<RequestCaptureScope>,
        pending: Box<PendingCapture>,
        source: RenderedRequestSource,
        durable_body_fingerprint: Option<[u8; 32]>,
        provider_endpoint: Option<String>,
        provider_route_path_sha256: Option<String>,
        destination_fingerprint: [u8; 32],
    },
    Refuse {
        scope: std::sync::Arc<RequestCaptureScope>,
        path: String,
    },
}

fn provider_endpoint_of(scheme: Option<&str>, authority: Option<&str>) -> Option<String> {
    let authority = authority?;
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    Some(match scheme {
        Some(scheme) => format!("{scheme}://{authority}"),
        None => authority.to_string(),
    })
}

/// The route identity of a destination: its path and query. A query can route
/// to another tenant or deployment behind the same authority, so it is part of
/// the issuer; Claude Code sends every Messages call to `/v1/messages?beta=true`.
/// A route without a query hashes its path alone, as stored captures did.
///
/// A Bedrock invoke path (`/model/<id>/invoke-with-response-stream`) and a
/// Vertex predict path (`.../models/<id>:streamRawPredict`) carry the model,
/// which is not part of the route: they hash with the model segment masked, so
/// a reasoning block captured on one model stays replayable on the same backend.
pub fn provider_route_path_sha256(path: &str, query: Option<&str>) -> String {
    let mut digest = Sha256::new();
    digest.update(route_identity_path(path).as_bytes());
    if let Some(query) = query {
        digest.update(b"?");
        digest.update(query.as_bytes());
    }
    format!("{:x}", digest.finalize())
}

/// The path of a route with a Bedrock or Vertex model segment masked.
fn route_identity_path(path: &str) -> std::borrow::Cow<'_, str> {
    for (model, method) in [
        ("/model/", "/invoke-with-response-stream"),
        ("/models/", ":streamRawPredict"),
    ] {
        if let Some(head) = path
            .strip_suffix(method)
            .and_then(|head| head.rfind(model).map(|at| &head[..at + model.len()]))
        {
            return std::borrow::Cow::Owned(format!("{head}{{model}}{method}"));
        }
    }
    std::borrow::Cow::Borrowed(path)
}

pub fn replay_issuer_for_destination(
    family: &str,
    destination: &http_client::Uri,
) -> Option<crate::claude_messages_body::ReplayIssuer> {
    replay_issuer_from_capture(
        family,
        &provider_endpoint_of(
            destination.scheme_str(),
            destination.authority().map(|authority| authority.as_str()),
        )?,
        &provider_route_path_sha256(destination.path(), destination.query()),
    )
}

pub fn replay_issuer_from_capture(
    family: &str,
    endpoint: &str,
    path_sha256: &str,
) -> Option<crate::claude_messages_body::ReplayIssuer> {
    if family.is_empty() || endpoint.is_empty() || path_sha256.is_empty() {
        return None;
    }
    Some(crate::claude_messages_body::ReplayIssuer {
        family: family.to_owned(),
        endpoint: serde_json::json!([endpoint, path_sha256]).to_string(),
    })
}

fn decide(
    call: &ProviderCall,
    path: &str,
    provider_endpoint: Option<String>,
    provider_route_path_sha256: Option<String>,
    destination_fingerprint: [u8; 32],
) -> CaptureDecision {
    let Some(source) = RenderedRequestSource::for_request_path(path) else {
        return CaptureDecision::Forward;
    };
    let Some((scope, claim)) = scope::claim_pending(call.capture.as_ref()) else {
        return CaptureDecision::Forward;
    };
    match claim {
        CaptureClaim::Armed(pending) => CaptureDecision::Capture {
            scope,
            pending: Box::new(pending),
            source,
            durable_body_fingerprint: None,
            provider_endpoint,
            provider_route_path_sha256,
            destination_fingerprint,
        },
        CaptureClaim::Resend {
            pending,
            durable_body_fingerprint,
        } => CaptureDecision::Capture {
            scope,
            pending: Box::new(pending),
            source,
            durable_body_fingerprint,
            provider_endpoint,
            provider_route_path_sha256,
            destination_fingerprint,
        },
        CaptureClaim::Unexplained => CaptureDecision::Refuse {
            scope,
            path: path.to_string(),
        },
    }
}

async fn capture_or_refuse(
    call: &ProviderCall,
    decision: CaptureDecision,
    body: &Bytes,
) -> http_client::Result<()> {
    let (
        scope,
        pending,
        source,
        durable_body_fingerprint,
        provider_endpoint,
        provider_route_path_sha256,
        destination_fingerprint,
    ) = match decision {
        CaptureDecision::Forward => return Ok(()),
        CaptureDecision::Refuse { scope, path } => {
            tracing::error!(
                request_id = %scope.context().request_id,
                session_id = %scope.context().session_id,
                path = %path,
                "refusing provider send: a completion body reached the transport with no armed \
                 rendered-request capture"
            );
            return Err(http_client::Error::Instance(Box::new(
                TransportError::UnexplainedSend {
                    request_id: scope.context().request_id.clone(),
                    path,
                },
            )));
        }
        CaptureDecision::Capture {
            scope,
            pending,
            source,
            durable_body_fingerprint,
            provider_endpoint,
            provider_route_path_sha256,
            destination_fingerprint,
        } => (
            scope,
            pending,
            source,
            durable_body_fingerprint,
            provider_endpoint,
            provider_route_path_sha256,
            destination_fingerprint,
        ),
    };

    let mut hasher = Sha256::new();
    hasher.update(match source {
        RenderedRequestSource::OpenAiResponses => [0],
        RenderedRequestSource::OpenAiChatCompletions => [1],
        RenderedRequestSource::ClaudeCliSubscription => [2],
    });
    hasher.update(body.as_ref());
    hasher.update(destination_fingerprint);
    let body_fingerprint: [u8; 32] = hasher.finalize().into();
    if durable_body_fingerprint == Some(body_fingerprint) {
        tracing::debug!(
            capture_scope = %pending.capture_scope,
            turn_index = pending.turn_index,
            attempt = pending.attempt,
            "reusing durable rendered-request capture for byte-identical transport resend"
        );
        return Ok(());
    }

    let capture_scope = pending.capture_scope.clone();
    let turn_index = pending.turn_index;
    let attempt = pending.attempt;
    let claimed = pending.clone();
    match scope::capture_body(
        scope.as_ref(),
        call,
        *pending,
        source,
        provider_endpoint,
        provider_route_path_sha256,
        body.as_ref(),
    )
    .await
    {
        Ok(()) => {
            scope.mark_claimed_durable(&claimed, body_fingerprint);
            Ok(())
        }
        Err(error) => {
            let stage = error.stage();
            // Never log the payload.
            tracing::error!(
                capture_scope = %capture_scope,
                request_id = %scope.context().request_id,
                session_id = %scope.context().session_id,
                turn_index,
                attempt,
                stage = stage.as_str(),
                error = %ErrorChain(&error),
                "refusing provider send: rendered-request capture failed"
            );
            Err(http_client::Error::Instance(Box::new(
                TransportError::CaptureFailed {
                    capture_scope,
                    turn_index,
                    attempt,
                    source: error,
                },
            )))
        }
    }
}

impl<H> Transport for RenderedRequestCapturingHttpClient<H>
where
    H: Clone + Transport + fmt::Debug + 'static,
{
    fn send_streaming(
        &self,
        call: &ProviderCall,
        req: Request<Bytes>,
    ) -> impl Future<Output = http_client::Result<StreamingResponse>> + Send {
        let inner = self.inner.clone();
        let call = call.clone();
        let (parts, body) = req.into_parts();
        let protocol = crate::provider_stream::ProviderStreamProtocol::for_path(parts.uri.path());
        let decision = decide(
            &call,
            parts.uri.path(),
            provider_endpoint_of(
                parts.uri.scheme_str(),
                parts.uri.authority().map(|authority| authority.as_str()),
            ),
            Some(provider_route_path_sha256(
                parts.uri.path(),
                parts.uri.query(),
            )),
            Sha256::digest(parts.uri.to_string().as_bytes()).into(),
        );
        let activity = match &decision {
            CaptureDecision::Capture { pending, .. } => Some(pending.activity.clone()),
            CaptureDecision::Forward | CaptureDecision::Refuse { .. } => None,
        };
        async move {
            capture_or_refuse(&call, decision, &body).await?;
            if let Some(activity) = &activity {
                activity.touch();
            }
            let req = Request::from_parts(parts, body);
            let response = match Transport::send_streaming(&inner, &call, req).await {
                Ok(response) => response,
                Err(error) => {
                    if let Some(activity) = &activity {
                        activity.settle();
                    }
                    return Err(error);
                }
            };
            if let Some(activity) = &activity {
                if response.status().is_success() {
                    activity.accept();
                } else {
                    activity.touch();
                }
            }
            Ok(crate::provider_stream::guard_response(
                response, protocol, activity,
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex};

    use serde_json::json;

    use super::*;
    use crate::rendered_request::scope::{
        arm, current_attempt_activity, test_scope, CaptureScopeKind,
    };
    use crate::rendered_request::{
        RenderedCompletionRequest, RenderedRequestCaptureSink, RenderedRequestContext,
        RenderedRequestError,
    };
    use crate::test_support::counting_transport::CountingInner;
    use crate::test_support::doubles::{empty_trace as trace, test_capture_context};

    fn context() -> RenderedRequestContext {
        let mut ctx = test_capture_context();
        ctx.provider_family = Some("OpenAiCompatible".into());
        ctx
    }

    fn recording_harness() -> (
        CountingInner,
        RenderedRequestCapturingHttpClient<CountingInner>,
        ProviderCall,
        Arc<Mutex<Vec<RenderedCompletionRequest>>>,
    ) {
        let inner = CountingInner::default();
        let client = RenderedRequestCapturingHttpClient::new(inner.clone());
        let (sink, seen) = recording_sink();
        let call = ProviderCall {
            capture: Some(test_scope(context(), sink)),
            ..Default::default()
        };
        (inner, client, call, seen)
    }

    fn recording_sink() -> (
        RenderedRequestCaptureSink,
        Arc<Mutex<Vec<RenderedCompletionRequest>>>,
    ) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink_seen = Arc::clone(&seen);
        let sink: RenderedRequestCaptureSink = Arc::new(move |rendered| {
            let seen = Arc::clone(&sink_seen);
            Box::pin(async move {
                seen.lock().expect("seen").push(rendered);
                Ok(())
            })
        });
        (sink, seen)
    }

    fn timed_out_sink() -> RenderedRequestCaptureSink {
        Arc::new(|_| {
            Box::pin(async {
                Err(RenderedRequestError::TransientStore(
                    "no RenderedRequest matches the capture key to reconcile with the failed create: \
                     graphql returned errors: [QueryResponseError { message: \"query execution timed out \
                     after 30 seconds; raise or turn off the node's query timeout: api.query_timeout in \
                     its config, with_query_timeout on its NodeBuilder, or query_timeout_secs in its C options\" }]"
                        .into(),
                ))
            })
        })
    }

    fn responses_request(body: serde_json::Value) -> Request<Bytes> {
        Request::builder()
            .method("POST")
            .uri("https://example.test/v1/responses")
            .body(Bytes::from(serde_json::to_vec(&body).expect("body")))
            .expect("request")
    }

    #[test]
    fn route_evidence_excludes_userinfo_and_binds_the_query() {
        assert_eq!(
            provider_endpoint_of(Some("https"), Some("user:secret@example.test:8443")),
            Some("https://example.test:8443".into())
        );
        assert_ne!(
            provider_route_path_sha256("/proxy/a/v1/responses", None),
            provider_route_path_sha256("/proxy/b/v1/responses", None)
        );
        assert_eq!(
            provider_route_path_sha256("/v1/responses", None),
            format!("{:x}", Sha256::digest(b"/v1/responses"))
        );
        let plain = provider_route_path_sha256("/v1/responses", None);
        let tenant_a = provider_route_path_sha256("/v1/responses", Some("tenant=a"));
        let tenant_b = provider_route_path_sha256("/v1/responses", Some("tenant=b"));
        assert_ne!(plain, tenant_a);
        assert_ne!(tenant_a, tenant_b);
        assert_ne!(plain, provider_route_path_sha256("/v1/responses", Some("")));
    }

    #[test]
    fn a_bedrock_route_identity_does_not_depend_on_the_model() {
        let bedrock = |model: &str| {
            replay_issuer_for_destination(
                "ClaudeBedrock",
                &format!(
                    "https://bedrock-runtime.us-west-2.amazonaws.com/model/{model}/invoke-with-response-stream"
                )
                .parse()
                .expect("URI"),
            )
            .expect("route")
        };
        let first = bedrock("us.anthropic.claude-sonnet-5");
        assert_eq!(first, bedrock("eu.anthropic.claude-opus-5"));
        assert_eq!(
            first,
            bedrock("arn:aws:bedrock:us-west-2:123:application-inference-profile%2Fabc")
        );
        assert_ne!(
            first,
            replay_issuer_for_destination(
                "ClaudeBedrock",
                &"https://bedrock-runtime.eu-west-1.amazonaws.com/model/x/invoke-with-response-stream"
                    .parse()
                    .expect("URI")
            )
            .unwrap()
        );
        let vertex = |model: &str| {
            provider_route_path_sha256(
                &format!("/v1/projects/p/locations/us-east5/publishers/anthropic/models/{model}:streamRawPredict"),
                None,
            )
        };
        assert_eq!(
            vertex("claude-opus-4-5@20251101"),
            vertex("claude-sonnet-5")
        );
        assert_ne!(
            vertex("m"),
            provider_route_path_sha256(
                "/v1/projects/q/locations/us-east5/publishers/anthropic/models/m:streamRawPredict",
                None
            )
        );
        // Another route under the same host is another route.
        assert_ne!(
            provider_route_path_sha256("/model/x/invoke", None),
            provider_route_path_sha256("/model/y/invoke", None)
        );
        assert_eq!(
            provider_route_path_sha256("/v1/messages", Some("beta=true")),
            provider_route_path_sha256("/v1/messages", Some("beta=true"))
        );
    }

    #[test]
    fn replay_issuer_binds_family_authority_and_full_path_without_query_guessing() {
        let route = |uri: &str| {
            replay_issuer_for_destination("openai_compatible", &uri.parse().expect("URI"))
        };
        let base = route("https://example.test/proxy/a/v1/responses").expect("route");
        assert_ne!(
            base,
            route("https://example.test/proxy/b/v1/responses").unwrap()
        );
        assert_ne!(
            base,
            route("https://other.test/proxy/a/v1/responses").unwrap()
        );
        assert_ne!(
            base,
            replay_issuer_for_destination(
                "grok_oauth",
                &"https://example.test/proxy/a/v1/responses"
                    .parse()
                    .expect("URI")
            )
            .unwrap()
        );
        assert_ne!(
            base,
            route("https://example.test/proxy/a/v1/responses?tenant=other").expect("query route")
        );
        let claude = |uri: &str| {
            replay_issuer_for_destination("claude_subscription", &uri.parse().expect("URI"))
        };
        let beta = claude("https://api.anthropic.com/v1/messages?beta=true").expect("beta route");
        assert_eq!(
            beta,
            claude("https://api.anthropic.com/v1/messages?beta=true").unwrap()
        );
        assert_ne!(
            beta,
            claude("https://api.anthropic.com/v1/messages").unwrap()
        );
        assert!(!base.endpoint.contains("proxy/a"));
    }

    #[nuclei::test]
    async fn captures_the_body_the_inner_client_receives() {
        let (inner, client, call, seen) = recording_harness();
        arm(
            call.capture.as_ref(),
            CaptureScopeKind::Inference,
            3,
            1,
            trace(),
        )
        .expect("armed");
        let _ = Transport::send_streaming(
            &client,
            &call,
            responses_request(json!({
                "model": "wire-model",
                "instructions": "hoisted",
                "input": [{"role": "user", "content": "hi"}],
                "store": false,
                "stream": true,
                "tools": [{"type": "function", "name": "read", "strict": false}],
            })),
        )
        .await
        .expect("send");

        let seen = seen.lock().expect("seen");
        assert_eq!(seen.len(), 1);
        let rendered = &seen[0];
        assert_eq!(rendered.turn_index, 3);
        assert_eq!(rendered.attempt, 1);
        assert_eq!(rendered.capture_scope, "inference.1");
        assert_eq!(rendered.source, RenderedRequestSource::OpenAiResponses);
        let manifest = crate::rendered_request::ProvenanceManifest::parse(
            &rendered.provenance_json.to_string(),
        )
        .expect("captured manifest");
        let crate::rendered_request::ParsedProvenance::Manifest(manifest) = manifest else {
            panic!("capture must have a supported manifest");
        };
        assert_eq!(
            manifest.provider_family.as_deref(),
            Some("OpenAiCompatible")
        );
        assert_eq!(
            manifest.provider_endpoint.as_deref(),
            Some("https://example.test")
        );
        assert_eq!(
            manifest.provider_route_path_sha256,
            Some(provider_route_path_sha256("/v1/responses", None))
        );
        assert_eq!(rendered.request_json["instructions"], "hoisted");
        assert_eq!(rendered.request_json["store"], false);
        assert_eq!(rendered.tools_json[0]["strict"], false);
        assert_eq!(rendered.messages_json[0]["role"], "user");
        assert_eq!(rendered.model_name, "wire-model");
        assert_eq!(
            rendered.sampling_json["max_tokens"],
            serde_json::Value::Null
        );

        assert_eq!(
            *inner.bodies.lock().expect("bodies").first().unwrap(),
            rendered.request_json,
            "the captured payload and the forwarded payload must be the same bytes"
        );
    }

    #[nuclei::test]
    async fn capturing_transport_matches_the_lean_capture_model() {
        for case in gents_lean_vocab::families::contract_cases_rendered_capture_transport::cases::<
            String,
            String,
            String,
            String,
            String,
            String,
        >() {
            let inner = CountingInner::default();
            let client = RenderedRequestCapturingHttpClient::new(inner.clone());
            let (sink, seen) = recording_sink();
            let mut request_context = context();
            if !case.input.main_family {
                request_context.provider_family = None;
            }
            let mut scope = test_scope(request_context, sink);
            if case.input.compaction_family {
                Arc::get_mut(&mut scope)
                    .unwrap()
                    .set_compaction_provider_family("XaiGrokOAuth".into());
            }
            let observed = async { let call = ProviderCall { capture: Some(scope), ..Default::default() };
                let mut observed = Vec::new();
                for send in &case.input.sends {
                    let kind = CaptureScopeKind::from_label(&send.kind).expect("scope kind");
                    arm(call.capture.as_ref(), kind, 0, 0, trace()).expect("armed");
                    let path = match send.route.as_str() {
                        "responses" => "/v1/responses",
                        "chat_completions" => "/v1/chat/completions",
                        other => panic!("unknown route {other}"),
                    };
                    let body = match send.body.as_str() {
                        "json" => Bytes::from(
                            serde_json::to_vec(&json!({"model": "summary", "input": [], "messages": []}))
                                .expect("body"),
                        ),
                        "unparseable" => Bytes::from_static(b"not json"),
                        other => panic!("unknown body {other}"),
                    };
                    let captured_before = seen.lock().expect("seen").len();
                    let sent_before = inner.send_count();
                    let request = Request::builder()
                        .method("POST")
                        .uri(format!("https://example.test{path}"))
                        .body(body)
                        .expect("request");
                    let refused_at = match Transport::send_streaming(&client, &call, request).await {
                        Ok(_) => None,
                        Err(http_client::Error::Instance(refusal)) => {
                            match refusal.downcast_ref::<TransportError>() {
                                Some(TransportError::CaptureFailed { source, .. }) => {
                                    Some(source.stage().as_str().to_owned())
                                }
                                other => panic!("{:?}: unexpected refusal {other:?}", case.input),
                            }
                        }
                        Err(other) => panic!("{:?}: unexpected transport error {other}", case.input),
                    };
                    let recorded = {
                        let seen = seen.lock().expect("seen");
                        match &seen[captured_before..] {
                            [] => None,
                            [rendered] => {
                                let crate::rendered_request::ParsedProvenance::Manifest(manifest) =
                                    crate::rendered_request::ProvenanceManifest::parse(
                                        &rendered.provenance_json.to_string(),
                                    )
                                    .expect("captured manifest")
                                else {
                                    panic!("capture must have a supported manifest");
                                };
                                Some(gents_lean_vocab::families::contract_cases_rendered_capture_transport::RecordedCapture {
                                    family: match manifest.provider_family.as_deref() {
                                        Some("OpenAiCompatible") => "main_client",
                                        Some("XaiGrokOAuth") => "compaction_client",
                                        None => "absent",
                                        Some(other) => panic!("unknown provider family {other}"),
                                    }
                                    .to_owned(),
                                    source: serde_json::to_value(rendered.source)
                                        .expect("source")
                                        .as_str()
                                        .expect("source name")
                                        .to_owned(),
                                })
                            }
                            more => panic!("one send recorded {} captures", more.len()),
                        }
                    };
                    let issued = match inner.send_count() - sent_before {
                        0 => false,
                        1 => true,
                        more => panic!("one send issued {more} provider calls"),
                    };
                    observed.push(gents_lean_vocab::families::contract_cases_rendered_capture_transport::SendObservation {
                        recorded,
                        issued,
                        refused_at,
                    });
                }
                observed
            }
            .await;
            case.check(observed);
        }
    }

    #[nuclei::test]
    async fn capture_timeouts_follow_the_lean_transport_retry_budget() {
        use crate::completion_retry::{
            CompletionRetryPolicy, CompletionRetryState, PreStreamDirective, RetryKind,
        };
        use crate::openai_responses_wire::ResponsesStream;
        use crate::provider::error::{classify_completion_error, StreamingError};
        use crate::provider::exchange::event_stream;
        use futures::StreamExt;

        use gents_lean_vocab::families::completion_retry_contracts_capture_timeout;

        for case in completion_retry_contracts_capture_timeout::cases() {
            let inner = CountingInner::default();
            let client = RenderedRequestCapturingHttpClient::new(inner.clone());
            let call = ProviderCall {
                capture: Some(test_scope(context(), timed_out_sink())),
                ..Default::default()
            };
            let mut retry = CompletionRetryState::new(CompletionRetryPolicy::interactive_default());
            let mut observed = Vec::new();
            for attempt in 0..case.input {
                arm(
                    call.capture.as_ref(),
                    CaptureScopeKind::Inference,
                    0,
                    u32::try_from(attempt).expect("attempt"),
                    trace(),
                )
                .expect("armed");
                let error = event_stream(
                    client.clone(),
                    call.clone(),
                    responses_request(json!({"input": []})),
                    ResponsesStream::default(),
                )
                .next()
                .await
                .expect("first stream item")
                .expect_err("send must fail when capture fails");
                assert!(error.to_string().contains("was not issued"), "{error}");

                let failure = classify_completion_error(&StreamingError::Completion(error));
                let retry_transport =
                    match retry.on_pre_stream_failure(&failure, chrono::Utc::now(), None) {
                        PreStreamDirective::RetryAfter {
                            kind: RetryKind::Transport,
                            ..
                        } => true,
                        PreStreamDirective::Fail { .. } => false,
                        other => panic!("unexpected capture timeout directive {other:?}"),
                    };
                observed.push(
                    completion_retry_contracts_capture_timeout::CaptureTimeoutOutcome {
                        issued: inner.send_count() != 0,
                        retry_transport,
                        retry_count: u64::from(retry.retry_count()),
                    },
                );
                if !retry_transport {
                    break;
                }
            }
            case.check(observed);
        }
    }

    #[nuclei::test]
    async fn capture_integrity_failure_is_permanent_and_transient_store_failure_retries_and_completes(
    ) {
        use crate::completion_retry::{
            CompletionRetryPolicy, CompletionRetryState, PreStreamDirective, RetryKind,
        };
        use crate::openai_responses_wire::ResponsesStream;
        use crate::provider::error::{classify_completion_error, StreamingError};
        use crate::provider::exchange::event_stream;
        use futures::StreamExt;
        use std::sync::atomic::AtomicUsize;

        // 1. Permanent integrity failure fails immediately without retrying.
        let inner = CountingInner::default();
        let client = RenderedRequestCapturingHttpClient::new(inner.clone());
        let integrity_sink: RenderedRequestCaptureSink = Arc::new(|_| {
            Box::pin(async {
                Err(RenderedRequestError::Sink(
                    "rendered-request integrity violation: capture key already names a different fact"
                        .into(),
                ))
            })
        });
        let call = ProviderCall {
            capture: Some(test_scope(context(), integrity_sink)),
            ..Default::default()
        };
        arm(
            call.capture.as_ref(),
            CaptureScopeKind::Inference,
            0,
            0,
            trace(),
        )
        .expect("armed");
        let error = event_stream(
            client.clone(),
            call.clone(),
            responses_request(json!({"input": []})),
            ResponsesStream::default(),
        )
        .next()
        .await
        .expect("first stream item")
        .expect_err("integrity violation must fail capture");
        let failure = classify_completion_error(&StreamingError::Completion(error));
        assert!(
            matches!(
                failure.error,
                crate::error::InferenceError::PermanentFailure { .. }
            ),
            "expected permanent failure, got {:?}",
            failure.error
        );
        let mut retry = CompletionRetryState::new(CompletionRetryPolicy::interactive_default());
        assert!(matches!(
            retry.on_pre_stream_failure(&failure, chrono::Utc::now(), None),
            PreStreamDirective::Fail { .. }
        ));
        assert_eq!(inner.send_count(), 0);

        // 2. Transient store timeout once on capture write classifies as transient,
        // retries, and succeeds on the next attempt.
        let inner = CountingInner::default();
        let client = RenderedRequestCapturingHttpClient::new(inner.clone());
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_in_sink = Arc::clone(&calls);
        let fail_once_sink: RenderedRequestCaptureSink = Arc::new(move |_| {
            let calls = Arc::clone(&calls_in_sink);
            Box::pin(async move {
                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    Err(RenderedRequestError::TransientStore(
                        "query execution timed out after 30 seconds".into(),
                    ))
                } else {
                    Ok(())
                }
            })
        });
        let call = ProviderCall {
            capture: Some(test_scope(context(), fail_once_sink)),
            ..Default::default()
        };
        let mut retry = CompletionRetryState::new(CompletionRetryPolicy::interactive_default());

        arm(
            call.capture.as_ref(),
            CaptureScopeKind::Inference,
            0,
            0,
            trace(),
        )
        .expect("armed attempt 0");
        let first_err = event_stream(
            client.clone(),
            call.clone(),
            responses_request(json!({"input": []})),
            ResponsesStream::default(),
        )
        .next()
        .await
        .expect("attempt 0 item")
        .expect_err("attempt 0 times out in capture");
        let failure = classify_completion_error(&StreamingError::Completion(first_err));
        assert!(
            matches!(
                failure.error,
                crate::error::InferenceError::TransientFailure { .. }
            ),
            "expected transient failure, got {:?}",
            failure.error
        );
        assert!(matches!(
            retry.on_pre_stream_failure(&failure, chrono::Utc::now(), None),
            PreStreamDirective::RetryAfter {
                kind: RetryKind::Transport,
                ..
            }
        ));
        assert_eq!(inner.send_count(), 0);

        arm(
            call.capture.as_ref(),
            CaptureScopeKind::Inference,
            0,
            1,
            trace(),
        )
        .expect("armed attempt 1");
        let _ = Transport::send_streaming(&client, &call, responses_request(json!({"input": []})))
            .await
            .expect("attempt 1 succeeds after transient capture timeout");
        assert_eq!(inner.send_count(), 1);
    }

    #[nuclei::test]
    async fn non_completion_paths_pass_through_without_consuming_the_arm() {
        let (inner, client, call, seen) = recording_harness();
        arm(
            call.capture.as_ref(),
            CaptureScopeKind::Inference,
            0,
            0,
            trace(),
        )
        .expect("armed");
        let req = Request::builder()
            .method("GET")
            .uri("https://example.test/v1/models")
            .body(Bytes::from_static(b"{}"))
            .expect("request");
        let _ = Transport::send_streaming(&client, &call, req)
            .await
            .expect("models listing succeeds");
        assert!(crate::rendered_request::scope::pending_is_armed(
            call.capture.as_ref()
        ));
        assert_eq!(inner.sends.load(Ordering::SeqCst), 1);
        assert!(seen.lock().expect("seen").is_empty());
    }

    #[nuclei::test]
    async fn a_completion_inside_a_scope_that_never_armed_is_refused() {
        let (inner, client, call, seen) = recording_harness();
        let error = Transport::send_streaming(
            &client,
            &call,
            responses_request(json!({"input": [{"role": "user", "content": "hi"}]})),
        )
        .await
        .err()
        .expect("an unarmed completion inside a request must be refused");

        assert!(
            matches!(
                &error,
                http_client::Error::Instance(refusal)
                    if matches!(
                        refusal.downcast_ref::<TransportError>(),
                        Some(TransportError::UnexplainedSend { .. })
                    )
            ),
            "{error:?}"
        );
        assert_eq!(inner.sends.load(Ordering::SeqCst), 0);
        assert!(seen.lock().expect("seen").is_empty());
    }

    #[nuclei::test]
    async fn a_transport_resend_reuses_the_durable_capture_rather_than_being_refused() {
        let (inner, client, call, seen) = recording_harness();
        arm(
            call.capture.as_ref(),
            CaptureScopeKind::Inference,
            2,
            1,
            trace(),
        )
        .expect("armed");
        let body = json!({"model": "m", "input": [{"role": "user", "content": "hi"}]});
        let _ = Transport::send_streaming(&client, &call, responses_request(body.clone()))
            .await
            .expect("first send");
        let _ = Transport::send_streaming(&client, &call, responses_request(body))
            .await
            .expect("reconnect send");

        let seen = seen.lock().expect("seen");
        assert_eq!(seen.len(), 1);
        assert_eq!((seen[0].turn_index, seen[0].attempt), (2, 1));
        assert_eq!(inner.sends.load(Ordering::SeqCst), 2);
    }

    #[nuclei::test]
    async fn only_a_success_answer_accepts_the_attempt() {
        for (status, accepted) in [(200, true), (429, false)] {
            let client = RenderedRequestCapturingHttpClient::new(CountingInner {
                status: http::StatusCode::from_u16(status).unwrap(),
                ..Default::default()
            });
            let (sink, _seen) = recording_sink();
            let call = ProviderCall {
                capture: Some(test_scope(context(), sink)),
                ..Default::default()
            };
            arm(
                call.capture.as_ref(),
                CaptureScopeKind::Inference,
                0,
                0,
                trace(),
            )
            .expect("armed");
            let activity = current_attempt_activity(call.capture.as_ref()).expect("activity");
            let _ = Transport::send_streaming(
                &client,
                &call,
                responses_request(json!({"model": "m", "input": []})),
            )
            .await
            .expect("answer");
            assert_eq!(activity.accepted(), accepted, "{status}");
        }
    }

    #[nuclei::test]
    async fn an_identical_body_to_a_changed_destination_cannot_reuse_capture() {
        let (inner, client, call, seen) = recording_harness();
        arm(
            call.capture.as_ref(),
            CaptureScopeKind::Inference,
            2,
            1,
            trace(),
        )
        .expect("armed");
        let body = json!({"model": "m", "input": [{"role": "user", "content": "hi"}]});
        Transport::send_streaming(&client, &call, responses_request(body.clone()))
            .await
            .expect("first send");
        let changed = Request::builder()
            .method("POST")
            .uri("https://example.test/proxy/v1/responses")
            .body(Bytes::from(serde_json::to_vec(&body).unwrap()))
            .unwrap();
        Transport::send_streaming(&client, &call, changed)
            .await
            .expect("recording sink accepts changed test destination");

        let seen = seen.lock().expect("seen");
        assert_eq!(seen.len(), 2);
        assert_ne!(seen[0].provenance_json, seen[1].provenance_json);
        assert_eq!(inner.sends.load(Ordering::SeqCst), 2);
    }

    #[nuclei::test]
    async fn chat_completions_bodies_index_the_messages_field() {
        let (_inner, client, call, seen) = recording_harness();
        arm(
            call.capture.as_ref(),
            CaptureScopeKind::Inference,
            0,
            0,
            trace(),
        )
        .expect("armed");
        let req = Request::builder()
            .method("POST")
            .uri("https://example.test/v1/chat/completions")
            .body(Bytes::from(
                serde_json::to_vec(&json!({
                    "model": "m",
                    "messages": [{"role": "user", "content": "hi"}],
                    "max_tokens": 512,
                    "temperature": 0.2,
                }))
                .expect("body"),
            ))
            .expect("request");
        let _ = Transport::send_streaming(&client, &call, req)
            .await
            .expect("send");

        let seen = seen.lock().expect("seen");
        assert_eq!(seen[0].source, RenderedRequestSource::OpenAiChatCompletions);
        assert_eq!(seen[0].messages_json[0]["role"], "user");
        assert_eq!(seen[0].sampling_json["max_tokens"], 512);
        assert_eq!(seen[0].sampling_json["temperature"], 0.2);
    }
}
