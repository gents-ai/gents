#[cfg(feature = "embedded-node")]
use std::sync::Arc;

use anyhow::{Context, Result};
use bytes::Bytes;
use chrono::{DateTime, Duration, Utc};
#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;
use gents_loop::provider::http::{self as http_client, HeaderMap, HeaderValue, Request};
use gents_loop::provider_call::ProviderCall;
use gents_loop::provider_patches::patch_instructions_body;

use crate::auth::credential::{oauth_credential_id, OAuthCredential};
#[cfg(feature = "embedded-node")]
use crate::auth::credential::{
    OAuthBrokerClient, OAuthRefreshKind, RuntimeBearer, CHATGPT_OAUTH_PRODUCT,
};

pub const CHATGPT_CODEX_PROVIDER: &str = "chatgpt-codex";
const CHATGPT_CODEX_BASE_URL: &str = "https://chatgpt.com/backend-api/codex";

pub fn default_backend_endpoint() -> &'static str {
    CHATGPT_CODEX_BASE_URL
}

impl OAuthCredential {
    pub fn from_login_tokens(
        node_did: impl Into<String>,
        provider: impl Into<String>,
        id_token: &str,
        access_token: String,
        refresh_token: String,
        now: DateTime<Utc>,
    ) -> Self {
        let node_did = node_did.into();
        let provider = provider.into();
        let id_claims = crate::auth::chatgpt_refresh::decode_id_token_claims(id_token);
        let access_token_expires_at = crate::auth::chatgpt_refresh::jwt_expiration(&access_token)
            .or(id_claims.expires_at)
            .unwrap_or_else(|| now + Duration::hours(1));
        let provider_account_key = crate::auth::chatgpt_refresh::chatgpt_account_key(
            &access_token,
            Some(id_token),
            id_claims.account_id.as_deref(),
        );
        Self {
            doc_id: None,
            credential_id: oauth_credential_id(&node_did, &provider),
            node_did,
            provider,
            access_token,
            refresh_token,
            id_token: Some(id_token.to_string()),
            account_id: id_claims.account_id,
            chatgpt_plan_type: id_claims.plan_type,
            is_fedramp: id_claims.is_fedramp,
            access_token_expires_at,
            last_refresh: Some(now),
            enabled: true,
            account_ref: None,
            connected_at: None,
            provider_account_key,
            label: None,
        }
    }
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
        CHATGPT_CODEX_PROVIDER.to_string()
    } else {
        provider.to_string()
    }
}

pub fn build_chatgpt_codex_headers(
    account_id: Option<&str>,
    is_fedramp: bool,
    client_version: Option<&str>,
) -> Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    headers.insert("originator", HeaderValue::from_static("codex_cli_rs"));
    headers.insert(
        "User-Agent",
        HeaderValue::from_static(concat!("gents/", env!("CARGO_PKG_VERSION"))),
    );
    headers.insert(
        "Accept",
        HeaderValue::from_static("text/event-stream, application/json"),
    );
    if let Some(account_id) = account_id.map(str::trim).filter(|value| !value.is_empty()) {
        let account_id = HeaderValue::from_str(account_id)
            .context("ChatGPT account id could not be encoded as an HTTP header")?;
        headers.insert("ChatGPT-Account-ID", account_id);
    }
    if is_fedramp {
        headers.insert("X-OpenAI-Fedramp", HeaderValue::from_static("true"));
    }
    headers.insert(
        "version",
        HeaderValue::from_str(&chatgpt_codex_client_version(client_version))
            .context("ChatGPT Codex client version could not be encoded as an HTTP header")?,
    );
    Ok(headers)
}

/// The `version` the Codex backend is asked to accept; `None` is the built-in version.
pub fn chatgpt_codex_client_version(client_version: Option<&str>) -> String {
    client_version.map_or_else(|| CHATGPT_CODEX_CLIENT_VERSION.to_string(), str::to_string)
}

const CHATGPT_CODEX_CLIENT_VERSION: &str = "0.172.0";

#[derive(Clone, Default)]
pub struct ChatGptCodexPolicy;

impl crate::auth::http::OAuthHttpPolicy for ChatGptCodexPolicy {
    const REJECTION_STATUSES: &'static [u16] = &[401, 403];

    fn patch_request_body(&self, call: &ProviderCall, req: Request<Bytes>) -> Request<Bytes> {
        let (mut parts, body) = req.into_parts();
        let mut body = body;
        if parts.uri.path().ends_with("/responses") {
            for name in ["session_id", "x-client-request-id", "x-codex-turn-state"] {
                parts.headers.remove(name);
            }
            if let Some(affinity) = &call.routing_affinity {
                if let Ok(session) = HeaderValue::from_str(affinity.session()) {
                    parts.headers.insert("session_id", session.clone());
                    parts.headers.insert("x-client-request-id", session);
                }
                if let Some(mut token) = affinity
                    .token()
                    .and_then(|token| HeaderValue::from_str(token).ok())
                {
                    token.set_sensitive(true);
                    parts.headers.insert("x-codex-turn-state", token);
                }
            }
            if let Some(patched) = patch_instructions_body(&body) {
                body = patched;
            }
            let join = call
                .admission
                .as_ref()
                .and_then(|admission| admission.current_join());
            tracing::info!(
                call_id = join.as_ref().map(|join| join.call_id.as_str()),
                call_seq = join.as_ref().map(|join| join.call_seq),
                affinity_scope_present = call.routing_affinity.is_some(),
                session_header_present = parts.headers.contains_key("session_id"),
                client_request_header_present = parts.headers.contains_key("x-client-request-id"),
                turn_state_header_present = parts.headers.contains_key("x-codex-turn-state"),
                "Codex cache routing request"
            );
        }
        Request::from_parts(parts, body)
    }

    /// Every `/responses` call is a streaming send: the backend answers only
    /// as an event stream.
    fn patch_streaming(
        &self,
        call: &ProviderCall,
        response: http_client::StreamingResponse,
    ) -> http_client::StreamingResponse {
        retain_turn_state(call, response.headers());
        response
    }
}

fn retain_turn_state(call: &ProviderCall, headers: &HeaderMap) {
    let affinity = call.routing_affinity.as_ref();
    let returned = headers
        .get("x-codex-turn-state")
        .and_then(|header| header.to_str().ok());
    let retained = affinity.and_then(|affinity| affinity.token());
    let join = call
        .admission
        .as_ref()
        .and_then(|admission| admission.current_join());
    // Opaque routing tokens may carry provider state. Record presence and
    // equality only; body comparisons use the existing rendered captures.
    tracing::info!(
        call_id = join.as_ref().map(|join| join.call_id.as_str()),
        call_seq = join.as_ref().map(|join| join.call_seq),
        provider_request_id = headers
            .get("x-request-id")
            .and_then(|value| value.to_str().ok()),
        affinity_scope_present = affinity.is_some(),
        turn_state_header_present = headers.contains_key("x-codex-turn-state"),
        turn_state_header_valid = returned.is_some(),
        retained_turn_state_present = retained.is_some(),
        returned_turn_state_matches = retained.zip(returned).map(|(a, b)| a == b),
        "Codex cache routing response"
    );
    if let Some(affinity) = affinity {
        affinity.observe(returned);
    }
}

pub type ChatGptCodexHttpClient<S, H = crate::clients::provider_http::ProviderHttpClient> =
    crate::auth::http::BearerAuthHttpClient<S, ChatGptCodexPolicy, H>;

#[cfg(feature = "embedded-node")]
pub struct CodexClientParams<'a> {
    pub node_did: &'a str,
    pub account_ref: Option<&'a str>,
    pub endpoint: &'a str,
    pub service_tier: Option<crate::resolved::ServiceTier>,
    pub client_version: Option<&'a str>,
    pub oauth_broker: Option<&'a OAuthBrokerClient>,
}

#[cfg(feature = "embedded-node")]
pub async fn build_responses_client(
    cache: Arc<crate::usage_observation::UsageCache>,
    node: Arc<EmbeddedNode>,
    params: CodexClientParams<'_>,
) -> Result<
    crate::clients::openai_responses::OpenAiResponsesClient<
        ChatGptCodexHttpClient<
            RuntimeBearer,
            crate::rendered_request::RenderedRequestCapturingHttpClient<
                crate::clients::provider_http::ProviderHttpClient,
            >,
        >,
    >,
> {
    let provider = CHATGPT_CODEX_PROVIDER;
    let (bearer, account_id, is_fedramp, usage_account) = match params.oauth_broker {
        Some(broker) => {
            let account = broker.resolve_account(provider, params.account_ref).await?;
            let bearer = Arc::new(RuntimeBearer::Brokered(broker.bearer_for(&account)));
            let usage_account =
                crate::usage_observation::UsageAccount::for_brokered(params.node_did, &account);
            (
                bearer,
                account.account_id,
                account.is_fedramp,
                usage_account,
            )
        }
        None => {
            let (bearer, credential) = crate::auth::http::bootstrap_oauth_client(
                node.clone(),
                params.node_did,
                provider,
                OAuthRefreshKind::ChatGpt,
                CHATGPT_OAUTH_PRODUCT,
                crate::auth::credential::AccountPick::Reference(params.account_ref),
            )
            .await?;
            let usage_account = crate::usage_observation::UsageAccount::for_credential(&credential);
            (
                Arc::new(RuntimeBearer::Local(bearer)),
                credential.account_id,
                credential.is_fedramp,
                usage_account,
            )
        }
    };
    let headers =
        build_chatgpt_codex_headers(account_id.as_deref(), is_fedramp, params.client_version)?;
    let endpoint = normalize_endpoint(params.endpoint);
    let usage = crate::usage_observation::UsageReporter::new(cache, node, usage_account);
    let inner_http = crate::clients::provider_http::ProviderHttpClient::with_usage(
        net::http::Client::new(gents_protocol::graphql::process_edge()?),
        usage,
    );
    let http = ChatGptCodexHttpClient::with_inner(
        bearer,
        crate::rendered_request::RenderedRequestCapturingHttpClient::new(inner_http),
    )
    .with_policy(ChatGptCodexPolicy);
    crate::clients::openai_responses::OpenAiResponsesClient::new(
        "chatgpt-oauth-managed",
        &endpoint,
        http,
        headers,
        gents_loop::openai_responses_wire::ResponsesDialect::ChatGptCodex,
    )
    .map(|client| client.with_service_tier(params.service_tier))
    .context("building ChatGPT Codex Responses client")
}

#[cfg(test)]
mod usage_tests;

#[cfg(test)]
mod tests;
