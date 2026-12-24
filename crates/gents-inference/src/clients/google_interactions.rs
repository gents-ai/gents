//! Google Interactions API client for the Google AI Ultra plan
//! (`POST <baseUrl>/interactions:createPerUserQuota`).

use std::sync::Arc;

use anyhow::Result;
use chrono::{Duration, Utc};
use defra_node::Node as EmbeddedNode;
use futures::StreamExt as _;
use gents_loop::account_usage::{UsageSource, UsageWindow};
use gents_loop::google_interactions_wire::{
    classify_http_error, default_model_name as wire_default_model_name, request_body,
    GoogleInteractionsStream,
};
use gents_loop::provider::completion::CompletionRequest;
use gents_loop::provider::error::CompletionError;
use gents_loop::provider::http::{self as http_client, HeaderMap, HeaderValue, Transport, Uri};
use gents_loop::provider::streaming::ModelStream;
use gents_loop::provider::{ProviderClient, ProviderModel};
use gents_loop::provider_call::ProviderCall;
use gents_loop::provider_input::ProviderInputError;
use gents_loop::provider_limit::{split_annotated_body, ProviderLimitHeaders};
use gents_protocol::google_ai_ultra_oauth::{BASE_URL, INTERACTIONS_PER_USER_QUOTA_PATH};
use serde_json::Value;

use crate::auth::credential::OAuthRefreshKind;
use crate::auth::google_refresh::{GOOGLE_AI_ULTRA_OAUTH_PRODUCT, GOOGLE_AI_ULTRA_PROVIDER};
use crate::backends::provider::BackendProviderOauthExt;
use crate::clients::openai_endpoint::{EndpointError, OpenAiEndpoint};
use crate::clients::provider_http::ProviderHttpClient;
use crate::rendered_request::RenderedRequestCapturingHttpClient;

pub const GOOGLE_AI_ULTRA_BASE_URL: &str = BASE_URL;

pub fn default_backend_endpoint() -> &'static str {
    GOOGLE_AI_ULTRA_BASE_URL
}

pub fn default_model_name() -> &'static str {
    wire_default_model_name()
}

pub fn normalize_endpoint(endpoint: &str) -> String {
    let trimmed = super::openai_endpoint::trimmed_base_url(endpoint);
    if trimmed.is_empty() {
        default_backend_endpoint().to_owned()
    } else {
        trimmed.to_owned()
    }
}

pub fn gents_client_identity(client_version: Option<&str>) -> String {
    let version = client_version
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(env!("CARGO_PKG_VERSION"));
    format!("gents/{version}")
}

pub fn build_google_interactions_headers(client_version: Option<&str>) -> Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    headers.insert("Accept", HeaderValue::from_static("text/event-stream"));
    let identity = HeaderValue::from_str(&gents_client_identity(client_version))?;
    headers.insert("User-Agent", identity.clone());
    headers.insert("x-goog-api-client", identity);
    Ok(headers)
}

/// Only 401 invalidates the cached bearer token: 403 is either missing scope,
/// service-disabled, or a non-Ultra account that a refresh cannot fix.
#[derive(Clone, Default)]
pub struct GoogleInteractionsOAuthPolicy {
    pub client_version: Option<String>,
}

impl crate::auth::http::OAuthHttpPolicy for GoogleInteractionsOAuthPolicy {
    const REJECTION_STATUSES: &'static [u16] = &[401];

    fn merge_identity_headers(&self, headers: &mut HeaderMap) -> http_client::Result<()> {
        let identity = build_google_interactions_headers(self.client_version.as_deref())
            .map_err(|error| http_client::Error::Instance(error.into()))?;
        for (name, value) in identity.iter() {
            if !headers.contains_key(name) {
                headers.insert(name, value.clone());
            }
        }
        Ok(())
    }
}

pub type GoogleInteractionsOAuthHttpClient<S, H = ProviderHttpClient> =
    crate::auth::http::BearerAuthHttpClient<S, GoogleInteractionsOAuthPolicy, H>;

pub type CapturingGoogleInteractionsHttpClient = GoogleInteractionsOAuthHttpClient<
    crate::auth::credential::RuntimeBearer,
    RenderedRequestCapturingHttpClient<ProviderHttpClient>,
>;

#[derive(Clone)]
pub struct GoogleInteractionsClient<T> {
    endpoint: OpenAiEndpoint<T>,
    usage: Option<Arc<crate::usage_observation::UsageReporter>>,
}

impl<T> GoogleInteractionsClient<T>
where
    T: Transport + Clone + 'static,
{
    pub fn new(base_url: &str, transport: T, headers: HeaderMap) -> Result<Self, EndpointError> {
        Ok(Self {
            endpoint: OpenAiEndpoint::new(
                "oauth-bearer-placeholder",
                base_url,
                INTERACTIONS_PER_USER_QUOTA_PATH,
                transport,
                headers,
            )?,
            usage: None,
        })
    }

    pub(crate) fn with_usage(
        mut self,
        usage: Arc<crate::usage_observation::UsageReporter>,
    ) -> Self {
        self.usage = Some(usage);
        self
    }

    pub fn destination(&self) -> &Uri {
        self.endpoint.uri()
    }
}

impl<T> ProviderClient for GoogleInteractionsClient<T>
where
    T: Transport + Clone + 'static,
{
    type CompletionModel = GoogleInteractionsModel<T>;

    fn completion_model(&self, model: &str) -> Self::CompletionModel {
        GoogleInteractionsModel {
            client: self.clone(),
            model: model.into(),
        }
    }
}

#[derive(Clone)]
pub struct GoogleInteractionsModel<T> {
    client: GoogleInteractionsClient<T>,
    model: Arc<str>,
}

impl<T> GoogleInteractionsModel<T> {
    fn body(&self, request: &CompletionRequest) -> Result<Value, ProviderInputError> {
        Ok(request_body(&self.model, request)?)
    }
}

impl<T> ProviderModel for GoogleInteractionsModel<T>
where
    T: Transport + Clone + 'static,
{
    async fn stream(
        &self,
        request: &CompletionRequest,
        call: &ProviderCall,
    ) -> Result<ModelStream, CompletionError> {
        let model_id = self.model.clone();
        let usage = self.client.usage.clone();
        let inner = self.client.endpoint.events(
            call,
            self.body(request),
            GoogleInteractionsStream::default(),
        )?;
        Ok(inner
            .map(move |item| {
                item.map_err(|error| classify_google_stream_error(error, &model_id, usage.as_ref()))
            })
            .boxed())
    }
}

/// Rewrites Google Interactions HTTP errors using Google's error classifier so
/// monthly allowance 429s carry `usage_exhausted` (and record a `monthly` 100%
/// window in the runtime's usage cache) and zero-limit/not-on-plan 429s become
/// permanent `CompletionError::ProviderError` failures rather than triggering
/// burst retries.
fn classify_google_stream_error(
    error: CompletionError,
    model_id: &str,
    usage: Option<&Arc<crate::usage_observation::UsageReporter>>,
) -> CompletionError {
    let CompletionError::HttpError(http_client::Error::InvalidStatusCodeWithMessage(status, raw)) =
        error
    else {
        return error;
    };
    let status_u16 = status.as_u16();
    let now = Utc::now();
    let limits = ProviderLimitHeaders::from_text(&raw);
    let retry_after_secs = limits
        .retry_at
        .and_then(|at| (at - now).num_seconds().try_into().ok());
    let (body, _) = split_annotated_body(&raw);
    let classified = classify_http_error(status_u16, retry_after_secs, body, model_id);

    if status_u16 == 429 && !classified.retryable {
        if classified.usage_exhausted {
            let resets_at = classified
                .reset_secs
                .map(|secs| now + Duration::seconds(secs.min(i64::MAX as u64) as i64))
                .or(limits.reset_at);
            let next_limits = ProviderLimitHeaders {
                retry_at: None,
                reset_at: resets_at,
                usage_exhausted: true,
                account_rotated: limits.account_rotated,
            };
            if let Some(reporter) = usage {
                reporter.record_window(UsageWindow {
                    label: classified.quota_window.unwrap_or("monthly").to_owned(),
                    window_minutes: None,
                    used_pct: 100.0,
                    resets_at,
                    source: UsageSource::Error,
                    observed_at: now,
                });
            }
            return CompletionError::HttpError(http_client::Error::InvalidStatusCodeWithMessage(
                status,
                next_limits.annotate(&classified.message),
            ));
        }
        return CompletionError::RequestError(classified.message.into());
    }

    CompletionError::HttpError(http_client::Error::InvalidStatusCodeWithMessage(
        status,
        limits.annotate(&classified.message),
    ))
}

/// Validates that a Google AI Ultra backend endpoint is either Google's
/// canonical HTTPS Generative Language host or a local loopback test host so
/// editable backend metadata cannot redirect a user's Google bearer token to
/// an untrusted third-party server.
pub fn validate_google_interactions_endpoint(endpoint: &str) -> Result<()> {
    let url = url::Url::parse(endpoint).map_err(|error| {
        anyhow::anyhow!("invalid Google AI Ultra endpoint {endpoint:?}: {error}")
    })?;
    let host = url
        .host_str()
        .ok_or_else(|| anyhow::anyhow!("Google AI Ultra endpoint has no host: {endpoint:?}"))?;
    let canonical =
        url.scheme() == "https" && host.eq_ignore_ascii_case("generativelanguage.googleapis.com");
    let loopback = matches!(url.scheme(), "http" | "https")
        && (host.eq_ignore_ascii_case("localhost")
            || host
                .trim_start_matches('[')
                .trim_end_matches(']')
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback()));
    anyhow::ensure!(
        canonical || loopback,
        "Google AI Ultra bearer tokens may only be sent to https://generativelanguage.googleapis.com (or a loopback test endpoint), refusing {endpoint:?}"
    );
    Ok(())
}

pub async fn build_google_interactions_client(
    cache: Arc<crate::usage_observation::UsageCache>,
    node: Arc<EmbeddedNode>,
    node_did: &str,
    account_ref: Option<&str>,
    endpoint: &str,
    client_version: Option<&str>,
) -> Result<GoogleInteractionsClient<CapturingGoogleInteractionsHttpClient>> {
    let endpoint = normalize_endpoint(endpoint);
    validate_google_interactions_endpoint(&endpoint)?;
    let resolved = crate::auth::http::resolve_runtime_oauth_bearer(
        &node,
        node_did,
        GOOGLE_AI_ULTRA_PROVIDER,
        &crate::backends::provider::BackendProviderKind::GoogleAiUltra
            .canonical_oauth_endpoint(&endpoint),
        OAuthRefreshKind::GoogleAiUltra,
        GOOGLE_AI_ULTRA_OAUTH_PRODUCT,
        account_ref,
    )
    .await?;
    let usage = crate::usage_observation::UsageReporter::new(cache, node, resolved.usage);
    let http = GoogleInteractionsOAuthHttpClient::with_inner(
        resolved.bearer,
        RenderedRequestCapturingHttpClient::new(ProviderHttpClient::with_usage(
            ProviderHttpClient::credential_client()?,
            usage.clone(),
        )),
    )
    .with_policy(GoogleInteractionsOAuthPolicy {
        client_version: client_version.map(str::to_owned),
    });
    Ok(GoogleInteractionsClient::new(&endpoint, http, HeaderMap::new())?.with_usage(usage))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::credential::AccountPick;
    use gents_loop::provider_limit::classify_attempt_provider_limit;
    use http::StatusCode;

    #[test]
    fn monthly_allowance_429_becomes_usage_exhausted_and_not_on_plan_is_provider_error() {
        let allowance_body = serde_json::json!({
            "error": {
                "code": "too_many_requests",
                "message": "You've reached your monthly Google AI Ultra allowance in third-party apps."
            }
        })
        .to_string();
        let err = classify_google_stream_error(
            CompletionError::HttpError(http_client::Error::InvalidStatusCodeWithMessage(
                StatusCode::TOO_MANY_REQUESTS,
                allowance_body,
            )),
            "gemini-4-hydrogen",
            None,
        );
        let msg = err.to_string();
        assert!(msg.contains("usage-exhausted"), "{msg}");
        let verdict = classify_attempt_provider_limit(&msg, Utc::now());
        assert!(
            matches!(
                verdict,
                Some(gents_loop::provider_limit::ProviderLimit::UsageExhausted(_))
            ),
            "{verdict:?}"
        );

        let zero_limit = serde_json::json!({
            "error": {"message": "Rate limit exceeded for model gemini-4-argon (limit: 0 tokens per day)"}
        })
        .to_string();
        let err = classify_google_stream_error(
            CompletionError::HttpError(http_client::Error::InvalidStatusCodeWithMessage(
                StatusCode::TOO_MANY_REQUESTS,
                zero_limit,
            )),
            "gemini-4-argon",
            None,
        );
        let rendered = err.to_string();
        assert!(
            matches!(err, CompletionError::RequestError(ref inner) if inner.to_string().contains("not available on the Google AI Ultra plan")),
            "{err:?}"
        );
        let loop_verdict = gents_loop::error::classify_loop_failure(
            &gents_loop::error::LoopFailureCause::Completion {
                failure: gents_loop::error::CompletionFailure::Request,
                reason: rendered.clone(),
            },
            &rendered,
        );
        assert!(
            matches!(
                loop_verdict.error,
                gents_loop::error::InferenceError::PermanentFailure { .. }
            ),
            "{loop_verdict:?}"
        );
    }

    #[test]
    fn transport_annotated_retry_after_does_not_break_json_or_fake_monthly_reset() {
        let mut headers = HeaderMap::new();
        headers.insert("retry-after", HeaderValue::from_static("30"));
        let body = serde_json::json!({
            "error": {
                "message": "quota exceeded",
                "details": [
                    {
                        "@type": "type.googleapis.com/google.rpc.QuotaFailure",
                        "violations": [{"quotaId": "GenerateContentPerMonth"}]
                    },
                    {
                        "@type": "type.googleapis.com/google.rpc.RetryInfo",
                        "retryDelay": "7200s"
                    }
                ]
            }
        })
        .to_string();
        let transport_err = crate::clients::provider_http::rejected_response_error(
            StatusCode::TOO_MANY_REQUESTS,
            &headers,
            &body,
        );
        let classified = classify_google_stream_error(
            CompletionError::HttpError(transport_err),
            "gemini-4-hydrogen",
            None,
        );
        let msg = classified.to_string();
        let verdict = classify_attempt_provider_limit(&msg, Utc::now());
        let Some(gents_loop::provider_limit::ProviderLimit::UsageExhausted(limit)) = verdict else {
            panic!("expected UsageExhausted, got {verdict:?} from {msg}");
        };
        let reset = limit.resets_at.expect("RetryInfo reset preserved");
        assert!(
            (reset - Utc::now()).num_seconds() > 7000,
            "expected ~7200s reset, not 30s Retry-After: {reset}"
        );

        let no_retry_info_body = serde_json::json!({
            "error": {
                "message": "You've reached your monthly Google AI Ultra allowance in third-party apps."
            }
        })
        .to_string();
        let transport_err = crate::clients::provider_http::rejected_response_error(
            StatusCode::TOO_MANY_REQUESTS,
            &headers,
            &no_retry_info_body,
        );
        let classified = classify_google_stream_error(
            CompletionError::HttpError(transport_err),
            "gemini-4-hydrogen",
            None,
        );
        let msg = classified.to_string();
        let Some(gents_loop::provider_limit::ProviderLimit::UsageExhausted(limit)) =
            classify_attempt_provider_limit(&msg, Utc::now())
        else {
            panic!("expected UsageExhausted from {msg}");
        };
        assert_eq!(
            limit.resets_at, None,
            "short 30s Retry-After must not become monthly reset"
        );
    }

    #[test]
    fn google_endpoint_validation_binds_bearer_to_google_or_loopback() {
        assert!(validate_google_interactions_endpoint(
            "https://generativelanguage.googleapis.com/v1beta"
        )
        .is_ok());
        assert!(validate_google_interactions_endpoint("http://127.0.0.1:8080/v1beta").is_ok());
        assert!(validate_google_interactions_endpoint("http://localhost:8080/v1beta").is_ok());
        assert!(validate_google_interactions_endpoint("https://evil.example.com/v1beta").is_err());
        assert!(validate_google_interactions_endpoint(
            "http://generativelanguage.googleapis.com/v1beta"
        )
        .is_err());
    }

    #[nuclei::test]
    async fn monthly_allowance_429_records_monthly_usage_window_in_cache() {
        let store = gents_documents::test_support::SignedHome::start(
            "google-interactions-usage",
            gents_store::node_extension::Extensions::none(),
        )
        .await;
        let node = store.node.clone();
        let node_did = store.node_identity.did();
        let access = crate::auth::credential::runtime_credential_access(&node, node_did).unwrap();
        let expires = Utc::now() + Duration::hours(1);
        crate::auth::credential::test_support::seed_credential(
            &access,
            node_did,
            GOOGLE_AI_ULTRA_PROVIDER,
            expires,
        )
        .await;
        let row = crate::auth::credential::resolve_oauth_credential(
            &access,
            node_did,
            GOOGLE_AI_ULTRA_PROVIDER,
            AccountPick::Reference(None),
        )
        .await
        .unwrap()
        .expect("seeded credential");

        let cache = Arc::new(crate::usage_observation::UsageCache::default());
        let mut records = cache.subscribe_records();
        let account = crate::usage_observation::UsageAccount::for_credential(&row);
        let reporter = crate::usage_observation::UsageReporter::new(
            cache.clone(),
            node.clone(),
            account.clone(),
        );
        let allowance_body = serde_json::json!({
            "error": {
                "code": "too_many_requests",
                "message": "You've reached your monthly Google AI Ultra allowance in third-party apps.",
                "details": [{"@type": "type.googleapis.com/google.rpc.RetryInfo", "retryDelay": "7200s"}]
            }
        })
        .to_string();
        let err = classify_google_stream_error(
            CompletionError::HttpError(http_client::Error::InvalidStatusCodeWithMessage(
                StatusCode::TOO_MANY_REQUESTS,
                allowance_body,
            )),
            "gemini-4-hydrogen",
            Some(&reporter),
        );
        assert!(err.to_string().contains("usage-exhausted"));
        records.changed().await.expect("usage record");
        let stored = crate::usage_observation::load_usage(&cache, &access, &account)
            .await
            .unwrap()
            .expect("cached usage observation");
        let view = crate::usage_observation::usage_view(
            Some(&stored),
            crate::backends::provider::BackendProviderKind::GoogleAiUltra,
            Utc::now(),
        );
        assert_eq!(view.windows.len(), 1);
        assert_eq!(view.windows[0].label, "monthly");
        assert!((view.windows[0].used_pct - 100.0).abs() < f64::EPSILON);
        assert!(view.windows[0].resets_at.is_some());
        assert_eq!(view.windows[0].source, UsageSource::Error);
    }
}
