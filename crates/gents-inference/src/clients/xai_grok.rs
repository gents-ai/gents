#[cfg(any(test, feature = "embedded-node"))]
use std::sync::Arc;

use anyhow::{Context, Result};
use bytes::Bytes;
#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;
use gents_loop::provider_patches::patch_store_false;
use net::http::header::{HeaderMap, HeaderValue};

use crate::auth::credential::{classify_oauth_auth_error, OAuthAuthProblem, XAI_OAUTH_PRODUCT};
#[cfg(feature = "embedded-node")]
use crate::auth::credential::{OAuthBrokerClient, OAuthRefreshKind, RuntimeBearer};
use gents_loop::provider::http::{self as http_client, Request};

pub const XAI_OAUTH_PROVIDER: &str = "xai-oauth";

pub const XAI_GROK_OAUTH_BASE_URL: &str = "https://cli-chat-proxy.grok.com/v1";

// The proxy answers HTTP 426 when the advertised `x-grok-client-version` is
// below its minimum (observed floor 1.0.13). Keep this at or above the floor;
// a backend's `client_version` overrides it.
const GROK_CLIENT_VERSION: &str = "1.0.46";

pub fn default_backend_endpoint() -> &'static str {
    XAI_GROK_OAUTH_BASE_URL
}

pub fn default_model_name() -> &'static str {
    "grok-4.7"
}

pub fn normalize_endpoint(endpoint: &str) -> String {
    let trimmed = super::openai_endpoint::trimmed_base_url(endpoint);
    if trimmed.is_empty() {
        default_backend_endpoint().to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn normalize_provider(provider: &str) -> String {
    let provider = provider.trim();
    if provider.is_empty() {
        XAI_OAUTH_PROVIDER.to_string()
    } else {
        provider.to_string()
    }
}

pub fn classify_xai_auth_error(
    node_did: &str,
    provider: &str,
    problem: &OAuthAuthProblem,
) -> String {
    classify_oauth_auth_error(&XAI_OAUTH_PRODUCT, node_did, provider, problem)
}

/// The `x-grok-client-version` this client advertises; `None` is the built-in version.
pub fn grok_client_version(client_version: Option<&str>) -> String {
    client_version.map_or_else(|| GROK_CLIENT_VERSION.to_string(), str::to_string)
}

pub fn grok_client_version_gate_guidance(client_version: Option<&str>) -> String {
    format!(
        "Grok proxy rejected the client version gents sent ({}). Update gents, or set \
         client_version on the Grok backend to a version the proxy accepts and retry.",
        grok_client_version(client_version)
    )
}

pub fn build_xai_grok_oauth_headers(client_version: Option<&str>) -> Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    headers.insert(
        "Accept",
        HeaderValue::from_static("text/event-stream, application/json"),
    );
    headers.insert("x-xai-token-auth", HeaderValue::from_static("xai-grok-cli"));
    headers.insert(
        "x-authenticateresponse",
        HeaderValue::from_static("authenticate-response"),
    );
    headers.insert(
        "x-grok-client-identifier",
        HeaderValue::from_static("grok-shell"),
    );
    headers.insert(
        "x-grok-client-version",
        HeaderValue::from_str(&grok_client_version(client_version))
            .context("Grok client version could not be encoded as an HTTP header")?,
    );
    headers.insert("User-Agent", HeaderValue::from_static("xai-grok-cli"));
    Ok(headers)
}

/// Only 401 kills the bearer: 403 is the NotEntitled tier gate no refresh
/// fixes, and with rotating refresh tokens a force-refresh loop would burn a
/// rotation per request. Identity headers ride per-request (the Chat
/// Completions client builder has no default-header hook).
#[derive(Clone, Default)]
pub struct XaiGrokOAuthPolicy {
    pub client_version: Option<String>,
}

impl crate::auth::http::OAuthHttpPolicy for XaiGrokOAuthPolicy {
    const REJECTION_STATUSES: &'static [u16] = &[401];

    fn merge_identity_headers(&self, headers: &mut HeaderMap) -> http_client::Result<()> {
        let identity = build_xai_grok_oauth_headers(self.client_version.as_deref())
            .map_err(|error| http_client::Error::Instance(error.into()))?;
        for (name, header_value) in identity.iter() {
            if !headers.contains_key(name) {
                headers.insert(name, header_value.clone());
            }
        }
        Ok(())
    }

    fn patch_request_body(
        &self,
        call: &gents_loop::provider_call::ProviderCall,
        req: Request<Bytes>,
    ) -> Request<Bytes> {
        let (mut parts, mut body) = req.into_parts();
        if let Some(admission) = &call.admission {
            if !parts.headers.contains_key("x-grok-conv-id") {
                if let Ok(value) = HeaderValue::from_str(admission.session_id()) {
                    parts.headers.insert("x-grok-conv-id", value);
                }
            }
        }
        if parts.uri.path().ends_with("/responses") {
            if let Some(patched) = patch_store_false(&body) {
                body = patched;
            }
        }
        Request::from_parts(parts, body)
    }
}

pub type XaiGrokOAuthHttpClient<S, H = crate::clients::provider_http::ProviderHttpClient> =
    crate::auth::http::BearerAuthHttpClient<S, XaiGrokOAuthPolicy, H>;

#[cfg(feature = "embedded-node")]
async fn build_authenticated_http(
    node: Arc<EmbeddedNode>,
    node_did: &str,
    account_ref: Option<&str>,
    client_version: Option<&str>,
    oauth_broker: Option<&OAuthBrokerClient>,
) -> Result<CapturingXaiGrokOAuthHttpClient> {
    let provider = XAI_OAUTH_PROVIDER;
    let bearer = match oauth_broker {
        Some(broker) => {
            let account = broker.resolve_account(provider, account_ref).await?;
            Arc::new(RuntimeBearer::Brokered(broker.bearer_for(&account)))
        }
        None => {
            let (bearer, _credential) = crate::auth::http::bootstrap_oauth_client(
                node,
                node_did,
                provider,
                OAuthRefreshKind::Xai,
                XAI_OAUTH_PRODUCT,
                crate::auth::credential::AccountPick::Reference(account_ref),
            )
            .await?;
            Arc::new(RuntimeBearer::Local(bearer))
        }
    };
    Ok(XaiGrokOAuthHttpClient::with_inner(
        bearer,
        crate::rendered_request::RenderedRequestCapturingHttpClient::<
            crate::clients::provider_http::ProviderHttpClient,
        >::default(),
    )
    .with_policy(XaiGrokOAuthPolicy {
        client_version: client_version.map(str::to_owned),
    }))
}

#[cfg(feature = "embedded-node")]
pub type CapturingXaiGrokOAuthHttpClient = XaiGrokOAuthHttpClient<
    RuntimeBearer,
    crate::rendered_request::RenderedRequestCapturingHttpClient<
        crate::clients::provider_http::ProviderHttpClient,
    >,
>;

#[cfg(feature = "embedded-node")]
pub async fn build_responses_client(
    node: Arc<EmbeddedNode>,
    node_did: &str,
    account_ref: Option<&str>,
    endpoint: &str,
    client_version: Option<&str>,
    oauth_broker: Option<&OAuthBrokerClient>,
) -> Result<crate::clients::openai_responses::OpenAiResponsesClient<CapturingXaiGrokOAuthHttpClient>>
{
    let endpoint = normalize_endpoint(endpoint);
    let http =
        build_authenticated_http(node, node_did, account_ref, client_version, oauth_broker).await?;
    crate::clients::openai_responses::OpenAiResponsesClient::new(
        "xai-oauth-managed",
        &endpoint,
        http,
        HeaderMap::new(),
        gents_loop::openai_responses_wire::ResponsesDialect::Xai,
    )
    .context("building Grok OAuth Responses client")
}

#[cfg(feature = "embedded-node")]
pub async fn build_chat_completions_client(
    node: Arc<EmbeddedNode>,
    node_did: &str,
    account_ref: Option<&str>,
    endpoint: &str,
    client_version: Option<&str>,
    oauth_broker: Option<&OAuthBrokerClient>,
) -> Result<crate::clients::openai_chat::OpenAiChatClient<CapturingXaiGrokOAuthHttpClient>> {
    let endpoint = normalize_endpoint(endpoint);
    let http =
        build_authenticated_http(node, node_did, account_ref, client_version, oauth_broker).await?;
    crate::clients::openai_chat::OpenAiChatClient::new("xai-oauth-managed", &endpoint, http)
        .context("building Grok OAuth Chat Completions client")
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::test_support::StaticBearer;

    #[nuclei::test]
    async fn injects_fresh_bearer() {
        let bearer = Arc::new(StaticBearer::new("tok-xyz"));
        let client = XaiGrokOAuthHttpClient::new(bearer.clone());
        let req = Request::builder()
            .method("POST")
            .uri("https://cli-chat-proxy.grok.com/v1/responses")
            .header("authorization", "Bearer STALE")
            .body(Bytes::from_static(br#"{"model":"grok-4.5"}"#))
            .unwrap();
        let prepared = client.prepare_for_test(req).await.unwrap();
        assert_eq!(
            prepared
                .headers()
                .get("authorization")
                .and_then(|value| value.to_str().ok()),
            Some("Bearer tok-xyz")
        );
        let body: serde_json::Value = serde_json::from_slice(prepared.body()).unwrap();
        assert_eq!(body["store"], false);
    }

    #[test]
    fn only_401_invalidates_bearer_403_is_a_tier_gate() {
        use crate::auth::http::{is_bearer_rejection, OAuthHttpPolicy as _};
        let statuses = XaiGrokOAuthPolicy::REJECTION_STATUSES;
        let unauthorized =
            http_client::Error::InvalidStatusCode("401".parse().expect("valid status"));
        let forbidden = http_client::Error::InvalidStatusCode("403".parse().expect("valid status"));
        assert!(is_bearer_rejection(statuses, &unauthorized));
        assert!(!is_bearer_rejection(statuses, &forbidden));
    }

    #[nuclei::test]
    async fn prepare_injects_identity_headers_when_absent() {
        let bearer = Arc::new(StaticBearer::new("tok-abc"));
        let client = XaiGrokOAuthHttpClient::new(bearer);
        let req = Request::builder()
            .method("POST")
            .uri("https://cli-chat-proxy.grok.com/v1/chat/completions")
            .body(Bytes::from_static(br#"{"model":"grok-4.5"}"#))
            .unwrap();
        let prepared = client.prepare_for_test(req).await.unwrap();
        for (name, expected) in [
            ("x-xai-token-auth", "xai-grok-cli"),
            ("x-authenticateresponse", "authenticate-response"),
            ("x-grok-client-identifier", "grok-shell"),
            ("user-agent", "xai-grok-cli"),
        ] {
            assert_eq!(
                prepared
                    .headers()
                    .get(name)
                    .and_then(|value| value.to_str().ok()),
                Some(expected),
                "{name} must be injected for proxy requests on any wire API"
            );
        }
        assert_eq!(
            prepared
                .headers()
                .get("x-grok-client-version")
                .and_then(|value| value.to_str().ok()),
            Some(grok_client_version(None).as_str())
        );
    }

    #[nuclei::test]
    async fn prepare_preserves_caller_supplied_identity_headers() {
        let bearer = Arc::new(StaticBearer::new("tok-abc"));
        let client = XaiGrokOAuthHttpClient::new(bearer);
        let req = Request::builder()
            .method("POST")
            .uri("https://cli-chat-proxy.grok.com/v1/responses")
            .header("x-grok-client-version", "9.9.9-custom")
            .body(Bytes::from_static(br#"{"model":"grok-4.5"}"#))
            .unwrap();
        let prepared = client.prepare_for_test(req).await.unwrap();
        assert_eq!(
            prepared
                .headers()
                .get("x-grok-client-version")
                .and_then(|value| value.to_str().ok()),
            Some("9.9.9-custom"),
            "caller-supplied identity headers must not be overwritten"
        );
    }

    #[test]
    fn classify_missing_points_at_grok_login() {
        let msg = classify_xai_auth_error(
            "did:key:zAgent",
            XAI_OAUTH_PROVIDER,
            &OAuthAuthProblem::Missing,
        );
        assert!(msg.contains("gents accounts login grok"), "{msg}");
    }

    /// The capture seam must be installed below this wrapper so the row
    /// carries the `store:false` Grok injects; swapping the order compiles,
    /// only composing the real stack catches it.
    #[nuclei::test]
    async fn the_captured_row_carries_the_store_false_grok_injects() {
        use crate::rendered_request::scope::{arm, test_scope, CaptureScopeKind};
        use crate::rendered_request::{
            AssemblyBuildPath, AssemblyTrace, RenderedCompletionRequest,
            RenderedRequestCaptureSink, RenderedRequestContext,
        };
        use gents_loop::test_support::counting_transport::CountingInner;
        use std::sync::Mutex;

        let terminal = CountingInner::default();
        let client = XaiGrokOAuthHttpClient::with_inner(
            Arc::new(StaticBearer::new("tok")),
            crate::rendered_request::RenderedRequestCapturingHttpClient::new(terminal.clone()),
        );

        let seen: Arc<Mutex<Vec<RenderedCompletionRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let sink_seen = Arc::clone(&seen);
        let sink: RenderedRequestCaptureSink = Arc::new(move |rendered| {
            let seen = Arc::clone(&sink_seen);
            Box::pin(async move {
                seen.lock().expect("seen").push(rendered);
                Ok(())
            })
        });
        let scope = test_scope(
            RenderedRequestContext {
                request_doc_id: "doc-1".to_string(),
                request_commit_cid: "bafy-request-commit".to_string(),
                request_id: "req-1".to_string(),
                node_did: "did:key:agent".to_string(),
                requester_did: String::new(),
                agent_did: "behavior".to_string(),
                session_id: "session".to_string(),
                model_name: "configured-model".to_string(),
                provider_family: None,
            },
            sink,
        );

        async {
            let call = gents_loop::provider_call::ProviderCall {
                capture: Some(scope),
                ..Default::default()
            };
            arm(
                call.capture.as_ref(),
                CaptureScopeKind::Inference,
                0,
                0,
                AssemblyTrace::from_effective_messages(AssemblyBuildPath::Budgeted, Vec::new()),
            )
            .expect("armed");
            let req = Request::builder()
                .method("POST")
                .uri("https://api.x.ai/v1/responses")
                .body(Bytes::from(
                    serde_json::to_vec(&serde_json::json!({
                        "model": "grok-4.5",
                        "input": [{"role": "user", "content": "hi"}],
                    }))
                    .expect("assembled body"),
                ))
                .expect("request");
            let _ = gents_loop::provider::http::Transport::send_streaming(&client, &call, req)
                .await
                .expect("send");
        }
        .await;

        let seen = seen.lock().expect("seen");
        assert_eq!(seen.len(), 1);
        assert_eq!(
            seen[0].request_json["store"],
            serde_json::Value::Bool(false),
            "the row must show the body after Grok's rewrite: {}",
            seen[0].request_json
        );
        assert_eq!(
            terminal.bodies().first().expect("a forwarded body"),
            &seen[0].request_json,
            "the persisted row and the bytes the network client received must be identical"
        );
    }

    #[test]
    fn patch_request_body_sets_x_grok_conv_id_from_session_admission() {
        use crate::auth::http::OAuthHttpPolicy as _;
        use gents_loop::provider_call::admission::AdmissionCallContext;

        let policy = XaiGrokOAuthPolicy::default();
        let mut request = crate::test_support::agent_request("req-grok-conv");
        request.session_id = "sess-grok-123".to_owned();
        let admission = AdmissionCallContext::for_request(&request, "agent", "backend");
        let call = gents_loop::provider_call::ProviderCall {
            admission: Some(admission),
            ..Default::default()
        };
        for uri in [
            "https://cli-chat-proxy.grok.com/v1/responses",
            "https://cli-chat-proxy.grok.com/v1/chat/completions",
        ] {
            let req = Request::builder()
                .method("POST")
                .uri(uri)
                .body(Bytes::from_static(br#"{"model":"grok-4.7"}"#))
                .unwrap();
            let patched = policy.patch_request_body(&call, req);
            assert_eq!(
                patched
                    .headers()
                    .get("x-grok-conv-id")
                    .and_then(|value| value.to_str().ok()),
                Some("sess-grok-123"),
                "x-grok-conv-id must be set for {uri}"
            );
        }
    }
}
